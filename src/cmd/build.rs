//! `foam build`: three cached layers.
//! 1. Compiled libraries: Gradle's build cache, plus C++ through foam.init.gradle.
//! 2. The app shell: a finished APK or AAB, reused while nothing native changed.
//! 3. JavaScript: always bundled fresh, then swapped into the shell.
use crate::project::{Pm, Project, foam_home};
use crate::ui::{self, Item, Step, elapsed};
use crate::{android, proc};
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

pub const INIT_SCRIPT: &str = include_str!("../../assets/foam.init.gradle");
/// Marks an android/ folder that foam generated, and which project state it matches.
const STAMP: &str = ".foam-key";
const BUNDLE: &str = "index.android.bundle";
/// Real phones. x86 is only for emulators and doubles the C++ work.
const PHONE_ABIS: &str = "arm64-v8a,armeabi-v7a";

#[derive(clap::Args, Default)]
pub struct Args {
    /// What to build, for example `apk`, `apk aab` or `apk debug` [default: release]
    #[arg(value_enum)]
    what: Vec<What>,
    /// CPU architectures, comma separated
    #[arg(long, default_value = PHONE_ABIS)]
    abi: String,
    /// Where to put the result [default: dist/android in the project]
    #[arg(long, short)]
    out: Option<PathBuf>,
    /// Build with Gradle from start to finish, without foam's caches
    #[arg(long)]
    no_cache: bool,
    /// Log and tune for GitHub Actions: folded steps, annotations, a summary, and limits that fit its small runners
    #[arg(long)]
    ci: bool,
    /// Arguments passed on to Gradle, for example `-- --info -PmyFlag=true`
    #[arg(last = true)]
    gradle: Vec<String>,
}

#[derive(clap::ValueEnum, Clone, Copy, PartialEq)]
enum What {
    /// To install or share directly
    Apk,
    /// For the Play Store
    Aab,
    /// Optimized, signed, with the JavaScript inside
    Release,
    /// Loads its JavaScript from `foam dev`
    Debug,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Apk,
    Aab,
}

impl Kind {
    fn ext(self) -> &'static str {
        if self == Kind::Apk { "apk" } else { "aab" }
    }
    fn task(self, debug: bool) -> String {
        format!(":app:{}{}", if self == Kind::Apk { "assemble" } else { "bundle" }, if debug { "Debug" } else { "Release" })
    }
    fn gradle_output(self, debug: bool) -> String {
        let (dir, variant) = (if self == Kind::Apk { "apk" } else { "bundle" }, if debug { "debug" } else { "release" });
        format!("app/build/outputs/{dir}/{variant}/app-{variant}.{}", self.ext())
    }
    fn bundle_entry(self) -> String {
        format!("{}assets/{BUNDLE}", if self == Kind::Apk { "" } else { "base/" })
    }
}

