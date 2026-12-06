//! Credentials (key in the Secret Service: GNOME Keyring / KWallet), start at login (XDG autostart),
//! firewall (ufw / firewalld), app icons and the running-app list for the editor.

use super::{dbus, desktop, process, window};
use crate::platform::unix::{self, decode_key, run_output, which};
use crate::platform::normalize_app;
use crate::util::JObj;
use base64::Engine;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;
use zbus::{OwnedObjectPath, OwnedVariant as OwnedValue, Variant as ZValue};

pub use unix::{SECRET_PREFIX, SingleInstance};

/// No COM on Linux.
pub fn com_init() {}

// ---- Credentials --------------------------------------------------------------------------------

const SECRETS: &str = "org.freedesktop.secrets";
const SECRETS_PATH: &str = "/org/freedesktop/secrets";
const SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";

fn attributes() -> HashMap<String, String> {
    HashMap::from([("application".to_string(), "padnook-rs".to_string()), ("purpose".to_string(), "secrets-key".to_string())])
}

/// Reads the key from the default keyring, or stores `new` there. None if there is no Secret Service
/// or the keyring is locked (then the key goes to a private file).
fn secret_service(new: &[u8; 32]) -> Option<[u8; 32]> {
    let (_, session): (OwnedValue, OwnedObjectPath) = dbus::call(false, SECRETS, SECRETS_PATH, SERVICE_IFACE, "OpenSession", &("plain", ZValue::from(""))).ok()?;
    let (unlocked, _locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = dbus::call(false, SECRETS, SECRETS_PATH, SERVICE_IFACE, "SearchItems", &(attributes(),)).ok()?;
    for item in &unlocked {
        let secret: Result<(OwnedObjectPath, Vec<u8>, Vec<u8>, String), _> = dbus::call(false, SECRETS, item.as_str(), "org.freedesktop.Secret.Item", "GetSecret", &(&session,));
        if let Some(k) = secret.ok().and_then(|s| decode_key(&String::from_utf8_lossy(&s.2))) {
            return Some(k);
        }
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(new);
    let mut props: HashMap<&str, ZValue> = HashMap::new();
    props.insert("org.freedesktop.Secret.Item.Label", ZValue::from("PadNook"));
    props.insert("org.freedesktop.Secret.Item.Attributes", ZValue::from(attributes()));
    let secret = (&session, Vec::<u8>::new(), b64.into_bytes(), "text/plain");
    let (item, prompt): (OwnedObjectPath, OwnedObjectPath) =
        dbus::call(false, SECRETS, "/org/freedesktop/secrets/aliases/default", "org.freedesktop.Secret.Collection", "CreateItem", &(props, secret, true)).ok()?;
    // A prompt means the keyring is locked: don't wait for it, use the file.
    (prompt.as_str() == "/" && item.as_str() != "/").then_some(*new)
}

pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
    unix::protect_with(&unix::secrets_key(secret_service), data)
}

pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    unix::unprotect_with(&unix::secrets_key(secret_service), data)
}

// ---- Start at login -----------------------------------------------------------------------------

fn autostart_file() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".config")).join("autostart/padnook-rs.desktop")
}

/// The file to start: the AppImage itself when running from one.
fn exe_path() -> String {
    std::env::var("APPIMAGE").ok().filter(|p| Path::new(p).is_file()).unwrap_or_else(|| std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_default())
}

fn desktop_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('`', "\\`").replace('$', "\\$"))
}

pub fn autostart_enabled() -> bool {
    std::fs::read_to_string(autostart_file()).is_ok_and(|s| s.contains(&desktop_quote(&exe_path())))
}

pub fn set_autostart(enabled: bool) {
    let file = autostart_file();
    if !enabled {
        let _ = std::fs::remove_file(&file);
        return;
    }
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=PadNook\nExec={} --autostart\nIcon=padnook\nTerminal=false\nX-GNOME-Autostart-enabled=true\nX-GNOME-Autostart-Delay=3\n",
        desktop_quote(&exe_path())
    );
    let _ = std::fs::create_dir_all(file.parent().unwrap_or(Path::new("/")));
    if let Err(e) = std::fs::write(&file, text) {
        crate::log_error!("Unable to enable autostart: {e}");
    }
}

// ---- Firewall -----------------------------------------------------------------------------------

