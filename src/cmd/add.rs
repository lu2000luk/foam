//! `foam add`: installs libraries through the project's Expo CLI and finishes their setup.
use crate::project::{Pm, Project, read_json, write_json};
use crate::ui::{self, Item, Step};
use crate::{npm, proc};
use anyhow::{Context, Result, bail};
use edit::Metro;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(clap::Args, Default)]
#[command(after_help = menu())]
pub struct Args {
    /// A name from the list below, or any npm package: skia, dayjs, @scope/pkg@1.2.3. Leave empty to pick from a menu
    libs: Vec<String>,
}

pub fn run(args: Args) -> Result<()> {
    let project = Project::find()?;
    let mut libs = args.libs;
    if libs.is_empty() {
        if !ui::interactive() {
            bail!("name the libraries to add, for example `foam add skia mmkv`");
        }
        ui::info("this list is what foam also sets up. `foam add <name>` installs any other npm package");
        let items = choices();
        libs = ui::multiselect("Which libraries do you want to add?", &items, &[])?.into_iter().map(|i| items[i].label.clone()).collect();
        if libs.is_empty() {
            ui::info("nothing picked, nothing changed");
        }
    }
    add(&project, &meant(libs, Some(&project))?)
}

struct Recipe {
    name: &'static str,
    hint: &'static str,
    /// The library first, then everything it needs, required peer dependencies included.
    packages: &'static [&'static str],
    dev: &'static [&'static str],
    setup: fn(&mut Setup) -> Result<()>,
    /// Printed at the end, for what only the user can do.
    tip: &'static str,
}

const fn plain(name: &'static str, hint: &'static str, packages: &'static [&'static str], tip: &'static str) -> Recipe {
    Recipe { name, hint, packages, dev: &[], setup: |_| Ok(()), tip }
}

const REANIMATED: &str = "react-native-reanimated";
const WORKLETS: &str = "react-native-worklets";
const GESTURES: &str = "react-native-gesture-handler";
const SAFE_AREA: &str = "react-native-safe-area-context";
const NITRO: &str = "react-native-nitro-modules";
const SVG: &str = "react-native-svg";
const SKIA: &str = "@shopify/react-native-skia";

const RECIPES: &[Recipe] = &[
    Recipe {
        name: "nativewind",
        hint: "Tailwind CSS 4 classes, NativeWind v5 rc",
        // shortcut: the exact release candidate pair that works on SDK 58, unpin once v5 is stable.
        packages: &["nativewind@5.0.0-rc.2", "react-native-css@4.0.0-rc.1", REANIMATED, WORKLETS, SAFE_AREA, "tailwindcss", "@tailwindcss/postcss", "postcss"],
        dev: &[],
        setup: nativewind,
        tip: "NativeWind v5 is a release candidate. foam uses it because v4 needs a Babel preset, which turns off Expo's faster oxc transformer.",
    },
    Recipe {
        name: "uniwind",
        hint: "Tailwind CSS 4 classes, no Babel",
        packages: &["uniwind", "tailwindcss"],
        dev: &[],
        setup: |s| uniwind(s, &[]),
        tip: "",
    },
    Recipe {
        name: "heroui-native",
        hint: "component library on Uniwind",
        packages: &["heroui-native", "uniwind", "tailwindcss", "tailwind-variants", "tailwind-merge", SVG, REANIMATED, WORKLETS, GESTURES, SAFE_AREA],
        dev: &[],
        setup: heroui,
        tip: "HeroUI Native is made for Android and iOS, its authors do not recommend it on web yet.",
    },
    Recipe { name: "unistyles", hint: "StyleSheet with themes and variants", packages: &["react-native-unistyles", NITRO], dev: &[], setup: unistyles, tip: "" },
    plain("reanimated", "animations on the UI thread", &[REANIMATED, WORKLETS], ""),
    Recipe { name: "gesture-handler", hint: "native touch gestures", packages: &[GESTURES], dev: &[], setup: gesture_root, tip: "" },
    Recipe { name: "bottom-sheet", hint: "@gorhom/bottom-sheet", packages: &["@gorhom/bottom-sheet", REANIMATED, WORKLETS, GESTURES], dev: &[], setup: gesture_root, tip: "" },
    Recipe { name: "keyboard-controller", hint: "keyboard animations and avoiding views", packages: &["react-native-keyboard-controller", REANIMATED, WORKLETS], dev: &[], setup: keyboard, tip: "" },
    Recipe { name: "skia", hint: "2D graphics", packages: &[SKIA, REANIMATED, WORKLETS], dev: &[], setup: skia, tip: "" },
    plain("svg", "SVG elements", &[SVG], ""),
    plain(
        "lucide",
        "icons",
        &["lucide-react-native", SVG],
        "Import Lucide icons one by one: import Camera from 'lucide-react-native/icons/camera'. Importing from 'lucide-react-native' loads every icon, about 2,200 modules.",
    ),
    plain("lottie", "After Effects animations", &["lottie-react-native"], ""),
    plain("flash-list", "fast lists", &["@shopify/flash-list"], ""),
    plain("mmkv", "fast key-value storage", &["react-native-mmkv", NITRO], ""),
    Recipe { name: "sqlite", hint: "expo-sqlite", packages: &["expo-sqlite"], dev: &[], setup: sqlite, tip: "" },
    Recipe {
        name: "drizzle",
        hint: "typed SQL on expo-sqlite, with migrations",
        packages: &["drizzle-orm", "expo-sqlite"],
        dev: &["drizzle-kit", "babel-plugin-inline-import"],
        setup: drizzle,
        tip: "",
    },
    plain("zustand", "small state store", &["zustand"], ""),
    Recipe { name: "tanstack-query", hint: "server state and caching", packages: &["@tanstack/react-query"], dev: &[], setup: query, tip: "" },
    Recipe { name: "vision-camera", hint: "camera with frame processing", packages: &["react-native-vision-camera", "react-native-nitro-image", NITRO], dev: &[], setup: camera, tip: "" },
    Recipe { name: "maps", hint: "react-native-maps", packages: &["react-native-maps"], dev: &[], setup: maps, tip: "" },
    plain(
        "notifications",
        "expo-notifications",
        &["expo-notifications"],
        "Local notifications work now. Push on Android also needs your Firebase google-services.json, set as expo.android.googleServicesFile in the app config.",
    ),
    Recipe { name: "sentry", hint: "crash reporting", packages: &["@sentry/react-native"], dev: &[], setup: sentry, tip: "" },
    Recipe { name: "firebase", hint: "React Native Firebase, native SDK", packages: &["@react-native-firebase/app"], dev: &[], setup: firebase, tip: "" },
    plain(
        "purchases",
        "RevenueCat in-app purchases",
        &["react-native-purchases"],
        "Call Purchases.configure({ apiKey }) with the Google key from your RevenueCat dashboard. For ready-made paywalls run `foam add react-native-purchases-ui`.",
    ),
];

/// Names people type that would otherwise install something else from npm.
const ALIASES: &[(&str, &str)] = &[("react-query", "tanstack-query"), ("query", "tanstack-query"), ("revenuecat", "purchases"), ("worklets", "reanimated"), ("heroui", "heroui-native"), ("react-native-skia", "skia")];

/// Packages that got a new name: the first SDK with it, the old name, the new one. Both contain the same native code, so an app can only have one.
pub const RENAMED: &[(u32, &str, &str)] = &[(59, SKIA, "react-native-skia")];

/// Each of these replaces how Metro resolves React Native components.
const STYLING: &[(&str, &str)] = &[("nativewind", "NativeWind"), ("uniwind", "Uniwind"), ("react-native-unistyles", "Unistyles")];

/// Libraries offered in menus. The label is the name `add` takes.
pub fn choices() -> Vec<Item> {
    RECIPES.iter().map(|r| Item::new(r.name, r.hint)).collect()
}

/// The same list for the help text.
fn menu() -> String {
    let width = RECIPES.iter().map(|r| r.name.len()).max().unwrap_or(0);
    RECIPES.iter().fold("Libraries foam also sets up:".into(), |list, r| format!("{list}\n  {:width$}  {}", r.name, r.hint))
}

fn recipe(name: &str) -> Option<&'static Recipe> {
    // People write NativeWind, and npm has no capital letters.
    let name = &*name.to_lowercase();
    let name = ALIASES.iter().find(|(a, _)| *a == name).map_or(name, |(_, n)| n);
    RECIPES.iter().find(|r| r.name == name || split(r.packages[0]).0 == name)
}

/// The name a package has on this SDK.
fn renamed(name: &str, sdk: Option<u32>) -> &str {
    RENAMED.iter().find(|(since, old, _)| *old == name && sdk.is_some_and(|v| v >= *since)).map_or(name, |(.., new)| new)
}

/// Whether a recipe installs this package. Returns the exact version when the recipe needs one.
pub fn known(name: &str) -> Option<Option<&'static str>> {
    let more = ["react-native-skia", "@lottiefiles/dotlottie-react", "react-native-purchases-ui"];
    let mut recipes = RECIPES.iter().flat_map(|r| r.packages.iter().chain(r.dev)).map(|p| split(p));
    recipes.find(|(n, _)| *n == name).map(|(_, pin)| pin).or((more.contains(&name) || name.starts_with("@react-native-firebase/")).then_some(None))
}

