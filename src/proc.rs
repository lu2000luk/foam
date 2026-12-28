//! Finding and starting external programs.
use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

/// Process id of the long-running program foam waits for, 0 when there is none.
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// Waits for a program, and lets `stop` end it.
pub fn wait(child: &mut Child) -> std::io::Result<ExitStatus> {
    RUNNING.store(child.id(), Ordering::Relaxed);
    let status = child.wait();
    RUNNING.store(0, Ordering::Relaxed);
    status
}

/// Ends the program foam waits for. Ctrl+C reaches it anyway, but `kill` and a cancelled CI run only reach foam.
pub fn stop() {
    let id = RUNNING.load(Ordering::Relaxed);
    if cfg!(unix) && id != 0 {
        let _ = Command::new("kill").arg(id.to_string()).status();
    }
}

/// Looks a program up on PATH. Windows needs this because npx, eas and gradlew are .cmd/.bat files.
pub fn which(name: &str) -> Option<PathBuf> {
    let exts: &[&str] = if cfg!(windows) { &["exe", "cmd", "bat"] } else { &[""] };
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|dir| {
        exts.iter().map(|e| if e.is_empty() { dir.join(name) } else { dir.join(format!("{name}.{e}")) }).find(|p| p.is_file())
    })
}

/// The real node. Version managers put a batch file on PATH, which is slow, cannot take arguments with line breaks,
/// and asks "Terminate batch job?" on Ctrl+C.
fn node() -> Option<&'static PathBuf> {
    static NODE: OnceLock<Option<PathBuf>> = OnceLock::new();
    let find = || {
        let found = which("node")?;
        let wrapped = found.extension().is_some_and(|e| e == "cmd" || e == "bat");
        if wrapped { output(Command::new(&found).args(["-p", "process.execPath"])).map(PathBuf::from).ok().or(Some(found)) } else { Some(found) }
    };
    NODE.get_or_init(find).as_ref()
}

/// A command for a program on PATH, or an error that names what is missing.
pub fn cmd(name: &str) -> Result<Command> {
    let path = if name == "node" { node().cloned() } else { which(name) }.with_context(|| format!("`{name}` was not found on PATH"))?;
    let mut c = Command::new(path);
    c.env("EXPO_NO_TELEMETRY", "1");
    Ok(c)
}

/// Runs quietly and returns trimmed stdout. For short lookups; long work goes through `ui::Step::run`.
pub fn output(c: &mut Command) -> Result<String> {
    let out = c.output().with_context(|| format!("could not start {}", c.get_program().display()))?;
    if !out.status.success() {
        bail!("{} failed: {}", c.get_program().display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}
