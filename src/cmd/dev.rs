//! `foam dev`: pick a target, start Expo on a cache that survives, and bundle before the app asks for it.
use crate::android::{self, Device};
use crate::project::{Project, foam_home, read_json};
use crate::ui::{self, Item, elapsed};
use crate::{cmd, proc};
use anyhow::{Context, Result, bail};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::thread::{scope, sleep, spawn};
use std::time::{Duration, Instant};

const METRO_PORT: u16 = 8081;
const EXPO_GO: &str = "host.exp.exponent";

/// Folders in node_modules that the server and the first bundles of a new project load, the server's first.
/// Collected on SDK 58 from `require.cache` and the module names in an Android and a web bundle. An outdated line only costs speed.
const LOADED: &str = include_str!("../../assets/loaded.txt");

#[derive(clap::Args, Default)]
pub struct Args {
    /// Open the app in the browser
    #[arg(long, conflicts_with_all = ["go", "device", "server"])]
    web: bool,
    /// Use Expo Go, also when a library seems to be missing from it
    #[arg(long)]
    go: bool,
    /// Use a debug build of the app instead of Expo Go
    #[arg(long, conflicts_with_all = ["go", "web"])]
    build: bool,
    /// Device or emulator to use, by its serial in `adb devices`
    #[arg(long, value_name = "SERIAL", conflicts_with = "server")]
    device: Option<String>,
    /// Only start the server and show its QR code
    #[arg(long)]
    server: bool,
    /// Port for the dev server (default: the first free one from 8081)
    #[arg(long)]
    port: Option<u16>,
    /// Empty the Metro cache first
    #[arg(long)]
    clear: bool,
}

enum Target {
    Web,
    Server,
    Device(Device),
}

