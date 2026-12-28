//! `foam doctor`: checks that each say what a problem costs, and fix it when that is safe.
use crate::android;
use crate::proc;
use crate::project::{Pm, Project, read_json};
use crate::ui::{self, Step};
use anyhow::{Context, Result, bail};
use oxc_allocator::Allocator;
use oxc_ast::ast::{ImportDeclarationSpecifier, Statement};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[derive(clap::Args, Default)]
pub struct Args {
    /// Fix what can be fixed safely
    #[arg(long)]
    fix: bool,
}

pub fn run(args: Args) -> Result<()> {
    let project = Project::find()?;
    if check(&project, args.fix)? > 0 {
        std::process::exit(1);
    }
    Ok(())
}

type Fix = Box<dyn FnOnce(&Project, &Step) -> Result<()> + Send>;

struct Finding {
    text: String,
    kind: Kind,
}

enum Kind {
    /// Worth knowing, not counted as a problem.
    Info,
    Problem,
    /// A problem with what `--fix` does about it.
    Fixable(String, Fix),
}

fn info(text: impl Into<String>) -> Finding {
    Finding { text: text.into(), kind: Kind::Info }
}
fn problem(text: impl Into<String>) -> Finding {
    Finding { text: text.into(), kind: Kind::Problem }
}
fn fixable(text: impl Into<String>, title: impl Into<String>, fix: impl FnOnce(&Project, &Step) -> Result<()> + Send + 'static) -> Finding {
    Finding { text: text.into(), kind: Kind::Fixable(title.into(), Box::new(fix)) }
}

type Check = fn(&Project) -> Result<Vec<Finding>>;

/// In the order their fixes have to run.
const CHECKS: [(&str, Check); 10] = [
    ("the JDK and Android SDK", toolchain),
    ("the project path", path_length),
    ("Watchman", watchman),
    ("version ranges", floating_versions),
    ("lockfiles", lockfiles),
    ("versions for this Expo SDK", sdk_versions),
    ("duplicate packages", duplicates),
    ("the Babel config", babel_config),
    ("the transformer", transformer),
    ("barrel imports", barrels),
];

/// Runs every check, fixing what it can when `fix` is set. Returns how many problems remain.
pub fn check(project: &Project, fix: bool) -> Result<usize> {
    let mut findings = ui::step("Checking the project", |_| {
        Ok(std::thread::scope(|s| {
            let jobs: Vec<_> = CHECKS.iter().chain([&("the android folder", gradle as Check)]).map(|(name, f)| (name, s.spawn(move || f(project)))).collect();
            let results = jobs.into_iter().map(|(name, job)| match job.join() {
                Ok(Ok(found)) => found,
                Ok(Err(e)) => vec![info(format!("Could not check {name}: {e:#}"))],
                Err(_) => vec![info(format!("Could not check {name}: the check crashed"))],
            });
            results.flatten().collect::<Vec<_>>()
        }))
    })?;
    // Problems first, because the last lines are the ones that stay on screen after a long fix.
    findings.sort_by_key(|f| matches!(f.kind, Kind::Info));
    let (mut left, mut can_fix) = (0, 0);
    for f in findings {
        match f.kind {
            Kind::Info => ui::info(&f.text),
            Kind::Problem => {
                ui::warn(&f.text);
                left += 1;
            }
            Kind::Fixable(title, run) => {
                ui::warn(&f.text);
                if !fix {
                    left += 1;
                    can_fix += 1;
                } else if let Err(e) = ui::step(&title, |s| run(project, s)) {
                    ui::error(&e);
                    left += 1;
                }
            }
        }
    }
    match (left, can_fix) {
        (0, _) => ui::ok("No problems left"),
        (n, 0) => ui::warn(&format!("{n} to look at")),
        (n, c) => ui::warn(&format!("{n} to look at, `foam doctor --fix` takes care of {c}")),
    }
    Ok(left)
}

// ---- machine ----

fn toolchain(_: &Project) -> Result<Vec<Finding>> {
    let mut found = vec![];
    if android::sdk().is_none() {
        found.push(problem("Android SDK not found, so nothing can be built or installed. Install Android Studio, or set ANDROID_HOME"));
    }
    let range = format!("{} to {}", android::JDK_RANGE.start(), android::JDK_RANGE.end());
    match (android::jdk(), std::env::var_os("JAVA_HOME").map(PathBuf::from)) {
        (Err(e), _) => found.push(problem(format!("Gradle cannot build: {e}"))),
        (Ok(good), Some(home)) if good.home != home => found.push(info(format!(
            "JAVA_HOME ({}) is not a JDK {range}. foam uses {} by itself, but running gradlew or `expo run:android` directly will fail until JAVA_HOME points there",
            home.display(),
            good.home.display()
        ))),
        _ => {}
    }
    Ok(found)
}

