//! `foam ci`: one GitHub Actions workflow per app, at the root of the repository.
use crate::project::{Pm, Project};
use crate::ui::{self, Item};
use crate::{android, proc};
use anyhow::{Context, Result, bail, ensure};
use clap::builder::BoolishValueParser;
use clap::{Args as _, FromArgMatches, ValueEnum};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

const TEMPLATE: &str = include_str!("../../assets/ci/android.yml");

const SEAL: &str = "foam-checksum: ";
const KEY_SECRETS: [&str; 4] = ["ANDROID_KEYSTORE_BASE64", "ANDROID_KEYSTORE_PASSWORD", "ANDROID_KEY_ALIAS", "ANDROID_KEY_PASSWORD"];
const S3_SECRETS: [&str; 2] = ["S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY"];

#[derive(Clone, Copy, PartialEq, Debug, ValueEnum)]
enum Build {
    Apk,
    Aab,
    Both,
}

#[derive(Clone, Copy, PartialEq, Debug, ValueEnum)]
enum To {
    None,
    Artifacts,
    S3,
}

#[derive(Clone, Copy, PartialEq, Debug, ValueEnum)]
enum Signing {
    Release,
    Debug,
}

#[derive(clap::Args, Default)]
pub struct Args {
    /// What to build
    #[arg(long)]
    build: Option<Build>,
    /// Where the result goes
    #[arg(long)]
    to: Option<To>,
    /// Bucket and folder: https://ENDPOINT/BUCKET/FOLDER, or s3://BUCKET/FOLDER on AWS
    #[arg(long, value_name = "URL")]
    s3: Option<String>,
    /// Keep compiled C++ and downloaded libraries between runs
    #[arg(long, value_name = "yes|no", value_parser = BoolishValueParser::new())]
    cache: Option<bool>,
    /// Sign with your own key, which the Play Store needs, or with the debug key
    #[arg(long)]
    signing: Option<Signing>,
    /// Build pushes to this branch [default: the default branch of the repository]
    #[arg(long)]
    branch: Option<String>,
    /// Replace the workflow even when it was edited by hand
    #[arg(long)]
    force: bool,
}

/// The answers to every question.
struct Options {
    build: Build,
    to: To,
    s3: Option<String>,
    cache: bool,
    signing: Signing,
    branch: String,
}

pub fn run(args: Args) -> Result<()> {
    setup(&Project::find()?, &args)
}

/// Asks what to build and writes the workflow.
pub fn setup(project: &Project, args: &Args) -> Result<()> {
    let place = Place::of(project)?;
    if let Some(edited) = place.edited().filter(|_| !args.force) {
        ensure!(ui::interactive(), "{edited}. Pass --force to replace it");
        if !ui::confirm(&format!("{edited}. Replace it?"), false)? {
            ui::info("nothing was changed");
            return Ok(());
        }
    }
    let options = ui::questions(|| ask(project, args))?;
    let written = place.write(project, &options)?;
    ui::ok(&format!("{}{}", place.workflow(), if written { "" } else { " is already up to date" }));
    explain(project, &place, &options);
    Ok(())
}

/// Rewrites a workflow an older foam generated, with the same options. True when a file changed: false when there
/// is no workflow, when it is current, and when it was edited by hand, which this reports.
pub fn regenerate(project: &Project) -> Result<bool> {
    let place = Place::of(project)?;
    let file = place.root.join(place.workflow());
    let Some(text) = fs::read_to_string(file).ok().filter(|t| t.contains(SEAL)) else { return Ok(false) };
    if let Some(edited) = place.edited() {
        ui::warn(&format!("{edited}, so foam leaves it alone. `foam ci --force` replaces it"));
        return Ok(false);
    }
    let options = recorded(&text).and_then(|args| ask(project, &args));
    let options = options.with_context(|| format!("could not read the options in {}, run `foam ci` again", place.workflow()))?;
    place.write(project, &options)
}