pub fn run(mut args: Args) -> Result<()> {
    let project = Project::find()?;
    project.expo()?;
    if cfg!(windows) && let Some(expo) = project.node_module("expo") {
        spawn(move || read_ahead(&expo.with_file_name("")));
    }
    if !args.go && !args.build && !args.web {
        let missing = missing_in_expo_go(&project);
        if let Some(name) = &missing {
            ui::info(&format!("Expo Go does not contain {name}, so this is a debug build of the app. `foam dev --go` tries Expo Go anyway"));
        }
        args.go = missing.is_none();
    }
    let target = pick(&args)?;
    let app = match &target {
        Target::Device(d) if !args.go => Some(App::read(cmd::build::dev_apk(&project, &d.abi)?)?),
        _ => None,
    };
    let dev_client = project.has("expo-dev-client");
    let port = free_port(args.port)?;
    if let Target::Device(d) = &target
        && app.is_some()
        && !dev_client
        && port != METRO_PORT
        && d.serial.starts_with("emulator-")
    {
        bail!("an emulator reaches this app's server only on port {METRO_PORT}, which is in use. Stop the other server, or add expo-dev-client");
    }

    let mut expo = expo_start(&project, port)?;
    if cfg!(windows) && matches!(target, Target::Server) {
        open_firewall(Path::new(expo.get_program()))?;
    }
    if args.clear {
        expo.arg("--clear");
    }
    let bundle = match (&target, &app) {
        (Target::Web, _) => Bundle::Web,
        (_, Some(app)) if !dev_client => Bundle::Native(app.id.clone()),
        _ => Bundle::Manifest,
    };
    expo.args(match (&target, &app) {
        (Target::Web, _) => Some("--web"),
        (_, Some(_)) => Some("--dev-client"),
        _ if args.go => Some("--go"),
        _ => None,
    });
    let start = Instant::now();
    let mut child = expo.spawn().context("could not start the Expo CLI")?;
    // Expo owns the terminal from here on, so foam only adds finished lines.
    // An I/O error means the server was stopped, and Expo says so itself.
    let report = |r: Result<()>| if let Err(e) = r && !e.is::<std::io::Error>() { ui::error(&e) };
    spawn(move || report(warm_up(port, &bundle, start)));
    if let Target::Device(device) = target {
        let sdk = project.sdk();
        spawn(move || {
            let opened = match &app {
                Some(app) => open_build(&device, app, dev_client, port, start),
                None => open_expo_go(&device, sdk, port),
            };
            report(opened);
        });
    }
    let status = proc::wait(&mut child)?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

/// The first library with native code that is not in Expo Go. The ones Expo picks versions for are.
/// shortcut: that list also has a few that are not, like react-native-bootsplash. Name them here when somebody runs into it.
fn missing_in_expo_go(project: &Project) -> Option<String> {
    let known = read_json(&project.node_module("expo")?.join("bundledNativeModules.json")).ok()?;
    let mut names = project.pkg["dependencies"].as_object()?.keys().filter(|n| *n != "expo" && known.get(n.as_str()).is_none());
    names.find(|n| project.node_module(n).is_some_and(|dir| cmd::add::has_android(&dir))).cloned()
}

fn pick(args: &Args) -> Result<Target> {
    if args.web {
        return Ok(Target::Web);
    }
    if args.server {
        return Ok(Target::Server);
    }
    let mut waiting = vec![];
    let mut devices = vec![];
    if android::sdk().is_some() {
        (devices, waiting) = ui::step("Looking for a device", |_| Ok((android::devices()?, not_ready(&proc::output(android::adb()?.arg("devices"))?))))?;
    } else {
        ui::warn("Android SDK not found, so foam cannot use connected devices. Install Android Studio, or set ANDROID_HOME");
    }
    for (serial, state) in waiting {
        let hint = if state == "unauthorized" { "unlock it and allow USB debugging" } else { "reconnect it" };
        ui::warn(&format!("{serial} is {state}, {hint}"));
    }
    if let Some(serial) = &args.device {
        let known = devices.iter().map(|d| d.serial.as_str()).collect::<Vec<_>>().join(", ");
        let found = devices.into_iter().find(|d| d.serial == *serial);
        return found.map(Target::Device).with_context(|| format!("{serial} is not connected. Ready devices: {}", if known.is_empty() { "none" } else { &known }));
    }
    match devices.len() {
        0 => {
            let phone = if args.go { "show a QR code for the Expo Go app" } else { "show a QR code for a phone with `foam build apk debug`" };
            let items = [Item::new("phone", phone), Item::new("web", "open the app in the browser")];
            let chosen = ui::select("No device is connected. What should foam start?", &items, 0)?;
            Ok(if chosen == 0 { Target::Server } else { Target::Web })
        }
        1 => Ok(Target::Device(devices.remove(0))),
        _ => {
            let items: Vec<Item> = devices.iter().map(|d| Item::new(&d.model, format!("{} {}", d.serial, d.abi))).collect();
            let i = ui::select("Which device?", &items, 0)?;
            Ok(Target::Device(devices.remove(i)))
        }
    }
}

/// Connected devices that adb cannot use yet, with their state.
fn not_ready(adb_devices: &str) -> Vec<(String, String)> {
    adb_devices.lines().filter_map(|l| l.split_once('\t')).filter(|(_, s)| ["unauthorized", "offline"].contains(s)).map(|(d, s)| (d.into(), s.into())).collect()
}

fn free_port(wanted: Option<u16>) -> Result<u16> {
    let taken = |r: std::io::Result<TcpListener>| r.is_err_and(|e| matches!(e.kind(), ErrorKind::AddrInUse | ErrorKind::PermissionDenied));
    // Windows lets a program share a port that another one holds on all addresses, so also see whether somebody answers.
    // Trying all addresses here instead makes Windows Firewall ask about foam.
    let answers = |p: u16| TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, p).into(), Duration::from_millis(100)).is_ok();
    let free = |p: u16| !answers(p) && !taken(TcpListener::bind((Ipv4Addr::LOCALHOST, p))) && !taken(TcpListener::bind((Ipv6Addr::LOCALHOST, p)));
    if let Some(p) = wanted {
        return if free(p) { Ok(p) } else { bail!("port {p} is in use, pass another one with --port") };
    }
    let port = (METRO_PORT..METRO_PORT + 50).find(|&p| free(p)).context("no free port from 8081 up, pass one with --port")?;
    if port != METRO_PORT {
        ui::info(&format!("Port {METRO_PORT} is in use, using {port}"));
    }
    Ok(port)
}

