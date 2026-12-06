//! The PadNook extension for GNOME Shell (gnome-extension/): PadNook installs it in the user's
//! extensions folder and talks to it over the session bus. On GNOME (Wayland and X11) it provides key
//! and mouse input, the focused window, window commands, workspaces and screenshots.

use super::dbus;
use crate::util::AResult;
use crate::{log_error, log_info, tr};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const UUID: &str = "padnook@padnook.app";
const BUS: &str = "app.padnook.Shell";
const PATH: &str = "/app/padnook/Shell";
const FILES: &[(&str, &str)] = &[("metadata.json", include_str!("gnome-extension/metadata.json")), ("extension.js", include_str!("gnome-extension/extension.js"))];

/// True in a GNOME session (Ubuntu's included).
pub fn is_gnome() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|p| p.eq_ignore_ascii_case("gnome") || p.eq_ignore_ascii_case("ubuntu")))
}

static AVAILABLE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

/// The extension is running (checked at most every 5 s while it is missing).
pub fn available() -> bool {
    if !is_gnome() {
        return false;
    }
    let mut g = AVAILABLE.lock();
    if let Some((t, ok)) = *g {
        if ok || t.elapsed() < Duration::from_secs(5) {
            return ok;
        }
    }
    let ok = dbus::has_owner(BUS);
    *g = Some((Instant::now(), ok));
    ok
}

fn mark_gone() {
    *AVAILABLE.lock() = Some((Instant::now(), false));
}

/// Calls a method of the extension. Errors are user-facing.
pub fn call(method: &str, args: Value) -> AResult<Value> {
    let reply: String = dbus::call(false, BUS, PATH, BUS, "Call", &(method, args.to_string())).map_err(|e| {
        mark_gone();
        log_error!("GNOME extension call {method} failed: {e}");
        tr!("L'estensione PadNook per GNOME non risponde: esci e rientra nella sessione")
    })?;
    let v: Value = serde_json::from_str(&reply).map_err(|e| e.to_string())?;
    if v.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(v.get("value").cloned().unwrap_or(Value::Null))
    } else {
        let e = v.get("error").and_then(Value::as_str).unwrap_or("?").to_string();
        log_error!("GNOME extension {method}: {e}");
        Err(tr!("GNOME ha rifiutato il comando: {0}", e))
    }
}

pub fn call_ok(method: &str, args: Value) -> AResult<()> {
    call(method, args).map(|_| ())
}

fn ext_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".local/share")).join("gnome-shell/extensions").join(UUID)
}

/// Installs or updates the extension files and enables it. Returns a notice for the user when an
/// action of theirs is needed (log out and back in).
pub fn install() -> Option<(String, String)> {
    if !is_gnome() {
        return None;
    }
    let dir = ext_dir();
    let mut changed = false;
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log_error!("Unable to create {}: {e}", dir.display());
        return None;
    }
    for (name, content) in FILES {
        let path = dir.join(name);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(*content) {
            if let Err(e) = std::fs::write(&path, content) {
                log_error!("Unable to write {}: {e}", path.display());
                return None;
            }
            changed = true;
        }
    }
    let _ = super::super::unix::run_output("gnome-extensions", &["enable", UUID], Duration::from_secs(10));
    if changed {
        log_info!("GNOME extension installed/updated in {}", dir.display());
    }
    let disabled = super::super::unix::run_ok("gsettings", &["get", "org.gnome.shell", "disable-user-extensions"]).is_some_and(|s| s.trim() == "true");
    if disabled {
        return Some((
            tr!("PadNook: estensioni di GNOME disattivate"),
            tr!("Attiva le estensioni nell'app «Estensioni» e poi esci e rientra: servono a PadNook per tasti, mouse e finestre."),
        ));
    }
    // GNOME Shell loads new or updated extensions only at login.
    std::thread::sleep(Duration::from_millis(500));
    *AVAILABLE.lock() = None;
    if available() && !changed {
        return None;
    }
    if available() {
        // Running an older copy: the new files take effect at the next login.
        let v = call("version", json!({})).ok().and_then(|v| v.as_u64()).unwrap_or(0);
        if v >= 1 {
            return None;
        }
    }
    Some((
        tr!("PadNook: esci e rientra nella sessione"),
        tr!("Per usare tasti, mouse e finestre su GNOME, PadNook ha installato la sua estensione: si attiva dopo che esci e rientri."),
    ))
}

/// Waits for the extension's FocusChanged signal on its own thread and calls f for each one.
/// Returns false if the subscription could not be made.
pub fn watch_focus(f: impl Fn() + Send + 'static) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("gnome-focus".into()).spawn(move || {
        use futures_util::StreamExt;
        let result = zbus::block_on(async {
            let conn = zbus::Connection::session().await?;
            let rule = format!("type='signal',interface='{BUS}',member='FocusChanged'");
            let mut stream = zbus::MessageStream::for_match_rule(rule.as_str(), &conn, None).await?;
            let _ = tx.send(true);
            while let Some(m) = stream.next().await {
                if m.is_ok() {
                    f();
                }
            }
            Ok::<(), zbus::Error>(())
        });
        if let Err(e) = result {
            log_error!("GNOME focus watch failed: {e}");
            let _ = tx.send(false);
        }
    });
    spawned.is_ok() && rx.recv_timeout(Duration::from_secs(3)).unwrap_or(false)
}