/// `@scope/pkg@1.2.3` -> (`@scope/pkg`, `1.2.3`)
fn split(spec: &str) -> (&str, Option<&str>) {
    match spec.char_indices().skip(1).find(|(_, c)| *c == '@') {
        Some((i, _)) => (&spec[..i], Some(&spec[i + 1..])),
        None => (spec, None),
    }
}

fn check_spec(spec: &str) -> Result<()> {
    let (name, version) = split(spec);
    let part = |s: &str| !s.is_empty() && !s.starts_with(['.', '-']) && s.chars().all(|c| c.is_ascii_alphanumeric() || "-._~".contains(c));
    let name_ok = match name.strip_prefix('@') {
        Some(scoped) => scoped.split_once('/').is_some_and(|(scope, n)| part(scope) && part(n)),
        None => part(name),
    };
    if !name_ok || version.is_some_and(|v| v.is_empty() || !v.chars().all(|c| c.is_ascii_alphanumeric() || "-._~^=+*".contains(c))) {
        bail!("`{spec}` is not an npm package. Use a name like skia, dayjs or @scope/pkg@1.2.3");
    }
    Ok(())
}

/// Packages that Expo supports, with the versions for this SDK.
fn supported(project: &Project) -> Value {
    project.node_module("expo").and_then(|d| read_json(&d.join("bundledNativeModules.json")).ok()).unwrap_or_default()
}

/// The library a name is a misspelling of. Never when something has exactly that name.
fn misspelled<'a>(name: &str, supported: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let ours = RECIPES.iter().flat_map(|r| std::iter::once(&r.name).chain(r.packages).chain(r.dev)).map(|p| split(p).0);
    let known: Vec<&str> = ours.chain(ALIASES.iter().map(|a| a.0)).chain(supported).collect();
    if recipe(name).is_some() || known.contains(&name) { None } else { ui::closest(name, known) }
}

/// Stops misspelled names, because npm may have another package there. `npm:` in front of a name takes it as it is.
pub fn meant(names: Vec<String>, project: Option<&Project>) -> Result<Vec<String>> {
    let supported = project.map(supported).unwrap_or_default();
    let (mut fixed, mut unclear) = (vec![], vec![]);
    for spec in names {
        let name = split(&spec).0;
        let packages = supported.as_object().into_iter().flatten().map(|(name, _)| name.as_str());
        let right = if spec.starts_with("npm:") || project.is_some_and(|p| p.has(name)) { None } else { misspelled(name, packages) };
        let Some(right) = right else {
            fixed.push(spec);
            continue;
        };
        if !ui::interactive() {
            unclear.push((name.to_string(), right));
            continue;
        }
        let items = [Item::new(right, recipe(right).map_or("supported by Expo", |r| r.hint)), Item::new(name, "the npm package with exactly this name")];
        let pick = ui::select(&format!("foam does not know {name}. Which one do you mean?"), &items, 0)?;
        fixed.push(if pick == 0 { spec.replacen(name, right, 1) } else { format!("npm:{spec}") });
    }
    if let Some((first, _)) = unclear.first() {
        let list: Vec<String> = unclear.iter().map(|(name, right)| format!("`{right}` instead of `{name}`")).collect();
        bail!("did you mean {}? If you want the npm package with exactly that name, write `npm:{first}`", list.join(", "));
    }
    Ok(fixed)
}

/// Installs and fully configures the named libraries.
pub fn add(project: &Project, names: &[String]) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    let names = &names.iter().map(|n| n.trim_start_matches("npm:").to_string()).collect::<Vec<_>>()[..];
    names.iter().try_for_each(|n| check_spec(n))?;
    project.expo()?;
    let plan = plan(project, names)?;

    let fresh = |specs: &[String]| -> Vec<String> { specs.iter().filter(|s| !installed(project, s)).cloned().collect() };
    let (packages, dev) = (fresh(&plan.packages), fresh(&plan.dev));
    if plan.recipes.iter().any(|r| r.name == "nativewind") {
        pin_lightningcss(project)?;
    }
    let mut blocked = false;
    if !packages.is_empty() {
        let mut cmd = project.expo_install(&packages.iter().map(String::as_str).collect::<Vec<_>>())?;
        blocked |= ui::step(&format!("Installing {}", names.join(", ")), |s| {
            s.status(if packages.len() == 1 { "1 package".into() } else { format!("{} packages", packages.len()) });
            install(project, s, &mut cmd, &packages)
        })?;
    }
    if !dev.is_empty() {
        let mut cmd = project.pm_cmd()?;
        cmd.args(project.pm.add_args(true)).args(&dev);
        blocked |= ui::step(&format!("Installing {}", dev.iter().map(|d| split(d).0).collect::<Vec<_>>().join(", ")), |s| install(project, s, &mut cmd, &dev))?;
    }

    let mut s = Setup { project: Project::load(&project.root)?, changed: BTreeSet::new(), todo: vec![], tips: vec![], native: false, computed: None };
    s.native = packages.iter().any(|p| s.project.node_module(split(p).0).is_some_and(|dir| has_android(&dir)));
    if blocked {
        let pm = project.pm.name();
        s.todo.push(format!("{pm} did not run the install scripts of some packages, and its next installs fail until you decide about them. Run `{pm} approve-builds`"));
    }
    for p in &plan.packages {
        s.plugin(split(p).0)?;
    }
    s.plugins_by_hand();
    for r in &plan.recipes {
        (r.setup)(&mut s).with_context(|| format!("could not finish the setup of {}", r.name))?;
        s.tips.extend((!r.tip.is_empty()).then(|| r.tip.to_string()));
    }

    if packages.is_empty() && dev.is_empty() && s.changed.is_empty() {
        ui::ok("Already installed and set up");
    }
    if !s.changed.is_empty() {
        ui::ok(&format!("Updated {}", s.changed.iter().map(String::as_str).collect::<Vec<_>>().join(", ")));
    }
    s.todo.iter().for_each(|t| ui::warn(t));
    s.tips.iter().collect::<BTreeSet<_>>().iter().for_each(|t| ui::info(t));
    if s.native {
        ui::info("Native code changed, so the next `foam dev` or `foam build` rebuilds the native app");
    }
    Ok(())
}

/// Runs an install command. Returns whether install scripts were left out, which pnpm reports as a failure.
fn install(project: &Project, s: &Step, cmd: &mut Command, specs: &[String]) -> Result<bool> {
    let mut said = String::new();
    let Err(error) = s.run_each(cmd, |line| said.extend([line, "\n"])) else { return Ok(false) };
    let blocked = said.contains("_IGNORED_BUILDS");
    // With a computed app config, Expo installs everything and then fails because it cannot write the plugins.
    if (blocked || project.app_json().is_none()) && Project::load(&project.root).is_ok_and(|p| specs.iter().all(|s| installed(&p, s))) {
        return Ok(blocked);
    }
    Err(error)
}

/// Whether the project already has what the spec asks for.
fn installed(project: &Project, spec: &str) -> bool {
    let (name, version) = split(spec);
    let listed = ["dependencies", "devDependencies"].iter().find_map(|k| project.pkg[k][name].as_str());
    let Some((listed, now)) = listed.zip(project.installed_version(name)) else { return false };
    version.is_none_or(|v| v == now || v == listed)
}

/// Whether Android has to compile something from this package.
fn has_android(dir: &Path) -> bool {
    match read_json(&dir.join("expo-module.config.json")) {
        Ok(c) => c["platforms"].as_array().is_some_and(|p| p.iter().any(|p| p == "android")),
        Err(_) => dir.join("android").is_dir(),
    }
}

#[derive(Default)]
struct Plan {
    recipes: Vec<&'static Recipe>,
    packages: Vec<String>,
    dev: Vec<String>,
}

impl Plan {
    fn has(&self, name: &str) -> bool {
        self.packages.iter().chain(&self.dev).any(|s| split(s).0 == name)
    }

    fn push(&mut self, spec: String, dev: bool) {
        let name = split(&spec).0.to_string();
        // A version the user asked for replaces the one a recipe brought in.
        if self.has(&name) && split(&spec).1.is_some() {
            self.packages.iter_mut().chain(&mut self.dev).filter(|s| split(s).0 == name).for_each(|s| *s = spec.clone());
        } else if !self.has(&name) {
            if dev { &mut self.dev } else { &mut self.packages }.push(spec);
        }
    }
}