/// Offers to let phones reach the server. Windows blocks a program for good when somebody closes the question about it, and
/// then the app loads forever without a word in the terminal.
fn open_firewall(node: &Path) -> Result<()> {
    const RULES: &str = r"HKLM\SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules";
    // Fails when nothing is found.
    let rules = proc::output(Command::new("reg").args(["query", RULES, "/d", "/f"]).arg(node)).unwrap_or_default();
    if !blocks(&rules, &node.to_string_lossy()) {
        return Ok(());
    }
    ui::warn(&format!("Windows Firewall blocks {}, so a phone cannot load the app", node.display()));
    let command = "Get-NetFirewallApplicationFilter -Program $path | Get-NetFirewallRule | Where-Object { $_.Direction -eq 'Inbound' -and $_.Action -eq 'Block' } | Set-NetFirewallRule -Action Allow";
    if ui::interactive() && ui::confirm("Allow it? Windows asks for permission", true)? && ui::step("Allow Node.js in Windows Firewall", |s| s.run_as_admin(command, node)).is_ok() {
        return Ok(());
    }
    ui::info("To allow it later: Windows Security > Firewall & network protection > Allow an app through firewall");
    Ok(())
}

/// Whether one of the firewall rules in the registry keeps others from connecting to the program.
fn blocks(rules: &str, program: &str) -> bool {
    let app = format!("|app={}|", program.to_lowercase());
    rules.to_lowercase().lines().any(|l| [&*app, "|action=block|", "|active=true|", "|dir=in|", "|protocol=6|"].iter().all(|part| l.contains(part)))
}

/// Opens the files Expo is about to load, many at once. Windows scans a file for viruses when it is opened for the first time,
/// and Expo waits for those scans one by one, which takes longer than all its work.
fn read_ahead(modules: &Path) {
    let script = |p: &PathBuf| {
        let name = p.to_string_lossy();
        !name.ends_with(".d.ts") && [".js", ".mjs", ".cjs", ".json", ".ts", ".tsx", ".jsx", ".node"].iter().any(|e| name.ends_with(e))
    };
    let files = Mutex::new(LOADED.lines().filter_map(|l| std::fs::read_dir(modules.join(l)).ok()).flatten().flatten().map(|e| e.path()).filter(script));
    let next = || files.lock().unwrap().next();
    scope(|s| {
        for _ in 0..32 {
            s.spawn(|| while let Some(file) = next() { _ = std::fs::read(file) });
        }
    });
}

/// `expo start`, with Metro's caches in foam's folder instead of the system temp folder, which gets emptied.
/// All projects share them, so a new one does not compile React Native again.
fn expo_start(project: &Project, port: u16) -> Result<Command> {
    let cache = foam_home().join("metro");
    std::fs::create_dir_all(&cache).with_context(|| format!("could not create {}", cache.display()))?;
    clean(&cache);
    // Metro takes both of its cache folders from os.tmpdir(). Changing TEMP would do too, but the browser and adb inherit it.
    const HOOK: &str = "require('node:os').tmpdir = () => __dirname;\nrequire('node:module').syncBuiltinESMExports();\n";
    let hook = cache.join("tmpdir.cjs");
    // Not while another project's server may be reading it.
    if !std::fs::read_to_string(&hook).is_ok_and(|t| t == HOOK) {
        std::fs::write(&hook, HOOK)?;
    }
    let expo = project.expo()?;
    let mut c = Command::new(expo.get_program());
    // Without the second one, the QR code for Expo Go opens a web page that asks which app to use.
    c.current_dir(&project.root).env("EXPO_NO_TELEMETRY", "1").env("EXPO_NO_REDIRECT_PAGE", "1");
    c.arg("--require").arg(hook).args(expo.get_args()).args(["start", "--port", &port.to_string()]);
    Ok(c)
}

