use crate::cmd::new::{MANAGED, git};
use crate::cmd::{add, ci, doctor};
use crate::project::{Pm, Project, read_json, write_json};
use crate::{proc, ui};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(clap::Args, Default)]
pub struct Args {
    /// Upgrade the Expo SDK, also to a beta [default: to the newest stable one]
    #[arg(long, value_name = "N")]
    sdk: Option<Option<u32>>,
    /// Upgrade the libraries `foam add` knows, like NativeWind, MMKV and Zustand
    #[arg(long)]
    libs: bool,
    /// Upgrade the tooling foam manages: the project's own foam, oxlint, oxfmt and the generated CI workflow
    #[arg(long)]
    tools: bool,
    /// Show what would change and change nothing
    #[arg(long)]
    dry_run: bool,
    /// Go on with uncommitted changes, or without a Git repository to undo the upgrade with
    #[arg(long)]
    no_warn: bool,
}

/// Name, installed version, new version.
type Change = (String, String, String);

struct Outdated {
    current: u32,
    /// The SDK asked for, else the newest stable one.
    newest: u32,
    beta: bool,
    /// The versions Expo wants on the newest SDK.
    wanted: Value,
    /// Packages that do not match the current SDK. Only looked up when the SDK itself stays.
    mismatched: Vec<Change>,
    tools: Vec<Change>,
}

