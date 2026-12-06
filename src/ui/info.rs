//! "Collega un dispositivo" window: address, QR code and the 6-digit pairing code.

use super::{UiEvent, post, window_icon};
use crate::app::App;
use crate::tr;
use serde_json::{Value, json};
use std::net::Ipv4Addr;
use std::time::Instant;
use tao::dpi::LogicalSize;
use tao::event_loop::EventLoopWindowTarget;
use tao::window::{Theme, Window, WindowBuilder};
use wry::{WebContext, WebView, WebViewBuilder};

pub struct InfoWindow {
    pub window: Window,
    webview: WebView,
    ips: Vec<(Ipv4Addr, String)>,
    selected: usize,
}

/// LAN IPv4 addresses of this PC; the most likely Wi-Fi/Ethernet address comes first.
pub fn lan_addresses() -> Vec<(Ipv4Addr, String)> {
    let virt = regex::Regex::new("(?i)vEthernet|VirtualBox|VMware|Hyper-V|WSL|Bluetooth|TAP-|Tailscale|ZeroTier|Npcap|Loopback").unwrap();
    let mut list: Vec<(Ipv4Addr, String, bool)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(v4) if !v4.is_loopback() && crate::web::server::is_local(v4.into()) => {
                let preferred = !virt.is_match(&i.name) && v4.octets()[0] != 169;
                Some((v4, i.name.clone(), preferred))
            }
            _ => None,
        })
        .collect();
    list.sort_by_key(|(ip, _, pref)| (!*pref, ip.octets()[0] == 169));
    list.into_iter().map(|(ip, n, _)| (ip, n)).collect()
}

fn qr_svg(text: &str) -> String {
    use qrcode::render::svg;
    match qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M) {
        Ok(code) => code.render::<svg::Color>().quiet_zone(false).min_dimensions(248, 248).dark_color(svg::Color("#000")).light_color(svg::Color("#fff")).build(),
        Err(_) => String::new(),
    }
}

impl InfoWindow {
    pub fn open(target: &EventLoopWindowTarget<UiEvent>, ctx: &mut WebContext) -> Result<Self, String> {
        let window = WindowBuilder::new()
            .with_title(tr!("PadNook – Collega un dispositivo"))
            .with_inner_size(LogicalSize::new(380.0, 724.0))
            .with_resizable(false)
            .with_maximizable(false)
            .with_theme(Some(Theme::Dark))
            .with_window_icon(window_icon())
            .build(target)
            .map_err(|e| e.to_string())?;
        if let Some(m) = window.current_monitor() {
            let (ms, ws, p) = (m.size(), window.outer_size(), m.position());
            window.set_outer_position(tao::dpi::PhysicalPosition::new(p.x + (ms.width as i32 - ws.width as i32) / 2, p.y + (ms.height as i32 - ws.height as i32) / 2));
        }
        let webview = super::build_webview(WebViewBuilder::new_with_web_context(ctx)
            .with_html(include_str!("../../assets/info.html"))
            .with_background_color((15, 16, 18, 255))
            .with_devtools(cfg!(debug_assertions))
            .with_ipc_handler(|req| post(UiEvent::InfoMessage(req.body().clone())))
            , &window)
            .map_err(|e| e.to_string())?;
        Ok(Self { window, webview, ips: lan_addresses(), selected: 0 })
    }

    fn base_url(&self, port: u16) -> String {
        match self.ips.get(self.selected) {
            Some((ip, _)) => format!("http://{ip}:{port}"),
            None => format!("http://localhost:{port}"),
        }
    }

    pub fn render(&mut self, app: &App, force_new: bool, status: Option<String>) {
        let (code, expires) = app.pairing.tray_code(force_new);
        let url = self.base_url(app.port());
        let state = json!({
            "qr": qr_svg(&format!("{url}/#pair={code}")),
            "url": url,
            "code": code,
            "expiresInSec": expires.saturating_duration_since(Instant::now()).as_secs(),
            "status": status,
        });
        let _ = self.webview.evaluate_script(&format!("window.padnookRender({state})"));
    }

    /// Returns true when the page asked to open the editor.
    pub fn on_message(&mut self, app: &App, body: &str) -> bool {
        let Ok(m) = serde_json::from_str::<Value>(body) else { return false };
        match m.get("cmd").and_then(Value::as_str) {
            Some("ready") => {
                let strings = json!({
                    "title": tr!("Collega un dispositivo"),
                    "hint": tr!("Inquadra il QR code con la fotocamera di iPhone o iPad. Il dispositivo deve essere sulla stessa rete Wi-Fi del PC."),
                    "lNet": tr!("Rete"),
                    "lAddr": tr!("Indirizzo"),
                    "lCode": tr!("Codice di accoppiamento"),
                    "codeHint": tr!("Per l'app aggiunta alla schermata Home."),
                    "newCode": tr!("Nuovo codice"),
                    "copy": tr!("Copia indirizzo"),
                    "editor": tr!("Apri editor"),
                    "expiry": tr!("Valido ancora {0}:{1:D2} · si usa una sola volta"),
                });
                let mut ips: Vec<String> = self.ips.iter().map(|(ip, n)| format!("{ip}  ({n})")).collect();
                if ips.is_empty() {
                    ips.push(tr!("Nessuna rete locale trovata"));
                }
                let _ = self.webview.evaluate_script(&format!("window.padnookInit({strings}, {})", json!(ips)));
                self.render(app, false, None);
            }
            Some("size") => {
                // Fit the window to the page (the text length depends on the language).
                let w = m.get("w").and_then(Value::as_f64).unwrap_or(380.0);
                let h = m.get("h").and_then(Value::as_f64).unwrap_or(724.0);
                let _ = self.window.set_inner_size(LogicalSize::new(w, h));
            }
            Some("ip") => {
                self.selected = m.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                self.render(app, false, None);
            }
            Some("expired") => self.render(app, true, None),
            Some("newCode") => self.render(app, true, None),
            Some("copy") => {
                let url = self.base_url(app.port());
                let ok = arboard::Clipboard::new().and_then(|mut c| c.set_text(url)).is_ok();
                if ok {
                    let _ = self.webview.evaluate_script(&format!("window.padnookStatus({})", json!(tr!("Indirizzo copiato negli appunti."))));
                }
            }
            Some("editor") => return true,
            _ => {}
        }
        false
    }
}