pub fn run(args: Args) -> Result<()> {
    let start = Instant::now();
    if args.ci {
        ui::ci();
    }
    let project = Project::find()?;
    let wants = |w: What| args.what.contains(&w);
    let debug = wants(What::Debug);
    if debug && wants(What::Release) {
        bail!("choose release or debug, not both");
    }
    let kinds = match (wants(What::Apk), wants(What::Aab)) {
        (false, false) => {
            let items = [Item::new("APK", "install or share directly"), Item::new("AAB", "upload to the Play Store"), Item::new("Both", "")];
            [vec![Kind::Apk], vec![Kind::Aab], vec![Kind::Apk, Kind::Aab]][ui::select("What do you want to build?", &items, 0)?].clone()
        }
        (apk, aab) => [(apk, Kind::Apk), (aab, Kind::Aab)].into_iter().filter(|k| k.0).map(|k| k.1).collect(),
    };
    let signer = if debug { None } else { Some(Signer::find(&project)?) };
    let config = ui::step("Read the project", |_| project.config())?;
    let native = ui::step("Check what changed", |_| native_key(&project, &config))?;
    prepare(&project, &native)?;

    let android = project.root.join("android");
    let layered = !debug && !args.no_cache && can_split(&project)?;
    let js = if layered { Some(ui::step("Bundle JavaScript", |s| bundle(&project, s))?) } else { None };
    let shell = |kind: Kind| -> Result<Option<PathBuf>> {
        // Arguments for Gradle can change what it builds, and they have to reach it.
        if args.no_cache || !args.gradle.is_empty() {
            return Ok(None);
        }
        let key = match &js {
            // Images are compiled into the app's resources, so a changed set needs a new shell.
            Some(js) => digest([native.as_str(), &args.abi, "release", &hash_dir(&js.join("res"))?]),
            None if debug => digest([native.as_str(), &args.abi, "debug"]),
            None => return Ok(None),
        };
        Ok(Some(shells()?.join(format!("{key}.{}", kind.ext()))))
    };

    let mut missing = Vec::new();
    for &kind in &kinds {
        if !shell(kind)?.is_some_and(|p| p.is_file()) {
            missing.push(kind);
        }
    }
    if missing.is_empty() {
        ui::info("nothing native changed, reusing the last app shell");
    } else {
        let mut tasks: Vec<String> = missing.iter().map(|k| k.task(debug)).collect();
        tasks.push(format!("-PreactNativeArchitectures={}", args.abi));
        if args.ci {
            // For the 8 GB runners of private repositories. A daemon has nobody to wait for there.
            tasks.extend(["--no-daemon", "-Dorg.gradle.jvmargs=-Xmx3g -XX:MaxMetaspaceSize=1g", "-Pkotlin.daemon.jvmargs=-Xmx2g"].map(String::from));
        }
        tasks.extend(args.gradle.iter().cloned());
        ui::step("Build the native app", |s| gradle(&android, &tasks, !args.no_cache, js.as_deref(), s))?;
        if !args.gradle.is_empty() {
            ui::info(&format!("Gradle's output: {}", ui::log_path().display()));
        }
        for &kind in &missing {
            if let Some(cached) = shell(kind)? {
                fs::copy(android.join(kind.gradle_output(debug)), cached)?;
            }
        }
    }

    let out = args.out.unwrap_or_else(|| project.root.join("dist").join("android"));
    fs::create_dir_all(&out)?;
    let suffix = if debug { "-debug" } else { "" };
    let key = signer.as_ref().filter(|s| !s.debug).map_or("the debug key".to_string(), |s| format!("your key `{}`", s.alias));
    let mut summary = String::from("| File | Size | Signed with |\n| --- | --- | --- |");
    let name = format!("{}-{}{suffix}", config["slug"].as_str().unwrap_or("app"), config["version"].as_str().unwrap_or("1.0.0"));
    for &kind in &kinds {
        let target = out.join(format!("{name}.{}", kind.ext()));
        let source = shell(kind)?.unwrap_or_else(|| android.join(kind.gradle_output(debug)));
        ui::step(&format!("Package and sign the {}", kind.ext().to_uppercase()), |_| {
            let Some(signer) = &signer else {
                fs::copy(&source, &target)?; // Gradle signs debug builds itself
                return Ok(());
            };
            let work = target.with_extension("tmp");
            let bundle = js.as_ref().map(|js| fs::read(js.join(BUNDLE))).transpose()?;
            repack(&source, &work, &kind.bundle_entry(), bundle.as_deref())?;
            let signed = signer.sign(kind, &work, &target);
            let _ = fs::remove_file(&work);
            signed
        })?;
        let size = format!("{:.1} MB", fs::metadata(&target)?.len() as f64 / 1e6);
        ui::ok(&format!("{}  {size}", target.display()));
        summary += &format!("\n| {name}.{} | {size} | {key} |", kind.ext());
    }
    ui::summary(&summary)?;
    if debug {
        ui::info("a debug build has no JavaScript inside, it loads that from `foam dev`");
    }
    if signer.is_some_and(|s| s.debug) {
        ui::warn("signed with the debug key, which the Play Store rejects. Set ANDROID_KEYSTORE_PATH, ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_ALIAS and ANDROID_KEY_PASSWORD, or add credentials.json");
    }
    ui::ok(&format!("Done in {}", elapsed(start.elapsed())));
    Ok(())
}