fn ask(project: &Project, args: &Args) -> Result<Options> {
    let build = match args.build {
        Some(b) => b,
        None => {
            let items = [Item::new("APK", "install or share directly"), Item::new("AAB", "upload to the Play Store"), Item::new("Both", "")];
            Build::value_variants()[ui::select("What should CI build?", &items, 0)?]
        }
    };
    let to = match args.to.or(args.s3.as_ref().map(|_| To::S3)) {
        Some(t) => t,
        None => {
            let items = [
                Item::new("Nowhere", "only check that it builds"),
                Item::new("GitHub artifacts", "download from the run page, kept for 7 days"),
                Item::new("S3 bucket", "AWS, Cloudflare R2, Backblaze B2 and others"),
            ];
            To::value_variants()[ui::select("Where should the result go?", &items, 1)?]
        }
    };
    ensure!(to == To::S3 || args.s3.is_none(), "--s3 only works with --to s3");
    let s3 = match &args.s3 {
        Some(url) => {
            bucket(url)?;
            Some(url.clone())
        }
        None if to == To::S3 => {
            ensure!(ui::interactive(), "--to s3 also needs --s3 https://ENDPOINT/BUCKET/FOLDER, or s3://BUCKET/FOLDER on AWS");
            ui::info("https://ENDPOINT/BUCKET/FOLDER, or s3://BUCKET/FOLDER on AWS. The folder is optional. R2 shows it as \"S3 API\" in the bucket settings");
            Some(ui::text("Bucket address?", "", |s| bucket(s).map(drop))?)
        }
        None => None,
    };
    let cache = match args.cache {
        Some(c) => c,
        None => ui::confirm("Cache compiled C++ and libraries between runs?", true)?,
    };
    let signing = match args.signing {
        Some(s) => s,
        None => {
            let items = [Item::new("Your own key", "needed for the Play Store, takes 4 secrets"), Item::new("Debug key", "for testing, nothing to set up")];
            Signing::value_variants()[ui::select("Which key should sign it?", &items, usize::from(build == Build::Apk))?]
        }
    };
    let branch = args.branch.clone().unwrap_or_else(|| default_branch(project));
    ensure!(!branch.is_empty() && !branch.contains(char::is_whitespace), "\"{branch}\" is not a branch name");
    Ok(Options { build, to, s3, cache, signing, branch })
}

