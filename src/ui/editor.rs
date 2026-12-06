//! Editor window: the webapp in a webview window, with a small bridge that mimics the C# host
//! (window.__padnookDesktop + chrome.webview messages) so the webapp runs unchanged on every OS.

use super::{UiEvent, open_url, post, window_icon};
use crate::tr;
use crate::web::hub::DESKTOP_KEY;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tao::dpi::LogicalSize;
use tao::event_loop::EventLoopWindowTarget;
use tao::window::{Theme, Window, WindowBuilder};
use wry::{DragDropEvent, NewWindowResponse, WebContext, WebView, WebViewBuilder};

pub struct Editor {
    pub window: Window,
    pub webview: WebView,
}

/// Paths of the last drop on the window (the page asks for them right after its own drop event).
static LAST_DROP: Mutex<Option<(Instant, Vec<PathBuf>)>> = Mutex::new(None);

fn bridge_script(origin: &str) -> String {
    format!(
        r#"(function () {{
  if (location.origin !== '{origin}') return;
  window.__padnookDesktop = {{ key: '{key}' }};
  // WebView2 (Windows) has chrome.webview; WKWebView (macOS) and WebKitGTK (Linux) only have wry's window.ipc,
  // which may be defined after this script runs, so it is looked up on each send.
  const native = window.chrome && window.chrome.webview;
  const send = native
    ? native.postMessage.bind(native)
    : (s) => window.ipc && window.ipc.postMessage(s);
  const listeners = [];
  const bridge = {{
    postMessage: (m) => send(typeof m === 'string' ? m : JSON.stringify({{ __pn: m }})),
    postMessageWithAdditionalObjects: (m) => send(JSON.stringify({{ __pn: m }})),
    addEventListener: (type, fn) => {{ if (type === 'message') listeners.push(fn); }},
    removeEventListener: (type, fn) => {{ const i = listeners.indexOf(fn); if (i >= 0) listeners.splice(i, 1); }},
  }};
  window.__padnookDeliver = (data) => listeners.forEach((fn) => {{ try {{ fn({{ data }}); }} catch (e) {{ console.error(e); }} }});
  try {{ Object.defineProperty(window.chrome, 'webview', {{ value: bridge, configurable: true }}); }}
  catch (e) {{ window.chrome = Object.assign({{}}, window.chrome, {{ webview: bridge }}); }}
}})();"#,
        key = *DESKTOP_KEY
    )
}

impl Editor {
    pub fn open(target: &EventLoopWindowTarget<UiEvent>, ctx: &mut WebContext, port: u16) -> Result<Self, String> {
        let origin = format!("http://localhost:{port}");
        let (w, h) = target
            .primary_monitor()
            .map(|m| {
                let s = m.size().to_logical::<f64>(m.scale_factor());
                ((s.width * 0.9).min(1480.0), (s.height * 0.9).min(940.0))
            })
            .unwrap_or((1280.0, 820.0));
        let window = WindowBuilder::new()
            .with_title("PadNook – Editor")
            .with_inner_size(LogicalSize::new(w, h))
            .with_min_inner_size(LogicalSize::new(900.0, 600.0))
            .with_theme(Some(Theme::Dark))
            .with_window_icon(window_icon())
            .build(target)
            .map_err(|e| e.to_string())?;
        center(&window);

        let nav_origin = origin.clone();
        let ipc_origin = origin.clone();
        let webview = super::build_webview(WebViewBuilder::new_with_web_context(ctx)
            .with_url(format!("{origin}/?desktop=1"))
            .with_background_color((14, 15, 19, 255))
            .with_devtools(cfg!(debug_assertions))
            .with_initialization_script_for_main_only(bridge_script(&origin), true)
            .with_navigation_handler(move |url| {
                if url == nav_origin || url.starts_with(&format!("{nav_origin}/")) {
                    return true;
                }
                open_external(&url);
                false
            })
            .with_new_window_req_handler(|url, _| {
                open_external(&url);
                NewWindowResponse::Deny
            })
            .with_ipc_handler(move |req| {
                let url = req.uri().to_string();
                if !url.starts_with(&ipc_origin) {
                    return;
                }
                on_message(req.body());
            })
            .with_drag_drop_handler(|e| {
                if let DragDropEvent::Drop { paths, .. } = e {
                    *LAST_DROP.lock() = Some((Instant::now(), paths));
                }
                false // the page still gets its own drop event
            })
            , &window)
            .map_err(|e| e.to_string())?;
        Ok(Self { window, webview })
    }

    pub fn reply(&self, id: i64, result: Value) {
        let msg = json!({ "id": id, "result": result });
        let _ = self.webview.evaluate_script(&format!("window.__padnookDeliver && window.__padnookDeliver({msg})"));
    }
}