/// Works out every package to install, so that one package manager run is enough.
fn plan(project: &Project, names: &[String]) -> Result<Plan> {
    let mut plan = Plan::default();
    let sdk = project.sdk();
    let known = supported(project);
    let mut todo: Vec<String> = names.to_vec();
    while !todo.is_empty() {
        let mut lookups = vec![];
        for spec in std::mem::take(&mut todo) {
            let (name, version) = split(&spec);
            if let Some(r) = recipe(name) {
                if r.name == "nativewind" && version.is_some() {
                    bail!("foam sets up the exact NativeWind release that works with your Expo SDK. Run `foam add nativewind` without a version");
                }
                if let Some(v) = version {
                    plan.push(format!("{}@{v}", renamed(split(r.packages[0]).0, sdk)), false);
                }
                r.packages.iter().for_each(|p| plan.push(renamed(p, sdk).to_string(), false));
                if r.name == "lottie" && project.has("react-native-web") {
                    // Lottie draws with this player on web, and the web bundle fails without it.
                    plan.push("@lottiefiles/dotlottie-react@^0.13.5".into(), false);
                }
                r.dev.iter().for_each(|p| plan.push(p.to_string(), true));
                if !plan.recipes.iter().any(|x| x.name == r.name) {
                    plan.recipes.push(r);
                }
            } else if !plan.has(name) {
                if installed(project, &spec) {
                    plan.push(spec, false);
                } else {
                    // Look at the version Expo is going to pick, its peers can differ from the latest ones.
                    let range = version.or_else(|| known[name].as_str());
                    lookups.push((spec.clone(), range.map_or(name.to_string(), |r| format!("{name}@{r}"))));
                }
            }
        }
        if lookups.is_empty() {
            break;
        }
        let found = ui::step(&format!("Checking {} on npm", lookups.iter().map(|l| split(&l.0).0).collect::<Vec<_>>().join(", ")), |_| {
            std::thread::scope(|scope| {
                let jobs: Vec<_> = lookups.iter().map(|(_, q)| scope.spawn(|| lookup(project, q))).collect();
                jobs.into_iter().map(|j| j.join().unwrap_or_else(|_| bail!("npm lookup crashed"))).collect::<Result<Vec<Value>>>()
            })
        })?;
        for ((spec, _), meta) in lookups.iter().zip(&found) {
            let (name, version) = split(spec);
            // Ranges with several parts do not survive every shell on the way to the package manager.
            let complex = version.is_some_and(|v| v.contains([' ', '|', '<', '>']));
            let spec = if complex { format!("{name}@{}", meta["version"].as_str().unwrap_or("latest")) } else { spec.clone() };
            plan.push(spec, name.starts_with("@types/"));
            todo.extend(missing_peers(project, meta).into_iter().filter(|p| !plan.has(split(p).0)));
        }
    }
    check_styling(project, &plan)?;
    if let Some((_, old, new)) = RENAMED.iter().find(|(_, old, new)| project.has(old) && plan.has(new) || project.has(new) && plan.has(old)) {
        bail!("{old} is now called {new}, and an app cannot have both. From SDK 59 on, `foam upgrade --sdk` replaces the old one");
    }
    Ok(plan)
}

/// Required peer dependencies the project does not have yet, as specs.
fn missing_peers(project: &Project, meta: &Value) -> Vec<String> {
    let peers = meta["peerDependencies"].as_object().into_iter().flatten();
    peers
        .filter(|(name, _)| meta["peerDependenciesMeta"][name.as_str()]["optional"] != true && !project.has(name))
        // Build tools that Expo brings along are fine where they are. Native code has to be listed in package.json.
        .filter(|(name, _)| {
            let hidden = [".pnpm", ".store"].map(|store| project.root.join("node_modules").join(store).join("node_modules").join(name.as_str()));
            project.node_module(name).or(hidden.into_iter().find(|d| d.is_dir())).is_none_or(|dir| has_android(&dir))
        })
        .map(|(name, range)| match range.as_str().unwrap_or("*") {
            "*" | "" | "latest" => name.clone(),
            r if r.starts_with(">=") && !r.contains(' ') => name.clone(),
            r => format!("{name}@{r}"),
        })
        .collect()
}

/// Package metadata for the newest version that matches the query.
fn lookup(project: &Project, query: &str) -> Result<Value> {
    let (name, version) = split(query);
    if let Ok(Some(meta)) = npm::manifest(name, version.unwrap_or("latest")) {
        return Ok(meta);
    }
    // npm knows private registries and every kind of range, and explains what is wrong with the rest.
    let out = proc::cmd("npm").or_else(|_| project.pm_cmd())?.args(["view", query, "name", "version", "peerDependencies", "peerDependenciesMeta", "--json"]).current_dir(&project.root).output()?;
    let meta: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    match &meta {
        Value::Object(o) if o.contains_key("error") => match meta["error"]["code"].as_str() {
            Some("E404") => bail!("`{name}` is not on npm. Check the spelling, or run `foam add` to pick from a list"),
            _ => bail!("could not look up `{name}` on npm: {}", meta["error"]["summary"].as_str().unwrap_or("unknown error")),
        },
        Value::Array(all) if !all.is_empty() => Ok(all[all.len() - 1].clone()),
        Value::Object(_) => Ok(meta),
        _ if out.status.success() => bail!("no version of `{name}` matches `{query}`"),
        _ => bail!("could not look up `{name}` on npm: {}", String::from_utf8_lossy(&out.stderr).trim()),
    }
}

fn check_styling(project: &Project, plan: &Plan) -> Result<()> {
    let used: Vec<_> = STYLING.iter().filter(|(pkg, _)| project.has(pkg) || plan.has(pkg)).map(|(_, name)| *name).collect();
    if used.len() > 1 && STYLING.iter().any(|(pkg, _)| plan.has(pkg)) {
        bail!("{} cannot be used together, each one takes over how Metro loads React Native components. Keep one", used.join(" and "));
    }
    if plan.has("nativewind") && project.has("nativewind") && project.installed_version("nativewind").is_some_and(|v| !v.starts_with("5.")) {
        bail!("this project uses an older NativeWind. Migrate it first: https://www.nativewind.dev/v5/guides/migrate-from-v4");
    }
    Ok(())
}

/// NativeWind v5 rc cannot read the output of newer lightningcss versions. Has to be in place before the install.
pub fn pin_lightningcss(project: &Project) -> Result<()> {
    const VERSION: &str = "1.30.1";
    let mut pkg = read_json(&project.root.join("package.json"))?;
    let key = match project.pm {
        Pm::Yarn => "resolutions",
        Pm::Pnpm => {
            let path = project.repo_root().ancestors().take(1).chain(project.root.ancestors().take(1)).map(|d| d.join("pnpm-workspace.yaml")).find(|p| p.is_file());
            let path = path.unwrap_or_else(|| project.root.join("pnpm-workspace.yaml"));
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            if text.contains("lightningcss") {
                return Ok(());
            }
            if text.lines().any(|l| l.starts_with("overrides:")) {
                bail!("add `lightningcss: {VERSION}` under `overrides:` in {}, then run this again. NativeWind needs that version", path.display());
            }
            let gap = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
            return std::fs::write(&path, format!("{text}{gap}overrides:\n  lightningcss: {VERSION}\n")).context("could not write pnpm-workspace.yaml");
        }
        _ => "overrides",
    };
    if pkg[key].get("lightningcss").is_none() {
        pkg[key]["lightningcss"] = json!(VERSION);
        write_json(&project.root.join("package.json"), &pkg)?;
    }
    Ok(())
}

/// What the recipes work with after the install.
struct Setup {
    project: Project,
    /// Files foam created or edited.
    changed: BTreeSet<String>,
    /// What the user has to do by hand.
    todo: Vec<String>,
    tips: Vec<String>,
    native: bool,
    /// What app.config.js evaluates to, and the plugins it still needs.
    computed: Option<(Value, Vec<String>)>,
}

impl Setup {
    fn path(&self, file: &str) -> PathBuf {
        self.project.root.join(file)
    }

    fn write(&mut self, file: &str, text: &str) -> Result<()> {
        let path = self.path(file);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Keep Windows line endings in files that have them.
        let crlf = std::fs::read_to_string(&path).is_ok_and(|old| old.contains("\r\n"));
        let text = if crlf { text.replace("\r\n", "\n").replace('\n', "\r\n") } else { text.into() };
        std::fs::write(&path, text).with_context(|| format!("could not write {}", path.display()))?;
        self.changed.insert(file.into());
        Ok(())
    }

    /// Creates a file, and leaves an existing one alone.
    fn create(&mut self, file: &str, text: &str) -> Result<()> {
        if self.path(file).exists() { Ok(()) } else { self.write(file, text) }
    }

    fn by_hand(&mut self, file: &str, snippet: &str) {
        self.todo.push(format!("Add this to {file} yourself, foam could not edit it safely:\n\n{}\n", indent(snippet, "    ")));
    }