fn default_branch(project: &Project) -> String {
    let git = |args: &[&str]| proc::output(proc::cmd("git").ok()?.current_dir(&project.root).args(args)).ok().filter(|s| !s.is_empty());
    let origin = git(&["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).and_then(|b| Some(b.strip_prefix("origin/")?.to_string()));
    let local = |b: &&str| git(&["rev-parse", "--verify", "--quiet", &format!("refs/heads/{b}")]).is_some();
    origin
        .or_else(|| ["main", "master"].iter().find(|b| local(b)).map(|b| b.to_string()))
        .or_else(|| git(&["branch", "--show-current"]))
        .unwrap_or_else(|| "main".into())
}

impl Options {
    fn release(&self) -> bool {
        self.signing == Signing::Release
    }

    /// The flags that give the same answers again, kept in the workflow for `regenerate`.
    fn flags(&self) -> String {
        let name = |v: Option<clap::builder::PossibleValue>| v.map(|v| v.get_name().to_string()).unwrap_or_default();
        let s3 = self.s3.as_ref().map(|u| format!(" --s3 {u}")).unwrap_or_default();
        let (build, to, signing) = (name(self.build.to_possible_value()), name(self.to.to_possible_value()), name(self.signing.to_possible_value()));
        let cache = if self.cache { "yes" } else { "no" };
        format!("--build {build} --to {to}{s3} --cache {cache} --signing {signing} --branch {}", self.branch)
    }

    fn secrets(&self) -> Vec<&'static str> {
        let mut s = Vec::new();
        if self.release() {
            s.extend(KEY_SECRETS);
        }
        if self.to == To::S3 {
            s.extend(S3_SECRETS);
        }
        s
    }
}

/// The options in the header of a generated workflow.
fn recorded(text: &str) -> Result<Args> {
    let flags = text.lines().find_map(|l| l.split_once(" with: foam ci ")).context("no foam header")?.1;
    let parser = Args::augment_args(clap::Command::new("ci").no_binary_name(true));
    Ok(Args::from_arg_matches(&parser.try_get_matches_from(flags.split_whitespace())?)?)
}

#[derive(Debug, PartialEq)]
struct Bucket {
    endpoint: Option<String>,
    region: String,
    target: String,
}

fn bucket(url: &str) -> Result<Bucket> {
    let (scheme, rest) = url.split_once("://").context("start with https:// or s3://")?;
    let rest = rest.trim_end_matches('/');
    let (host, path) = match scheme {
        "s3" => ("", rest),
        "https" => rest.split_once('/').context("add the bucket name after the endpoint: https://ENDPOINT/BUCKET")?,
        _ => bail!("start with https:// or s3://"),
    };
    let plain = |s: &str, extra: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c));
    ensure!(path.split('/').all(|p| plain(p, "-_.")), "use only letters, digits, - _ and . in the bucket and folder names");
    ensure!(scheme == "s3" || plain(host, "-.:"), "\"{host}\" is not a server name");
    ensure!(!host.ends_with(".amazonaws.com") || host.starts_with("s3."), "write AWS buckets as s3://BUCKET/FOLDER");
    // s3.REGION.example.com is the usual form. shortcut: other hosts get us-east-1, add a flag when a provider refuses it
    let region = match host.split('.').collect::<Vec<_>>()[..] {
        _ if host.ends_with(".r2.cloudflarestorage.com") => "auto",
        ["s3", region, _, _, ..] => region,
        _ => "us-east-1",
    };
    let endpoint = (scheme == "https").then(|| format!("https://{host}"));
    Ok(Bucket { endpoint, region: region.into(), target: format!("s3://{path}") })
}

/// Where the project, its lockfile and the generated files are, relative to the repository.
struct Place {
    root: PathBuf,
    /// The app folder with forward slashes, empty at the repository root.
    dir: String,
}

impl Place {
    fn of(project: &Project) -> Result<Place> {
        let root = project.repo_root();
        Ok(Place { dir: relative(&root, &project.root)?, root })
    }

    /// Also the cache prefix. Named after the folder, so that several apps in one repository do not collide.
    fn id(&self) -> String {
        let folder: String = self.dir.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        if folder.is_empty() { "android".into() } else { format!("android-{folder}") }
    }

    fn workflow(&self) -> String {
        format!(".github/workflows/{}.yml", self.id())
    }

    /// Says so when the workflow does not match its checksum, or when foam did not write it.
    fn edited(&self) -> Option<String> {
        let file = self.root.join(self.workflow());
        let changed = file.exists() && !fs::read_to_string(file).is_ok_and(|t| untouched(&t));
        changed.then(|| format!("{} was edited by hand", self.workflow()))
    }

    /// True when the workflow was not there yet or differed.
    fn write(&self, project: &Project, options: &Options) -> Result<bool> {
        let (path, text) = (self.root.join(self.workflow()), workflow(project, self, options)?);
        if fs::read_to_string(&path).is_ok_and(|old| old.replace("\r\n", "\n") == text) {
            return Ok(false);
        }
        fs::create_dir_all(path.parent().unwrap_or(&self.root))?;
        fs::write(&path, text).with_context(|| format!("could not write {}", path.display()))?;
        Ok(true)
    }
}

fn relative(root: &Path, path: &Path) -> Result<String> {
    let rel = path.strip_prefix(root).with_context(|| format!("{} is outside the repository", path.display()))?;
    Ok(rel.to_string_lossy().replace('\\', "/"))
}

