//! Locating the Android SDK, a JDK that Gradle accepts, and connected devices.
use crate::proc;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// JDK major versions that the Gradle and Android plugin versions Expo ships can run on.
pub const JDK_RANGE: std::ops::RangeInclusive<u32> = 17..=21;

fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.into() }
}

fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

pub fn sdk() -> Option<PathBuf> {
    let env = ["ANDROID_HOME", "ANDROID_SDK_ROOT"].iter().filter_map(std::env::var_os).map(PathBuf::from);
    let known = [home().join("AppData/Local/Android/Sdk"), home().join("Library/Android/sdk"), home().join("Android/Sdk")];
    env.chain(known).find(|p| p.join("platform-tools").is_dir())
}

pub struct Jdk {
    pub home: PathBuf,
    pub major: u32,
}

/// Major version from the `release` file every JDK ships, so nothing has to be started.
fn jdk_at(home: &Path) -> Option<Jdk> {
    let release = std::fs::read_to_string(home.join("release")).ok()?;
    let v = release.lines().find_map(|l| l.strip_prefix("JAVA_VERSION="))?.trim_matches('"').to_string();
    let major = v.split(['.', '-', '+']).next()?.parse().ok()?;
    home.join("bin").join(exe("javac")).is_file().then(|| Jdk { home: home.to_path_buf(), major })
}

/// Every JDK in the usual places, JAVA_HOME first.
pub fn jdks() -> Vec<Jdk> {
    let mut homes: Vec<PathBuf> = std::env::var_os("JAVA_HOME").map(PathBuf::from).into_iter().collect();
    let parents: Vec<PathBuf> = if cfg!(windows) {
        ["Java", "Eclipse Adoptium", "Microsoft", "Zulu", "Amazon Corretto"].iter().map(|d| Path::new("C:/Program Files").join(d)).collect()
    } else {
        vec!["/usr/lib/jvm".into(), "/Library/Java/JavaVirtualMachines".into(), home().join(".sdkman/candidates/java")]
    };
    for p in parents {
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            homes.push(e.path());
            homes.push(e.path().join("Contents/Home"));
        }
    }
    homes.push("C:/Program Files/Android/Android Studio/jbr".into());
    homes.push("/Applications/Android Studio.app/Contents/jbr/Contents/Home".into());
    homes.iter().filter_map(|h| jdk_at(h)).collect()
}

/// A JDK Gradle can use: JAVA_HOME when it fits, otherwise the oldest supported one installed.
pub fn jdk() -> Result<Jdk> {
    let all = jdks();
    if let Some(first) = all.first().filter(|j| JDK_RANGE.contains(&j.major)) {
        return Ok(Jdk { home: first.home.clone(), major: first.major });
    }
    all.into_iter()
        .filter(|j| JDK_RANGE.contains(&j.major))
        .min_by_key(|j| j.major)
        .with_context(|| format!("no JDK {} to {} found. Install Temurin 17: https://adoptium.net", JDK_RANGE.start(), JDK_RANGE.end()))
}

/// Points a command at the SDK and JDK foam picked.
pub fn env(c: &mut Command) -> Result<()> {
    let sdk = sdk().context("Android SDK not found. Install Android Studio, or set ANDROID_HOME")?;
    c.env("ANDROID_HOME", sdk).env("JAVA_HOME", jdk()?.home);
    Ok(())
}

pub fn adb() -> Result<Command> {
    let sdk = sdk().context("Android SDK not found. Install Android Studio, or set ANDROID_HOME")?;
    Ok(Command::new(sdk.join("platform-tools").join(exe("adb"))))
}

pub struct Device {
    pub serial: String,
    pub model: String,
    /// Preferred CPU architecture, e.g. arm64-v8a.
    pub abi: String,
}

/// Devices and emulators that are ready to use.
pub fn devices() -> Result<Vec<Device>> {
    let list = proc::output(adb()?.arg("devices"))?;
    Ok(list
        .lines()
        .filter_map(|l| l.strip_suffix("\tdevice"))
        .map(|serial| {
            let prop = |p: &str| adb().and_then(|mut c| proc::output(c.args(["-s", serial, "shell", "getprop", p]))).unwrap_or_default();
            Device { serial: serial.into(), model: prop("ro.product.model"), abi: prop("ro.product.cpu.abi") }
        })
        .collect())
}