    /// `src/` when the project keeps its code there, otherwise an empty prefix.
    fn src(&self) -> &'static str {
        if self.path("src").is_dir() { "src/" } else { "" }
    }

    fn web(&self) -> bool {
        self.project.has("react-native-web")
    }

    /// For libraries that crash the web page that imports them.
    fn native_only(&mut self, name: &str) {
        if self.web() {
            self.tips.push(format!("{name} does not run on web, and importing it breaks the page. Keep the component that uses it in its own file, with a .web.tsx version next to it."));
        }
    }

    /// The component around the whole app: Expo Router's root layout, or App.
    fn layout(&self) -> Option<String> {
        let names = ["src/app/_layout", "app/_layout", "App", "src/App"];
        names.iter().flat_map(|n| ["tsx", "jsx", "js", "ts"].map(|e| format!("{n}.{e}"))).find(|f| self.path(f).is_file())
    }

    /// Edits the root component. `None` from `change` means the edit is not safe.
    fn edit_layout(&mut self, marker: &str, by_hand: &str, change: impl FnOnce(&str) -> Option<String>) -> Result<()> {
        let Some(file) = self.layout() else {
            self.by_hand("your root component", by_hand);
            return Ok(());
        };
        let text = std::fs::read_to_string(self.path(&file))?;
        if text.contains(marker) {
            return Ok(());
        }
        match change(&text) {
            Some(new) => self.write(&file, &new),
            None => {
                self.by_hand(&file, by_hand);
                Ok(())
            }
        }
    }

    /// Puts a provider around the app.
    fn wrap(&mut self, imports: &str, before: &str, open: &str) -> Result<()> {
        let tag = open.trim_start_matches('<').split([' ', '>']).next().unwrap_or_default().to_string();
        let gap = if before.is_empty() { "" } else { "\n\n" };
        let by_hand = format!("{imports}{gap}{before}\n\n{open}\n  {{/* what the component returns now */}}\n</{tag}>");
        self.edit_layout(&format!("<{tag}"), &by_hand, |t| edit::wrap(t, imports, before, open, &tag))
    }

    fn metro(&mut self, marker: &str, change: &Metro) -> Result<()> {
        let other = ["metro.config.ts", "metro.config.cjs", "metro.config.mjs", "metro.config.json"].into_iter().find(|f| self.path(f).is_file());
        let text = std::fs::read_to_string(self.path("metro.config.js")).unwrap_or_else(|_| edit::METRO.into());
        if other.is_none() && text.contains(marker) {
            return Ok(());
        }
        let esm = self.project.pkg["type"] == "module";
        match edit::metro(&text, change).filter(|_| other.is_none() && !esm) {
            Some(new) => self.write("metro.config.js", &new),
            None => {
                let file = other.unwrap_or("metro.config.js");
                if !std::fs::read_to_string(self.path(file)).unwrap_or_default().contains(marker) {
                    self.by_hand(file, &edit::metro(edit::METRO, change).unwrap_or_default());
                }
                Ok(())
            }
        }
    }

    /// The value of a computed app config. Slow to get, so foam asks Expo once.
    fn computed(&mut self) -> Result<&mut (Value, Vec<String>)> {
        if self.computed.is_none() {
            self.computed = Some((ui::step("Reading the app config", |_| self.project.config())?, vec![]));
        }
        self.computed.as_mut().context("no app config")
    }

    /// Edits the static app config. With a computed one, prints what to add instead.
    fn app_config(&mut self, by_hand: &str, change: impl FnOnce(&mut Value)) -> Result<()> {
        let Some(path) = self.project.app_json() else {
            let old = self.computed()?.0.clone();
            let mut new = old.clone();
            change(&mut new);
            if new != old {
                self.by_hand("your app config", by_hand);
            }
            return Ok(());
        };
        let mut json = read_json(&path)?;
        let old = json.clone();
        change(if json.get("expo").is_some() { &mut json["expo"] } else { &mut json });
        if json != old {
            write_json(&path, &json)?;
            self.changed.insert("app.json".into());
            self.native = true;
        }
        Ok(())
    }

    /// Whether the app config, static or computed, contains one of these words.
    fn config_mentions(&self, words: &[&str]) -> bool {
        let files = ["app.json", "app.config.js", "app.config.ts", "app.config.mjs", "app.config.cjs"];
        files.iter().any(|f| std::fs::read_to_string(self.path(f)).is_ok_and(|t| words.iter().any(|w| t.contains(w))))
    }

    fn package_json(&mut self, change: impl FnOnce(&mut Value)) -> Result<()> {
        let mut pkg = read_json(&self.path("package.json"))?;
        change(&mut pkg);
        if pkg != self.project.pkg {
            write_json(&self.path("package.json"), &pkg)?;
            self.changed.insert("package.json".into());
            self.project.pkg = pkg;
        }
        Ok(())
    }

    /// Registers the config plugin a package ships, when `expo install` did not.
    fn plugin(&mut self, name: &str) -> Result<()> {
        let Some(dir) = self.project.node_module(name).filter(|d| d.join("app.plugin.js").is_file()) else { return Ok(()) };
        let config = match self.project.app_json() {
            Some(path) => read_json(&path)?,
            None => self.computed()?.0.clone(),
        };
        let plugins = config.get("expo").unwrap_or(&config)["plugins"].as_array().cloned().unwrap_or_default();
        let listed = |p: &Value| p.as_str().or(p[0].as_str()).is_some_and(|p| p == name || p.strip_prefix(name).is_some_and(|rest| rest.starts_with('/')));
        if plugins.iter().any(listed) || auto_plugins(&dir).iter().any(|p| p == name) {
            return Ok(());
        }
        if self.project.app_json().is_none() {
            self.computed()?.1.push(name.into());
            return Ok(());
        }
        self.app_config("", |c| {
            let mut plugins = plugins;
            plugins.push(json!(name));
            c["plugins"] = json!(plugins);
        })
    }

    fn plugins_by_hand(&mut self) {
        let names = self.computed.iter().flat_map(|c| &c.1).map(|p| format!("'{p}'")).collect::<Vec<_>>();
        if !names.is_empty() {
            self.by_hand("your app config", &format!("plugins: [{}]", names.join(", ")));
        }
    }

    /// Adds `@import` lines to the global stylesheet and loads it in the root component. Returns the stylesheet.
    fn css(&mut self, imports: &[&str]) -> Result<Option<String>> {
        let known = ["src/global.css", "global.css", "src/app/global.css", "app/global.css", "src/styles/global.css", "styles/global.css"];
        let file = known.iter().find(|f| self.path(f).is_file()).map_or_else(|| format!("{}global.css", self.src()), |f| f.to_string());
        let text = std::fs::read_to_string(self.path(&file)).unwrap_or_default();
        match edit::css(&text, imports) {
            Some(new) if new == text => {}
            Some(new) => self.write(&file, &new)?,
            None => {
                self.by_hand(&file, &imports.iter().map(|i| format!("@import {i};")).collect::<Vec<_>>().join("\n"));
                return Ok(None);
            }
        }
        let line = format!("import '{}';", relative(&self.layout().unwrap_or_default(), &file));
        self.edit_layout("global.css", &line, |t| edit::first_import(t, &line))?;
        Ok(Some(file))
    }
}

/// Plugins that Expo applies by itself during prebuild.
fn auto_plugins(near: &Path) -> Vec<String> {
    let script = "const from = p => require.resolve(p + '/package.json', { paths: [dir] }); let dir = process.argv[1]; dir = from('expo'); dir = require('path').dirname(dir); \
        dir = require('path').dirname(from('@expo/cli')); console.log(JSON.stringify(require(require.resolve('@expo/prebuild-config', { paths: [dir] })).getAutoPlugins()))";
    let list = proc::cmd("node").and_then(|mut c| proc::output(c.args(["-e", script]).arg(near)));
    list.ok().and_then(|l| serde_json::from_str(&l).ok()).unwrap_or_default()
}

/// The path that imports `to` in `from`, both relative to the project folder.
fn relative(from: &str, to: &str) -> String {
    let same = from.split('/').zip(to.split('/')).take_while(|(a, b)| a == b).map(|(a, _)| a.len() + 1).sum::<usize>();
    let up = from[same..].matches('/').count();
    format!("{}{}", if up == 0 { "./".into() } else { "../".repeat(up) }, &to[same..])
}

fn indent(text: &str, by: &str) -> String {
    text.lines().map(|l| if l.is_empty() { String::new() } else { format!("{by}{l}") }).collect::<Vec<_>>().join("\n")
}

fn nativewind(s: &mut Setup) -> Result<()> {
    // Unlayered utilities, or React Native Web's own styles win over them.
    s.css(&["'tailwindcss/theme.css' layer(theme)", "'tailwindcss/preflight.css' layer(base)", "'tailwindcss/utilities.css'", "'nativewind/theme'"])?;
    let postcss = "export default {\n  plugins: {\n    '@tailwindcss/postcss': {},\n  },\n};\n";
    let existing = ["postcss.config.mjs", "postcss.config.js", "postcss.config.json", ".postcssrc", ".postcssrc.json"].into_iter().find(|f| s.path(f).is_file());
    match existing {
        None => s.create("postcss.config.mjs", postcss)?,
        Some(f) if std::fs::read_to_string(s.path(f))?.contains("@tailwindcss/postcss") => {}
        Some(f) => s.by_hand(f, postcss),
    }
    let wrap = Some(("withNativewind(".into(), ")".into()));
    s.metro("nativewind/metro", &Metro { require: "const { withNativewind } = require('nativewind/metro');", wrap, ..Default::default() })
}