/// Adds a header with a checksum of everything else in the file.
fn seal(comment: &str, intro: &str, body: &str) -> String {
    let (head, body) = (format!("{comment} {intro}\n{comment} "), body.replace("\r\n", "\n"));
    let sum = checksum(&head, &body);
    format!("{head}{SEAL}{sum}\n{body}")
}

fn untouched(text: &str) -> bool {
    // Git may check the file out with Windows line endings.
    let text = text.replace("\r\n", "\n");
    let Some((head, rest)) = text.split_once(SEAL) else { return false };
    rest.split_once('\n').is_some_and(|(sum, body)| sum == checksum(head, body))
}

fn checksum(head: &str, body: &str) -> String {
    Sha256::digest(format!("{head}{body}")).iter().take(16).map(|b| format!("{b:02x}")).collect()
}

fn workflow(project: &Project, place: &Place, options: &Options) -> Result<String> {
    let intro = format!("Generated by foam {} with: foam ci {}", env!("CARGO_PKG_VERSION"), options.flags());
    let intro = format!("{intro}\n# Run that with other flags to change it. `foam upgrade` keeps it current unless you edit it.");
    Ok(seal("#", &intro, &render(project, place, options)?))
}

fn render(project: &Project, place: &Place, options: &Options) -> Result<String> {
    let pm = project.pm;
    let within = |dir: &Path| dir.starts_with(&place.root);
    let lock = project.root.ancestors().take_while(|d| within(d)).flat_map(|d| pm.lockfiles().iter().map(move |l| d.join(l))).find(|p| p.is_file());
    let lock = lock.with_context(|| format!("no lockfile in the repository. Run `{} install` first, CI installs exactly what the lockfile lists", pm.name()))?;
    let install = lock.parent().unwrap_or(&place.root);
    let install_dir = relative(&place.root, install)?;
    let at = |dir: &str, file: &str| if dir.is_empty() { file.to_string() } else { format!("{dir}/{file}") };
    let quote = |s: &str| serde_json::Value::from(s).to_string();
    let path = |s: &str| quote(if s.is_empty() { "." } else { s });
    let hashed = |s: &str| format!("'{}'", s.replace('\'', "''"));

    let yarn1 = pm == Pm::Yarn && fs::read_to_string(&lock)?.contains("yarn lockfile v1");
    let frozen = if yarn1 { &["install", "--frozen-lockfile"] } else { pm.frozen_args() };
    let pkg = crate::project::read_json(&install.join("package.json")).unwrap_or_default();
    let pinned = pkg["packageManager"].as_str().is_some_and(|p| p.starts_with(&format!("{}@", pm.name())));
    let manifest = path(&at(&install_dir, "package.json"));
    let pm_version = match pm {
        Pm::Bun if pinned => format!("bun-version-file: {manifest}"),
        Pm::Bun => "bun-version: latest".into(),
        Pm::Pnpm if pinned || pkg["devEngines"]["packageManager"]["name"] == "pnpm" => format!("package_json_file: {manifest}"),
        // The lockfile was written by the version on this machine.
        Pm::Pnpm => format!("version: {}", installed_major(project).unwrap_or_else(|| "latest".into())),
        _ => String::new(),
    };
    let node = [project.root.as_path(), install, &place.root].iter().flat_map(|d| [d.join(".nvmrc"), d.join(".node-version")]).find(|p| p.is_file());
    let node = match node {
        Some(file) => format!("node-version-file: {}", path(&relative(&place.root, &file)?)),
        None => "node-version: 24".into(),
    };

    let bucket = options.s3.as_deref().map(bucket).transpose()?;
    let (apk, aab) = (options.build != Build::Aab, options.build != Build::Apk);
    let sentry = project.has("@sentry/react-native");
    let on = |name: &str| match name {
        "paths" => !install_dir.is_empty(),
        "cache" => options.cache,
        // Bun needs about 12 seconds without one, and space in GitHub's cache is worth more to the C++.
        "js_cache" => options.cache && pm != Pm::Bun,
        "secrets" => !options.secrets().is_empty(),
        "release" => options.release(),
        "s3" => options.to == To::S3,
        "s3_endpoint" => bucket.as_ref().is_some_and(|b| b.endpoint.is_some()),
        "artifacts" => options.to == To::Artifacts,
        "apk" => apk,
        "aab" => aab,
        "bun" => pm == Pm::Bun,
        "pnpm" => pm == Pm::Pnpm,
        "corepack" => pm == Pm::Yarn && !yarn1,
        "sentry" => sentry,
        "build_env" => sentry || options.release(),
        _ => unreachable!("unknown block {name}"),
    };
    // The whole install folder: in a monorepo the app also uses packages next to it.
    let paths = serde_json::json!([at(&install_dir, "**"), place.workflow()]).to_string();
    // shortcut: native modules elsewhere in a monorepo do not renew the cache, add their folders when that gets slow
    let app = ["app.json", "app.config.*", "assets/**", "android/**", "modules/**", "plugins/**", "patches/**"].map(|f| at(&place.dir, f));
    let mut native = vec![relative(&place.root, &lock)?];
    native.extend(app.into_iter().chain([at(&install_dir, "patches/**"), place.workflow()]));
    native.dedup();
    let without = match (options.release(), options.to == To::S3) {
        (true, true) => "it is signed with the debug key and not uploaded",
        (true, false) => "it is signed with the debug key",
        _ => "it is not uploaded",
    };
    let what: Vec<&str> = [(apk, "apk"), (aab, "aab")].iter().filter(|t| t.0).map(|t| t.1).collect();
    let vars = [
        ("name", quote(&if place.dir.is_empty() { "Android".into() } else { format!("Android ({})", place.dir) })),
        ("id", place.id()),
        ("branch", quote(&options.branch)),
        ("paths", paths),
        ("dir", path(&place.dir)),
        ("native_files", native.iter().map(|f| hashed(f)).collect::<Vec<_>>().join(", ")),
        // Another SDK shares almost nothing, and its libraries would stay in the cache forever.
        ("sdk", project.sdk().map(|v| v.to_string()).unwrap_or_default()),
        ("install_dir", path(&install_dir)),
        ("install", format!("{} {}", pm.name(), frozen.join(" "))),
        ("lockfile", path(&relative(&place.root, &lock)?)),
        ("pm", pm.name().into()),
        ("pm_version", pm_version),
        ("node", node),
        ("version", env!("CARGO_PKG_VERSION").into()),
        ("what", what.join(" ")),
        ("secrets", options.secrets().join(" ")),
        ("without_secrets", without.into()),
        ("s3_region", bucket.as_ref().map(|b| b.region.clone()).unwrap_or_default()),
        ("s3_endpoint", bucket.as_ref().and_then(|b| b.endpoint.clone()).unwrap_or_default()),
        ("s3_target", bucket.as_ref().map(|b| b.target.clone()).unwrap_or_default()),
    ];
    Ok(format!("{}\n", fill(TEMPLATE, on, &vars).trim_end()))
}

