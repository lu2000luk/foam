use crate::cmd::{add, ci, upgrade};
use crate::project::{CHOSEN, FOAM, Pm, Project, read_json, write_json};
use crate::proc;
use crate::ui::{self, Item, Step};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::path::{Path, PathBuf};

/// Dev tools foam installs and `foam upgrade` keeps current. Everything else follows the Expo SDK.
pub const MANAGED: &[&str] = &[FOAM, "oxlint", "oxfmt"];

const OXLINT: &str = include_str!("../../assets/template/oxlintrc.json");
const OXFMT: &str = include_str!("../../assets/template/oxfmtrc.jsonc");
const GITATTRIBUTES: &str = include_str!("../../assets/template/gitattributes");
const README: &str = include_str!("../../assets/template/README.md");
const AGENTS: &str = include_str!("../../assets/template/AGENTS.md");
const SKILL: &str = include_str!("../../skills/foam/SKILL.md");

const IGNORED: &[&str] = &["dist/", "/android", "/ios", "*.apk", "*.aab", "*.keystore", "!debug.keystore", "credentials.json", ".yarn/install-state.gz"];

/// Words the Android build rejects in a package id, the same list Expo checks.
const JAVA_WORDS: &[&str] = &[
    "abstract", "assert", "boolean", "break", "byte", "case", "catch", "char", "class", "const", "continue", "default", "do", "double", "else", "enum",
    "extends", "false", "final", "finally", "float", "for", "goto", "if", "implements", "import", "instanceof", "int", "interface", "long", "native", "new",
    "null", "package", "private", "protected", "public", "return", "short", "static", "strictfp", "super", "switch", "synchronized", "this", "throw", "throws",
    "transient", "true", "try", "void", "volatile", "while",
];

#[derive(clap::Args, Default)]
pub struct Args {
    /// Folder to create. Its last part becomes the app name
    name: Option<String>,
    /// Android package id, like com.acme.app
    #[arg(long, value_name = "ID")]
    package: Option<String>,
    /// Libraries to add, separated by commas, or `none`
    #[arg(long, value_name = "NAMES", value_delimiter = ',')]
    add: Option<Vec<String>>,
    /// Expo SDK to use, also a beta [default: the newest stable one]
    #[arg(long, value_name = "N")]
    sdk: Option<u32>,
    /// Generate a GitHub Actions workflow (--ci=false to skip the question)
    #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    ci: Option<bool>,
    /// Windows: keep Defender from scanning the project's folder, which asks for administrator rights
    #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    defender_exclusion: Option<bool>,
}