/// Deletes what is too old. Unlike the temp folder, nothing else empties this one.
/// shortcut: Metro does not note when it uses an entry, so ones in use go too and are made again. Track the use when that is noticed.
fn clean(cache: &Path) {
    for e in std::fs::read_dir(cache).into_iter().flatten().flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            clean(&e.path());
            continue;
        }
        // Expo writes some MB of source maps per web session and leaves them behind.
        let days = if e.file_name().to_string_lossy().starts_with("require-utils-") { 1 } else { 30 };
        if e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age > Duration::from_secs(days * 24 * 3600))) {
            _ = std::fs::remove_file(e.path());
        }
    }
}

/// Where the client that will be opened gets its bundle URL from.
enum Bundle {
    /// The page in the browser.
    Web,
    /// The manifest that Expo Go and expo-dev-client load.
    Manifest,
    /// React Native itself, in a debug build with this application id.
    Native(String),
}

/// Requests the bundle the client is about to request, so both wait for the same work.
fn warm_up(port: u16, bundle: &Bundle, start: Instant) -> Result<()> {
    wait_for_server(port);
    let server = start.elapsed();
    let url = match bundle {
        Bundle::Web => script_path(&String::from_utf8_lossy(&get(port, "/", "Accept: text/html\r\n")?.body)).context("the page has no bundle, see the messages above")?,
        Bundle::Manifest => {
            let manifest = get(port, "/", "Expo-Platform: android\r\nAccept: application/expo+json,application/json\r\n")?;
            let json: serde_json::Value = serde_json::from_slice(&manifest.body).context("the dev server sent no manifest, see the messages above")?;
            path_of(json["launchAsset"]["url"].as_str().context("the manifest has no bundle URL")?)
        }
        // The same parameters as DevServerHelper.kt in React Native.
        Bundle::Native(id) => format!(
            "/.expo/.virtual-metro-entry.bundle?platform=android&dev=true&lazy=true&minify=false&app={id}&modulesOnly=false&runModule=true&excludeSource=true&sourcePaths=url-server"
        ),
    };
    let r = get(port, &url, "")?;
    if r.status != 200 {
        bail!("the app does not bundle, the reason is above. Fix it and press r");
    }
    let modules = r.body.split(|&b| b == b'\n').filter(|l| l.starts_with(b"__d(")).count();
    let total = start.elapsed();
    let mb = r.body.len() as f64 / 1e6;
    say(&format!("Bundle ready in {}  (server {}, bundle {}, {modules} modules, {mb:.1} MB)", elapsed(total), elapsed(server), elapsed(total - server)));
    Ok(())
}

/// Prints a finished line below Metro's.
fn say(line: &str) {
    // Metro redraws its progress in place and would erase a line that comes between two redraws.
    sleep(Duration::from_millis(400));
    ui::ok(line);
}

struct Response {
    status: u16,
    head: String,
    body: Vec<u8>,
}

/// A GET to the dev server. HTTP/1.0, so the answer is never chunked and ends with the connection.
fn get(port: u16, path: &str, headers: &str) -> Result<Response> {
    // Windows retries a refused connection for two seconds unless there is a timeout.
    let mut s = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_millis(500))?;
    write!(s, "GET {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n{headers}\r\n")?;
    let mut raw = vec![];
    s.read_to_end(&mut raw)?;
    if raw.is_empty() {
        return Err(std::io::Error::from(ErrorKind::ConnectionReset).into());
    }
    parse_response(raw).context("the dev server sent an invalid answer")
}

fn parse_response(mut raw: Vec<u8>) -> Option<Response> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let body = raw.split_off(end + 4);
    let head = String::from_utf8(raw).ok()?;
    Some(Response { status: head.split(' ').nth(1)?.parse().ok()?, head, body })
}

fn wait_for_server(port: u16) {
    while !get(port, "/status", "").is_ok_and(|r| r.body.starts_with(b"packager-status:running")) {
        sleep(Duration::from_millis(50));
    }
}

/// The path and query of an absolute URL. Paths stay as they are.
fn path_of(url: &str) -> String {
    match url.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("/".into(), |i| rest[i..].into()),
        None => url.into(),
    }
}

fn script_path(html: &str) -> Option<String> {
    let mut sources = html.split("src=\"").skip(1).filter_map(|s| s.split('"').next());
    sources.find(|s| s.contains(".bundle?")).map(|s| path_of(&s.replace("&amp;", "&")))
}