/// A debug APK for one CPU architecture that matches the project's native code, from cache when possible.
pub fn dev_apk(project: &Project, abi: &str) -> Result<PathBuf> {
    let native = ui::step("Check what changed", |_| native_key(project, &project.config()?))?;
    let cached = shells()?.join(format!("{}.apk", digest([native.as_str(), abi, "debug"])));
    if cached.is_file() {
        return Ok(cached);
    }
    prepare(project, &native)?;
    let android = project.root.join("android");
    let tasks = [Kind::Apk.task(true), format!("-PreactNativeArchitectures={abi}")];
    ui::step("Build the development app", |s| gradle(&android, &tasks, true, None, s))?;
    fs::copy(android.join(Kind::Apk.gradle_output(true)), &cached)?;
    Ok(cached)
}

fn cache() -> PathBuf {
    std::env::var_os("FOAM_CACHE").map(PathBuf::from).unwrap_or_else(|| foam_home().join("cache"))
}

fn shells() -> Result<PathBuf> {
    let dir = cache().join("shell");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn digest<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut sha = Sha256::new();
    for p in parts {
        sha.update((p.len() as u64).to_le_bytes());
        sha.update(p);
    }
    sha.finalize().iter().take(16).map(|b| format!("{b:02x}")).collect()
}

fn hash_file(file: &Path) -> Result<String> {
    let data = fs::read(file).with_context(|| format!("could not read {}", file.display()))?;
    Ok(Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect())
}