fn path_length(project: &Project) -> Result<Vec<Finding>> {
    if !cfg!(windows) {
        return Ok(vec![]);
    }
    let root = project.root.to_string_lossy();
    // Every library with generated C++: the name of that code, and the library's real folder.
    let libs: Vec<(String, String)> = dependencies(project)
        .filter_map(|(name, _)| {
            let dir = project.node_module(name)?;
            let lib = read_json(&dir.join("package.json")).ok()?["codegenConfig"]["name"].as_str()?.to_string();
            Some((lib, dir.canonicalize().ok()?.to_string_lossy().trim_start_matches(r"\\?\").to_string()))
        })
        .collect();
    let move_it = "Move the project to a folder like C:\\dev\\app (a `subst` drive does not help)";
    let folder = libs.iter().map(|(lib, _)| object_folder(&root, lib).len()).max().unwrap_or(0);
    if folder > 259 {
        let over = folder - 259;
        return Ok(vec![problem(format!("The project path is {over} characters too long for Android builds, which fail when they create a folder of 260 or more. {move_it}"))]);
    }
    if let Some((lib, dir)) = libs.iter().find(|(lib, dir)| codegen_source(dir, lib).len() > 260) {
        let isolated = !dir.starts_with(&*root) || dir[root.len()..].matches("node_modules").count() > 1;
        let advice = match project.pm {
            _ if !isolated => move_it,
            // pnpm ignores this setting in .npmrc since version 11.
            Pm::Pnpm => "Packages are linked into a deep store. Set `nodeLinker: hoisted` in pnpm-workspace.yaml and install again",
            _ => "Packages are linked into a deep store. Set `node-linker=hoisted` in .npmrc and install again",
        };
        let length = codegen_source(dir, lib).len();
        return Ok(vec![problem(format!("Android builds fail, because {lib} has a source file {length} characters deep and ninja stops at 260. {advice}"))]);
    }
    let long_paths = || proc::output(Command::new("reg").args(["query", r"HKLM\SYSTEM\CurrentControlSet\Control\FileSystem", "/v", "LongPathsEnabled"]));
    let too_deep = libs.iter().any(|(lib, _)| object_file(&root, lib) > 259);
    if too_deep && !long_paths().is_ok_and(|r| r.contains("0x1")) {
        return Ok(vec![problem(format!("Android builds write files deeper than 259 characters here, and Windows does not allow that. {move_it}"))]);
    }
    Ok(vec![])
}

/// Folder for the object files of a library's generated code, in a release build.
fn object_folder(root: &str, lib: &str) -> String {
    format!(r"{root}\android\app\.cxx\RelWithDebInfo\12345678\armeabi-v7a\{lib}_autolinked_build\CMakeFiles\react_codegen_{lib}.dir\react\renderer\components\{lib}")
}

fn codegen_source(dir: &str, lib: &str) -> String {
    format!(r"{dir}\android\build\generated\source\codegen\jni\react\renderer\components\{lib}\{lib}JSI-generated.cpp")
}

/// Length of the longest object file. CMake replaces the inner folders with a 32 character hash, but only when that gets it to 250.
fn object_file(root: &str, lib: &str) -> usize {
    let (folder, name) = (object_folder(root, lib), format!(r"\{lib}JSI-generated.cpp.o"));
    let hashed = folder.len() - format!(r"react\renderer\components\{lib}").len() + 32 + name.len();
    if hashed <= 250 { hashed } else { folder.len() + name.len() }
}

/// From SDK 58 on Expo looks files up on demand. Elsewhere than on Windows a fast `find` does this job.
fn watchman(project: &Project) -> Result<Vec<Finding>> {
    if !cfg!(windows) || project.sdk().is_none_or(|v| v >= 58) || proc::which("watchman").is_some() {
        return Ok(vec![]);
    }
    // Measured with 78,000 files on SDK 54: 4 s against 18 s from start to bundle with a warm cache.
    Ok(vec![info("Watchman is not installed, so Expo lists every file in node_modules at each start, about 10 extra seconds in a large app. Get it from https://facebook.github.io/watchman or upgrade to SDK 58")])
}

// ---- package.json ----

pub fn dependencies(project: &Project) -> impl Iterator<Item = (&str, &str)> {
    ["dependencies", "devDependencies"].into_iter().filter_map(|k| project.pkg[k].as_object()).flatten().filter_map(|(n, v)| Some((n.as_str(), v.as_str()?)))
}

/// `*`, or a dist-tag such as `latest`: installs a different version whenever the lockfile is rebuilt.
fn is_floating(spec: &str) -> bool {
    let spec = spec.trim();
    let mut chars = spec.chars();
    let version = chars.next() == Some('v') && chars.next().is_some_and(|c| c.is_ascii_digit());
    matches!(spec, "" | "*") || !version && spec.starts_with(|c: char| c.is_ascii_alphabetic()) && spec.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

fn floating_versions(project: &Project) -> Result<Vec<Finding>> {
    let mut pins = vec![];
    let mut found = vec![];
    for (name, spec) in dependencies(project).filter(|(_, spec)| is_floating(spec)) {
        match project.installed_version(name) {
            Some(version) => pins.push((name.to_string(), spec.to_string(), version)),
            None => found.push(problem(format!("{name} is \"{spec}\" in package.json, so every fresh install can bring another version. Install it, then pin it"))),
        }
    }
    if !pins.is_empty() {
        let list = |f: fn(&(String, String, String)) -> String| pins.iter().map(f).collect::<Vec<_>>().join(", ");
        let text = format!("{} in package.json: a fresh install can bring another version and break the app", list(|(n, s, _)| format!("{n} is \"{s}\"")));
        let title = format!("Pinning {}", list(|(n, _, v)| format!("{n} to {v}")));
        // The installed versions stay, so only the lockfile has to follow.
        let args: &[&str] = match project.pm {
            Pm::Bun | Pm::Pnpm => &["install", "--lockfile-only"],
            Pm::Npm => &["install", "--package-lock-only"],
            Pm::Yarn => &["install"],
        };
        found.push(fixable(text, title, move |project, step| set_versions(project, &pins, args, step)));
    }
    Ok(found)
}

/// Writes new ranges into package.json and installs. Both files go back when that fails.
pub fn set_versions(project: &Project, versions: &[(String, String, String)], install: &[&str], step: &Step) -> Result<()> {
    let file = project.root.join("package.json");
    let before = std::fs::read_to_string(&file)?;
    let mut after = before.clone();
    for (name, old, new) in versions {
        after = replace_version(&after, name, old, new).with_context(|| format!("could not find \"{name}\": \"{old}\" in package.json"))?;
    }
    // The lockfile repeats the ranges, and a CI install fails when the two differ.
    let lock = project.root.ancestors().flat_map(|d| project.pm.lockfiles().iter().map(move |l| d.join(l))).find(|l| l.is_file());
    let lock_before = lock.as_ref().map(std::fs::read).transpose()?;
    std::fs::write(&file, &after)?;
    if let Err(e) = project.pm_cmd().and_then(|mut c| step.run(c.args(install))) {
        std::fs::write(&file, before)?;
        if let (Some(path), Some(bytes)) = (lock, lock_before) {
            std::fs::write(path, bytes)?;
        }
        return Err(e.context("the install failed, so package.json and the lockfile were put back"));
    }
    Ok(())
}

/// Changes `"name": "old"` in JSON text and nothing else. None when it is not there.
fn replace_version(json: &str, name: &str, old: &str, new: &str) -> Option<String> {
    let key = format!("\"{name}\"");
    let mut out = String::new();
    let mut rest = json;
    let mut changed = false;
    while let Some(i) = rest.find(&key) {
        let (before, after) = rest.split_at(i + key.len());
        out.push_str(before);
        rest = after;
        let value = after.trim_start().strip_prefix(':').map(str::trim_start);
        if let Some(tail) = value.and_then(|v| v.strip_prefix(&format!("\"{old}\""))) {
            let between = &after[..after.len() - value?.len()];
            out.push_str(&format!("{between}\"{new}\""));
            rest = tail;
            changed = true;
        }
    }
    out.push_str(rest);
    changed.then_some(out)
}

fn lockfiles(project: &Project) -> Result<Vec<Finding>> {
    let present: Vec<&str> = Pm::ALL.iter().flat_map(|pm| pm.lockfiles()).copied().filter(|l| project.root.join(l).is_file()).collect();
    if present.len() < 2 {
        return Ok(vec![]);
    }
    Ok(vec![problem(format!("{} are all here, so versions depend on which package manager runs. foam uses {}. Keep its lockfile and delete the others", present.join(" and "), project.pm.name()))])
}

fn sdk_versions(project: &Project) -> Result<Vec<Finding>> {
    // Exits with 1 when versions differ, so the output decides and not the exit code.
    let out = project.expo()?.args(["install", "--check", "--json"]).output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let json: Value = text.find('{').and_then(|i| serde_json::from_str(&text[i..]).ok()).with_context(|| {
        let e = String::from_utf8_lossy(&out.stderr);
        format!("`expo install --check` gave no result. {}", e.lines().next().unwrap_or_default())
    })?;
    let wrong: Vec<(String, String, String)> = json["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| Some((d["packageName"].as_str()?.into(), d["actualVersion"].as_str()?.into(), d["expectedVersionOrRange"].as_str()?.into())))
        .collect();
    if wrong.is_empty() {
        return Ok(vec![]);
    }
    let list = wrong.iter().map(|(n, has, wants)| format!("{n} {has} (wants {wants})")).collect::<Vec<_>>().join(", ");
    let text = format!("Versions that do not fit Expo SDK {}, a common cause of native build errors: {list}", project.sdk().unwrap_or(0));
    Ok(vec![fixable(text, "Installing the versions this Expo SDK wants", move |project, step| {
        // package.json may have changed since the check, and Expo's own --fix does not know every package manager.
        let pkg = read_json(&project.root.join("package.json"))?;
        let spec = |n: &str| ["dependencies", "devDependencies"].iter().find_map(|k| pkg[k][n].as_str()).map(String::from);
        let versions: Vec<_> = wrong.into_iter().filter_map(|(n, _, wants)| Some((n.clone(), spec(&n)?, wants))).collect();
        set_versions(project, &versions, &["install"], step)
    })])
}

fn duplicates(project: &Project) -> Result<Vec<Finding>> {
    let mut found = vec![];
    for name in ["react", "react-native"] {
        let Some(main) = project.node_module(name).and_then(|p| p.canonicalize().ok()) else { continue };
        let mut copies = vec![];
        // The folder that holds the main copy, which is a parent folder in a workspace.
        let top = project.root.ancestors().map(|d| d.join("node_modules")).find(|d| d.join(name).exists());
        nested_copies(&top.unwrap_or_default(), name, &main, &mut copies);
        let version = |p: &Path| read_json(&p.join("package.json")).ok().and_then(|j| Some(j["version"].as_str()?.to_string())).unwrap_or_default();
        if !copies.is_empty() {
            let list: Vec<String> = copies.iter().map(|p| format!("{} in {}", version(p), p.strip_prefix(&project.root).unwrap_or(p).display())).collect();
            found.push(problem(format!(
                "{name} is installed more than once ({}, and {}). Both end up in the app, and hooks or native modules fail at runtime. Add {name} {0} to `{}` in package.json",
                version(&main),
                list.join(", "),
                if matches!(project.pm, Pm::Yarn) { "resolutions" } else { "overrides" }
            )));
        }
    }
    Ok(found)
}

/// Copies of a package below other packages. Links to the main copy, as pnpm makes them, do not count.
fn nested_copies(modules: &Path, name: &str, main: &Path, copies: &mut Vec<PathBuf>) {
    let list = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect::<Vec<_>>();
    let packages = list(modules).into_iter().flat_map(|p| if p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('@')) { list(&p) } else { vec![p] });
    for package in packages {
        let inner = package.join("node_modules");
        if !inner.is_dir() {
            continue;
        }
        let copy = inner.join(name);
        if copy.join("package.json").is_file() && copy.canonicalize().is_ok_and(|c| c != main) {
            copies.push(copy);
        }
        nested_copies(&inner, name, main, copies);
    }
}

// ---- android folder ----

fn gradle(project: &Project) -> Result<Vec<Finding>> {
    let tracked = proc::cmd("git").and_then(|mut c| proc::output(c.current_dir(&project.root).args(["ls-files", "android"])));
    // Only for a committed folder, the next prebuild replaces a generated one.
    if !tracked.is_ok_and(|t| !t.is_empty()) {
        return Ok(vec![]);
    }
    let read = |f: &str| std::fs::read_to_string(project.root.join("android").join(f)).unwrap_or_default();
    let mut found = vec![];
    if release_uses_debug_key(&(read("app/build.gradle") + &read("app/build.gradle.kts"))) {
        found.push(info("Release builds are signed with the debug key (android/app/build.gradle). They install for testing, but Google Play rejects them"));
    }
    let properties = read("gradle.properties");
    if !properties.is_empty() && !properties.lines().any(|l| l.replace(' ', "") == "org.gradle.caching=true") {
        found.push(info("The Gradle build cache is off, so clean builds repeat work they could reuse. Add org.gradle.caching=true to android/gradle.properties"));
    }
    Ok(found)
}

fn release_uses_debug_key(gradle: &str) -> bool {
    let code: String = gradle.lines().map(|l| l.split("//").next().unwrap_or_default().to_string() + "\n").collect();
    let block = |text: &str, name: &str| -> Option<String> {
        let open = text.match_indices(name).map(|(i, _)| i + name.len()).find_map(|i| {
            let gap = text[i..].find('{')?;
            text[i..i + gap].chars().all(|c| c.is_whitespace() || "\")".contains(c)).then_some(i + gap)
        })?;
        let mut depth = 0;
        let end = text[open..].char_indices().find_map(|(i, c)| {
            depth += i32::from(c == '{') - i32::from(c == '}');
            (depth == 0).then_some(open + i)
        })?;
        Some(text[open..end].to_string())
    };
    let release = block(&code, "buildTypes").and_then(|b| block(&b, "release"));
    release.is_some_and(|r| r.contains("signingConfigs.debug") || r.contains("signingConfigs.getByName(\"debug\")"))
}

/// Runs a script and returns what it prints.
pub fn node(script: &str, args: &[&str]) -> Result<String> {
    let out = proc::cmd("node")?.args(["-e", script, "--"]).args(args).output()?;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr);
        bail!("{}", e.lines().find(|l| l.contains("Error")).unwrap_or("node failed"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

// ---- Babel config ----

/// In the order Expo looks for them.
const BABEL_CONFIGS: [&str; 6] = [".babelrc", ".babelrc.js", "babel.config.js", "babel.config.cjs", "babel.config.mjs", "babel.config.json"];

/// Prints `same` when a config resolves to the plugins babel-preset-expo adds without any config.
const COMPARE_BABEL: &str = r"
const path = require('node:path');
const [root, config] = process.argv.slice(1);
const find = (dir, id) => require.resolve(id, { paths: [dir] });
const expo = path.dirname(find(root, 'expo/package.json'));
const preset = find(expo, 'babel-preset-expo');
const babel = require(find(path.dirname(find(expo, '@expo/metro-config/package.json')), '@babel/core'));
const show = ({ plugins, ...rest }) => JSON.stringify([rest, [...new Set(plugins.map(p => JSON.stringify([p.key, p.options || {}])))].sort()]);
let same = true;
for (const platform of ['android', 'ios', 'web']) for (const isDev of [true, false]) for (const file of ['App.tsx', 'node_modules/x/index.js']) {
  const caller = { name: 'metro', bundler: 'metro', platform, isDev, engine: platform === 'web' ? undefined : 'hermes', isServer: false, isReactServer: false,
    baseUrl: '', routerRoot: 'app', projectRoot: root, isNodeModule: file !== 'App.tsx', isHMREnabled: true, metroSourceType: 'module', supportsStaticESM: false };
  const shared = { cwd: root, root, filename: path.join(root, file), babelrc: false, configFile: false, envName: isDev ? 'development' : 'production', caller };
  same &&= show(babel.loadOptions({ ...shared, extends: path.join(root, config) })) === show(babel.loadOptions({ ...shared, presets: [preset] }));
}
console.log(same ? 'same' : 'different');
";

fn babel_config(project: &Project) -> Result<Vec<Finding>> {
    let Some(config) = BABEL_CONFIGS.into_iter().find(|f| project.root.join(f).is_file()) else { return Ok(vec![]) };
    // Jest reads this file itself and has no preset without it.
    if ["jest", "jest-expo", "babel-jest"].iter().any(|d| project.has(d)) {
        return Ok(vec![]);
    }
    // Rules for single files, like the one for Drizzle's migrations, do not show up in this comparison.
    if std::fs::read_to_string(project.root.join(config))?.contains("overrides") {
        return Ok(vec![]);
    }
    let out = node(COMPARE_BABEL, &[&project.root.to_string_lossy(), config])?;
    if out.lines().last() != Some("same") {
        return Ok(vec![]);
    }
    let cost = if project.sdk().unwrap_or(0) >= 58 { "and it keeps Expo from using its faster oxc transformer" } else { "and from SDK 58 on it blocks Expo's faster oxc transformer" };
    Ok(vec![fixable(format!("{config} only repeats what babel-preset-expo already does, {cost}"), format!("Deleting {config}"), move |project, _| {
        Ok(std::fs::remove_file(project.root.join(config))?)
    })])
}

/// The oxc transformer that new SDK 58 apps have on. It is skipped when there is a Babel config.
fn transformer(project: &Project) -> Result<Vec<Finding>> {
    if project.sdk().is_none_or(|v| v < 58) || BABEL_CONFIGS.iter().any(|f| project.root.join(f).is_file()) {
        return Ok(vec![]);
    }
    let on = project.config()?["experiments"]["noxcturnalTransformWorker"] == true;
    // Measured on the default SDK 58 app: 12 s against 19 s from start to first bundle, 57 s against 94 s of CPU time.
    let text = "Bundling from scratch takes about 60% longer than it has to. Set experiments.noxcturnalTransformWorker to true in the app config, as new Expo apps do";
    Ok(if on { vec![] } else { vec![info(text)] })
}

// ---- barrel imports ----

/// How many modules a package has to load for nothing before it is worth a line.
const WASTE: usize = 200;

/// `import { a, b as c } from 'package'` in the app.
struct Import {
    span: Range<usize>,
    from: String,
    /// Imported name, local name, and whether it is marked as a type.
    names: Vec<(String, String, bool)>,
    /// False for default and namespace imports, which cannot be split.
    only_names: bool,
}

/// What a module of a package loads and passes on.
#[derive(Default)]
struct Module {
    loads: Vec<String>,
    /// Exported name to the module it comes from and its name there.
    passes_on: HashMap<String, (String, String)>,
    stars: Vec<String>,
    own: HashSet<String>,
}

fn source_type(path: &Path) -> SourceType {
    // Packages ship JSX and even Flow in plain .js files.
    SourceType::from_path(path).unwrap_or_default().with_jsx(!path.extension().is_some_and(|e| e == "ts" || e == "mts" || e == "cts"))
}

fn app_imports(path: &Path, source: &str) -> Vec<Import> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type(path)).parse();
    let mut imports = vec![];
    for s in &parsed.program.body {
        let Statement::ImportDeclaration(d) = s else { continue };
        let Some(from) = d.source.value.as_str() else { continue };
        let specifiers = d.specifiers.iter().flatten();
        if d.import_kind.is_type() || from.starts_with('.') {
            continue;
        }
        let names: Vec<_> = specifiers
            .clone()
            .filter_map(|s| match s {
                ImportDeclarationSpecifier::ImportSpecifier(s) => Some((s.imported.name().to_string(), s.local.name.to_string(), s.import_kind.is_type())),
                _ => None,
            })
            .collect();
        let only_names = !names.is_empty() && names.len() == specifiers.count() && d.with_clause.is_none();
        imports.push(Import { span: d.span.start as usize..d.span.end as usize, from: from.into(), names, only_names });
    }
    imports
}

fn read_module(path: &Path) -> Module {
    let Ok(source) = std::fs::read_to_string(path) else { return Module::default() };
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, &source, source_type(path)).parse();
    let mut m = Module::default();
    let mut esm = false;
    for s in &parsed.program.body {
        esm |= s.is_module_declaration();
        match s {
            Statement::ImportDeclaration(d) if !d.import_kind.is_type() => m.loads.extend(d.source.value.as_str().map(String::from)),
            Statement::ExportFromDeclaration(d) if !d.export_kind.is_type() => {
                let Some(from) = d.source.value.as_str() else { continue };
                m.loads.push(from.into());
                m.passes_on.extend(d.specifiers.iter().map(|s| (s.exported.name().to_string(), (from.to_string(), s.local.name().to_string()))));
            }
            Statement::ExportAllDeclaration(d) if !d.export_kind.is_type() => {
                let Some(from) = d.source.value.as_str() else { continue };
                m.loads.push(from.into());
                match &d.exported {
                    Some(name) => _ = m.own.insert(name.name().to_string()),
                    None => m.stars.push(from.into()),
                }
            }
            Statement::ExportNamedDeclaration(d) => m.own.extend(d.specifiers.iter().map(|s| s.exported.name().to_string())),
            Statement::ExportDefaultDeclaration(_) => _ = m.own.insert("default".into()),
            // `export const x`: the name does not matter, only that this module is where a search ends.
            Statement::ExportDeclaration(d) => {
                let text = &source[d.span().start as usize..d.span().end as usize];
                let words = text.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$').filter(|w| !w.is_empty());
                m.own.extend(words.skip(1).take(3).map(String::from));
            }
            _ => {}
        }
    }
    if !esm {
        for quote in ['"', '\''] {
            m.loads.extend(source.split(&format!("require({quote}")).skip(1).filter_map(|s| s.split(quote).next()).map(String::from));
        }
    }
    m
}

/// An installed package, with its modules read on demand.
struct Package {
    dir: PathBuf,
    json: Value,
    modules: HashMap<PathBuf, Module>,
}

/// The conditions Metro uses for `import` on Android and on the web, and the ones TypeScript uses.
const ANDROID: &[&str] = &["import", "react-native", "default"];
const WEB: &[&str] = &["import", "browser", "default"];
const TYPES: &[&str] = &["types", "import", "react-native", "default"];

/// The file a value in `exports` points to, following conditions in the order they are written.
fn condition<'a>(value: &'a Value, conditions: &[&str]) -> Option<&'a str> {
    match value {
        Value::String(s) => Some(s),
        Value::Object(o) => o.iter().filter(|(k, _)| conditions.contains(&k.as_str())).find_map(|(_, v)| condition(v, conditions)),
        Value::Array(a) => a.iter().find_map(|v| condition(v, conditions)),
        _ => None,
    }
}

/// What `*` stands for when `text` matches a pattern with one star.
fn star<'a>(pattern: &str, text: &'a str) -> Option<&'a str> {
    let (before, after) = pattern.split_once('*')?;
    text.strip_prefix(before)?.strip_suffix(after)
}