/// A debug build and what is needed to start it.
struct App {
    apk: PathBuf,
    id: String,
    activity: String,
}

impl App {
    fn read(apk: PathBuf) -> Result<Self> {
        let tools = android::sdk().context("Android SDK not found. Install Android Studio, or set ANDROID_HOME")?.join("build-tools");
        let version = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().split('.').map(|n| n.parse().unwrap_or(0)).collect::<Vec<u32>>();
        let aapt = std::fs::read_dir(&tools)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join(if cfg!(windows) { "aapt2.exe" } else { "aapt2" }).is_file())
            .max_by_key(|p| version(p))
            .with_context(|| format!("no Android build tools in {}. Install them in Android Studio's SDK Manager", tools.display()))?
            .join("aapt2");
        let info = proc::output(Command::new(aapt).args(["dump", "badging"]).arg(&apk))?;
        let (id, activity) = parse_badging(&info).with_context(|| format!("{} has no activity to launch", apk.display()))?;
        Ok(Self { apk, id, activity })
    }
}

/// Application id and launcher activity from `aapt2 dump badging`.
fn parse_badging(info: &str) -> Option<(String, String)> {
    let name = |prefix: &str| info.lines().find_map(|l| l.strip_prefix(prefix)?.split('\'').next().map(String::from));
    Some((name("package: name='")?, name("launchable-activity: name='")?))
}

fn adb(serial: &str, args: &[&str]) -> Result<String> {
    proc::output(android::adb()?.args(["-s", serial]).args(args))
}

/// Installs the build when the device has a different one, and opens it on the dev server.
fn open_build(device: &Device, app: &App, dev_client: bool, port: u16, start: Instant) -> Result<()> {
    let mut times = vec![];
    if !is_installed(&device.serial, app)? {
        let t = Instant::now();
        install(&device.serial, app)?;
        times.push(format!("install {}", elapsed(t.elapsed())));
    }
    wait_for_server(port);
    let host = format!("tcp:{port}");
    // React Native itself always asks for port 8081, whichever port the server got.
    let on_device = if dev_client { host.clone() } else { format!("tcp:{METRO_PORT}") };
    adb(&device.serial, &["reverse", &on_device, &host])?;
    let intent = if dev_client {
        let link = get(port, "/_expo/link?choice=expo-dev-client&platform=android", "")?;
        let url = dev_client_url(&link.head, port).context("this project has no URL scheme, so its dev client cannot be opened. Set `scheme` in the app config")?;
        format!("-a android.intent.action.VIEW -d '{url}' -p {}", app.id)
    } else {
        format!("-n {}/{}", app.id, app.activity)
    };
    // `adb shell` joins its arguments with spaces, so the quotes have to get through to the device.
    let before = adb(&device.serial, &["shell", "date '+%m-%d %H:%M:%S.000'"])?;
    launch(&device.serial, &format!("-S {intent}"))?;
    let opened = Instant::now();
    if wait_for_js(&device.serial, &before) {
        times.push(format!("first load {}", elapsed(opened.elapsed())));
        say(&format!("Running on {} after {}  ({})", device.model, elapsed(start.elapsed()), times.join(", ")));
    }
    Ok(())
}

fn launch(serial: &str, intent: &str) -> Result<()> {
    let out = adb(serial, &["shell", &format!("am start {intent}")])?;
    // `am` reports failures with exit code 0 on many Android versions.
    if let Some(e) = out.lines().find(|l| l.starts_with("Error")) {
        bail!("the app did not open: {e}");
    }
    Ok(())
}

/// Android keeps the installed APK as a byte for byte copy, so equal hashes mean the same build.
fn is_installed(serial: &str, app: &App) -> Result<bool> {
    let ours = sha256(&app.apk)?;
    let theirs = adb(serial, &["shell", &format!("sha256sum $(pm path {} | cut -d: -f2)", app.id)]).unwrap_or_default();
    Ok(theirs.starts_with(&ours))
}

fn sha256(file: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(file).with_context(|| format!("could not read {}", file.display()))?;
    Ok(Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect())
}