fn uniwind(s: &mut Setup, more: &[&str]) -> Result<()> {
    let css = s.css(&[&["'tailwindcss'", "'uniwind'"], more].concat())?.unwrap_or_else(|| format!("{}global.css", s.src()));
    let options = format!(", {{\n  cssEntryFile: './{css}',\n  dtsFile: './{}uniwind-types.d.ts',\n}})", s.src());
    let wrap = Some(("withUniwindConfig(".into(), options));
    s.metro("uniwind/metro", &Metro { require: "const { withUniwindConfig } = require('uniwind/metro');", wrap, ..Default::default() })
}

fn heroui(s: &mut Setup) -> Result<()> {
    uniwind(s, &["'heroui-native/styles'"])?;
    gesture_root(s)?;
    s.wrap("import { HeroUINativeProvider } from 'heroui-native/provider';", "", "<HeroUINativeProvider>")
}

fn unistyles(s: &mut Setup) -> Result<()> {
    let wrap = Some(("withUnistylesConfig(".into(), ")".into()));
    s.metro("react-native-unistyles/metro", &Metro { require: "const { withUnistylesConfig } = require('react-native-unistyles/metro');", wrap, ..Default::default() })?;
    let src = s.src();
    s.create(
        &format!("{src}unistyles.ts"),
        "import { StyleSheet } from 'react-native-unistyles';

const themes = {
  light: { colors: { background: '#ffffff', text: '#000000' } },
  dark: { colors: { background: '#000000', text: '#ffffff' } },
};

const breakpoints = { xs: 0, sm: 576, md: 768, lg: 992, xl: 1200 };

type AppThemes = typeof themes;
type AppBreakpoints = typeof breakpoints;

declare module 'react-native-unistyles' {
  export interface UnistylesThemes extends AppThemes {}
  export interface UnistylesBreakpoints extends AppBreakpoints {}
}

StyleSheet.configure({ themes, breakpoints, settings: { adaptiveThemes: true } });
",
    )?;

    // Expo Router loads the routes itself, so the themes have to be set up in the entry file, before any screen.
    let import = format!("import './{src}unistyles';");
    if !s.project.has("expo-router") {
        let near = format!("import '{}';", relative(&s.layout().unwrap_or_default(), &format!("{src}unistyles")));
        return s.edit_layout("unistyles", &near, |t| edit::first_import(t, &near));
    }
    let main = s.project.pkg["main"].as_str().unwrap_or_default().trim_start_matches("./").to_string();
    if main == "expo-router/entry" && !["index.ts", "index.tsx", "index.js"].iter().any(|f| s.path(f).exists()) {
        s.create("index.ts", &format!("import 'expo-router/entry';\n{import}\n"))?;
        s.package_json(|pkg| pkg["main"] = json!("index.ts"))?;
    } else if !std::fs::read_to_string(s.path(&main)).unwrap_or_default().contains("unistyles") {
        s.by_hand(if main == "expo-router/entry" { "the file `main` in package.json points to" } else { &main }, &format!("import 'expo-router/entry';\n{import}"));
    }

    // Rendering on the server or at build time never runs the entry file. It starts from this document instead.
    let output = match s.project.app_json() {
        Some(path) => read_json(&path)?["expo"]["web"]["output"].clone(),
        None => s.computed()?.0["web"]["output"].clone(),
    };
    if !s.web() || !(output == "server" || output == "static") {
        return Ok(());
    }
    let app = if s.path("src/app").is_dir() { "src/app" } else { "app" };
    let html = UNISTYLES_HTML.replace("UNISTYLES", &relative(&format!("{app}/+html.tsx"), &format!("{src}unistyles")));
    match ["tsx", "jsx", "js"].map(|e| format!("{app}/+html.{e}")).into_iter().find(|f| s.path(f).is_file()) {
        Some(f) if std::fs::read_to_string(s.path(&f))?.contains("unistyles") => {}
        Some(f) => s.by_hand(&f, &html),
        // The document API this uses came with SDK 58.
        None if s.project.sdk().is_some_and(|v| v < 58) => s.todo.push("Unistyles needs an app/+html.tsx file for web, see https://www.unistyl.es/v3/guides/expo-router".into()),
        None => s.create(&format!("{app}/+html.tsx"), &html)?,
    }
    Ok(())
}

/// Expo's default document, plus the styles of the page.
const UNISTYLES_HTML: &str = "import 'UNISTYLES';
import { ScrollViewStyleReset, useServerDocumentContext } from 'expo-router/html';
import type { PropsWithChildren } from 'react';
import { useServerUnistyles } from 'react-native-unistyles/server';

// Rendered after the page, so it has the styles of everything on it.
function UnistylesStyles() {
  return <>{useServerUnistyles({ includeRNWStyles: false })}</>;
}

export default function Root({ children }: PropsWithChildren) {
  const { htmlAttributes, bodyAttributes, headNodes, bodyNodes } = useServerDocumentContext();
  return (
    <html lang=\"en\" {...htmlAttributes}>
      <head>
        <meta charSet=\"utf-8\" />
        <meta httpEquiv=\"X-UA-Compatible\" content=\"IE=edge\" />
        <meta name=\"viewport\" content=\"width=device-width, initial-scale=1, shrink-to-fit=no\" />
        <ScrollViewStyleReset />
        {headNodes}
      </head>
      <body {...bodyAttributes}>
        {children}
        <UnistylesStyles />
        {bodyNodes}
      </body>
    </html>
  );
}
";

fn gesture_root(s: &mut Setup) -> Result<()> {
    s.wrap("import { GestureHandlerRootView } from 'react-native-gesture-handler';", "", "<GestureHandlerRootView>")
}

fn keyboard(s: &mut Setup) -> Result<()> {
    s.wrap("import { KeyboardProvider } from 'react-native-keyboard-controller';", "", "<KeyboardProvider>")
}

fn query(s: &mut Setup) -> Result<()> {
    s.wrap("import { QueryClient, QueryClientProvider } from '@tanstack/react-query';", "const queryClient = new QueryClient();", "<QueryClientProvider client={queryClient}>")
}

fn skia(s: &mut Setup) -> Result<()> {
    if !s.web() {
        return Ok(());
    }
    // CanvasKit has to match the Skia version, so every install copies it again. The script guesses the wrong folder without an argument.
    const COPY: &str = "setup-skia-web public";
    let old = s.project.pkg["scripts"]["postinstall"].as_str().unwrap_or_default().to_string();
    if !old.contains("setup-skia-web") {
        s.package_json(|pkg| pkg["scripts"]["postinstall"] = json!(if old.is_empty() { COPY.to_string() } else { format!("{old} && {COPY}") }))?;
        let file = format!("{}components/with-skia", s.src());
        s.create(&format!("{file}.tsx"), SKIA_NATIVE)?;
        s.create(&format!("{file}.web.tsx"), &SKIA_WEB.replace(SKIA, renamed(SKIA, s.project.sdk())))?;
        s.tips.push(format!(
            "On web, Skia draws after its WebAssembly is loaded. Keep the component that draws in its own file outside the app folder, and use it with withSkia from \
             {file}.tsx: const Drawing = withSkia(() => import('@/components/drawing'));"
        ));
    }
    if !s.path("public/canvaskit.wasm").is_file() {
        let script = s.project.node_module(renamed(SKIA, s.project.sdk())).context("Skia is not installed")?.join("scripts/setup-canvaskit.js");
        proc::output(proc::cmd("node")?.arg(script).arg("public").current_dir(&s.project.root))?;
        s.changed.insert("public/canvaskit.wasm".into());
    }
    Ok(())
}

const SKIA_NATIVE: &str = "import { lazy, Suspense, type ComponentType } from 'react';

// Android and iOS only have to load the component. On web, with-skia.web.tsx loads CanvasKit first.
export function withSkia<P extends object>(load: () => Promise<{ default: ComponentType<P> }>) {
  const Loaded = lazy(load) as unknown as ComponentType<P>;
  return function WithSkia(props: P) {
    return (
      <Suspense>
        <Loaded {...props} />
      </Suspense>
    );
  };
}
";

const SKIA_WEB: &str = "import { LoadSkiaWeb } from '@shopify/react-native-skia/lib/module/web';
import { lazy, Suspense, useSyncExternalStore, type ComponentType } from 'react';

const subscribe = () => () => {};

// Loads CanvasKit, then the component. Only in the browser, because CanvasKit cannot start on the server.
export function withSkia<P extends object>(load: () => Promise<{ default: ComponentType<P> }>) {
  const Loaded = lazy(async () => {
    await LoadSkiaWeb({ locateFile: (file) => `${process.env.EXPO_BASE_URL ?? ''}/${file}` });
    return load();
  }) as unknown as ComponentType<P>;
  return function WithSkia(props: P) {
    const inBrowser = useSyncExternalStore(subscribe, () => true, () => false);
    return inBrowser ? (
      <Suspense>
        <Loaded {...props} />
      </Suspense>
    ) : null;
  };
}
";

