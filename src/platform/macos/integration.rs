//! Credentials (key in the Keychain), start at login (LaunchAgent), app icons and the running-app
//! list for the editor.

use super::ffi::*;
use super::system::find_app_bundle;
use super::window::{apps_with_windows, running_apps};
use crate::platform::unix::{self, decode_key, run_ok};
use crate::util::JObj;
use base64::Engine;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub use unix::{SECRET_PREFIX, SingleInstance};

/// No COM on macOS.
pub fn com_init() {}

// ---- Credentials --------------------------------------------------------------------------------

// The same Keychain entry as the classic PadNook for Mac, so its saved credentials still open.
const SERVICE: &str = "PadNook";
const ACCOUNT: &str = "secrets-key";

/// Read through /usr/bin/security: app updates (new ad-hoc signature) don't make the Keychain ask again.
fn keychain(new: &[u8; 32]) -> Option<[u8; 32]> {
    let find = || run_ok("/usr/bin/security", &["find-generic-password", "-s", SERVICE, "-a", ACCOUNT, "-w"]).and_then(|s| decode_key(&s));
    if let Some(k) = find() {
        return Some(k);
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(new);
    run_ok("/usr/bin/security", &["add-generic-password", "-U", "-s", SERVICE, "-a", ACCOUNT, "-l", "PadNook", "-w", &b64])?;
    find()
}

pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
    unix::protect_with(&unix::secrets_key(keychain), data)
}

pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    unix::unprotect_with(&unix::secrets_key(keychain), data)
}

// ---- Start at login -----------------------------------------------------------------------------

const AGENT: &str = "app.padnook.rs";

fn agent_file() -> PathBuf {
    dirs::home_dir().unwrap_or_default().join("Library/LaunchAgents").join(format!("{AGENT}.plist"))
}

fn exe_path() -> String {
    std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_default()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn autostart_enabled() -> bool {
    std::fs::read_to_string(agent_file()).is_ok_and(|s| s.contains(&xml_escape(&exe_path())))
}

pub fn set_autostart(enabled: bool) {
    let file = agent_file();
    if !enabled {
        let _ = std::fs::remove_file(&file);
        return;
    }
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{AGENT}</string>
  <key>ProgramArguments</key>
  <array><string>{}</string><string>--autostart</string></array>
  <key>RunAtLoad</key><true/>
  <key>ProcessType</key><string>Interactive</string>
</dict>
</plist>
"#,
        xml_escape(&exe_path())
    );
    let _ = std::fs::create_dir_all(file.parent().unwrap_or(Path::new("/")));
    if let Err(e) = std::fs::write(&file, plist) {
        crate::log_error!("Unable to enable autostart: {e}");
    }
}

// ---- Firewall -----------------------------------------------------------------------------------

/// The macOS application firewall asks the user by itself the first time: nothing to set up.
pub fn firewall_needed() -> bool {
    false
}

pub fn apply_firewall_rule(_port: u16) -> i32 {
    0
}

pub fn request_firewall_setup(_port: u16) -> bool {
    true
}

// ---- Icons --------------------------------------------------------------------------------------

/// The Finder icon of a file, folder or app, as a PNG of size×size points.
pub fn program_icon_png(path: &str, size: u32) -> Option<Vec<u8>> {
    if !Path::new(path).exists() {
        return None;
    }
    pool(|| {
        let ws = send(class("NSWorkspace"), "sharedWorkspace");
        let img = send1(ws, "iconForFile:", nsstring(path));
        if img.is_null() {
            return None;
        }
        let sz = CGSize { width: size as f64, height: size as f64 };
        msg!(img, "setSize:", sz => CGSize; ());
        let cg = msg!(img, "CGImageForProposedRect:context:hints:", std::ptr::null_mut() => Id, std::ptr::null_mut() => Id, std::ptr::null_mut() => Id; Id);
        if cg.is_null() {
            return None;
        }
        let rep = send1(send(class("NSBitmapImageRep"), "alloc"), "initWithCGImage:", cg);
        if rep.is_null() {
            return None;
        }
        let props = send(class("NSDictionary"), "dictionary");
        let data = msg!(rep, "representationUsingType:properties:", 4usize => usize, props => Id; Id); // PNG
        let out = if data.is_null() {
            None
        } else {
            let len = msg!(data, "length"; usize);
            let bytes = msg!(data, "bytes"; *const c_void) as *const u8;
            (!bytes.is_null()).then(|| unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec())
        };
        send(rep, "release");
        out
    })
}

fn data_url(png: &[u8]) -> String {
    format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png))
}

static ICONS: LazyLock<Mutex<HashMap<String, Option<String>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn icon_for_path(path: &str) -> Option<String> {
    if let Some(v) = ICONS.lock().get(path) {
        return v.clone();
    }
    let v = program_icon_png(path, 32).map(|p| data_url(&p));
    ICONS.lock().insert(path.to_string(), v.clone());
    v
}

/// Icon of a running app by name ("google chrome"), as a data URL.
pub fn app_icon_data_url(name: &str) -> Option<String> {
    let target = crate::platform::normalize_app(name);
    let bundle = running_apps().into_iter().find(|(n, _, _)| *n == target).map(|(_, _, b)| b).or_else(|| find_app_bundle(name))?;
    icon_for_path(&bundle)
}

// ---- Running programs ---------------------------------------------------------------------------

/// Running apps for the editor's picker: first the ones with a window, then (all = true) every other app.
pub fn process_list(all: bool) -> Value {
    let running: HashMap<String, String> = running_apps().into_iter().map(|(n, _, b)| (n, b)).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let entry = |name: &str, bundle: Option<&String>, window: bool| -> Value {
        let mut o = JObj::new();
        o.insert("name".into(), json!(name));
        o.insert("desc".into(), json!(bundle.map(|b| Path::new(b).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default())));
        o.insert("path".into(), json!(bundle));
        o.insert("icon".into(), json!(bundle.and_then(|b| icon_for_path(b))));
        o.insert("titles".into(), json!([]));
        o.insert("window".into(), json!(window));
        o.insert("audio".into(), json!(false));
        Value::Object(o)
    };
    for (name, pid) in apps_with_windows() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let bundle = running.get(&name).cloned().or_else(|| path_of_pid(pid).and_then(|p| bundle_of(&p)));
        out.push(entry(&name, bundle.as_ref(), true));
    }
    if all {
        let mut rest: Vec<(&String, &String)> = running.iter().filter(|(n, _)| !seen.contains(*n)).collect();
        rest.sort_by(|a, b| a.0.cmp(b.0));
        for (name, bundle) in rest {
            out.push(entry(name, Some(bundle), false));
        }
    }
    Value::Array(out)
}