fn install(serial: &str, app: &App) -> Result<()> {
    let out = android::adb()?.args(["-s", serial, "install", "-r", "-d"]).arg(&app.apk).output()?;
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    if out.status.success() {
        return Ok(());
    }
    if text.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE") {
        bail!("{0} is on the device with another signature. Remove it with `adb -s {serial} uninstall {0}`, which deletes its data, then run foam dev again", app.id);
    }
    bail!("the build could not be installed: {}", text.lines().find(|l| l.contains("INSTALL_")).unwrap_or(text.trim()))
}

/// The dev client link Expo redirects to, with the server's address replaced by the one `adb reverse` serves.
fn dev_client_url(head: &str, port: u16) -> Option<String> {
    let link = head.lines().find_map(|l| l.split_once(": ").filter(|(k, _)| k.eq_ignore_ascii_case("location")))?.1;
    let (before, rest) = link.split_once("http%3A%2F%2F")?;
    let (_, after) = rest.split_once(&format!("%3A{port}"))?;
    Some(format!("{before}http%3A%2F%2F127.0.0.1%3A{port}{after}"))
}

/// Waits until React Native logs that it started the app. False when it does not within two minutes.
fn wait_for_js(serial: &str, since: &str) -> bool {
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_secs(120) {
        let log = adb(serial, &["logcat", "-t", since, "-v", "raw", "-s", "ReactNativeJS"]).unwrap_or_default();
        if log.lines().any(|l| l.starts_with("Running \"")) {
            return true;
        }
        sleep(Duration::from_millis(300));
    }
    false
}

