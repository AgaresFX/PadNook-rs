//! "Update available" window: icon, new version, release notes and Skip / Later / Update now.

use super::{UiEvent, post, window_icon};
use crate::core::updater::ReleaseInfo;
use crate::tr;
use base64::Engine;
use serde_json::{Value, json};
use tao::dpi::LogicalSize;
use tao::event_loop::EventLoopWindowTarget;
use tao::window::{Theme, Window, WindowBuilder};
use wry::{WebContext, WebView, WebViewBuilder};

pub struct UpdateWindow {
    pub window: Window,
    webview: WebView,
    pub info: ReleaseInfo,
    /// Download in progress: the window cannot be closed from the page.
    pub busy: bool,
}

/// What the page asked for.
pub enum Action {
    None,
    Skip,
    Later,
    Install,
}

/// True when this copy installs the update itself (installed copy on Windows); otherwise it opens the release page.
pub fn installs_in_place() -> bool {
    cfg!(windows) && crate::install::is_installed_copy()
}

impl UpdateWindow {
    pub fn open(target: &EventLoopWindowTarget<UiEvent>, ctx: &mut WebContext, info: ReleaseInfo) -> Result<Self, String> {
        let window = WindowBuilder::new()
            .with_title(tr!("Aggiornamento di PadNook"))
            .with_inner_size(LogicalSize::new(480.0, 520.0))
            .with_resizable(false)
            .with_maximizable(false)
            .with_minimizable(false)
            .with_theme(Some(Theme::Dark))
            .with_window_icon(window_icon())
            .build(target)
            .map_err(|e| e.to_string())?;
        center(&window);
        let webview = super::build_webview(
            WebViewBuilder::new_with_web_context(ctx)
                .with_html(include_str!("../../assets/update.html"))
                .with_background_color((15, 16, 18, 255))
                .with_devtools(cfg!(debug_assertions))
                .with_ipc_handler(|req| post(UiEvent::UpdateMessage(req.body().clone()))),
            &window,
        )
        .map_err(|e| e.to_string())?;
        Ok(Self { window, webview, info, busy: false })
    }

    pub fn focus(&self) {
        self.window.set_minimized(false);
        self.window.set_focus();
    }

    pub fn on_message(&mut self, body: &str) -> Action {
        let Ok(m) = serde_json::from_str::<Value>(body) else { return Action::None };
        match m.get("cmd").and_then(Value::as_str) {
            Some("ready") => {
                let icon = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(include_bytes!("../../assets/padnook-icon.png")));
                let strings = json!({
                    "icon": icon,
                    "title": tr!("PadNook {0} è disponibile", self.info.version),
                    "current": tr!("Hai la versione {0}", env!("CARGO_PKG_VERSION")),
                    "whatsNew": tr!("Novità"),
                    "notes": self.info.notes,
                    "noNotes": tr!("Nessuna nota per questa versione."),
                    "skip": tr!("Salta questa versione"),
                    "later": tr!("Più tardi"),
                    "install": if installs_in_place() { tr!("Aggiorna ora") } else { tr!("Scarica") },
                    "retry": tr!("Riprova"),
                });
                let _ = self.webview.evaluate_script(&format!("window.padnookInit({strings})"));
                Action::None
            }
            Some("size") => {
                let w = m.get("w").and_then(Value::as_f64).unwrap_or(480.0);
                let h = m.get("h").and_then(Value::as_f64).unwrap_or(520.0);
                let _ = self.window.set_inner_size(LogicalSize::new(w, h));
                Action::None
            }
            Some("open") => {
                if let Some(url) = m.get("url").and_then(Value::as_str).filter(|u| u.starts_with("https://")) {
                    super::open_url(url);
                }
                Action::None
            }
            Some("skip") if !self.busy => Action::Skip,
            Some("later") if !self.busy => Action::Later,
            Some("install") if !self.busy => Action::Install,
            _ => Action::None,
        }
    }

    pub fn set_busy(&mut self) {
        self.busy = true;
        let text = json!(tr!("Download e verifica della versione {0}…", self.info.version));
        let _ = self.webview.evaluate_script(&format!("window.padnookBusy({text})"));
    }

    pub fn set_error(&mut self, e: &str) {
        self.busy = false;
        let text = json!(tr!("Aggiornamento non riuscito: {0}", e));
        let _ = self.webview.evaluate_script(&format!("window.padnookError({text})"));
    }
}

fn center(window: &Window) {
    if let Some(m) = window.current_monitor() {
        let (ms, ws, p) = (m.size(), window.outer_size(), m.position());
        window.set_outer_position(tao::dpi::PhysicalPosition::new(p.x + (ms.width as i32 - ws.width as i32) / 2, p.y + (ms.height as i32 - ws.height as i32) / 3));
    }
}