/// Keeps the `#if name` / `#if !name` ... `#end` blocks that apply and fills in every `{{name}}`.
fn fill(template: &str, on: impl Fn(&str) -> bool, vars: &[(&str, String)]) -> String {
    let (mut out, mut open) = (String::new(), Vec::new());
    for line in template.lines() {
        if let Some(name) = line.strip_prefix("#if ") {
            open.push(name.strip_prefix('!').map_or_else(|| on(name), |n| !on(n)));
        } else if line == "#end" {
            open.pop();
        } else if open.iter().all(|&o| o) {
            out += line;
            out.push('\n');
        }
    }
    vars.iter().fold(out, |out, (name, value)| out.replace(&format!("{{{{{name}}}}}"), value))
}

fn installed_major(project: &Project) -> Option<String> {
    let version = proc::output(project.pm_cmd().ok()?.arg("--version")).ok()?;
    version.split('.').next().filter(|m| m.parse::<u32>().is_ok()).map(String::from)
}

/// What is left for the user to do. foam never creates secrets, commits or pushes.
fn explain(project: &Project, place: &Place, options: &Options) {
    ui::info(&format!("runs on pushes to {}, on pull requests, and by hand from the Actions tab", options.branch));
    if !place.root.join(".git").exists() {
        ui::warn("this is not a git repository yet. The workflow only works from the root of one");
    }
    for old in others(place) {
        ui::warn(&format!("{old} also builds Android. Delete it when the new workflow works, or both run on every push"));
    }
    if options.release() {
        let keytool = "keytool -genkeypair -keystore upload.jks -alias upload -keyalg RSA -keysize 2048 -validity 10000";
        ui::commands("Create the key that signs your app", &[(keytool, "")]);
        ui::info("keep upload.jks and its password in a safe place and out of git. Already have a key? Use that one instead");
        if proc::which("keytool").is_none() && let Ok(jdk) = android::jdk() {
            ui::info(&format!("keytool is in {}", jdk.home.join("bin").display()));
        }
    }
    let secrets: Vec<(String, &str)> = options.secrets().into_iter().map(set_secret).collect();
    if !secrets.is_empty() {
        ui::commands("Set the secrets", &secrets.iter().map(|(command, hint)| (command.as_str(), *hint)).collect::<Vec<_>>());
        ui::info(&format!("run these in {}. Commands without a value ask for it", project.root.display()));
        if proc::which("gh").is_none() {
            ui::info("gh is the GitHub CLI, from https://cli.github.com");
        }
    }
    if options.build != Build::Apk {
        if !options.release() {
            ui::warn("the Play Store rejects an AAB that is signed with the debug key");
        }
        ui::info("raise android.versionCode in your app config before every upload to the Play Store");
    }
    if options.release() && options.build != Build::Aab {
        ui::info("phones that have the app signed with another key must uninstall it before they can install this one");
    }
    ui::info("commit and push .github to start the first build. It compiles everything, later ones reuse that");
    ui::again(&format!("foam ci {} --yes", options.flags()));
}