fn open_expo_go(device: &Device, sdk: Option<u32>, port: u16) -> Result<()> {
    let info = adb(&device.serial, &["shell", "dumpsys", "package", EXPO_GO])?;
    let version = info.lines().find_map(|l| l.trim().strip_prefix("versionName=")?.split('.').next()?.parse().ok());
    wait_for_server(port);
    if version != sdk {
        // Expo knows which version to download, and asks before it replaces one.
        ui::warn(&format!("{} has no Expo Go for SDK {}. Press a and Expo installs it", device.model, sdk.map_or("?".into(), |v| v.to_string())));
        return Ok(());
    }
    let tcp = format!("tcp:{port}");
    adb(&device.serial, &["reverse", &tcp, &tcp])?;
    // Expo opens the home screen first as well, a link alone does not always start Expo Go.
    launch(&device.serial, &format!("-n {EXPO_GO}/.experience.HomeActivity"))?;
    launch(&device.serial, &format!("-a android.intent.action.VIEW -d 'exp://127.0.0.1:{port}' -p {EXPO_GO}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_bundle_urls() {
        let html = r#"<script src="/a.js"></script><script src="/index.bundle?platform=web&amp;dev=true" defer></script>"#;
        assert_eq!(script_path(html).unwrap(), "/index.bundle?platform=web&dev=true");
        assert_eq!(script_path("<p>no scripts</p>"), None);
        assert_eq!(path_of("http://192.168.1.4:8081/index.bundle?a=http://x"), "/index.bundle?a=http://x");
        assert_eq!(path_of("/index.bundle"), "/index.bundle");
    }

    #[test]
    fn parses_responses() {
        let r = parse_response(b"HTTP/1.1 200 OK\r\nA: b\r\n\r\nx\r\n\r\ny".to_vec()).unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, b"x\r\n\r\ny".as_slice()));
        assert!(parse_response(b"garbage".to_vec()).is_none());
    }

    #[test]
    fn points_dev_client_links_at_the_device() {
        let sdk58 = "HTTP/1.1 307 Temporary Redirect\r\nLocation: exp+app://?__expo_url=http%3A%2F%2F192.168.1.4%3A8082&disableOnboarding=1\r\n\r\n";
        assert_eq!(dev_client_url(sdk58, 8082).unwrap(), "exp+app://?__expo_url=http%3A%2F%2F127.0.0.1%3A8082&disableOnboarding=1");
        let sdk54 = "HTTP/1.1 307 Temporary Redirect\r\nlocation: exp+app://expo-development-client/?url=http%3A%2F%2F10.0.0.2%3A8081\r\n\r\n";
        assert_eq!(dev_client_url(sdk54, 8081).unwrap(), "exp+app://expo-development-client/?url=http%3A%2F%2F127.0.0.1%3A8081");
        assert_eq!(dev_client_url("HTTP/1.1 404 Not Found\r\n\r\n", 8081), None);
    }

    #[test]
    fn reads_firewall_rules() {
        let rule = |action: &str, active: &str, version: &str| format!(r"    TCP Query User{{1}}C:\x    REG_SZ    v2.10|Action={action}|Active={active}|Dir=In|Protocol=6|Profile=Public|App=C:\users\me\node\{version}\node.exe|Name=node.exe|");
        let node = r"C:\Users\me\node\26.1.0\node.exe";
        assert!(blocks(&[rule("Allow", "TRUE", "26.0.0"), rule("Block", "TRUE", "26.1.0")].join("\r\n"), node));
        assert!(!blocks(&[rule("Block", "TRUE", "26.0.0"), rule("Allow", "TRUE", "26.1.0"), rule("Block", "FALSE", "26.1.0")].join("\r\n"), node));
    }

    #[test]
    fn finds_what_expo_go_lacks() {
        let root = std::env::temp_dir().join(format!("foam-go-{}", std::process::id()));
        for native in ["expo", "react-native-svg", "react-native-mmkv"] {
            std::fs::create_dir_all(root.join("node_modules").join(native).join("android")).unwrap();
        }
        std::fs::create_dir_all(root.join("node_modules/dayjs")).unwrap();
        for name in ["expo", "react-native-svg", "react-native-mmkv", "dayjs"] {
            std::fs::write(root.join("node_modules").join(name).join("package.json"), "{}").unwrap();
        }
        std::fs::write(root.join("node_modules/expo/bundledNativeModules.json"), r#"{"react-native-svg":"1.0.0"}"#).unwrap();
        let missing = |deps: serde_json::Value| missing_in_expo_go(&Project { root: root.clone(), pkg: serde_json::json!({ "dependencies": deps }), pm: crate::project::Pm::Npm });
        assert_eq!(missing(serde_json::json!({ "expo": "1", "react-native-svg": "1", "dayjs": "1" })), None);
        assert_eq!(missing(serde_json::json!({ "expo": "1", "dayjs": "1", "react-native-mmkv": "1" })).as_deref(), Some("react-native-mmkv"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reads_adb_and_aapt_output() {
        let list = "List of devices attached\nR5CT\tunauthorized\nemulator-5554\tdevice\n";
        assert_eq!(not_ready(list), [("R5CT".to_string(), "unauthorized".to_string())]);
        let info = "package: name='com.a.b' versionCode='1'\nsdkVersion:'24'\nlaunchable-activity: name='com.a.b.MainActivity'  label='' icon=''\n";
        assert_eq!(parse_badging(info).unwrap(), ("com.a.b".into(), "com.a.b.MainActivity".into()));
        assert_eq!(parse_badging("package: name='com.a.b'"), None);
    }

    #[test]
    fn cleans_only_old_files() {
        let dir = std::env::temp_dir().join(format!("foam-dev-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("metro-cache")).unwrap();
        let put = |name: &str, days: u64| {
            let f = std::fs::File::create(dir.join(name)).unwrap();
            f.set_modified(std::time::SystemTime::now() - Duration::from_secs(days * 24 * 3600)).unwrap();
        };
        put("require-utils-1-render.js.bundle.map", 2);
        put("require-utils-2-render.js.bundle.map", 0);
        put("metro-file-map-x", 9);
        put("metro-cache/old", 31);
        put("metro-cache/new", 29);
        clean(&dir);
        let mut left: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["metro-cache", "metro-file-map-x", "require-utils-2-render.js.bundle.map"]);
        assert!(dir.join("metro-cache/new").is_file() && !dir.join("metro-cache/old").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_used_port_is_skipped() {
        let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        assert!(free_port(Some(held.local_addr().unwrap().port())).is_err());
    }
}