impl Package {
    fn open(project: &Project, name: &str) -> Option<Self> {
        let dir = project.node_module(name)?;
        let json = read_json(&dir.join("package.json")).ok()?;
        Some(Self { dir, json, modules: HashMap::new() })
    }

    /// The file for `.` or `./sub/path`, as listed in `exports`.
    fn exported(&self, path: &str, conditions: &[&str]) -> Option<String> {
        let exports = &self.json["exports"];
        let Some(map) = exports.as_object().filter(|m| m.keys().all(|k| k.starts_with('.'))) else {
            return if path == "." { condition(exports, conditions).map(String::from) } else { None };
        };
        if let Some(v) = map.get(path) {
            return condition(v, conditions).map(String::from);
        }
        let (key, part) = map.keys().filter_map(|k| Some((k, star(k, path)?))).max_by_key(|(k, _)| k.len())?;
        Some(condition(&map[key], conditions)?.replace('*', part))
    }

    fn entry(&self) -> Option<PathBuf> {
        let main = || ["react-native", "browser", "main"].iter().find_map(|k| self.json[k].as_str()).unwrap_or("index.js").to_string();
        let file = if self.json["exports"].is_null() { main() } else { self.exported(".", ANDROID)? };
        resolve_file(&self.dir, &file)
    }