pub fn run(args: Args) -> Result<()> {
    let mut project = Project::find()?;
    let found = ui::step("Look for updates", |_| outdated(&project, args.sdk.flatten()))?;
    let sdk_outdated = found.newest > found.current || !found.mismatched.is_empty();
    let sdk_hint = if found.newest > found.current {
        format!("{} -> {}", found.current, found.newest)
    } else if sdk_outdated {
        format!("SDK {}, but some packages do not match it", found.current)
    } else {
        format!("SDK {} and its packages are up to date", found.current)
    };

    let (sdk, libs, tools) = if args.sdk.is_some() || args.libs || args.tools {
        (args.sdk.is_some(), args.libs, args.tools)
    } else if args.dry_run {
        (true, true, true)
    } else {
        let tools_hint = if found.tools.is_empty() { "up to date" } else { "the project's own foam, oxlint, oxfmt and the generated CI workflow" };
        let items = [ui::Item::new("Expo SDK", &sdk_hint), ui::Item::new("Libraries", "the ones `foam add` knows"), ui::Item::new("foam tooling", tools_hint)];
        let picked = ui::multiselect("What do you want to upgrade?", &items, &[0, 1, 2])?;
        (picked.contains(&0), picked.contains(&1), picked.contains(&2))
    };

    let (mut lib_changes, mut majors) = (vec![], vec![]);
    if libs {
        // Libraries have to fit the SDK the project ends up with.
        let other = if !sdk && found.newest > found.current { Some(expo_versions(found.current)?) } else { None };
        let wanted = other.as_ref().unwrap_or(&found.wanted);
        (lib_changes, majors) = ui::step("Look up the libraries", |_| libraries(&project, wanted))?;
        // Expo already moves the ones on its own list.
        lib_changes.retain(|(name, ..)| !sdk || wanted[name].is_null());
    }
    if sdk {
        let changes = if found.newest > found.current { sdk_changes(&project, &found) } else { found.mismatched.clone() };
        show(&format!("Expo SDK: {sdk_hint}"), &changes);
        // Expo leaves these at their last version, which was made for another SDK.
        let had = project.node_module("expo").and_then(|d| read_json(&d.join("bundledNativeModules.json")).ok()).unwrap_or_default();
        for (name, _) in doctor::dependencies(&project).filter(|(n, _)| !had[n].is_null() && found.wanted[n].is_null()) {
            ui::warn(&format!("{name} is not part of SDK {} any more. Remove it, the changelog says what replaces it", found.newest));
        }
    }
    if libs {
        show(if lib_changes.is_empty() { "Libraries: up to date" } else { "Libraries:" }, &lib_changes);
    }
    if tools {
        show(if found.tools.is_empty() { "foam tooling: up to date" } else { "foam tooling:" }, &found.tools);
    }
    if !majors.is_empty() {
        ui::info("Left out, because a new major version can break your code. Install one with:");
        for (name, from, to) in &majors {
            // foam chooses the version itself where a recipe needs an exact one.
            let version = if add::known(name).flatten().is_some() { String::new() } else { format!("@{to}") };
            println!("    foam add {name}{version}  (from {from} to {to})");
        }
    }
    if args.dry_run {
        if tools && generated_workflow(&project) {
            ui::info("The workflow from `foam ci` is written again if this foam makes a different one");
        }
        ui::ok("Nothing was changed");
        return Ok(());
    }
    let work = sdk && sdk_outdated || !lib_changes.is_empty() || tools && (!found.tools.is_empty() || generated_workflow(&project));
    if work && !args.no_warn && !may_change(&project)? {
        return Ok(());
    }

    let pm = project.pm.name();
    let mut changed = false;
    if sdk && sdk_outdated {
        let first = (found.current + 1).min(found.newest);
        for v in first..=found.newest {
            let expo = format!("expo@^{v}.0.0");
            let renamed = replaced(&project, v);
            let moves = v > found.current;
            let title = if moves { format!("Upgrade to Expo SDK {v}") } else { format!("Match the packages to SDK {v}") };
            ui::step(&title, |s| {
                for (old, new) in &renamed {
                    // Before the install, so that one run takes the old package out and brings the new one in.
                    rename_dependency(&project, old, new, found.wanted[new].as_str().unwrap_or("*"))?;
                }
                let expo_install = |package: &str| {
                    let mut c = project.expo_install(&[package])?;
                    if project.pm == Pm::Npm {
                        // npm compares the new versions with the old installed ones and gives up. Relax that, then let a normal install check the result.
                        c.env("npm_config_legacy_peer_deps", "true");
                    }
                    s.run(&mut c)
                };
                // `expo install expo --fix` does both, but the second part through npx, which cannot start Expo in a pnpm project on Windows.
                if moves {
                    expo_install(&expo)?;
                }
                expo_install("--fix")?;
                if project.pm == Pm::Npm { s.run(project.pm_cmd()?.arg("install")) } else { Ok(()) }
            })
            .with_context(|| format!("the upgrade to SDK {v} stopped halfway. To undo it, restore package.json and the lockfile from git and run `{pm} install`{}", undecided(pm)))?;
            project = Project::load(&project.root)?;
            if project.sdk() != Some(v) {
                bail!("SDK {v} was not installed, `expo` is still at {}. See {}", project.installed_version("expo").unwrap_or_default(), ui::log_path().display());
            }
            for (old, new) in renamed {
                let files = rename_imports(&project, old, new)?;
                ui::ok(&format!("{old} is now {new}, and foam changed the imports in {files} files"));
            }
        }
        changed = true;
    }
    if !lib_changes.is_empty() {
        let versions: Vec<_> = lib_changes
            .iter()
            .filter_map(|(name, _, to)| {
                let old = doctor::dependencies(&project).find(|(n, _)| n == name)?.1.to_string();
                // A version from a recipe or from Expo's list is taken as it is.
                let given = add::known(name).flatten().is_some() || !found.wanted[name].is_null();
                let new = if given { to.clone() } else { with_sign(&old, to) };
                Some((name.clone(), old, new))
            })
            .collect();
        ui::step("Upgrade the libraries", |s| {
            if lib_changes.iter().any(|(name, ..)| name == "nativewind") {
                add::pin_lightningcss(&project)?;
            }
            doctor::set_versions(&project, &versions, &["install"], s)
        })
        .with_context(|| format!("the libraries were not upgraded{}. Run `{pm} install` to get the old ones back{}", if changed { ", the SDK was" } else { "" }, undecided(pm)))?;
        project = Project::load(&project.root)?;
        changed = true;
    }
    if changed {
        expo_doctor(&project)?;
    }
    if sdk && found.newest > found.current {
        native_folders(&project, found.current, found.newest);
        for v in found.current + 1..=found.newest {
            let beta = if found.beta && v == found.newest { "-beta" } else { "" };
            ui::info(&format!("Breaking changes in SDK {v}: https://expo.dev/changelog/sdk-{v}{beta}"));
        }
    }
    if tools {
        if !found.tools.is_empty() {
            // Not the exact version: pnpm and Yarn can refuse releases younger than a day, and then take the one before.
            let packages: Vec<String> = found.tools.iter().map(|(n, ..)| format!("{n}@latest")).collect();
            ui::step("Upgrade the foam tooling", |s| s.run(project.pm_cmd()?.args(project.pm.add_args(true)).args(&packages)))
                .with_context(|| format!("the tooling was not upgraded, everything before it was. Retry with `foam upgrade --tools{}`", if changed { " --no-warn" } else { "" }))?;
            ui::info(&format!("New versions can format or lint differently: run `{pm} run format` and `{pm} run lint`"));
            changed = true;
        }
        if ci::regenerate(&project)? {
            ui::ok("Regenerated the CI workflow");
            changed = true;
        }
    }
    ui::ok(if changed { "Done. Review the changes with `git diff`, then run `foam dev`" } else { "Nothing to upgrade" });
    Ok(())
}