fn center(window: &Window) {
    if let Some(m) = window.current_monitor() {
        let ms = m.size();
        let ws = window.outer_size();
        let p = m.position();
        window.set_outer_position(tao::dpi::PhysicalPosition::new(
            p.x + (ms.width as i32 - ws.width as i32) / 2,
            p.y + (ms.height as i32 - ws.height as i32) / 2,
        ));
    }
}

fn open_external(url: &str) {
    let l = url.to_lowercase();
    if l.starts_with("http://") || l.starts_with("https://") {
        open_url(url);
    }
}

/// Bridge: {__pn: {id, cmd, ...}} -> {id, result}
fn on_message(body: &str) {
    let Ok(v) = serde_json::from_str::<Value>(body) else { return };
    let Some(m) = v.get("__pn") else { return };
    let Some(id) = m.get("id").and_then(Value::as_i64) else { return };
    match m.get("cmd").and_then(Value::as_str) {
        Some("browse") => post(UiEvent::EditorBrowse {
            id,
            kind: m.get("kind").and_then(Value::as_str).unwrap_or("file").to_string(),
            current: m.get("current").and_then(Value::as_str).unwrap_or("").to_string(),
        }),
        Some("dropPaths") => {
            // The native drop and the page's drop event arrive in either order: wait briefly.
            std::thread::spawn(move || {
                let start = Instant::now();
                let paths = loop {
                    let got = LAST_DROP.lock().as_ref().filter(|(t, _)| t.elapsed() < Duration::from_secs(3)).map(|(_, p)| p.clone());
                    if let Some(p) = got {
                        *LAST_DROP.lock() = None;
                        break p;
                    }
                    if start.elapsed() > Duration::from_millis(800) {
                        break Vec::new();
                    }
                    std::thread::sleep(Duration::from_millis(20));
                };
                let list: Vec<String> = paths.iter().map(|p| p.to_string_lossy().to_string()).collect();
                let msg = json!({ "id": id, "result": list });
                post(UiEvent::EditorScript(format!("window.__padnookDeliver && window.__padnookDeliver({msg})")));
            });
        }
        _ => {
            let msg = json!({ "id": id, "result": Value::Null });
            post(UiEvent::EditorScript(format!("window.__padnookDeliver && window.__padnookDeliver({msg})")));
        }
    }
}

/// The system "Open" / folder dialog, modal to the editor window.
pub fn browse(parent: &Window, kind: &str, current: &str) -> Option<String> {
    let current = crate::util::expand_env(current.trim().trim_matches('"'));
    let cur = Path::new(&current);
    if kind == "folder" {
        let mut d = rfd::FileDialog::new().set_title(tr!("Scegli una cartella")).set_parent(parent);
        if cur.is_dir() {
            d = d.set_directory(cur);
        }
        return d.pick_folder().map(|p| p.to_string_lossy().to_string());
    }
    let title = match kind {
        "program" => tr!("Scegli un programma o un file"),
        "sound" => tr!("Scegli un suono"),
        "plugin" => tr!("Scegli un plugin da installare"),
        _ => tr!("Scegli un file"),
    };
    let mut d = rfd::FileDialog::new().set_title(title).set_parent(parent);
    match kind {
        "program" if cfg!(windows) => d = d.add_filter(tr!("Programmi e collegamenti"), &["exe", "lnk", "bat", "cmd", "ps1", "url"]),
        "program" if cfg!(target_os = "macos") => d = d.add_filter(tr!("App e script"), &["app", "command", "sh", "py", "scpt"]),
        "program" => d = d.add_filter(tr!("App e script"), &["desktop", "sh", "py", "AppImage"]),
        "sound" => d = d.add_filter("Audio", &["wav", "mp3", "ogg", "flac", "m4a", "wma"]),
        "plugin" => d = d.add_filter(tr!("Plugin di PadNook"), &["pdk"]),
        _ => {}
    }
    d = d.add_filter(tr!("Tutti i file"), &["*"]);
    if cur.is_file() {
        if let Some(dir) = cur.parent() {
            d = d.set_directory(dir);
        }
        if let Some(n) = cur.file_name() {
            d = d.set_file_name(n.to_string_lossy());
        }
    } else if cur.is_dir() {
        d = d.set_directory(cur);
    } else if kind == "program" {
        let start = if cfg!(windows) {
            std::env::var("ProgramFiles").ok()
        } else if cfg!(target_os = "macos") {
            Some("/Applications".to_string())
        } else {
            Some("/usr/share/applications".to_string())
        };
        if let Some(dir) = start.filter(|d| Path::new(d).is_dir()) {
            d = d.set_directory(dir);
        }
    }
    let _ = Arc::new(()); // keep imports minimal across platforms
    d.pick_file().map(|p| p.to_string_lossy().to_string())
}