    fn module(&mut self, file: &Path) -> &Module {
        self.modules.entry(file.to_path_buf()).or_insert_with(|| read_module(file))
    }

    /// Every file of the package that these files load, themselves included.
    fn reach(&mut self, files: &[PathBuf]) -> usize {
        let mut seen: HashSet<PathBuf> = files.iter().cloned().collect();
        let mut queue = files.to_vec();
        while let Some(file) = queue.pop() {
            let dir = file.parent().unwrap_or(&self.dir).to_path_buf();
            let next: Vec<PathBuf> = self.module(&file).loads.iter().filter(|l| l.starts_with('.')).filter_map(|l| resolve_file(&dir, l)).collect();
            queue.extend(next.into_iter().filter(|f| seen.insert(f.clone())));
        }
        seen.len()
    }

    /// The modules an exported name passes through, ending with the one that defines it. Each with its name there.
    fn trace(&mut self, file: &Path, name: &str, depth: usize) -> Option<Vec<(PathBuf, String)>> {
        let here = (file.to_path_buf(), name.to_string());
        let dir = file.parent()?.to_path_buf();
        let m = self.module(file);
        if let Some((from, there)) = m.passes_on.get(name).cloned() {
            let next = resolve_file(&dir, &from).filter(|_| from.starts_with('.') && depth < 8);
            let rest = next.and_then(|f| self.trace(&f, &there, depth + 1)).unwrap_or_default();
            return Some(std::iter::once(here).chain(rest).collect());
        }
        if m.own.contains(name) {
            return Some(vec![here]);
        }
        let stars: Vec<PathBuf> = m.stars.iter().filter(|s| s.starts_with('.')).filter_map(|s| resolve_file(&dir, s)).collect();
        let rest = stars.iter().filter(|_| depth < 8).find_map(|f| self.trace(f, name, depth + 1))?;
        Some(std::iter::once(here).chain(rest).collect())
    }