fn show(title: &str, changes: &[Change]) {
    ui::info(title);
    let width = changes.iter().map(|(name, ..)| name.len()).max().unwrap_or(0);
    changes.iter().for_each(|(name, from, to)| println!("    {name:width$}  {from} -> {to}"));
}

/// Warns when Git could not undo the upgrade, and asks. Without a terminal that is an error.
fn may_change(project: &Project) -> Result<bool> {
    let risk = match git(&project.root, &["status", "--porcelain"]) {
        Err(_) => "This project is not in a Git repository, so nothing can undo the upgrade",
        Ok(changes) if !changes.is_empty() => "There are uncommitted changes. The upgrade mixes with them, and undoing it in Git would undo them too",
        Ok(_) => return Ok(true),
    };
    ui::warn(risk);
    if !ui::interactive() {
        bail!("nothing was changed. Commit the project first, or pass --no-warn to upgrade anyway");
    }
    let go_on = ui::confirm("Upgrade anyway?", false)?;
    if !go_on {
        ui::info("Nothing was changed");
    }
    Ok(go_on)
}

fn generated_workflow(project: &Project) -> bool {
    let files = std::fs::read_dir(project.repo_root().join(".github/workflows")).into_iter().flatten().flatten();
    files.into_iter().any(|f| std::fs::read_to_string(f.path()).is_ok_and(|t| t.contains("`foam upgrade` keeps it current")))
}

/// The Expo SDK asked for, else the newest stable one, and the npm tag of its packages.
pub fn release(sdk: Option<u32>) -> Result<(u32, String)> {
    let tags = proc::output(proc::cmd("npm")?.args(["view", "expo", "dist-tags", "--json"])).context("could not look up the Expo SDKs, check your connection")?;
    pick_release(&serde_json::from_str(&tags).context("npm returned unexpected versions for `expo`")?, sdk)
}

fn pick_release(tags: &Value, sdk: Option<u32>) -> Result<(u32, String)> {
    let major = |tag: &str| tags[tag].as_str()?.split('.').next()?.parse::<u32>().ok();
    let latest = major("latest").context("npm returned no newest version for `expo`")?;
    let sdk = sdk.unwrap_or(latest);
    // A beta lives on `next`. It has a tag with its number too, but that one stays behind.
    let tag = if sdk > latest && major("next") == Some(sdk) { "next".to_string() } else { format!("sdk-{sdk}") };
    if sdk != latest && major(&tag) != Some(sdk) {
        let mut known: Vec<u32> = tags.as_object().into_iter().flatten().filter(|(t, _)| t.starts_with("sdk-") || ["latest", "next"].contains(&t.as_str())).filter_map(|(t, _)| major(t)).collect();
        known.sort();
        known.dedup();
        bail!("there is no Expo SDK {sdk}. Choose one of {}", known.iter().map(u32::to_string).collect::<Vec<_>>().join(", "));
    }
    Ok((sdk, tag))
}

/// Newest stable version of an npm package.
pub fn latest(package: &str) -> Result<String> {
    proc::output(proc::cmd("npm")?.args(["view", package, "version"])).with_context(|| format!("could not look up the newest {package}, check your connection"))
}