pub fn run(args: Args) -> Result<()> {
    ui::title("New app for Android and web");
    let (folder, package, pm, libraries, with_ci, exclude) = ui::questions(|| {
        let folder = match &args.name {
            Some(n) => n.clone(),
            None => ui::text("Project name?", "my-app", |s| target(s).map(drop))?,
        };
        let (_, name) = target(&folder)?;

        let package = match &args.package {
            Some(p) => p.clone(),
            None => {
                let user = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default();
                ui::text("Android package id?", &format!("com.{}.{}", ident(&user), ident(&name)), check_package)?
            }
        };
        check_package(&package)?;

        let installed = Pm::available();
        let pm = match CHOSEN.get() {
            Some(p) if installed.contains(p) => *p,
            Some(p) => bail!("{} is not installed. Available here: {}", p.name(), installed.iter().map(|i| i.name()).collect::<Vec<_>>().join(", ")),
            None if installed.is_empty() => bail!("no package manager found. Install Node.js (https://nodejs.org), which includes npm"),
            None => installed[ui::select("Package manager?", &installed.iter().map(|p| Item::new(p.name(), "")).collect::<Vec<_>>(), 0)?],
        };

        let libraries = match &args.add {
            Some(names) => add::meant(names.iter().filter(|n| !n.is_empty() && *n != "none").cloned().collect(), None)?,
            None => {
                let choices = add::choices();
                ui::multiselect("Libraries to add?", &choices, &[])?.into_iter().map(|i| choices[i].label.clone()).collect()
            }
        };
        let with_ci = match args.ci {
            Some(b) => b,
            None => ui::confirm("Set up CI on GitHub Actions?", false)?,
        };
        let exclude = match args.defender_exclusion {
            _ if !cfg!(windows) => false,
            Some(b) => b,
            None => {
                let items = [Item::new("No", "Defender scans every file"), Item::new("Yes", "faster installs and builds, Windows asks for permission")];
                ui::select("Exclude the project's folder from Windows Defender?", &items, 0)? == 1
            }
        };
        Ok((folder, package, pm, libraries, with_ci, exclude))
    })?;
    let (dir, name) = target(&folder)?;

    let release = ui::step("Look up the Expo SDK", |_| upgrade::release(args.sdk))?;

    std::fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
    // Before anything is in the folder, so that the install profits too.
    if exclude && ui::step("Exclude the folder from Windows Defender", |s| exclude_from_defender(&dir, s)).is_err() {
        ui::warn("Windows Defender still scans the folder. Everything works, only slower");
    }
    // Starting the repository first keeps create-expo from committing its template before foam's changes are in.
    let own_repo = git(&dir, &["rev-parse", "--is-inside-work-tree"]).is_err() && git(&dir, &["init"]).is_ok();
    let project = create(&dir, &package, pm, &release).with_context(|| format!("the project in {} is incomplete. Clear that folder and run `foam new` again", dir.display()))?;

    // The app works from here on, so a failing extra must not throw it away.
    let mut problems = vec![];
    if !libraries.is_empty()
        && let Err(e) = add::add(&project, &libraries)
    {
        problems.push(format!("adding libraries: {e:#}. Retry with `foam add {}`", libraries.join(" ")));
    }
    let project = Project::load(&dir)?;
    if with_ci && let Err(e) = ci::setup(&project, &ci::Args::default()) {
        problems.push(format!("CI setup: {e:#}. Retry with `foam ci`"));
    }
    let format = || -> Result<_> {
        let mut c = proc::cmd("node")?;
        c.arg(project.node_module("oxfmt").context("oxfmt is not installed")?.join("bin/oxfmt")).current_dir(&dir);
        Ok(c)
    };
    if let Err(e) = ui::step("Format the code", |s| s.run(&mut format()?)) {
        problems.push(format!("formatting: {e:#}. Retry with `{} run format`", pm.name()));
    }
    if own_repo && git(&dir, &["add", "-A"]).and_then(|_| git(&dir, &["commit", "-m", "Initial commit"])).is_err() {
        ui::warn("Git could not commit the new files. Set user.name and user.email in git, then commit them");
    }

    if !problems.is_empty() {
        bail!("{name} was created, but some steps failed.\n  {}", problems.join("\n  "));
    }
    ui::ok(&format!("{name} is ready"));
    let folder = if folder.contains(' ') { format!("\"{folder}\"") } else { folder };
    let cd = format!("cd {folder}");
    let steps = [(cd.as_str(), ""), ("foam dev", "on a connected Android device, or in the browser"), ("foam build apk", "a file to install on a phone")];
    ui::commands("Next steps", &steps[usize::from(dir == std::env::current_dir()?)..]);
    let sdk = args.sdk.map(|v| format!("--sdk {v} ")).unwrap_or_default();
    let defender = if exclude { "--defender-exclusion " } else { "" };
    let add = if libraries.is_empty() { "none".into() } else { libraries.join(",") };
    ui::again(&format!("foam new {folder} {sdk}--package {package} --pm {} --add {add} --ci={with_ci} {defender}--yes", pm.name()));
    Ok(())
}