/// The command that stores a secret, and what to know about it.
fn set_secret(name: &str) -> (String, &'static str) {
    match name {
        "ANDROID_KEYSTORE_BASE64" if cfg!(windows) => {
            (format!("gh secret set {name} --body ([Convert]::ToBase64String([IO.File]::ReadAllBytes((Resolve-Path upload.jks))))"), "")
        }
        "ANDROID_KEYSTORE_BASE64" => (format!("base64 < upload.jks | gh secret set {name}"), ""),
        "ANDROID_KEY_ALIAS" => (format!("gh secret set {name} --body upload"), ""),
        "ANDROID_KEY_PASSWORD" => (format!("gh secret set {name}"), "the same password, unless your key has its own"),
        _ => (format!("gh secret set {name}"), ""),
    }
}

/// Workflows foam did not write that run Gradle too.
fn others(place: &Place) -> Vec<String> {
    let entries = fs::read_dir(place.root.join(".github/workflows")).into_iter().flatten().flatten();
    let other = |p: &PathBuf| p.extension().is_some_and(|e| e == "yml" || e == "yaml") && fs::read_to_string(p).is_ok_and(|t| t.contains("gradlew") && !t.contains(SEAL));
    entries.map(|e| e.path()).filter(other).filter_map(|p| relative(&place.root, &p).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(flags: &str) -> Options {
        let args = recorded(&format!("# Generated by foam 0 with: foam ci {flags}")).unwrap();
        Options { build: args.build.unwrap(), to: args.to.unwrap(), s3: args.s3, cache: args.cache.unwrap(), signing: args.signing.unwrap(), branch: args.branch.unwrap() }
    }

    #[test]
    fn installs_the_package_that_is_published() {
        let package: serde_json::Value = serde_json::from_str(include_str!("../../npm/package.json")).unwrap();
        assert!(TEMPLATE.contains(&format!(" {}@{{{{version}}}}\n", package["name"].as_str().unwrap())));
    }

    #[test]
    fn header_brings_the_options_back() {
        let flags = "--build both --to s3 --s3 https://id.r2.cloudflarestorage.com/apps/demo --cache no --signing release --branch feature/x";
        assert_eq!(options(flags).flags(), flags);
        assert!(recorded("name: Android").is_err());
        assert!(recorded("# x with: foam ci --gone 1").is_err());
    }

    #[test]
    fn notices_edits_but_not_line_endings() {
        let text = seal("#", "intro\n# more", "name: a\r\non: push\n");
        assert!(untouched(&text) && untouched(&text.replace('\n', "\r\n")));
        assert!(!untouched(&text.replace("push", "pull_request")) && !untouched(&text.replace("intro", "outro")));
        assert!(!untouched("name: mine\n"));
    }

    #[test]
    fn reads_bucket_addresses() {
        let b = |endpoint: Option<&str>, region: &str, target: &str| Bucket { endpoint: endpoint.map(String::from), region: region.into(), target: target.into() };
        let r2 = "https://id.eu.r2.cloudflarestorage.com";
        assert_eq!(bucket(&format!("{r2}/apps/demo/")).unwrap(), b(Some(r2), "auto", "s3://apps/demo"));
        assert_eq!(bucket("s3://apps").unwrap(), b(None, "us-east-1", "s3://apps"));
        assert_eq!(bucket("https://s3.us-west-004.backblazeb2.com/a").unwrap(), b(Some("https://s3.us-west-004.backblazeb2.com"), "us-west-004", "s3://a"));
        for bad in ["", "apps", "https://host", "https://host/", "s3://", "s3://a//b", "s3://a/$(id)", "https://h\"/a", "ftp://h/a", "https://a.s3.amazonaws.com/b"] {
            assert!(bucket(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn keeps_only_blocks_that_apply() {
        let t = "a {{x}}\n#if yes\nb\n#if no\nc\n#end\n#if !no\nd\n#end\n#end\n#if no\n#if yes\ne\n#end\n#end\n${{ f }}\n";
        assert_eq!(fill(t, |n| n == "yes", &[("x", "1".into())]), "a 1\nb\nd\n${{ f }}\n");
    }

    #[test]
    fn regenerates_only_what_foam_wrote() {
        let root = std::env::temp_dir().join(format!("foam-ci-test-{}", std::process::id()));
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("app")).unwrap();
        fs::write(root.join("app/package.json"), r#"{"dependencies":{"expo":"~58.0.0"}}"#).unwrap();
        fs::write(root.join("app/bun.lock"), "{}").unwrap();
        let project = Project::load(&root.join("app")).unwrap();
        let place = Place::of(&project).unwrap();
        let file = root.join(".github/workflows/android-app.yml");
        assert!(!regenerate(&project).unwrap());
        place.write(&project, &options("--build aab --to none --cache yes --signing release --branch dev")).unwrap();
        assert!(!regenerate(&project).unwrap(), "already current");

        // An older version wrote something else, with the same options.
        let current = fs::read_to_string(&file).unwrap();
        let (head, body) = current.split_once(SEAL).unwrap();
        let old = head.trim_start_matches("# ").trim_end_matches("\n# ").replace(env!("CARGO_PKG_VERSION"), "0.0.1");
        fs::write(&file, seal("#", &old, &body.replace("timeout-minutes: 90", "timeout-minutes: 30"))).unwrap();
        assert!(regenerate(&project).unwrap());
        assert_eq!(fs::read_to_string(&file).unwrap(), current);

        let edited = current.replace("timeout-minutes: 90", "timeout-minutes: 30");
        fs::write(&file, &edited).unwrap();
        assert!(!regenerate(&project).unwrap());
        assert_eq!(fs::read_to_string(&file).unwrap(), edited);
        fs::write(&file, "name: mine\n").unwrap();
        assert!(!regenerate(&project).unwrap());
        fs::remove_dir_all(root).unwrap();
    }
}