/// Names and contents of every file below a folder, without build output.
fn hash_dir(dir: &Path) -> Result<String> {
    let mut files = Vec::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(d) = open.pop() {
        for e in fs::read_dir(&d).into_iter().flatten() {
            let p = e?.path();
            if !p.is_dir() {
                files.push(p);
            } else if !["build", ".gradle", ".cxx", ".kotlin", "node_modules"].iter().any(|n| p.ends_with(n)) {
                open.push(p);
            }
        }
    }
    files.sort();
    let mut sha = Sha256::new();
    for f in files {
        sha.update(f.strip_prefix(dir)?.to_string_lossy().replace('\\', "/"));
        sha.update(hash_file(&f)?);
    }
    Ok(sha.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Changes whenever something that ends up in the native app may have changed. Packages count through the
/// lockfile: hashing their files, as Expo's strict fingerprint does, takes longer than the rest of the build.
fn native_key(project: &Project, config: &serde_json::Value) -> Result<String> {
    let mut parts = vec!["1".to_string(), config.to_string()];
    let locks: Vec<&str> = Pm::ALL.iter().flat_map(|pm| pm.lockfiles()).copied().collect();
    let lock = project.root.ancestors().flat_map(|d| locks.iter().map(move |l| d.join(l))).find(|p| p.is_file());
    parts.push(hash_file(&lock.context("no lockfile found, install your dependencies first")?)?);
    // Icons, fonts, google-services.json, local config plugins: every file the config names.
    let mut open = vec![config];
    while let Some(v) = open.pop() {
        match v {
            serde_json::Value::Array(a) => open.extend(a),
            serde_json::Value::Object(o) => open.extend(o.values()),
            serde_json::Value::String(s) if !s.is_empty() && s.len() < 250 => {
                let found = ["", ".js", ".ts", ".cjs", ".mjs"].iter().map(|ext| project.root.join(format!("{s}{ext}"))).find(|p| p.is_file());
                if let Some(file) = found {
                    parts.push(hash_file(&file)?);
                }
            }
            _ => {}
        }
    }
    for dir in ["patches", "modules", "plugins"] {
        parts.push(hash_dir(&project.root.join(dir))?);
    }
    parts.push(hash_dir(&project.repo_root().join("patches"))?);
    if !generated(project)? {
        parts.push(hash_dir(&project.root.join("android"))?);
    }
    Ok(digest(parts.iter().map(String::as_str)))
}

/// Whether android/ comes from prebuild: missing, made by foam, or ignored by git.
fn generated(project: &Project) -> Result<bool> {
    let android = project.root.join("android");
    if !android.is_dir() || android.join(STAMP).is_file() {
        return Ok(true);
    }
    Ok(proc::cmd("git")?.current_dir(&project.root).args(["check-ignore", "-q", "android"]).status().is_ok_and(|s| s.success()))
}

/// Creates or refreshes a generated android/ folder. A committed one belongs to the user and is left alone.
fn prepare(project: &Project, native: &str) -> Result<()> {
    let android = project.root.join("android");
    let stamp = android.join(STAMP);
    if !generated(project)? || fs::read_to_string(&stamp).is_ok_and(|s| s == native) {
        return Ok(());
    }
    let ours = stamp.is_file();
    if !ours && android.is_dir() {
        // Not recreated: it can hold a signing key or edits that exist nowhere else.
        ui::warn("android/ was not generated by foam, so it is updated in place. If it is from an older Expo SDK, recreate it with `npx expo prebuild --clean --platform android`, which deletes anything you changed inside");
    }
    ui::step("Generate the Android project", |s| {
        // Prebuild edits the scripts in package.json, which nobody asked for.
        let pkg = project.root.join("package.json");
        let before = fs::read(&pkg)?;
        let prebuild = || -> Result<()> {
            let mut c = project.expo()?;
            c.args(["prebuild", "--platform", "android", "--no-install"]).env("CI", "1");
            if ours {
                c.arg("--clean");
            }
            s.run(&mut c)
        };
        let mut result = prebuild();
        if result.is_err() && cfg!(windows) && wrapper(&android).is_file() {
            // An idle Gradle daemon keeps files in android/ open, and Windows then refuses to delete them.
            s.status("stopping Gradle to release locked files");
            let _ = s.run(Command::new(wrapper(&android)).current_dir(&android).arg("--stop").env("JAVA_HOME", android::jdk()?.home));
            result = prebuild();
        }
        fs::write(&pkg, before)?;
        result
    })?;
    Ok(fs::write(stamp, native)?)
}

fn wrapper(android: &Path) -> PathBuf {
    android.join(if cfg!(windows) { "gradlew.bat" } else { "gradlew" })
}

fn gradle(android: &Path, tasks: &[String], cached: bool, js: Option<&Path>, step: &Step) -> Result<()> {
    let mut c = if cfg!(windows) { Command::new(wrapper(android)) } else { Command::new("sh") };
    if !cfg!(windows) {
        c.arg(wrapper(android)); // the executable bit does not survive every checkout
    }
    c.current_dir(android).args(tasks).args(["--console=plain", "--stacktrace"]).env("NODE_ENV", if js.is_some() { "production" } else { "development" });
    if cfg!(windows) {
        // Since SDK 58 Expo stops CMake from shortening long paths. Android's default Ninja then fails at 260 characters,
        // which the default template already reaches. This is Expo's own switch to leave CMake alone.
        c.arg("-Pexpo.android.cmakeObjectPathMax=0");
    }
    if tasks.iter().any(|t| t.ends_with("Release")) {
        c.env("NODE_ENV", "production");
    }
    android::env(&mut c)?;
    if cached {
        let script = foam_home().join("foam.init.gradle");
        fs::create_dir_all(foam_home())?;
        fs::write(&script, INIT_SCRIPT)?;
        c.arg("--build-cache").arg("--init-script").arg(script).env("FOAM_CACHE", cache());
    }
    if let Some(js) = js {
        c.env("FOAM_JS", js);
    }
    let (mut count, mut problem, mut summary) = (0, Vec::new(), String::new());
    let mut explaining = false;
    let result = step.run_each(&mut c, |line| {
        if let Some(task) = line.strip_prefix("> Task ") {
            count += 1;
            step.status(format!("{count} tasks, {}", task.split(' ').next().unwrap_or(task)));
        }
        if let Some(s) = line.strip_prefix("foam: C++ libraries: ") {
            summary = s.to_string();
        }
        explaining = (explaining || line.starts_with("* What went wrong")) && !line.starts_with("* Try");
        let compiler = line.starts_with("e: ") || line.contains(" error: ") || line.starts_with("error: ");
        if (explaining || compiler) && problem.len() < 30 {
            problem.push(line.to_string());
        }
    });
    step.status(if summary.is_empty() { format!("{count} tasks") } else { format!("C++ libraries {summary}") });
    result.map_err(|e| if problem.is_empty() { e } else { anyhow::anyhow!("{e}\n\n{}", problem.join("\n")) })
}

/// Whether JavaScript can be swapped into a finished app. Anything that hooks into bundling, such as Sentry's
/// source map upload or expo-updates' manifest, needs Gradle to run from start to finish.
fn can_split(project: &Project) -> Result<bool> {
    let android = project.root.join("android");
    let gradle = fs::read_to_string(android.join("app/build.gradle")).unwrap_or_default();
    let props = fs::read_to_string(android.join("gradle.properties")).unwrap_or_default();
    let reason = if gradle.is_empty() {
        "android/app/build.gradle is not a Groovy script"
    } else if gradle.lines().any(|l| l.trim_start().starts_with("apply from:")) {
        "android/app/build.gradle applies extra scripts"
    } else if gradle.contains("productFlavors") {
        "the app has product flavors"
    } else if project.node_module("expo-updates").is_some() {
        "expo-updates embeds a manifest of the bundle"
    } else if !props.lines().any(|l| l.trim() == "hermesEnabled=true") {
        "Hermes is off"
    } else {
        return Ok(true);
    };
    ui::info(&format!("Gradle bundles the JavaScript in this project: {reason}"));
    Ok(false)
}

/// Produces what React Native's Gradle task would: Hermes bytecode, a composed source map and image resources.
fn bundle(project: &Project, step: &Step) -> Result<PathBuf> {
    let out = foam_home().join("js").join(digest([project.root.to_string_lossy().as_ref()]));
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(out.join("res"))?;
    let rn = project.node_module("react-native").context("react-native is not installed")?;
    let node = |args: &[&str]| -> Result<Command> {
        let mut c = proc::cmd("node")?;
        c.current_dir(&project.root).env("NODE_ENV", "production").args(args);
        Ok(c)
    };
    let entry = proc::output(node(&["-e", "require('expo/scripts/resolveAppEntry')"])?.arg(&project.root).args(["android", "absolute"]))?;
    let (file, map) = (out.join(BUNDLE), out.join(format!("{BUNDLE}.packager.map")));

    let mut c = project.expo()?;
    c.env("NODE_ENV", "production").args(["export:embed", "--platform", "android", "--dev", "false", "--minify", "false", "--entry-file", &entry]);
    c.arg("--bundle-output").arg(&file).arg("--sourcemap-output").arg(&map).arg("--assets-dest").arg(out.join("res"));
    if project.sdk().is_none_or(|v| v < 58) {
        c.arg("--reset-cache"); // before SDK 58, Metro's cache ignored changed EXPO_PUBLIC_ variables
    }
    step.run(&mut c)?;

    let (os, exe) = if cfg!(windows) { ("win64-bin", "hermesc.exe") } else if cfg!(target_os = "macos") { ("osx-bin", "hermesc") } else { ("linux64-bin", "hermesc") };
    let hermesc = [project.node_module("hermes-compiler").map(|p| p.join("hermesc")), Some(rn.join("sdks/hermesc"))]
        .into_iter()
        .flatten()
        .map(|p| p.join(os).join(exe))
        .find(|p| p.is_file())
        .context("the Hermes compiler is missing from node_modules")?;
    let bytecode = out.join("bytecode.hbc");
    step.run(Command::new(hermesc).current_dir(&project.root).args(["-w", "-emit-binary", "-max-diagnostic-width=80", "-out"]).arg(&bytecode).arg(&file).args(["-O", "-output-source-map"]))?;
    fs::rename(&bytecode, &file)?;
    step.run(node(&[])?.arg(rn.join("scripts/compose-source-maps.js")).arg(&map).arg(out.join("bytecode.hbc.map")).arg("-o").arg(out.join(format!("{BUNDLE}.map"))))?;
    Ok(out)
}

/// Copies an app without its signature, replacing the JavaScript bundle. Everything else stays byte for byte.
fn repack(from: &Path, to: &Path, entry: &str, bundle: Option<&[u8]>) -> Result<()> {
    let mut source = zip::ZipArchive::new(File::open(from)?).with_context(|| format!("{} is damaged", from.display()))?;
    let mut out = zip::ZipWriter::new(File::create(to)?);
    let mut swapped = bundle.is_none();
    for i in 0..source.len() {
        let file = source.by_index_raw(i)?;
        let name = file.name()?.to_string();
        let signature = name.strip_prefix("META-INF/").is_some_and(|n| n == "MANIFEST.MF" || [".SF", ".RSA", ".DSA", ".EC"].iter().any(|e| n.ends_with(e)));
        match bundle {
            _ if signature => {}
            Some(js) if name == entry => {
                out.start_file(name, zip::write::SimpleFileOptions::default().compression_method(file.compression()).large_file(false))?;
                std::io::Write::write_all(&mut out, js)?;
                swapped = true;
            }
            _ => out.raw_copy_file(file)?,
        }
    }
    out.finish()?;
    if !swapped {
        bail!("{} has no {entry}, so its JavaScript cannot be replaced. Run again with --no-cache", from.display());
    }
    Ok(())
}

struct Signer {
    keystore: PathBuf,
    store_password: String,
    alias: String,
    key_password: String,
    debug: bool,
}

impl Signer {
    /// The upload key from the environment or credentials.json (Expo's format), else the shared debug key.
    fn find(project: &Project) -> Result<Self> {
        let var = |n: &str| std::env::var(n).ok().filter(|v| !v.is_empty());
        if let Some(path) = var("ANDROID_KEYSTORE_PATH") {
            let need = |n: &str| var(n).with_context(|| format!("ANDROID_KEYSTORE_PATH is set but {n} is not"));
            let store_password = need("ANDROID_KEYSTORE_PASSWORD")?;
            let key_password = var("ANDROID_KEY_PASSWORD").unwrap_or_else(|| store_password.clone());
            return Self { keystore: path.into(), store_password, alias: need("ANDROID_KEY_ALIAS")?, key_password, debug: false }.checked();
        }
        let credentials = project.root.join("credentials.json");
        if credentials.is_file() {
            let json = crate::project::read_json(&credentials)?;
            let get = |k: &str| json["android"]["keystore"][k].as_str().map(str::to_string).with_context(|| format!("credentials.json has no android.keystore.{k}"));
            let (path, store_password, alias, key_password) = (get("keystorePath")?, get("keystorePassword")?, get("keyAlias")?, get("keyPassword")?);
            return Self { keystore: project.root.join(path), store_password, alias, key_password, debug: false }.checked();
        }
        let password = "android".to_string();
        Ok(Self { keystore: project.root.join("android/app/debug.keystore"), store_password: password.clone(), alias: "androiddebugkey".into(), key_password: password, debug: true })
    }

    fn checked(self) -> Result<Self> {
        if !self.keystore.is_file() {
            bail!("the keystore {} does not exist", self.keystore.display());
        }
        Ok(self)
    }

    /// Passwords go through the environment, so they never show up in a process list.
    fn sign(&self, kind: Kind, input: &Path, output: &Path) -> Result<()> {
        let java = android::jdk()?.home.join("bin");
        let mut c;
        if kind == Kind::Apk {
            let tools = build_tools()?;
            let aligned = input.with_extension("aligned");
            proc::output(Command::new(tools.join(if cfg!(windows) { "zipalign.exe" } else { "zipalign" })).args(["-P", "16", "-f", "4"]).arg(input).arg(&aligned))?;
            c = Command::new(java.join("java"));
            c.arg("-jar").arg(tools.join("lib/apksigner.jar")).arg("sign").arg("--ks").arg(&self.keystore).args(["--ks-key-alias", &self.alias]);
            c.args(["--ks-pass", "env:FOAM_STORE_PASSWORD", "--key-pass", "env:FOAM_KEY_PASSWORD", "--v4-signing-enabled", "false", "--out"]).arg(output).arg(&aligned);
            let signed = proc::output(c.env("FOAM_STORE_PASSWORD", &self.store_password).env("FOAM_KEY_PASSWORD", &self.key_password));
            let _ = fs::remove_file(&aligned);
            signed?;
        } else {
            c = Command::new(java.join("jarsigner"));
            c.arg("-keystore").arg(&self.keystore).args(["-storepass:env", "FOAM_STORE_PASSWORD", "-keypass:env", "FOAM_KEY_PASSWORD"]);
            c.args(["-sigalg", "SHA256withRSA", "-digestalg", "SHA-256", "-signedjar"]).arg(output).arg(input).arg(&self.alias);
            proc::output(c.env("FOAM_STORE_PASSWORD", &self.store_password).env("FOAM_KEY_PASSWORD", &self.key_password))?;
        }
        Ok(())
    }
}

/// The newest installed build tools. `zipalign -P` needs 35 or later.
fn build_tools() -> Result<PathBuf> {
    let version = |p: &Path| -> Vec<u32> { p.file_name().unwrap_or_default().to_string_lossy().split('.').filter_map(|n| n.parse().ok()).collect() };
    fs::read_dir(android::sdk().context("Android SDK not found")?.join("build-tools"))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| version(p).first().is_some_and(|&v| v >= 35))
        .max_by_key(|p| version(p))
        .context("Android build tools 35 or later are not installed. Install them in Android Studio's SDK Manager")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use zip::write::SimpleFileOptions;

    #[test]
    fn reads_the_command_line() {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            args: Args,
        }
        let args = |line: &str| <Cli as clap::Parser>::try_parse_from(format!("foam {line}").split(' ')).map(|c| c.args);
        let a = args("apk aab debug --ci -- --info -PmyFlag=true").unwrap();
        assert!(a.what == [What::Apk, What::Aab, What::Debug] && a.ci && a.gradle == ["--info", "-PmyFlag=true"]);
        assert!(args("ipa").is_err() && args("apk --info").is_err());
        assert_eq!(Kind::Aab.task(true), ":app:bundleDebug");
        assert_eq!(Kind::Aab.gradle_output(false), "app/build/outputs/bundle/release/app-release.aab");
        assert_eq!(Kind::Apk.gradle_output(true), "app/build/outputs/apk/debug/app-debug.apk");
    }

    #[test]
    fn repack_swaps_only_the_bundle() {
        let dir = std::env::temp_dir().join(format!("foam-repack-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("a.apk"), dir.join("b.apk"));
        let mut w = zip::ZipWriter::new(File::create(&from).unwrap());
        for (name, data) in [("classes.dex", "dex"), ("assets/index.android.bundle", "old"), ("META-INF/CERT.RSA", "sig"), ("META-INF/androidx.version", "1")] {
            w.start_file(name, SimpleFileOptions::default()).unwrap();
            w.write_all(data.as_bytes()).unwrap();
        }
        w.finish().unwrap();

        repack(&from, &to, "assets/index.android.bundle", Some(b"new")).unwrap();
        let mut z = zip::ZipArchive::new(File::open(&to).unwrap()).unwrap();
        let mut read = |n: &str| z.by_name(n).map(|mut f| { let mut s = String::new(); f.read_to_string(&mut s).unwrap(); s }).ok();
        assert_eq!(read("classes.dex").as_deref(), Some("dex"));
        assert_eq!(read("assets/index.android.bundle").as_deref(), Some("new"));
        assert_eq!(read("META-INF/CERT.RSA"), None);
        assert_eq!(read("META-INF/androidx.version").as_deref(), Some("1"));
        assert!(repack(&from, &to, "base/assets/index.android.bundle", Some(b"new")).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn digest_separates_its_parts() {
        assert_ne!(digest(["ab", "c"]), digest(["a", "bc"]));
    }
}