/// Runs one PowerShell command as administrator, after Windows has asked the user.
fn exclude_from_defender(dir: &Path, step: &Step) -> Result<()> {
    // The path goes in escaped and encoded, so that no folder name can end the string and run as administrator.
    const SCRIPT: &str = r"
$ErrorActionPreference = 'Stop'
$path = [Management.Automation.Language.CodeGeneration]::EscapeSingleQuotedStringContent($env:FOAM_DIR)
$code = 'Add-MpPreference -ErrorAction Stop -ExclusionPath ''' + $path + ''''
$code = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))
$p = Start-Process ($PSHOME + '\powershell.exe') -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ArgumentList '-NoProfile', '-NonInteractive', '-EncodedCommand', $code
if ($p.ExitCode -ne 0) { throw 'Defender did not accept the folder' }";
    step.status("confirm the prompt from Windows");
    step.run(proc::cmd("powershell")?.args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT]).env("FOAM_DIR", dir))
}

/// Expo's template for an SDK with foam's changes, installed.
fn create(dir: &Path, package: &str, pm: Pm, (sdk, tag): &(u32, String)) -> Result<Project> {
    ui::step("Download Expo's template", |s| {
        s.status(format!("Expo SDK {sdk}"));
        s.run(pm.exec()?.args(["create-expo@latest", ".", "--yes", "--no-install", "--template"]).arg(format!("default@{tag}")).current_dir(dir))
    })?;
    customize(dir, package, pm, *sdk)?;
    // Metro and Android builds need real packages directly in node_modules. Each manager reads that setting from its own file only.
    let above = |workspace: fn(&Path) -> bool| dir.ancestors().skip(1).any(workspace);
    match pm {
        Pm::Pnpm if !above(|d| d.join("pnpm-workspace.yaml").is_file()) => std::fs::write(dir.join("pnpm-workspace.yaml"), "nodeLinker: hoisted\n")?,
        Pm::Yarn => {
            std::fs::write(dir.join(".yarnrc.yml"), "nodeLinker: node-modules\n")?;
            // Without its own lockfile, Yarn takes a package.json further up, such as a forgotten one in the home folder, for the project.
            if !above(|d| read_json(&d.join("package.json")).is_ok_and(|p| p.get("workspaces").is_some())) {
                std::fs::write(dir.join("yarn.lock"), "")?;
            }
        }
        _ => {}
    }
    let mut project = Project::load(dir)?;
    project.pm = pm;
    // Adding the tools also installs everything the template lists, so there is one full install.
    ui::step(&format!("Install packages with {}", pm.name()), |s| s.run(project.pm_cmd()?.args(pm.add_args(true)).args(MANAGED.iter().filter(|p| **p != FOAM))))?;
    ui::step("Add the development build client", |s| s.run(&mut project.expo_install(&["expo-dev-client"])?))?;
    // At least this version. Some managers refuse a release in its first hours, and the project works without it.
    let foam = format!("{FOAM}@^{}", env!("CARGO_PKG_VERSION"));
    if ui::step("Add foam to the project", |s| s.run(project.pm_cmd()?.args(pm.add_args(true)).arg(&foam))).is_err() {
        ui::warn(&format!("foam is not in the project's packages. A very new version can be refused, so try again tomorrow: `{} {} {FOAM}`", pm.name(), pm.add_args(true).join(" ")));
    }
    Project::load(dir)
}

fn customize(dir: &Path, package: &str, pm: Pm, sdk: u32) -> Result<()> {
    let path = dir.join("package.json");
    let mut pkg = read_json(&path)?;
    for (script, command) in [
        ("android", "expo run:android"),
        ("ios", "expo run:ios"),
        ("web", "expo start --web"),
        ("web:export", "expo export --platform web"),
        ("web:serve", "expo serve"),
        ("lint", "oxlint"),
        ("format", "oxfmt"),
        ("format:check", "oxfmt --check"),
        // The first part generates the git-ignored types that a fresh clone lacks.
        ("typecheck", "expo customize tsconfig.json && tsc --noEmit"),
    ] {
        pkg["scripts"][script] = json!(command);
    }
    write_json(&path, &pkg)?;

    let path = dir.join("app.json");
    let mut app = read_json(&path)?;
    let expo = &mut app["expo"];
    expo["android"]["package"] = json!(package);
    expo["web"]["output"] = json!("static");
    if sdk >= 58 {
        expo["experiments"]["noxcturnalTransformWorker"] = json!(true);
    }
    write_json(&path, &app)?;

    std::fs::write(dir.join(".oxlintrc.json"), OXLINT)?;
    std::fs::write(dir.join(".oxfmtrc.jsonc"), OXFMT)?;
    std::fs::write(dir.join(".gitattributes"), GITATTRIBUTES)?;

    let path = dir.join(".gitignore");
    let ignore = std::fs::read_to_string(&path).unwrap_or_default();
    std::fs::write(&path, with_ignored(&ignore))?;

    std::fs::write(dir.join("README.md"), readme(&dir.file_name().unwrap_or_default().to_string_lossy(), pm))?;
    // Expo's text tells agents to run `expo lint`, which installs ESLint.
    let path = dir.join("AGENTS.md");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let kept: String = text.lines().filter(|l| !l.contains("expo lint") && !l.contains("agent-cli lint")).map(|l| format!("{l}\n")).collect();
    std::fs::write(&path, format!("{kept}{AGENTS}\n{}", guide()))?;
    // Claude Code reads this file instead of AGENTS.md. The line makes it load the other one.
    std::fs::write(dir.join("CLAUDE.md"), "@AGENTS.md\n")?;
    Ok(())
}

/// The project's README, with commands for its package manager.
fn readme(name: &str, pm: Pm) -> String {
    README.replace("{{name}}", name).replace("{{pm}}", pm.name()).replace("{{foam}}", pm.foam())
}

/// SKILL.md without its header, which only skill loaders need.
fn guide() -> &'static str {
    SKILL.splitn(3, "---").last().unwrap_or(SKILL).trim_start()
}

fn with_ignored(gitignore: &str) -> String {
    let missing: Vec<&str> = IGNORED.iter().copied().filter(|i| !gitignore.lines().any(|l| l.trim() == *i)).collect();
    if missing.is_empty() { gitignore.into() } else { format!("{}\n\n# builds and signing keys\n{}\n", gitignore.trim_end(), missing.join("\n")) }
}

/// Runs git in a folder and returns its output.
pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    proc::output(proc::cmd("git")?.current_dir(dir).args(args))
}

/// The folder and app name for a name, a path or `.`. Fails when something is already there.
fn target(folder: &str) -> Result<(PathBuf, String)> {
    let dir = std::path::absolute(folder).context("the project needs a name")?;
    let name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
        bail!("\"{name}\" does not work as a name. Use letters, digits, - and _, starting with a letter or digit");
    }
    if std::fs::read_dir(&dir).is_ok_and(|mut d| d.any(|e| e.is_ok_and(|e| e.file_name() != ".git"))) {
        bail!("{} is not empty, choose another name", dir.display());
    }
    Ok((dir, name))
}

/// Turns any text into one valid part of a package id.
fn ident(s: &str) -> String {
    let s: String = s.to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect();
    if s.starts_with(|c: char| c.is_ascii_alphabetic()) && !JAVA_WORDS.contains(&s.as_str()) { s } else { format!("app{s}") }
}

fn check_package(id: &str) -> Result<()> {
    let valid = |p: &str| p.starts_with(|c: char| c.is_ascii_alphabetic()) && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !id.contains('.') || !id.split('.').all(valid) {
        bail!("\"{id}\" is not a package id. Use two or more parts of letters, digits and _, like com.acme.app");
    }
    if let Some(word) = id.split('.').find(|p| JAVA_WORDS.contains(p)) {
        bail!("\"{word}\" is a reserved word in Java, so Android rejects it in a package id");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guide_has_no_header() {
        assert!(guide().starts_with("# foam") && guide().contains("## When something fails"));
    }

    #[test]
    fn readme_names_the_package_manager() {
        let text = readme("shop", Pm::Bun);
        assert!(text.starts_with("# shop\n") && text.contains("\nbun install\n") && text.contains("\nbun foam dev\n") && !text.contains("{{"), "{text}");
    }

    #[test]
    fn package_ids() {
        for ok in ["com.acme.app", "a.b", "com.acme_2.My_App"] {
            assert!(check_package(ok).is_ok(), "{ok}");
        }
        for bad in ["", "app", "com..app", "com.2acme.app", "com.my-app.x", "com.acme.new", "com.acme.app.", "com.ä.app"] {
            assert!(check_package(bad).is_err(), "{bad}");
        }
        for odd in ["", "42", "new", "Jörg K.", "my-app"] {
            assert!(check_package(&format!("com.{}", ident(odd))).is_ok(), "{odd}");
        }
    }

    #[test]
    fn folders() {
        let tmp = std::env::temp_dir().join(format!("foam-new-{}", std::process::id()));
        std::fs::create_dir_all(tmp.join("used/.git")).unwrap();
        let at = |s: &str| target(tmp.join(s).to_str().unwrap());
        assert_eq!(at("apps/shop").unwrap().1, "shop");
        assert!(at("used").is_ok(), "a fresh git repository counts as empty");
        std::fs::write(tmp.join("used/notes.txt"), "keep").unwrap();
        assert!(at("used").is_err());
        assert!(at("bad name").is_err());
        assert!(target("").is_err());
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn gitignore_gets_only_missing_lines() {
        let once = with_ignored("node_modules/\n/android\n");
        assert_eq!(once.matches("/android").count(), 1);
        assert!(once.contains("*.apk") && once.contains("credentials.json"));
        assert_eq!(with_ignored(&once), once);
    }
}