fn sqlite(s: &mut Setup) -> Result<()> {
    if !s.web() {
        return Ok(());
    }
    const HEADERS: [(&str, &str); 2] = [("Cross-Origin-Embedder-Policy", "credentialless"), ("Cross-Origin-Opener-Policy", "same-origin")];
    if s.project.has("expo-router") {
        let lines = HEADERS.map(|(name, value)| format!("'{name}': '{value}'")).join(", ");
        s.app_config(&format!("plugins: [['expo-router', {{ headers: {{ {lines} }} }}]]"), |c| {
            let Some(router) = c["plugins"].as_array_mut().and_then(|all| all.iter_mut().find(|p| *p == "expo-router" || p[0] == "expo-router")) else { return };
            let options = router.get(1).cloned().unwrap_or(json!({}));
            *router = json!(["expo-router", options]);
            for (name, value) in HEADERS {
                if router[1]["headers"].get(name).is_none() {
                    router[1]["headers"][name] = json!(value);
                }
            }
        })?;
    }
    s.tips.push(
        "On web, open SQLite databases with SQLiteProvider or openDatabaseAsync, openDatabaseSync fails while the page loads. If you host the website outside \
         EAS Hosting, send the headers Cross-Origin-Embedder-Policy: credentialless and Cross-Origin-Opener-Policy: same-origin."
            .into(),
    );
    let after = "// expo-sqlite on web: load its WebAssembly build, and send the headers SharedArrayBuffer needs.
config.resolver.assetExts.push('wasm');
const sqliteNext = config.server.enhanceMiddleware;
config.server.enhanceMiddleware = (middleware, server) => {
  const handler = sqliteNext ? sqliteNext(middleware, server) : middleware;
  return (req, res, next) => {
    res.setHeader('Cross-Origin-Embedder-Policy', 'credentialless');
    res.setHeader('Cross-Origin-Opener-Policy', 'same-origin');
    return handler(req, res, next);
  };
};";
    s.metro("wasm", &Metro { after, ..Default::default() })
}

fn drizzle(s: &mut Setup) -> Result<()> {
    sqlite(s)?;
    let src = s.src();
    s.create(
        &format!("{src}db/schema.ts"),
        "// Describe your tables here, then run the `db:generate` script to write a migration.
//
// import { integer, sqliteTable, text } from 'drizzle-orm/sqlite-core';
//
// export const notes = sqliteTable('notes', {
//   id: integer().primaryKey({ autoIncrement: true }),
//   text: text().notNull(),
// });
export {};
",
    )?;
    s.create(
        &format!("{src}db/index.ts"),
        "import { drizzle } from 'drizzle-orm/expo-sqlite';
import { useSQLiteContext } from 'expo-sqlite';
import { useMemo } from 'react';

import * as schema from './schema';

// For components inside <SQLiteProvider databaseName=\"app.db\" options={{ enableChangeListener: true }}>.
// The provider opens the database in the background, which is the only way that also works on web.
export function useDb() {
  const client = useSQLiteContext();
  return useMemo(() => drizzle(client, { schema }), [client]);
}
",
    )?;
    if !["ts", "js", "mjs", "json"].iter().any(|e| s.path(&format!("drizzle.config.{e}")).is_file()) {
        let config = format!(
            "import {{ defineConfig }} from 'drizzle-kit';\n\nexport default defineConfig({{\n  dialect: 'sqlite',\n  driver: 'expo',\n  schema: './{src}db/schema.ts',\n  out: './drizzle',\n}});\n"
        );
        s.create("drizzle.config.ts", &config)?;
    }
    s.package_json(|pkg| {
        if pkg["scripts"].get("db:generate").is_none() {
            pkg["scripts"]["db:generate"] = json!("drizzle-kit generate");
        }
    })?;

    // Strict package managers only expose the preset to Expo itself.
    let preset = match s.project.node_module("babel-preset-expo") {
        Some(_) => "'babel-preset-expo'",
        None => "require.resolve('babel-preset-expo', { paths: [require.resolve('expo/package.json')] })",
    };
    let scoped = "{ test: (file) => /[\\\\/]drizzle[\\\\/]migrations\\.js$/.test(file), plugins: [['inline-import', { extensions: ['.sql'] }]] }";
    let babel = format!(
        "module.exports = function (api) {{
  api.cache(true);
  return {{
    presets: [{preset}],
    // Bundles Drizzle's .sql files. Only for this one file: a plugin for all files turns off Expo's faster oxc transformer.
    overrides: [{scoped}],
  }};
}};
"
    );
    let names = ["babel.config.js", "babel.config.cjs", "babel.config.mjs", "babel.config.json", "babel.config.ts", "babel.config.cts", ".babelrc", ".babelrc.js", ".babelrc.json"];
    match names.into_iter().find(|f| s.path(f).is_file()) {
        None => s.create("babel.config.js", &babel)?,
        Some(f) if std::fs::read_to_string(s.path(f))?.contains("inline-import") => {}
        Some(f) => s.by_hand(f, &format!("overrides: [{scoped}],")),
    }
    s.tips.push(format!(
        "Drizzle: add tables in {src}db/schema.ts and run `{} run db:generate`. Put <SQLiteProvider databaseName=\"app.db\" options={{{{ enableChangeListener: true }}}}> from 'expo-sqlite' \
         around the screens that use the database. Inside it, call useMigrations(useDb(), migrations) from 'drizzle-orm/expo-sqlite/migrator', with migrations from ./drizzle/migrations.",
        s.project.pm.name()
    ));
    Ok(())
}

fn camera(s: &mut Setup) -> Result<()> {
    const ANDROID: &str = "android.permission.CAMERA";
    const IOS: &str = "Allow $(PRODUCT_NAME) to use the camera.";
    s.app_config(&format!("android: {{ permissions: ['{ANDROID}'] }},\nios: {{ infoPlist: {{ NSCameraUsageDescription: '{IOS}' }} }},"), |c| {
        let list = c["android"]["permissions"].as_array().cloned().unwrap_or_default();
        if !list.iter().any(|p| p == ANDROID || p == "CAMERA") {
            c["android"]["permissions"] = json!([list, vec![json!(ANDROID)]].concat());
        }
        if c["ios"]["infoPlist"].get("NSCameraUsageDescription").is_none() {
            c["ios"]["infoPlist"]["NSCameraUsageDescription"] = json!(IOS);
        }
    })?;
    s.native_only("VisionCamera");
    s.tips.push("To record sound with VisionCamera, also add android.permission.RECORD_AUDIO and NSMicrophoneUsageDescription.".into());
    Ok(())
}

fn maps(s: &mut Setup) -> Result<()> {
    s.native_only("react-native-maps");
    if !s.config_mentions(&["androidGoogleMapsApiKey", "googleMaps"]) {
        s.todo.push(
            "Google Maps on Android needs an API key. Create one at https://console.cloud.google.com/apis/credentials with \"Maps SDK for Android\" enabled, \
             then add this to plugins in your app config:\n\n    [\"react-native-maps\", { \"androidGoogleMapsApiKey\": \"YOUR_KEY\" }]\n"
                .into(),
        );
    }
    Ok(())
}

fn sentry(s: &mut Setup) -> Result<()> {
    let require = "const { getSentryExpoConfig } = require('@sentry/react-native/metro');";
    s.metro("@sentry/react-native/metro", &Metro { require, create: Some("getSentryExpoConfig"), ..Default::default() })?;
    let (import, init) = ("import * as Sentry from '@sentry/react-native';", "Sentry.init({\n  dsn: process.env.EXPO_PUBLIC_SENTRY_DSN,\n});");
    let by_hand = format!("{import}\n\n{init}\n\nexport default Sentry.wrap(App);");
    s.edit_layout("@sentry/react-native", &by_hand, |t| edit::wrap_export(t, import, init, "Sentry.wrap"))?;
    let env = [".env", ".env.local", ".env.production"].iter().any(|f| std::fs::read_to_string(s.path(f)).is_ok_and(|t| t.contains("EXPO_PUBLIC_SENTRY_DSN")));
    if !env {
        s.todo.push("Sentry needs your project's DSN. Add EXPO_PUBLIC_SENTRY_DSN=... to .env.local, from Settings > Client Keys on sentry.io".into());
    }
    if !s.config_mentions(&["organization"]) {
        s.todo.push(
            "Release builds upload source maps to Sentry and fail without access. Set SENTRY_AUTH_TOKEN, and add \"organization\" and \"project\" to the \
             @sentry/react-native plugin in your app config. To build without uploading, set SENTRY_DISABLE_AUTO_UPLOAD=true"
                .into(),
        );
    }
    Ok(())
}

fn firebase(s: &mut Setup) -> Result<()> {
    const FILE: &str = "google-services.json";
    if s.path(FILE).is_file() {
        s.app_config(&format!("android: {{ googleServicesFile: './{FILE}' }},"), |c| {
            if c["android"].get("googleServicesFile").is_none() {
                c["android"]["googleServicesFile"] = json!(format!("./{FILE}"));
            }
        })?;
    } else if !s.config_mentions(&["googleServicesFile"]) {
        s.todo.push(format!(
            "Firebase needs your own {FILE}, and Android builds fail until it is there. In the Firebase console add an Android app with the same package name as \
             expo.android.package, save the file as {FILE} next to package.json, then run `foam add firebase` again"
        ));
    }
    s.tips.push("Firebase on iOS also needs GoogleService-Info.plist, and expo-build-properties with ios.useFrameworks set to \"dynamic\".".into());
    Ok(())
}