fn outdated(project: &Project, sdk: Option<u32>) -> Result<Outdated> {
    let current = project.sdk().context("could not read the version of `expo`, install your dependencies first")?;
    std::thread::scope(|scope| {
        let tools: Vec<_> = MANAGED.iter().filter(|t| project.has(t)).map(|t| (*t, scope.spawn(move || latest(t)))).collect();
        let (wanted_sdk, tag) = release(sdk)?;
        if sdk.is_some_and(|n| n < current) {
            bail!("this project is on SDK {current}, and foam cannot go back to SDK {wanted_sdk}");
        }
        // A project on a beta is ahead of the newest stable SDK.
        let newest = wanted_sdk.max(current);
        let wanted = expo_versions(newest)?;
        let mut wrong: Vec<Change> = vec![];
        if newest == current {
            let text = |v: &Value| v.as_str().map(String::from);
            wrong = mismatched(project)?.iter().filter_map(|d| Some((text(&d["packageName"])?, text(&d["actualVersion"])?, text(&d["expectedVersionOrRange"])?))).collect();
            wrong.extend(renames(project, current, &wanted));
        }
        let mut old = vec![];
        for (name, version) in tools {
            let version = version.join().unwrap()?;
            let have = project.installed_version(name).unwrap_or_else(|| "not installed".into());
            if have != version {
                old.push((name.to_string(), have, version));
            }
        }
        Ok(Outdated { current, newest, beta: tag == "next", wanted, mismatched: wrong, tools: old })
    })
}

/// The lists `expo install` takes its versions from. The installed `expo` only has the one for its own SDK.
fn expo_versions(sdk: u32) -> Result<Value> {
    const SCRIPT: &str = "
const get = (path) => fetch('https://api.expo.dev/v2/' + path, { signal: AbortSignal.timeout(20000) }).then((r) => r.json()).then((r) => r.data);
const sdk = process.argv[1] + '.0.0';
Promise.all([get(`sdks/${sdk}/native-modules`), get('versions/latest')]).then(([modules, { sdkVersions }]) => {
  const { relatedPackages, expoVersion: expo, facebookReactVersion: react, facebookReactNativeVersion: native } = sdkVersions[sdk];
  const listed = Object.fromEntries(modules.map((m) => [m.npmPackage, m.versionRange]));
  console.log(JSON.stringify({ ...listed, ...relatedPackages, expo, react, 'react-dom': react, 'react-native': native }));
});";
    let list = doctor::node(SCRIPT, &[&sdk.to_string()]).with_context(|| format!("could not get the versions for SDK {sdk} from Expo"))?;
    serde_json::from_str(&list).context("Expo returned an unexpected list of versions")
}

/// What `expo install --fix` changes for another SDK.
fn sdk_changes(project: &Project, found: &Outdated) -> Vec<Change> {
    let skip = project.pkg["expo"]["install"]["exclude"].as_array().cloned().unwrap_or_default();
    let moved = replaced(project, found.newest);
    let fixed = doctor::dependencies(project).filter(|(n, _)| !skip.iter().any(|s| s == n) && !moved.iter().any(|(old, _)| old == n)).filter_map(|(name, _)| {
        let expo = format!("^{}.0.0", found.newest);
        let (from, to) = (project.installed_version(name)?, if name == "expo" { &expo } else { found.wanted[name].as_str()? });
        (!fits(&from, to)).then(|| (name.to_string(), from, to.to_string()))
    });
    fixed.chain(renames(project, found.newest, &found.wanted)).collect()
}

/// What to add to an error when the package manager only stopped because of install scripts nobody allowed or refused yet.
fn undecided(pm: &str) -> String {
    let log = std::fs::read_to_string(ui::log_path()).unwrap_or_default();
    if log.contains("_IGNORED_BUILDS") { format!(". Before you try again, run `{pm} approve-builds`: until then every install of {pm} fails") } else { String::new() }
}

