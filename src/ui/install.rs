//! "Installa PadNook" window (Windows), shown before the app starts when the exe runs from outside
//! the install folder. It has its own short event loop; the app's loop is created after it closes.

use super::window_icon;
use crate::tr;
use base64::Engine;
use serde_json::{Value, json};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::window::{Theme, WindowBuilder};
use wry::{WebContext, WebViewBuilder};

pub enum Choice {
    /// Installed and the installed copy started: this one exits.
    Installed,
    Portable,
    Cancel,
}

enum Ev {
    Ipc(String),
    Done(Result<(), String>),
}

pub struct Texts {
    pub installed_version: Option<String>,
    pub folder: String,
    /// Started by PadNook-Setup.exe: running without installing makes no sense from a temp folder.
    pub setup: bool,
}

/// Shows the window and waits for the choice (None: the window could not be shown). install runs off the UI thread.
pub fn run(texts: Texts, install: fn() -> Result<(), String>) -> Option<Choice> {
    let mut event_loop = EventLoopBuilder::<Ev>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let ipc_proxy = proxy.clone();
    let window = match WindowBuilder::new()
        .with_title("PadNook")
        .with_inner_size(LogicalSize::new(480.0, 520.0))
        .with_resizable(false)
        .with_maximizable(false)
        .with_minimizable(false)
        .with_theme(Some(Theme::Dark))
        .with_window_icon(window_icon())
        .build(&event_loop)
    {
        Ok(w) => w,
        Err(_) => return None,
    };
    if let Some(m) = window.current_monitor() {
        let (ms, ws, p) = (m.size(), window.outer_size(), m.position());
        window.set_outer_position(tao::dpi::PhysicalPosition::new(p.x + (ms.width as i32 - ws.width as i32) / 2, p.y + (ms.height as i32 - ws.height as i32) / 3));
    }
    window.set_focus();
    // WebView2 data in the temp folder: nothing is left next to the downloaded exe.
    let mut ctx = WebContext::new(Some(std::env::temp_dir().join("PadNook-rs-setup")));
    let webview = match super::build_webview(
        WebViewBuilder::new_with_web_context(&mut ctx)
            .with_html(include_str!("../../assets/install.html"))
            .with_background_color((15, 16, 18, 255))
            .with_devtools(cfg!(debug_assertions))
            .with_ipc_handler(move |req| {
                let _ = ipc_proxy.send_event(Ev::Ipc(req.body().clone()));
            }),
        &window,
    ) {
        Ok(w) => w,
        // No WebView2: the caller asks with a plain dialog.
        Err(_) => return None,
    };

    let mut choice = Choice::Cancel;
    let mut busy = false;
    event_loop.run_return(|event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } if !busy => *flow = ControlFlow::Exit,
            Event::UserEvent(Ev::Done(Ok(()))) => {
                choice = Choice::Installed;
                *flow = ControlFlow::Exit;
            }
            Event::UserEvent(Ev::Done(Err(e))) => {
                busy = false;
                let text = json!(tr!("Installazione non riuscita: {0}", e));
                let _ = webview.evaluate_script(&format!("window.padnookError({text})"));
            }
            Event::UserEvent(Ev::Ipc(body)) => {
                let Ok(m) = serde_json::from_str::<Value>(&body) else { return };
                match m.get("cmd").and_then(Value::as_str) {
                    Some("ready") => {
                        let _ = webview.evaluate_script(&format!("window.padnookInit({})", strings(&texts)));
                    }
                    Some("size") => {
                        let w = m.get("w").and_then(Value::as_f64).unwrap_or(480.0);
                        let h = m.get("h").and_then(Value::as_f64).unwrap_or(520.0);
                        window.set_inner_size(LogicalSize::new(w, h));
                    }
                    Some("install") if !busy => {
                        busy = true;
                        let text = json!(tr!("Installazione in corso…"));
                        let _ = webview.evaluate_script(&format!("window.padnookBusy({text})"));
                        let p = proxy.clone();
                        std::thread::spawn(move || {
                            let _ = p.send_event(Ev::Done(install()));
                        });
                    }
                    Some("portable") if !busy => {
                        choice = Choice::Portable;
                        *flow = ControlFlow::Exit;
                    }
                    Some("cancel") if !busy => *flow = ControlFlow::Exit,
                    _ => {}
                }
            }
            _ => {}
        }
    });
    drop(webview);
    drop(window);
    Some(choice)
}

fn strings(t: &Texts) -> Value {
    let icon = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(include_bytes!("../../assets/padnook-icon.png")));
    let this = env!("CARGO_PKG_VERSION");
    let (title, sub, install) = match &t.installed_version {
        Some(v) if v == this => (tr!("Reinstallare PadNook?"), tr!("La versione {0} è già installata", v), tr!("Reinstalla")),
        Some(v) => (tr!("Aggiornare PadNook?"), tr!("Installata: {0} · questa copia: {1}", v, this), tr!("Aggiorna")),
        None => (tr!("Installare PadNook?"), tr!("Versione {0}", this), tr!("Installa")),
    };
    json!({
        "icon": icon,
        "title": title,
        "sub": sub,
        "lFolder": tr!("Cartella"),
        "path": t.folder,
        "points": [
            tr!("Collegamento nel menu Start e voce in Impostazioni → App per disinstallarlo"),
            tr!("Si avvia con Windows e resta nell'area di notifica"),
            tr!("Si aggiorna da solo dalle release di GitHub"),
            tr!("Non servono permessi di amministratore"),
        ],
        "keep": tr!("Tasti, impostazioni e dispositivi associati restano quelli che hai già."),
        "portable": if t.setup { String::new() } else { tr!("Avvia senza installare") },
        "cancel": tr!("Annulla"),
        "install": install,
        "retry": tr!("Riprova"),
    })
}