/// Edits to config, component and style files. Each returns `None` when the file is too unusual to change safely.
mod edit {
    use oxc_allocator::Allocator;
    use oxc_ast::ast::{BindingPattern, ExportDefaultDeclarationKind as Exported, Expression, Function, Program, Statement};
    use oxc_parser::Parser;
    use oxc_span::{GetSpan, SourceType, Span};

    pub const METRO: &str = "const { getDefaultConfig } = require('expo/metro-config');

/** @type {import('expo/metro-config').MetroConfig} */
const config = getDefaultConfig(__dirname);

module.exports = config;
";

    #[derive(Default)]
    pub struct Metro<'a> {
        pub require: &'a str,
        /// Takes the place of `getDefaultConfig`.
        pub create: Option<&'a str>,
        /// Statements that change `config`.
        pub after: &'a str,
        /// Text around the exported config.
        pub wrap: Option<(String, String)>,
    }

    /// Runs `find` on the parsed file and applies the replacements it returns.
    fn rewrite(src: &str, kind: SourceType, find: impl FnOnce(&Program) -> Option<Vec<(Span, String)>>) -> Option<String> {
        let memory = Allocator::default();
        let parsed = Parser::new(&memory, src, kind).parse();
        if !parsed.diagnostics.is_empty() {
            return None;
        }
        let mut edits = find(&parsed.program)?;
        edits.sort_by_key(|(at, _)| at.start);
        let (mut out, mut last) = (String::new(), 0);
        for (at, text) in edits {
            out += src.get(last..at.start as usize)?;
            out += &text;
            last = at.end as usize;
        }
        Some(out + &src[last..])
    }

    fn text(src: &str, at: Span) -> &str {
        &src[at.start as usize..at.end as usize]
    }

    fn before(at: Span) -> Span {
        Span::new(at.start, at.start)
    }

    fn after(at: Span) -> Span {
        Span::new(at.end, at.end)
    }

    pub fn metro(src: &str, change: &Metro) -> Option<String> {
        rewrite(src, SourceType::cjs(), |program| {
            let (mut config, mut import, mut exports) = (None, None, vec![]);
            for statement in &program.body {
                match statement {
                    Statement::VariableDeclaration(d) if d.declarations.len() == 1 => {
                        let Some(Expression::CallExpression(call)) = &d.declarations[0].init else { continue };
                        match (&d.declarations[0].id, call.callee_name()) {
                            (BindingPattern::BindingIdentifier(id), Some("getDefaultConfig" | "getSentryExpoConfig")) => config = Some((id.name.as_str(), d.span, call.callee.span())),
                            (id, Some("require")) if matches!(text(src, id.span()).replace(' ', "").as_str(), "{getDefaultConfig}" | "{getSentryExpoConfig}") => import = Some(d.span),
                            _ => {}
                        }
                    }
                    Statement::ExpressionStatement(e) => {
                        if let Expression::AssignmentExpression(a) = &e.expression
                            && text(src, a.left.span()) == "module.exports"
                        {
                            exports.push(&a.right);
                        }
                    }
                    _ => {}
                }
            }
            let (name, declared, callee) = config?;
            let mut edits = vec![];
            match (change.create, import) {
                (Some(create), Some(import)) => edits.extend([(import, change.require.to_string()), (callee, create.to_string())]),
                (Some(_), None) => return None,
                _ if !change.require.is_empty() => {
                    // Next to the other require when there is one, so a doc comment stays with `config`.
                    edits.push(import.map_or((before(declared), format!("{}\n", change.require)), |i| (after(i), format!("\n{}", change.require))));
                }
                _ => {}
            }
            if !change.after.is_empty() {
                edits.push((after(declared), format!("\n\n{}", change.after.replace("config.", &format!("{name}.")))));
            }
            if let Some((open, close)) = &change.wrap {
                let [export] = exports[..] else { return None };
                let safe = match export {
                    Expression::Identifier(id) => id.name.as_str() == name,
                    Expression::CallExpression(call) => matches!(&call.callee, Expression::Identifier(id) if id.name.starts_with("with")),
                    _ => false,
                };
                if !safe {
                    return None;
                }
                edits.extend([(before(export.span()), open.clone()), (after(export.span()), close.clone())]);
            }
            Some(edits)
        })
    }

    /// The default exported function component, also when a call like `Sentry.wrap(App)` is around it.
    fn component<'a, 'b>(program: &'b Program<'a>) -> Option<&'b Function<'a>> {
        let exported = program.body.iter().find_map(|s| if let Statement::ExportDefaultDeclaration(d) = s { Some(&d.declaration) } else { None })?;
        let name = match exported {
            Exported::FunctionDeclaration(f) => return Some(f),
            Exported::Identifier(id) => id.name.as_str(),
            Exported::CallExpression(call) if call.arguments.len() == 1 => match call.arguments[0].as_expression()? {
                Expression::Identifier(id) => id.name.as_str(),
                _ => return None,
            },
            _ => return None,
        };
        program.body.iter().find_map(|s| match s {
            Statement::FunctionDeclaration(f) if f.id.as_ref().is_some_and(|id| id.name.as_str() == name) => Some(&**f),
            _ => None,
        })
    }

    fn after_imports(program: &Program, lines: &[&str]) -> Option<(Span, String)> {
        let last = program.body.iter().rfind(|s| matches!(s, Statement::ImportDeclaration(_)))?.span();
        let (imports, code) = lines.split_first()?;
        let code: String = code.iter().filter(|l| !l.is_empty()).map(|l| format!("\n\n{l}")).collect();
        Some((after(last), format!("\n{imports}{code}")))
    }

    /// Puts `open`...`</tag>` around what the root component returns, but inside a GestureHandlerRootView.
    pub fn wrap(src: &str, imports: &str, code: &str, open: &str, tag: &str) -> Option<String> {
        rewrite(src, SourceType::tsx(), |program| {
            let body = component(program)?.body.as_ref()?;
            let (last, rest) = body.statements.split_last()?;
            let Statement::ReturnStatement(ret) = last else { return None };
            // More than one screenful of UI to choose from: the user has to decide what goes inside the provider.
            let plain = |s: &Statement| matches!(s, Statement::VariableDeclaration(_) | Statement::ExpressionStatement(_) | Statement::FunctionDeclaration(_));
            if rest.iter().any(|s| !plain(s) && text(src, s.span()).contains('<')) {
                return None;
            }
            let shown = ret.argument.as_ref()?;
            let element = shown.without_parentheses();
            let line = src[..element.span().start as usize].rfind('\n').map_or(0, |i| i + 1);
            let margin: String = src[line..].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            let around = |inner: &str, margin: &str| {
                // Indenting would change the text inside a template literal.
                let inner = if inner.contains('`') { inner.into() } else { inner.replace('\n', "\n  ") };
                format!("{open}\n{margin}  {inner}\n{margin}</{tag}>")
            };
            let edit = match element {
                Expression::JSXElement(e) if e.opening_element.name.get_identifier_name().is_some_and(|n| n.as_str() == "GestureHandlerRootView") => {
                    let inside = Span::new(e.opening_element.span.end, e.closing_element.as_ref()?.span.start);
                    let inner = around(text(src, inside).trim(), &format!("{margin}  "));
                    (inside, format!("\n{margin}  {inner}\n{margin}"))
                }
                Expression::JSXElement(_) | Expression::JSXFragment(_) if matches!(shown, Expression::ParenthesizedExpression(_)) => (element.span(), around(text(src, element.span()), &margin)),
                Expression::JSXElement(_) | Expression::JSXFragment(_) => {
                    let inner = around(&text(src, element.span()).replace('\n', "\n  "), &format!("{margin}  "));
                    (element.span(), format!("(\n{margin}  {inner}\n{margin})"))
                }
                _ => return None,
            };
            Some(vec![after_imports(program, &[imports, code])?, edit])
        })
    }

    /// Exports `call(Component)` in place of the component, after some setup code.
    pub fn wrap_export(src: &str, imports: &str, code: &str, call: &str) -> Option<String> {
        rewrite(src, SourceType::tsx(), |program| {
            let export = program.body.iter().find_map(|s| if let Statement::ExportDefaultDeclaration(d) = s { Some(d) } else { None })?;
            let mut edits = vec![after_imports(program, &[imports, code])?];
            match &export.declaration {
                Exported::FunctionDeclaration(f) => {
                    let name = f.id.as_ref()?.name.as_str();
                    edits.push((Span::new(export.span.start, f.span.start), String::new()));
                    edits.push((after(program.span), format!("\nexport default {call}({name});\n")));
                }
                Exported::Identifier(id) => edits.push((id.span, format!("{call}({})", id.name))),
                _ => return None,
            }
            Some(edits)
        })
    }

    pub fn first_import(src: &str, line: &str) -> Option<String> {
        rewrite(src, SourceType::tsx(), |program| {
            let first = program.body.iter().find(|s| matches!(s, Statement::ImportDeclaration(_)))?.span();
            Some(vec![(before(first), format!("{line}\n"))])
        })
    }

    /// Adds `@import` rules. Each entry is what follows `@import`, starting with a quoted path.
    pub fn css(src: &str, imports: &[&str]) -> Option<String> {
        let path = |i: &str| i.split('\'').nth(1).unwrap_or_default().to_string();
        let position = |i: &str| src.find(&format!("'{0}'", path(i))).or_else(|| src.find(&format!("\"{0}\"", path(i))));
        let missing: Vec<_> = imports.iter().filter(|i| position(i).is_none()).collect();
        if missing.is_empty() {
            return Some(src.into());
        }
        // Tailwind 3 directives, or Tailwind loaded in a way that does not fit this library.
        let other = src.contains("@tailwind ") || (src.contains("tailwindcss") && missing.iter().any(|i| i.contains("tailwindcss")));
        if other {
            return None;
        }
        let lines: String = missing.iter().map(|i| format!("@import {i};\n")).collect();
        // `@import` only works at the top of a stylesheet.
        Some(match imports.iter().filter_map(|i| position(i)).max() {
            Some(at) => match src[at..].find('\n') {
                Some(end) => format!("{}{lines}{}", &src[..at + end + 1], &src[at + end + 1..]),
                None => format!("{src}\n{lines}"),
            },
            None if src.trim().is_empty() => lines,
            None => format!("{lines}\n{src}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAYOUT: &str = "import { Stack } from 'expo-router';\n\nexport default function Layout() {\n  const x = 1;\n  return (\n    <Stack>\n      <Stack.Screen name=\"a\" />\n    </Stack>\n  );\n}\n";

    #[test]
    fn specs() {
        assert_eq!(split("@scope/pkg@1.2.3"), ("@scope/pkg", Some("1.2.3")));
        assert_eq!(split("@scope/pkg"), ("@scope/pkg", None));
        assert!(["dayjs", "@a/b", "a@^1.2", "a@latest", "lodash.get"].iter().all(|s| check_spec(s).is_ok()));
        assert!(["", "-g", "a b", "../x", "@a", "a@", "a&calc", "a@1|b", "@/x"].iter().all(|s| check_spec(s).is_err()));
        assert_eq!(recipe("skia").unwrap().packages[0], "@shopify/react-native-skia");
        assert_eq!(recipe("@shopify/react-native-skia").unwrap().name, "skia");
        assert_eq!(recipe("react-native-skia").unwrap().name, "skia");
        assert_eq!([Some(58), Some(59), None].map(|sdk| renamed(SKIA, sdk)), [SKIA, "react-native-skia", SKIA]);
        assert_eq!((known("zustand"), known("dayjs"), known("@react-native-firebase/auth")), (Some(None), None, Some(None)));
        assert_eq!(known("nativewind"), Some(split(RECIPES[0].packages[0]).1));
        assert_eq!(recipe("nativewind").unwrap().name, "nativewind");
        assert!(recipe("firebase-tools").is_none());
    }

    #[test]
    fn misspelled_names() {
        let check = |name| misspelled(name, ["expo-camera", "expo-maps", "react-native-screens"].into_iter());
        for (typed, right) in [
            ("nativwind", "nativewind"),
            ("native-wind", "nativewind"),
            ("reanimted", "reanimated"),
            ("react-native-reanimted", "react-native-reanimated"),
            ("@shopfy/flash-list", "@shopify/flash-list"),
            ("sgv", "svg"),
            ("expo-camra", "expo-camera"),
        ] {
            assert_eq!(check(typed), Some(right));
        }
        // Real packages with names that look alike.
        for real in ["NativeWind", "MMKV", "expo-maps", "worklets", "drizzle-kit", "react-native-fs", "react-native-gps", "react-native-notifications", "lottie-web", "lucide-react", "@sentry/react", "@react-native-firebase/auth", "dayjs", "swr"] {
            assert_eq!(check(real), None, "{real}");
        }
    }

    #[test]
    fn import_paths() {
        assert_eq!(relative("src/app/_layout.tsx", "src/global.css"), "../global.css");
        assert_eq!(relative("src/app/_layout.tsx", "src/app/global.css"), "./global.css");
        assert_eq!(relative("app/_layout.tsx", "src/unistyles"), "../src/unistyles");
        assert_eq!(relative("App.tsx", "global.css"), "./global.css");
        assert_eq!(relative("", "src/global.css"), "./src/global.css");
    }

    #[test]
    fn metro_edits() {
        let wrap = Metro { require: "const { w } = require('w');", wrap: Some(("withW(".into(), ", {})".into())), ..Default::default() };
        let after = Metro { after: "config.resolver.assetExts.push('wasm');", ..Default::default() };
        let once = edit::metro(edit::METRO, &wrap).unwrap();
        assert!(once.contains("metro-config');\nconst { w } = require('w');\n") && once.ends_with("module.exports = withW(config, {});\n"), "{once}");
        let own = "const { getDefaultConfig } = require(\"expo/metro-config\");\nconst cfg = getDefaultConfig(__dirname);\ncfg.x = 1;\nmodule.exports = withOther(cfg);\n";
        let both = edit::metro(&edit::metro(own, &after).unwrap(), &wrap).unwrap();
        assert!(both.contains("(__dirname);\n\ncfg.resolver.assetExts.push('wasm');\ncfg.x = 1;") && both.contains("= withW(withOther(cfg), {});"), "{both}");
        for odd in ["module.exports = async () => ({});", "const c = getDefaultConfig(__dirname);\nmodule.exports = { ...c };", "export default {};", "const config = getDefaultConfig("] {
            assert_eq!(edit::metro(odd, &wrap), None, "{odd}");
        }
        let sentry = edit::metro(edit::METRO, &Metro { require: "const { getSentryExpoConfig } = require('s');", create: Some("getSentryExpoConfig"), ..Default::default() }).unwrap();
        assert!(!sentry.contains("getDefaultConfig") && sentry.contains("const config = getSentryExpoConfig(__dirname);"), "{sentry}");
    }

    #[test]
    fn providers() {
        let gestures = |s: &str| edit::wrap(s, "import { GestureHandlerRootView } from 'g';", "", "<GestureHandlerRootView>", "GestureHandlerRootView");
        let query = |s: &str| edit::wrap(s, "import { Q } from 'q';", "const q = 1;", "<Q client={q}>", "Q");
        let once = gestures(LAYOUT).unwrap();
        assert!(once.contains("  return (\n    <GestureHandlerRootView>\n      <Stack>\n        <Stack.Screen name=\"a\" />\n      </Stack>\n    </GestureHandlerRootView>\n  );"), "{once}");
        let twice = query(&once).unwrap();
        assert!(twice.contains("from 'q';\n\nconst q = 1;\n\nexport default"), "{twice}");
        assert!(twice.contains("<GestureHandlerRootView>\n      <Q client={q}>\n        <Stack>\n          <Stack.Screen name=\"a\" />\n        </Stack>\n      </Q>\n    </GestureHandlerRootView>"), "{twice}");
        let short = gestures("import a from 'a';\nexport default function L() {\n  return <Slot />;\n}\n").unwrap();
        assert!(short.contains("  return (\n    <GestureHandlerRootView>\n      <Slot />\n    </GestureHandlerRootView>\n  );"), "{short}");
        let loading = "import a from 'a';\nexport default function L() {\n  if (!a) return null;\n  return <Slot />;\n}\n";
        assert!(gestures(loading).is_some());
        for odd in [loading.replace("null", "<A />"), LAYOUT.replace("function Layout()", "() =>"), "export default Expo;".into(), LAYOUT.replace("<Stack>", "<Stack")] {
            assert_eq!(gestures(&odd), None, "{odd}");
        }
    }

    #[test]
    fn exports() {
        let wrap = |s: &str| edit::wrap_export(s, "import * as Sentry from 's';", "Sentry.init({});", "Sentry.wrap");
        let out = wrap(LAYOUT).unwrap();
        assert!(out.contains("Sentry.init({});\n\nfunction Layout() {") && out.ends_with("}\n\nexport default Sentry.wrap(Layout);\n"), "{out}");
        assert!(edit::wrap(&out, "import x from 'x';", "", "<P>", "P").unwrap().contains("<P>\n      <Stack>"));
        assert!(wrap("import a from 'a';\nfunction L() {}\nexport default L;\n").unwrap().ends_with("export default Sentry.wrap(L);\n"));
    }

    #[test]
    fn styles() {
        let tw = ["'tailwindcss'", "'uniwind'"];
        assert_eq!(edit::css("", &tw).unwrap(), "@import 'tailwindcss';\n@import 'uniwind';\n");
        let own = edit::css(":root {}\n", &tw).unwrap();
        assert_eq!(own, "@import 'tailwindcss';\n@import 'uniwind';\n\n:root {}\n");
        assert_eq!(edit::css(&own, &tw).unwrap(), own);
        assert_eq!(edit::css("@import \"tailwindcss\";\na {}\n", &tw).unwrap(), "@import \"tailwindcss\";\n@import 'uniwind';\na {}\n");
        assert_eq!(edit::css("@tailwind base;", &tw), None);
        assert_eq!(edit::css("@import 'tailwindcss';", &["'tailwindcss/theme.css' layer(theme)", "'nativewind/theme'"]), None);
    }
}