/// Packages of the project that have another name on this SDK, old and new.
fn replaced(project: &Project, sdk: u32) -> Vec<(&'static str, &'static str)> {
    add::RENAMED.iter().filter(|(since, old, _)| sdk >= *since && project.has(old)).map(|(_, old, new)| (*old, *new)).collect()
}

fn renames(project: &Project, sdk: u32, wanted: &Value) -> Vec<Change> {
    let new = |new: &str| format!("{new} {}", wanted[new].as_str().unwrap_or_default());
    replaced(project, sdk).into_iter().map(|(old, name)| (old.to_string(), project.installed_version(old).unwrap_or_default(), new(name))).collect()
}

fn rename_dependency(project: &Project, old: &str, new: &str, version: &str) -> Result<()> {
    let path = project.root.join("package.json");
    let mut pkg = read_json(&path)?;
    for section in ["dependencies", "devDependencies"] {
        if let Some(list) = pkg[section].as_object_mut()
            && list.remove(old).is_some()
        {
            list.insert(new.into(), version.into());
            list.sort_keys();
        }
    }
    write_json(&path, &pkg)
}

/// Points the project's imports to the new name of a package. Returns how many files changed.
fn rename_imports(project: &Project, old: &str, new: &str) -> Result<usize> {
    let mut files = vec![];
    doctor::source_files(&project.root, &mut files);
    let mut count = 0;
    for file in files {
        let before = std::fs::read_to_string(&file)?;
        let after = rename_modules(&before, old, new);
        if after != before {
            std::fs::write(&file, after)?;
            count += 1;
        }
    }
    Ok(count)
}

/// Only whole module names in quotes and the paths below them, not text that mentions the package.
fn rename_modules(source: &str, old: &str, new: &str) -> String {
    ['\'', '"', '`'].iter().fold(source.to_string(), |text, q| text.replace(&format!("{q}{old}{q}"), &format!("{q}{new}{q}")).replace(&format!("{q}{old}/"), &format!("{q}{new}/")))
}

// ---- libraries ----

/// Packages that only work next to the same release of another one. A name that ends with `/` stands for everything in that scope.
const SAME_RELEASE: &[(&str, &str)] = &[("@react-native-firebase/", "@react-native-firebase/app"), ("react-native-purchases-ui", "react-native-purchases")];

/// Packages that follow others past their own major version, because the code in those was made for a newer one.
const RUNTIMES: &[(&str, &[&str])] = &[
    ("react-native-css", &["nativewind"]),
    ("react-native-nitro-image", &["react-native-vision-camera"]),
    ("react-native-nitro-modules", &["react-native-mmkv", "react-native-unistyles", "react-native-vision-camera", "react-native-nitro-image"]),
];

