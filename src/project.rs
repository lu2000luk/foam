//! The Expo project foam is working on.
use crate::proc;
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// foam's own npm package. New projects list it, so that everyone who installs their packages has foam.
pub const FOAM: &str = "@oxums/foam";

/// The manager chosen with `--pm`, which wins over detection.
pub static CHOSEN: OnceLock<Pm> = OnceLock::new();

#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Pm {
    Bun,
    Pnpm,
    Npm,
    Yarn,
}

impl Pm {
    /// In order of preference for new projects.
    pub const ALL: [Pm; 4] = [Pm::Bun, Pm::Pnpm, Pm::Npm, Pm::Yarn];

    pub fn name(self) -> &'static str {
        match self {
            Pm::Bun => "bun",
            Pm::Pnpm => "pnpm",
            Pm::Yarn => "yarn",
            Pm::Npm => "npm",
        }
    }

    pub fn lockfiles(self) -> &'static [&'static str] {
        match self {
            Pm::Bun => &["bun.lock", "bun.lockb"],
            Pm::Pnpm => &["pnpm-lock.yaml"],
            Pm::Yarn => &["yarn.lock"],
            Pm::Npm => &["package-lock.json"],
        }
    }

    /// The project's manager, looking up to the filesystem root: what package.json declares, else the lockfile.
    pub fn detect(dir: &Path) -> Option<Pm> {
        let named = |v: &Value| Pm::ALL.into_iter().find(|pm| v.as_str().is_some_and(|s| s.split('@').next() == Some(pm.name())));
        dir.ancestors().find_map(|d| {
            let pkg = read_json(&d.join("package.json")).unwrap_or_default();
            named(&pkg["packageManager"])
                .or_else(|| named(&pkg["devEngines"]["packageManager"]["name"]))
                .or_else(|| Pm::ALL.into_iter().find(|pm| pm.lockfiles().iter().any(|l| d.join(l).is_file())))
        })
    }

    /// Managers installed on this machine, best first.
    pub fn available() -> Vec<Pm> {
        Pm::ALL.into_iter().filter(|pm| proc::which(pm.name()).is_some()).collect()
    }

    /// Arguments that add packages, e.g. `bun add -d x`.
    pub fn add_args(self, dev: bool) -> Vec<&'static str> {
        let mut a = vec![if self == Pm::Npm { "install" } else { "add" }];
        if dev {
            a.push(if self == Pm::Bun { "-d" } else { "-D" });
        }
        a
    }

    /// What to type to run the project's own foam. None of these download another package called foam when it is missing.
    pub fn foam(self) -> &'static str {
        match self {
            Pm::Bun => "bun foam",
            Pm::Pnpm => "pnpm foam",
            Pm::Yarn => "yarn foam",
            Pm::Npm => "npx @oxums/foam",
        }
    }

    /// Runs a package without installing it, e.g. `bun x NAME`.
    pub fn exec(self) -> Result<Command> {
        // Yarn 1 cannot do that. npx is there with Node.js.
        let yarn1 = || Ok::<_, anyhow::Error>(proc::output(proc::cmd("yarn")?.arg("--version"))?.starts_with("1."));
        let (program, arg) = match self {
            Pm::Bun => ("bun", "x"),
            Pm::Pnpm => ("pnpm", "dlx"),
            Pm::Yarn if !yarn1()? => ("yarn", "dlx"),
            Pm::Npm | Pm::Yarn => ("npx", "--yes"),
        };
        let mut c = proc::cmd(program)?;
        // Yarn 4 would run it from inside a zip file, where create-expo crashes.
        c.arg(arg).env("YARN_NODE_LINKER", "node-modules");
        Ok(c)
    }

    /// Arguments for a CI install that fails when the lockfile is out of date.
    pub fn frozen_args(self) -> &'static [&'static str] {
        match self {
            Pm::Npm => &["ci"],
            Pm::Yarn => &["install", "--immutable"],
            _ => &["install", "--frozen-lockfile"],
        }
    }
}

pub struct Project {
    pub root: PathBuf,
    pub pkg: Value,
    pub pm: Pm,
}

impl Project {
    /// The Expo project at or above the current folder, or the only one in a direct subfolder.
    pub fn find() -> Result<Self> {
        let cwd = std::env::current_dir()?;
        if let Some(root) = cwd.ancestors().find(|d| is_expo(d)) {
            return Self::load(root);
        }
        let mut below: Vec<PathBuf> = std::fs::read_dir(&cwd)?.flatten().map(|e| e.path()).filter(|p| is_expo(p)).collect();
        match below.len() {
            0 => bail!("no Expo project here (no package.json with an `expo` dependency). Create one with `foam new`"),
            1 => Self::load(&below.remove(0)),
            _ => bail!("several Expo projects here, run foam inside one of them"),
        }
    }

    pub fn load(root: &Path) -> Result<Self> {
        let pkg = read_json(&root.join("package.json"))?;
        let pm = CHOSEN.get().copied().or_else(|| Pm::detect(root)).or_else(|| Pm::available().first().copied()).unwrap_or(Pm::Npm);
        Ok(Self { root: root.to_path_buf(), pkg, pm })
    }