    /// How to import a file directly. Only a form that Metro resolves on every platform and that has types.
    fn specifier(&self, file: &Path) -> Option<String> {
        let name = self.json["name"].as_str()?;
        let inside = file.strip_prefix(&self.dir).ok()?.to_string_lossy().replace('\\', "/");
        let types = |f: &str| {
            let stem = f.trim_end_matches(".js").trim_end_matches(".mjs").trim_end_matches(".cjs");
            [".d.ts", ".d.mts", ".d.cts"].iter().any(|e| self.dir.join(format!("{stem}{e}")).is_file()) || f.contains(".d.") && self.dir.join(f).is_file()
        };
        let exports = &self.json["exports"];
        if exports.is_null() {
            return types(&inside).then(|| format!("{name}/{}", inside.trim_end_matches(".js")));
        }
        let target = format!("./{inside}");
        exports.as_object()?.iter().filter(|(k, _)| k.starts_with("./")).find_map(|(key, value)| {
            let to = condition(value, ANDROID)?;
            let path = if to.contains('*') { key.replace('*', star(to, &target)?) } else { (to == target).then(|| key.clone())? };
            let works = self.exported(&path, ANDROID)? == target && self.dir.join(self.exported(&path, WEB)?).is_file() && types(&self.exported(&path, TYPES)?);
            works.then(|| format!("{name}{}", &path[1..]))
        })
    }
}