/// New versions for the libraries `foam add` knows, and the major ones that are left out.
fn libraries(project: &Project, wanted: &Value) -> Result<(Vec<Change>, Vec<Change>)> {
    // Specs like `file:../x`, `workspace:*` or `user/repo` do not come from npm.
    let known = doctor::dependencies(project).filter(|(_, spec)| !spec.contains([':', '/']));
    let libs: Vec<_> = known.filter_map(|(name, _)| Some((name, add::known(name)?, project.installed_version(name)?))).collect();
    let on_npm: Vec<&str> = libs.iter().filter(|(name, pin, _)| pin.is_none() && wanted[name].is_null()).map(|(name, ..)| *name).collect();
    let npm = if on_npm.is_empty() { Value::Null } else { published(project, wanted, &on_npm)? };

    let (mut changes, mut majors) = (BTreeMap::new(), BTreeMap::new());
    for (name, pin, from) in &libs {
        let (to, major) = match (wanted[name].as_str(), pin) {
            (Some(range), _) => ((!fits(from, range)).then(|| range.to_string()), None),
            (_, Some(pin)) => choose(from, &[pin], pin),
            _ => {
                let versions: Vec<&str> = npm[name]["versions"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                choose(from, &versions, npm[name]["latest"].as_str().unwrap_or_default())
            }
        };
        to.map(|to| changes.insert(*name, to));
        major.map(|to| majors.insert(*name, to));
    }
    for (name, leaders) in RUNTIMES {
        if leaders.iter().any(|l| changes.contains_key(l))
            && let Some(to) = majors.remove(name)
        {
            changes.insert(name, to);
        }
    }
    for (name, _, from) in &libs {
        let Some((_, leader)) = SAME_RELEASE.iter().find(|(n, leader)| name != leader && (n == name || n.ends_with('/') && name.starts_with(n))) else { continue };
        let Some(release) = changes.get(leader).cloned().or_else(|| project.installed_version(leader)) else { continue };
        majors.remove(name);
        if release == *from { changes.remove(name) } else { changes.insert(name, release) };
    }
    let list = |found: BTreeMap<&str, String>| libs.iter().filter_map(|(name, _, from)| Some((name.to_string(), from.clone(), found.get(name)?.clone()))).collect();
    Ok((list(changes), list(majors)))
}

/// What npm has of each package: the newest release, and every version that fits the SDK. Without deprecated ones, and without
/// those younger than a day, which some package managers refuse to install.
fn published(project: &Project, wanted: &Value, names: &[&str]) -> Result<Value> {
    const SCRIPT: &str = "
const [native, list, ...names] = process.argv.slice(1);
const semver = require('node:module').createRequire(native)('semver');
const sdk = JSON.parse(list);
const fits = ({ peerDependencies = {}, peerDependenciesMeta = {} }) => Object.entries(peerDependencies).every(([name, range]) =>
  !sdk[name] || peerDependenciesMeta[name]?.optional || semver.satisfies(semver.minVersion(sdk[name]), range, { includePrerelease: true }));
Promise.all(names.map(async (name) => {
  const r = await fetch('https://registry.npmjs.org/' + name, { signal: AbortSignal.timeout(30000) });
  if (!r.ok) throw new Error(`npm answered ${r.status} for ${name}`);
  const { versions, time, 'dist-tags': tags } = await r.json();
  const usable = Object.keys(versions).filter((v) => !versions[v].deprecated && Date.now() - Date.parse(time[v]) > 864e5 && fits(versions[v]));
  return [name, { latest: tags.latest, versions: usable }];
})).then((all) => console.log(JSON.stringify(Object.fromEntries(all))));";
    let native = project.node_module("react-native").context("react-native is not installed")?.join("package.json");
    let list = wanted.to_string();
    let found = doctor::node(SCRIPT, &[&[&*native.to_string_lossy(), &list], names].concat()).context("could not look up the libraries on npm")?;
    serde_json::from_str(&found).context("npm returned an unexpected answer")
}

/// Sorts like semver: the three numbers, a release above its prereleases, then the parts of the prerelease, where text is above numbers.
type Version = ([u64; 3], bool, Vec<(u64, String)>);

/// Reads `1.2.3-rc.1`, also with the sign of a range in front.
fn version(text: &str) -> Option<Version> {
    let text = text.trim_start_matches(['^', '~', '=', 'v']).split('+').next()?;
    let (numbers, pre) = text.split_once('-').unwrap_or((text, ""));
    let mut n = numbers.split('.').map(|n| n.parse().ok());
    let numbers = [n.next()??, n.next()??, n.next()??];
    let parts = pre.split('.').filter(|p| !p.is_empty()).map(|p| p.parse().map_or((u64::MAX, p.to_string()), |n| (n, String::new())));
    Some((numbers, pre.is_empty(), parts.collect()))
}

/// Whether two versions are equal up to the first number that is not 0, the part `^` keeps.
fn compatible(a: &Version, b: &Version) -> bool {
    let kept = a.0.iter().position(|n| *n > 0).unwrap_or(2);
    a.0[..=kept] == b.0[..=kept]
}

/// Whether an installed version is what Expo asks for with `1.2.3`, `~1.2.3` or `^1.2.3`.
fn fits(installed: &str, range: &str) -> bool {
    let (Some(have), Some(want)) = (version(installed), version(range)) else { return true };
    match range.chars().next() {
        Some('^') => compatible(&want, &have) && have >= want,
        Some('~') => want.0[..2] == have.0[..2] && have >= want,
        _ => have == want,
    }
}

/// The newest version `^installed` allows, and the newest one past that. Neither goes beyond the release npm calls the latest.
fn choose(installed: &str, published: &[&str], latest: &str) -> (Option<String>, Option<String>) {
    let Some(have) = version(installed) else { return (None, None) };
    let latest = version(latest).filter(|l| *l >= have);
    let newest = |same: bool| {
        let newer = published.iter().filter_map(|v| Some((version(v)?, *v))).filter(|(v, _)| *v > have && latest.as_ref().is_none_or(|l| v <= l) && compatible(&have, v) == same);
        // Prereleases only after another prerelease of the same version, as in npm, or when one is the latest.
        newer.filter(|(v, _)| v.1 || (!have.1 && v.0 == have.0) || latest.as_ref() == Some(v)).max().map(|(_, v)| v.to_string())
    };
    (newest(true), newest(false))
}

/// The new version with the `^`, `~` or neither that package.json has now. Ranges from Expo stay as they are.
fn with_sign(old: &str, to: &str) -> String {
    let sign = match old.chars().next() {
        _ if to.starts_with(['^', '~']) => "",
        Some('~') => "~",
        Some(c) if c.is_ascii_digit() => "",
        _ => "^",
    };
    format!("{sign}{to}")
}

// ---- SDK ----

/// Packages whose version does not fit the installed SDK, as Expo lists them: packageName, packageType, expectedVersionOrRange.
fn mismatched(project: &Project) -> Result<Vec<Value>> {
    // Exits with 1 when something does not match, so `proc::output` does not fit.
    let out = project.expo()?.args(["install", "--check", "--json"]).output()?;
    parse_mismatched(&String::from_utf8_lossy(&out.stdout))
        .with_context(|| format!("`expo install --check` failed: {}", String::from_utf8_lossy(&out.stderr).trim()))
}

fn parse_mismatched(json: &str) -> Option<Vec<Value>> {
    let v: Value = serde_json::from_str(json.get(json.find('{')?..)?).ok()?;
    v["dependencies"].as_array().cloned()
}

/// Shows what expo-doctor says. Its findings do not undo the upgrade, so they are not an error.
fn expo_doctor(project: &Project) -> Result<()> {
    let (passed, report) = ui::step("Run expo-doctor", |s| {
        let mut report = vec![];
        let run = s.run_each(proc::cmd("npx")?.args(["--yes", "expo-doctor@latest"]).current_dir(&project.root), |l| report.push(l.to_string()));
        Ok((run.is_ok(), report))
    })?;
    if passed {
        ui::ok("expo-doctor found no problems");
    } else {
        ui::warn(&format!("expo-doctor found problems:\n  {}", report.join("\n  ")));
        let mentions = |text: &str| report.iter().any(|l| l.contains(text));
        if mentions("noxcturnalTransformWorker") {
            ui::info("The noxcturnalTransformWorker message is harmless: Expo reads the setting, but expo-doctor does not know it yet");
        }
    }
    Ok(())
}

fn native_folders(project: &Project, from: u32, to: u32) {
    for dir in ["android", "ios"].into_iter().filter(|d| project.root.join(d).is_dir()) {
        if git(&project.root, &["ls-files", dir]).is_ok_and(|files| files.is_empty()) && git(&project.root, &["check-ignore", dir]).is_ok() {
            // Not deleted: it can still hold a signing key or local edits that exist nowhere else.
            ui::warn(&format!("{dir}/ was generated for SDK {from}. Recreate it with `npx expo prebuild --clean --platform {dir}`, which deletes anything you changed inside"));
        } else {
            ui::warn(&format!("{dir}/ is your own code, so foam left it alone. Apply the native changes from https://docs.expo.dev/bare/upgrade/?fromSdk={from}&toSdk={to}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_expo_check() {
        let out = r#"{"dependencies":[{"packageName":"expo-image","packageType":"dependencies","expectedVersionOrRange":"~58.0.19","actualVersion":"57.0.5"}],"upToDate":false}"#;
        assert_eq!(parse_mismatched(out).unwrap()[0]["packageName"], "expo-image");
        assert!(parse_mismatched("env: load .env\n{\"dependencies\":[],\"upToDate\":true}").unwrap().is_empty());
        assert!(parse_mismatched("Error: no network").is_none());
    }

    #[test]
    fn chooses_the_sdk() {
        let tags = serde_json::json!({"latest": "58.1.5", "next": "59.0.7", "sdk-57": "57.0.34", "sdk-54": "54.0.38", "canary": "61.0.0-canary-1"});
        let pick = |sdk| pick_release(&tags, sdk).map_err(|e| e.to_string());
        assert_eq!(pick(None), Ok((58, "sdk-58".into())));
        assert_eq!(pick(Some(58)), Ok((58, "sdk-58".into())));
        assert_eq!(pick(Some(54)), Ok((54, "sdk-54".into())));
        assert_eq!(pick(Some(59)), Ok((59, "next".into())));
        assert_eq!(pick(Some(61)), Err("there is no Expo SDK 61. Choose one of 54, 57, 58, 59".into()));
        // `next` is behind once the beta is released.
        let after = serde_json::json!({"latest": "59.0.9", "next": "59.0.7", "sdk-59": "59.0.9"});
        assert_eq!(pick_release(&after, None).unwrap(), (59, "sdk-59".into()));
    }

    #[test]
    fn chooses_library_versions() {
        let pick = |installed, published: &[&str], latest| {
            let (to, major) = choose(installed, published, latest);
            [to.unwrap_or_default(), major.unwrap_or_default()]
        };
        let zustand = ["4.5.7", "5.0.2", "5.0.10", "5.1.0", "5.0.9", "6.0.0", "6.1.0-beta.1", "7.0.0"];
        assert_eq!(pick("5.0.2", &zustand, "6.0.0"), ["5.1.0", "6.0.0"], "the numbers count, and nothing past `latest`");
        assert_eq!(pick("5.1.0", &zustand, "5.1.0"), ["", ""]);
        assert_eq!(pick("0.31.0", &["0.31.10", "0.37.2"], "0.37.2"), ["0.31.10", "0.37.2"]);
        assert_eq!(pick("0.0.3", &["0.0.4"], "0.0.4"), ["", "0.0.4"]);
        assert_eq!(pick("5.0.0", &["5.0.1"], "5.1.0"), ["5.0.1", ""], "the latest does not fit the SDK or is too new");
        // Recipes pin one exact version.
        assert_eq!(pick("5.0.0-rc.1", &["5.0.0-rc.2"], "5.0.0-rc.2"), ["5.0.0-rc.2", ""]);
        assert_eq!(pick("4.2.7", &["5.0.0-rc.2"], "5.0.0-rc.2"), ["", "5.0.0-rc.2"]);
        assert_eq!(pick("5.0.0", &["5.0.0-rc.2"], "5.0.0-rc.2"), ["", ""], "never back");
        assert_eq!(pick("1.0.0-rc.9", &["1.0.0-rc.10", "1.1.0-rc.1"], "0.9.0"), ["1.0.0-rc.10", ""]);
        assert_eq!(["^5.0.2", "~5.0.2", "5.0.2", "latest"].map(|old| with_sign(old, "5.1.0")), ["^5.1.0", "~5.1.0", "5.1.0", "^5.1.0"]);
        assert!(fits("59.0.7", "~59.0.5") && fits("4.8.1", "4.8.1") && fits("0.21.9", "^0.21.4") && fits("1.0.0", "*"));
        assert!(!fits("59.1.0", "~59.0.5") && !fits("4.8.2", "4.8.1") && !fits("0.22.0", "^0.21.4") && !fits("58.0.0", "~59.0.5"));
    }

    #[test]
    fn renames_only_modules() {
        let source = "import { Canvas } from '@shopify/react-native-skia';\nconst w = import(\"@shopify/react-native-skia/lib/module/web\");\n// @shopify/react-native-skia\nimport x from '@shopify/react-native-skia-x';\n";
        let want = "import { Canvas } from 'react-native-skia';\nconst w = import(\"react-native-skia/lib/module/web\");\n// @shopify/react-native-skia\nimport x from '@shopify/react-native-skia-x';\n";
        assert_eq!(rename_modules(source, "@shopify/react-native-skia", "react-native-skia"), want);
    }
}