    /// Whether package.json lists the package.
    pub fn has(&self, dep: &str) -> bool {
        ["dependencies", "devDependencies"].iter().any(|k| self.pkg[k].get(dep).is_some())
    }

    /// Folder of an installed package, including ones hoisted to a workspace root.
    pub fn node_module(&self, name: &str) -> Option<PathBuf> {
        self.root.ancestors().map(|d| d.join("node_modules").join(name)).find(|p| p.join("package.json").is_file())
    }

    pub fn installed_version(&self, name: &str) -> Option<String> {
        let pkg = read_json(&self.node_module(name)?.join("package.json")).ok()?;
        Some(pkg["version"].as_str()?.to_string())
    }

    /// Expo SDK major version, from the installed package or else from package.json.
    pub fn sdk(&self) -> Option<u32> {
        let v = self.installed_version("expo").or_else(|| Some(self.pkg["dependencies"]["expo"].as_str()?.to_string()))?;
        v.trim_start_matches(|c: char| !c.is_ascii_digit()).split('.').next()?.parse().ok()
    }

    /// The project's own Expo CLI. Skips npx, which adds about a second per call.
    pub fn expo(&self) -> Result<Command> {
        let cli = self.node_module("expo").context("`expo` is not installed yet, install your dependencies first")?.join("bin/cli");
        let mut c = proc::cmd("node")?;
        c.arg(cli).current_dir(&self.root);
        Ok(c)
    }

    /// Adds packages at the versions that fit the project's SDK.
    pub fn expo_install(&self, packages: &[&str]) -> Result<Command> {
        self.step_aside();
        let mut c = self.expo()?;
        c.arg("install").args(packages).arg(format!("--{}", self.pm.name()));
        Ok(c)
    }

    /// The package manager, ready to run in the project.
    pub fn pm_cmd(&self) -> Result<Command> {
        self.step_aside();
        let mut c = proc::cmd(self.pm.name())?;
        c.current_dir(&self.root);
        Ok(c)
    }

    /// Windows does not let anyone delete a running program: Yarn then fails and leaves the package half deleted.
    /// A foam that runs from this project's node_modules moves away, and leaves a copy that can be replaced.
    fn step_aside(&self) {
        let real = |p: PathBuf| p.canonicalize().ok();
        let (Some(exe), Some(package)) = (std::env::current_exe().ok().and_then(real), self.node_module(FOAM).and_then(real)) else { return };
        if cfg!(windows) && exe.starts_with(package) && let Some(modules) = exe.ancestors().find(|d| d.ends_with("node_modules")) {
            let old = modules.join(".foam-old.exe");
            // Fails the second time, because foam runs from there now. The copy is in place then.
            if std::fs::rename(&exe, &old).is_ok() && std::fs::copy(&old, &exe).is_err() {
                let _ = std::fs::rename(&old, &exe);
            }
        }
    }

    /// app.json when the config is static. None when app.config.js/ts computes it and foam must not edit it.
    pub fn app_json(&self) -> Option<PathBuf> {
        let dynamic = ["app.config.js", "app.config.ts", "app.config.mjs", "app.config.cjs"];
        if dynamic.iter().any(|f| self.root.join(f).is_file()) {
            return None;
        }
        Some(self.root.join("app.json")).filter(|p| p.is_file())
    }

    /// The fully evaluated Expo config.
    pub fn config(&self) -> Result<Value> {
        let out = proc::output(self.expo()?.args(["config", "--json", "--type", "public"]))?;
        serde_json::from_str(&out).context("could not read the output of `expo config`")
    }

    /// The git repository root, or the project folder outside a repository.
    pub fn repo_root(&self) -> PathBuf {
        self.root.ancestors().find(|d| d.join(".git").exists()).unwrap_or(&self.root).to_path_buf()
    }
}

fn is_expo(dir: &Path) -> bool {
    read_json(&dir.join("package.json")).is_ok_and(|p| p["dependencies"].get("expo").is_some())
}

pub fn read_json(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).with_context(|| format!("{} is not valid JSON", path.display()))
}

pub fn write_json(path: &Path, value: &Value) -> Result<()> {
    std::fs::write(path, serde_json::to_string_pretty(value)? + "\n").with_context(|| format!("could not write {}", path.display()))
}

/// foam's own folder for caches and logs: $FOAM_HOME or ~/.foam.
pub fn foam_home() -> PathBuf {
    std::env::var_os("FOAM_HOME").map(PathBuf::from).unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(".foam"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_the_manager() {
        let dir = std::env::temp_dir().join(format!("foam-pm-{}", std::process::id()));
        let app = dir.join("apps/a");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(dir.join("pnpm-lock.yaml"), "").unwrap();
        assert_eq!(Pm::detect(&app), Some(Pm::Pnpm));
        std::fs::write(app.join("bun.lock"), "").unwrap();
        assert_eq!(Pm::detect(&app), Some(Pm::Bun));
        std::fs::write(app.join("package.json"), r#"{"devEngines":{"packageManager":{"name":"npm"}}}"#).unwrap();
        assert_eq!(Pm::detect(&app), Some(Pm::Npm));
        std::fs::write(app.join("package.json"), r#"{"packageManager":"yarn@4.19.0"}"#).unwrap();
        assert_eq!(Pm::detect(&app), Some(Pm::Yarn));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