/// A file as a relative import finds it, with the extensions Metro tries for Android.
fn resolve_file(dir: &Path, path: &str) -> Option<PathBuf> {
    let mut base = PathBuf::new();
    for part in dir.join(path).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => _ = base.pop(),
            p => base.push(p),
        }
    }
    if base.is_file() {
        return Some(base);
    }
    let with = |suffix: &str| PathBuf::from(format!("{}{suffix}", base.display()));
    let extensions = ["", ".android", ".native"].iter().flat_map(|p| [".ts", ".tsx", ".mjs", ".js", ".jsx", ".cjs"].map(|e| format!("{p}{e}")));
    let all: Vec<String> = extensions.collect();
    let mut tries = all.iter().map(|e| with(e)).chain(all.iter().map(|e| with(&format!("/index{e}"))));
    tries.find(|p| p.is_file())
}

/// The app's own source files.
pub fn source_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            if !name.starts_with('.') && !["node_modules", "android", "ios", "dist", "build", "web-build", "coverage"].contains(&name.as_str()) {
                source_files(&path, out);
            }
        } else if [".ts", ".tsx", ".js", ".jsx", ".mjs"].iter().any(|x| name.ends_with(x)) && !name.ends_with(".d.ts") {
            out.push(path);
        }
    }
}