fn ufw_enabled() -> bool {
    std::fs::read_to_string("/etc/ufw/ufw.conf").is_ok_and(|s| s.lines().any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes")))
}

fn firewalld_running() -> bool {
    run_output("systemctl", &["is-active", "--quiet", "firewalld"], Duration::from_secs(3)).is_some_and(|(c, _)| c == 0)
}

/// Ubuntu ships ufw turned off, Fedora has firewalld on: a rule is needed only when one is active.
pub fn firewall_needed() -> bool {
    ufw_enabled() || firewalld_running()
}

/// Runs as root (pkexec padnook --setup-firewall N). Returns the exit code.
pub fn apply_firewall_rule(port: u16) -> i32 {
    let mut code = 0;
    let rule = format!("{port}/tcp");
    if ufw_enabled() {
        if !matches!(run_output("ufw", &["allow", &rule, "comment", "PadNook"], Duration::from_secs(20)), Some((0, _))) {
            code = 1;
        }
    }
    if firewalld_running() {
        let ok = matches!(run_output("firewall-cmd", &["--permanent", &format!("--add-port={rule}")], Duration::from_secs(20)), Some((0, _)))
            && matches!(run_output("firewall-cmd", &["--reload"], Duration::from_secs(20)), Some((0, _)));
        if !ok {
            code = 1;
        }
    }
    code
}

/// Asks for the administrator password (polkit) and adds the rule. True if done or not needed.
pub fn request_firewall_setup(port: u16) -> bool {
    if !firewall_needed() {
        return true;
    }
    let Some(pkexec) = which("pkexec") else { return false };
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    matches!(run_output(&pkexec.to_string_lossy(), &[&exe, "--setup-firewall", &port.to_string()], Duration::from_secs(300)), Some((0, _)))
}

// ---- Icons --------------------------------------------------------------------------------------

/// The icon of an app (.desktop file, program, or app name), file or folder, as a PNG.
pub fn program_icon_png(path: &str, size: u32) -> Option<Vec<u8>> {
    let p = Path::new(path);
    if path.ends_with(".desktop") {
        let e = desktop::entries().into_iter().find(|e| e.path == p).or_else(|| desktop::by_name(&normalize_app(path)))?;
        return desktop::entry_icon_png(&e, size);
    }
    if p.is_dir() {
        return desktop::named_icon_png(&["folder", "inode-directory"], size);
    }
    if p.is_file() && !unix::is_executable(p) {
        let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if ["png", "jpg", "jpeg", "svg"].contains(&ext.as_str()) {
            if let Some(png) = desktop::render_png(p, size) {
                return Some(png);
            }
        }
        return desktop::named_icon_png(&["text-x-generic", "application-octet-stream"], size);
    }
    let name = normalize_app(path);
    desktop::for_app(&name).and_then(|e| desktop::entry_icon_png(&e, size)).or_else(|| desktop::named_icon_png(&["application-x-executable", "application-x-generic"], size))
}

fn data_url(png: &[u8]) -> String {
    format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png))
}

static ICONS: LazyLock<Mutex<HashMap<String, Option<String>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Icon of an app by name ("firefox"), as a data URL.
pub fn app_icon_data_url(name: &str) -> Option<String> {
    let key = normalize_app(name);
    if let Some(v) = ICONS.lock().get(&key) {
        return v.clone();
    }
    let v = desktop::for_app(&key).and_then(|e| desktop::entry_icon_png(&e, 32)).map(|p| data_url(&p));
    ICONS.lock().insert(key, v.clone());
    v
}

// ---- Running programs ---------------------------------------------------------------------------

/// Running apps for the editor's picker: first the ones with a window, then those playing audio and,
/// with all = true, every other app of the user that has a desktop entry.
pub fn process_list(all: bool) -> Value {
    let audio: HashSet<String> = super::audio::list_session_apps().into_iter().collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let entry = |name: &str, path: Option<String>, title: Option<String>, window: bool| -> Value {
        let de = desktop::for_app(name);
        let mut o = JObj::new();
        o.insert("name".into(), json!(name));
        o.insert("desc".into(), json!(de.as_ref().map(|e| e.name.clone()).filter(|n| !n.is_empty())));
        o.insert("path".into(), json!(path));
        o.insert("icon".into(), json!(app_icon_data_url(name)));
        o.insert("titles".into(), json!(title.filter(|t| !t.is_empty()).into_iter().collect::<Vec<_>>()));
        o.insert("window".into(), json!(window));
        o.insert("audio".into(), json!(audio.contains(name)));
        Value::Object(o)
    };
    for (name, pid, title) in window::apps_with_windows() {
        if seen.insert(name.clone()) {
            out.push(entry(&name, process::path_of(pid), Some(title), true));
        }
    }
    let procs = if all || !audio.is_empty() { process::user_processes() } else { Vec::new() };
    let mut rest: Vec<(String, String)> = Vec::new();
    for (_, name, path) in procs {
        if seen.contains(&name) {
            continue;
        }
        let wanted = audio.contains(&name) || (all && desktop::for_app(&name).is_some_and(|e| !e.hidden));
        if wanted && seen.insert(name.clone()) {
            rest.push((name, path));
        }
    }
    rest.sort();
    for (name, path) in rest {
        out.push(entry(&name, Some(path), None, false));
    }
    Value::Array(out)
}