fn barrels(project: &Project) -> Result<Vec<Finding>> {
    let mut files = vec![];
    source_files(&project.root, &mut files);
    let mut used: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut whole: HashSet<String> = HashSet::new();
    for file in &files {
        for i in app_imports(file, &std::fs::read_to_string(file).unwrap_or_default()) {
            if !i.only_names {
                whole.insert(i.from.clone());
            }
            used.entry(i.from).or_default().extend(i.names.into_iter().filter(|n| !n.2).map(|n| n.0));
        }
    }
    let mut found = vec![];
    for (name, names) in used {
        let Some(mut package) = Package::open(project, &name) else { continue };
        // The author's word that unused modules can be left out. Without it, skipping the barrel can change behavior.
        if package.json["sideEffects"] != false {
            continue;
        }
        let Some(entry) = package.entry() else { continue };
        let loaded = package.reach(std::slice::from_ref(&entry));
        if loaded < WASTE {
            continue;
        }
        let traced: Vec<_> = names.iter().filter_map(|n| package.trace(&entry, n, 0)?.pop()).map(|(file, _)| file).filter(|f| *f != entry).collect();
        let needed = package.reach(&traced);
        if loaded < needed + WASTE {
            continue;
        }
        let version = package.json["version"].as_str().unwrap_or_default();
        let text = format!("{name} loads all {loaded} of its modules into the app, for {} that need {needed}. That slows down every cold start and grows the app", plural(names.len(), "import"));
        let direct = !traced.is_empty() && traced.iter().all(|f| package.specifier(f).is_some());
        found.push(if direct && !whole.contains(&name) {
            fixable(text, format!("Importing from {name} directly"), move |project, step| split_imports(project, &name, step))
        } else if direct {
            problem(format!("{text}. Replace the default or namespace import, for example with {}", package.specifier(&traced[0]).unwrap_or_default()))
        } else {
            let hint = match newer_with_direct_imports(&package, traced.first()) {
                Ok(Some(v)) => format!("{version} has no direct imports but {v} does: run `{} {} {name}@{v}`, then foam doctor --fix", project.pm.name(), project.pm.add_args(false).join(" ")),
                _ => format!("{version} has no direct imports, look for a smaller package or a newer version"),
            };
            problem(format!("{text}. {hint}"))
        });
    }
    Ok(found)
}

fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// The latest version on npm, when it exports a pattern that covers this file.
fn newer_with_direct_imports(package: &Package, file: Option<&PathBuf>) -> Result<Option<String>> {
    let Some(file) = file else { return Ok(None) };
    let name = package.json["name"].as_str().unwrap_or_default();
    let script = "fetch(process.argv[1], { signal: AbortSignal.timeout(8000) }).then(r => r.json()).then(j => console.log(JSON.stringify({ version: j.version, exports: j.exports })))";
    let out = node(script, &[&format!("https://registry.npmjs.org/{name}/latest")])?;
    let latest: Value = serde_json::from_str(&out)?;
    let stem = |s: &str| s.trim_end_matches(".mjs").trim_end_matches(".cjs").trim_end_matches(".js").to_string();
    let inside = format!("./{}", stem(&file.strip_prefix(&package.dir)?.to_string_lossy().replace('\\', "/")));
    let covers = latest["exports"].as_object().into_iter().flatten().any(|(_, v)| condition(v, ANDROID).is_some_and(|t| star(&stem(t), &inside).is_some()));
    Ok(latest["version"].as_str().filter(|_| covers).map(String::from))
}

/// Rewrites the imports of one package, and takes everything back when TypeScript finds new errors.
fn split_imports(project: &Project, name: &str, step: &Step) -> Result<()> {
    let mut package = Package::open(project, name).context("the package is gone")?;
    let entry = package.entry().context("the package has no entry file")?;
    let mut files = vec![];
    source_files(&project.root, &mut files);
    let mut changed = vec![];
    for file in files {
        let before = std::fs::read_to_string(&file)?;
        if let Some(after) = rewrite(&mut package, &entry, name, &file, &before) {
            changed.push((file, before, after));
        }
    }
    let write = |after: bool| changed.iter().try_for_each(|(f, old, new)| std::fs::write(f, if after { new } else { old }));
    step.status("checking types");
    let errors_before = type_errors(project)?;
    write(true)?;
    let errors = type_errors(project).inspect_err(|_| _ = write(false))?;
    let new: Vec<&String> = errors.iter().filter(|e| !errors_before.contains(*e)).collect();
    if let Some(first) = new.first() {
        write(false)?;
        bail!("direct imports from {name} give type errors, so the files were put back. First one: {first}");
    }
    step.status(plural(changed.len(), "file"));
    Ok(())
}

/// The file with direct imports, or None when there is nothing to change.
fn rewrite(package: &mut Package, entry: &Path, name: &str, file: &Path, source: &str) -> Option<String> {
    let mut out = source.to_string();
    let newline = if source.contains("\r\n") { "\r\n" } else { "\n" };
    // From the end, so earlier positions stay valid.
    for i in app_imports(file, source).into_iter().rev().filter(|i| i.from == name && i.only_names) {
        let text = &source[i.span.clone()];
        if text.contains("//") || text.contains("/*") {
            continue;
        }
        let quote = if text.contains('"') { '"' } else { '\'' };
        let end = if text.ends_with(';') { ";" } else { "" };
        let named = |n: &str, l: &str| if n == l { n.to_string() } else { format!("{n} as {l}") };
        let mut lines = vec![];
        let mut types = vec![];
        let mut complete = true;
        for (imported, local, is_type) in &i.names {
            // A name without a value at runtime is a type that was imported without saying so.
            let Some(chain) = (!is_type).then(|| package.trace(entry, imported, 0)).flatten() else {
                types.push(named(imported, local));
                continue;
            };
            let direct = chain.iter().rev().filter(|(f, _)| f != entry).find_map(|(f, n)| Some((package.specifier(f)?, n)));
            match direct {
                Some((from, n)) if n == "default" => lines.push(format!("import {local} from {quote}{from}{quote}{end}")),
                Some((from, n)) => lines.push(format!("import {{ {} }} from {quote}{from}{quote}{end}", named(n, local))),
                None => complete = false,
            }
        }
        if !complete || lines.is_empty() {
            continue;
        }
        if !types.is_empty() {
            lines.push(format!("import type {{ {} }} from {quote}{name}{quote}{end}", types.join(", ")));
        }
        out.replace_range(i.span, &lines.join(newline));
    }
    (out != source).then_some(out)
}

/// TypeScript's errors without their positions, because a rewrite moves lines. Empty without TypeScript.
fn type_errors(project: &Project) -> Result<Vec<String>> {
    let Some(dir) = project.node_module("typescript").filter(|_| project.root.join("tsconfig.json").is_file()) else { return Ok(vec![]) };
    let bin = read_json(&dir.join("package.json"))?["bin"]["tsc"].as_str().context("typescript has no tsc")?.to_string();
    let out = proc::cmd("node")?
        .arg(dir.join(bin))
        .args(["--noEmit", "--pretty", "false", "--incremental", "false"])
        .current_dir(&project.root)
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text.lines().filter_map(|l| l.split_once("): error ").map(|(at, e)| format!("{}: {e}", at.split('(').next().unwrap_or_default()))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floating_specs() {
        for s in ["latest", "preview", "*", "", "next-15", "canary"] {
            assert!(is_floating(s), "{s}");
        }
        for s in ["^1.2.3", "1.x", "v1.0.0", "~54.0.0", "workspace:*", "github:a/b", "a/b", "file:../x", "npm:a@1", ">=1 <2", "https://x.y/z.tgz"] {
            assert!(!is_floating(s), "{s}");
        }
    }

    #[test]
    fn pins_only_the_version() {
        let json = "{\n\t\"name\": \"nativewind\",\n  \"dependencies\": {\n    \"nativewind\" :  \"preview\",\n    \"nativewind-x\": \"preview\"\n  }\n}\n";
        let want = json.replacen(":  \"preview\"", ":  \"5.0.0-preview.2\"", 1);
        assert_eq!(replace_version(json, "nativewind", "preview", "5.0.0-preview.2").unwrap(), want);
        assert_eq!(replace_version(json, "nativewind", "latest", "1.0.0"), None);
    }

    #[test]
    fn finds_the_debug_key() {
        let app = |release: &str| format!("signingConfigs {{ debug {{ }} }}\nbuildTypes {{\n debug {{ signingConfig signingConfigs.debug }}\n release {{\n {release}\n }}\n}}");
        assert!(release_uses_debug_key(&app("signingConfig signingConfigs.debug")));
        assert!(!release_uses_debug_key(&app("// signingConfig signingConfigs.debug\n signingConfig signingConfigs.release")));
        assert!(release_uses_debug_key("buildTypes { getByName(\"release\") { signingConfig = signingConfigs.getByName(\"debug\") } }"));
        assert!(!release_uses_debug_key(""));
    }

    #[test]
    fn measures_native_paths() {
        let lib = "rngesturehandler_codegen";
        // Longest file of a real build in C:\foam-lab\ep\native, and of one that CMake could not shorten.
        assert_eq!(object_file(r"C:\foam-lab\ep\native", lib), 247);
        assert_eq!(object_file(&"r".repeat(40), lib), 284);
        // Compiled with the same layout: 59 characters worked and 60 failed, for a short name 104 and 105.
        assert_eq!([59, 60].map(|n| object_folder(&"r".repeat(n), lib).len()), [259, 260]);
        assert_eq!([104, 105].map(|n| object_folder(&"r".repeat(n), "RNCSlider").len()), [259, 260]);
    }

    /// A package shaped like lucide: a barrel, one file per icon, and the given `exports`.
    fn icons(exports: &str) -> (PathBuf, Package) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("foam-doctor-{}-{n}", std::process::id()));
        let put = |f: &str, s: &str| {
            std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            std::fs::write(dir.join(f), s).unwrap();
        };
        put("index.js", "export { default as X, default as XIcon } from './icons/x.js';\nexport * from './more.js';\n");
        put("more.js", "export { Minus } from './icons/minus.js';\nexport const local = 1;\n");
        put("icons/x.js", "import h from '../h.js';\nexport default h('x');\n");
        put("icons/minus.js", "import h from '../h.js';\nconst Minus = h('minus');\nexport { Minus };\n");
        put("h.js", "export default (n) => n;\n");
        for t in ["icons/x.d.ts", "icons/minus.d.ts"] {
            put(t, "export {};\n");
        }
        let json = serde_json::from_str(&format!("{{ \"name\": \"icons\", \"sideEffects\": false, \"exports\": {exports} }}")).unwrap();
        (dir.clone(), Package { dir, json, modules: HashMap::new() })
    }

    const WITH_DIRECT: &str = r#"{ ".": { "import": "./index.js" }, "./icons/*": { "types": "./icons/*.d.ts", "import": "./icons/*.js" } }"#;

    #[test]
    fn rewrites_named_imports_and_nothing_else() {
        let (dir, mut p) = icons(WITH_DIRECT);
        let entry = p.entry().unwrap();
        assert_eq!(p.reach(std::slice::from_ref(&entry)), 5);
        let source = "// top\r\nimport React from 'react';\r\nimport { XIcon as Close, Minus, type Props, Size } from 'icons';\r\n\r\nconst a = \"import { X } from 'icons'\";\r\n";
        let want = "// top\r\nimport React from 'react';\r\nimport Close from 'icons/icons/x';\r\nimport { Minus } from 'icons/icons/minus';\r\nimport type { Props, Size } from 'icons';\r\n\r\nconst a = \"import { X } from 'icons'\";\r\n";
        assert_eq!(rewrite(&mut p, &entry, "icons", Path::new("a.tsx"), source).unwrap(), want);
        for keep in ["import * as I from 'icons';", "import { X /* why */ } from 'icons';", "import type { X } from 'icons';", "import { local, X } from 'icons';"] {
            assert_eq!(rewrite(&mut p, &entry, "icons", Path::new("a.tsx"), keep), None, "{keep}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_direct_import_without_an_export_for_it() {
        let (dir, mut p) = icons(r#"{ ".": { "import": "./index.js" } }"#);
        let entry = p.entry().unwrap();
        let file = p.trace(&entry, "X", 0).unwrap().pop().unwrap().0;
        assert_eq!(p.specifier(&file), None);
        assert_eq!(rewrite(&mut p, &entry, "icons", Path::new("a.tsx"), "import { X } from 'icons';"), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
