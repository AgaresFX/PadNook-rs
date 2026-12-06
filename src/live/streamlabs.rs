//! Streamlabs account: Socket API (socket.io v2 over WebSocket, events like donations, follows, bits)
//! and the v2.0 REST API (custom alerts). Tokens are pasted by the user and kept in the secret store.
//! Live sources: streamlabs.conn, streamlabs.last:donation|event, streamlabs.total.

use super::events::StreamEvent;
use super::{LiveService, v};
use crate::core::config::ConfigStore;
use crate::core::secrets::SecretStore;
use crate::core::templating::{Escape, Templating};
use crate::util::{AResult, Event, JsonExt};
use crate::tr;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

const SOCKET_SECRET: &str = "__streamlabs.socket";
const ACCESS_SECRET: &str = "__streamlabs.access";
const ALERT_TYPES: &[&str] = &["follow", "subscription", "donation", "host"];

fn dev_url(name: &str) -> Option<String> {
    if std::env::var("PADNOOK_DEV").as_deref() != Ok("1") {
        return None;
    }
    std::env::var(name).ok().filter(|u| !u.is_empty()).map(|u| u.trim_end_matches('/').to_string())
}
fn socket_base() -> String {
    dev_url("PADNOOK_DEV_STREAMLABS_SOCKET").unwrap_or_else(|| "wss://sockets.streamlabs.com".into())
}
fn api_base() -> String {
    dev_url("PADNOOK_DEV_STREAMLABS_API").unwrap_or_else(|| "https://streamlabs.com/api/v2.0".into())
}

pub struct Streamlabs {
    config: Arc<ConfigStore>,
    secrets: Arc<SecretStore>,
    live: Arc<LiveService>,
    http: reqwest::Client,
    task: Mutex<Option<JoinHandle<()>>>,
    connected: AtomicBool,
    error: Mutex<Option<String>>,
    total: Mutex<(f64, Option<String>)>,
    pub events: Event<StreamEvent>,
}

impl Streamlabs {
    pub fn new(config: Arc<ConfigStore>, secrets: Arc<SecretStore>, live: Arc<LiveService>) -> Arc<Self> {
        Arc::new(Self {
            config,
            secrets,
            live,
            http: reqwest::Client::builder().timeout(Duration::from_secs(15)).build().unwrap_or_default(),
            task: Mutex::new(None),
            connected: AtomicBool::new(false),
            error: Mutex::new(None),
            total: Mutex::new((0.0, None)),
            events: Event::default(),
        })
    }

    fn settings(&self) -> Value {
        let s = self.config.setting("streamlabs");
        if s.is_object() { s } else { json!({}) }
    }

    pub fn rules(&self) -> Vec<Value> {
        self.settings().arr("rules").cloned().unwrap_or_default()
    }

    fn enabled(&self) -> bool {
        self.settings().bool_("enabled").unwrap_or(true)
    }

    pub fn update(self: &Arc<Self>, msg: &Value) {
        let mut reconnect = false;
        if let Some(st) = msg.s("socketToken").map(str::trim).filter(|s| !s.is_empty()) {
            let _ = self.secrets.set(SOCKET_SECRET, st);
            reconnect = true;
        }
        if let Some(at) = msg.s("accessToken").map(str::trim).filter(|s| !s.is_empty()) {
            let _ = self.secrets.set(ACCESS_SECRET, at);
        }
        if msg.bool_("clearTokens") == Some(true) {
            reconnect = true;
            self.secrets.delete(SOCKET_SECRET);
            self.secrets.delete(ACCESS_SECRET);
        }
        let rules = msg.get("rules").filter(|r| r.is_array()).cloned();
        let enabled = msg.bool_("enabled");
        if enabled.is_some() {
            reconnect = true;
        }
        self.config.update_settings(|s| {
            let mut o = s.get("streamlabs").and_then(Value::as_object).cloned().unwrap_or_default();
            if let Some(r) = rules {
                o.insert("rules".into(), r);
            }
            if let Some(e) = enabled {
                o.insert("enabled".into(), json!(e));
            }
            s.insert("streamlabs".into(), Value::Object(o));
        });
        if reconnect {
            // Rules or the Access Token only: the socket stays connected.
            if let Some(t) = self.task.lock().take() {
                t.abort();
            }
            self.connected.store(false, Ordering::SeqCst);
            self.start();
        }
    }

    pub fn info(&self) -> Value {
        json!({
            "enabled": self.enabled(),
            "hasSocketToken": self.secrets.has(SOCKET_SECRET),
            "hasAccessToken": self.secrets.has(ACCESS_SECRET),
            "connected": self.connected.load(Ordering::SeqCst),
            "error": self.error.lock().clone(),
            "rules": self.settings().get("rules").cloned().unwrap_or(json!([])),
        })
    }

    pub fn start(self: &Arc<Self>) {
        let mut g = self.task.lock();
        if g.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let me = self.clone();
        *g = Some(tokio::spawn(async move { me.main_loop().await }));
    }

    async fn main_loop(self: Arc<Self>) {
        self.publish_saved();
        let mut backoff = 2u64;
        loop {
            let token = self.secrets.get(SOCKET_SECRET);
            let Some(token) = token.filter(|_| self.enabled()) else {
                self.connected.store(false, Ordering::SeqCst);
                let text = if self.secrets.has(SOCKET_SECRET) { tr!("Disattivato") } else { tr!("Token mancante") };
                self.live.publish("streamlabs.conn", v(text).state(false).j());
                return; // update() starts it again
            };
            let started = Instant::now();
            if let Err(e) = self.run(&token).await {
                *self.error.lock() = Some(e);
            }
            self.connected.store(false, Ordering::SeqCst);
            let mut val = v(tr!("Non connesso")).state(false);
            if let Some(e) = self.error.lock().clone() {
                val = val.sub(e);
            }
            self.live.publish("streamlabs.conn", val.j());
            if started.elapsed() > Duration::from_secs(120) {
                backoff = 2;
            }
            tokio::time::sleep(Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(120);
        }
    }

    /// Engine.IO v3 / socket.io v2 over a plain WebSocket: "0{open}", "40", "2"/"3" ping-pong, "42[event,data]".
    async fn run(self: &Arc<Self>, token: &str) -> AResult<()> {
        let lost = || tr!("Connessione a Streamlabs persa, riconnessione…");
        let url = format!("{}/socket.io/?token={}&EIO=3&transport=websocket", socket_base(), urlencoding::encode(token));
        let (ws, _) = tokio_tungstenite::connect_async(url).await.map_err(|_| lost())?;
        let (mut sink, mut stream) = ws.split();
        let mut ping_interval = 25_000u64;
        let mut ping_timeout = 60_000u64;
        let mut next_ping: Option<Instant> = None;
        loop {
            let wait = Duration::from_millis(ping_interval + ping_timeout);
            let until_ping = next_ping.map(|p| p.saturating_duration_since(Instant::now())).unwrap_or(wait);
            let msg = tokio::select! {
                m = tokio::time::timeout(wait, stream.next()) => m,
                _ = tokio::time::sleep(until_ping), if next_ping.is_some() => {
                    sink.send(Message::text("2")).await.map_err(|_| lost())?;
                    next_ping = Some(Instant::now() + Duration::from_millis(ping_interval));
                    continue;
                }
            };
            let text = match msg {
                Ok(Some(Ok(Message::Text(t)))) => t.to_string(),
                Ok(Some(Ok(Message::Ping(p)))) => {
                    let _ = sink.send(Message::Pong(p)).await;
                    continue;
                }
                Ok(Some(Ok(Message::Close(_)))) | Ok(None) | Ok(Some(Err(_))) | Err(_) => return Err(lost()),
                Ok(Some(Ok(_))) => continue,
            };
            if text.is_empty() {
                continue;
            }
            match text.as_bytes()[0] {
                b'0' => {
                    let open: Value = serde_json::from_str(&text[1..]).unwrap_or(Value::Null);
                    ping_interval = open.int("pingInterval").unwrap_or(ping_interval as i64).max(1000) as u64;
                    ping_timeout = open.int("pingTimeout").unwrap_or(ping_timeout as i64).max(1000) as u64;
                    next_ping = Some(Instant::now() + Duration::from_millis(ping_interval));
                }
                b'4' => {
                    if text.starts_with("40") {
                        self.connected.store(true, Ordering::SeqCst);
                        *self.error.lock() = None;
                        self.live.publish("streamlabs.conn", v(tr!("Connesso")).state(true).j());
                    } else if text.starts_with("44") {
                        return Err(tr!("Streamlabs ha rifiutato il Socket API Token"));
                    } else if let Some(rest) = text.strip_prefix("42") {
                        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(rest) {
                            if arr.first().and_then(Value::as_str) == Some("event") {
                                if let Some(data) = arr.get(1).filter(|d| d.is_object()) {
                                    self.on_event(data);
                                }
                            }
                        }
                    }
                }
                b'1' => return Err(lost()),
                _ => {}
            }
        }
    }

    // ---- Events -------------------------------------------------------------------------------

    fn on_event(&self, data: &Value) {
        let kind = data.s("type").unwrap_or("");
        let platform = data.s("for").unwrap_or("streamlabs");
        let items: Vec<Value> = match data.get("message") {
            Some(Value::Array(a)) => a.clone(),
            Some(o @ Value::Object(_)) => vec![o.clone()],
            _ => vec![],
        };
        for m in items.iter().filter(|m| m.is_object()) {
            let name = m.s("name").or(m.s("from")).map(str::to_string).unwrap_or_else(|| tr!("Anonimo"));
            let msg = m.s("message").map(str::to_string);
            let ev = match kind {
                "donation" => {
                    let amount = num(m.get("amount"));
                    let currency = m.s("currency").map(str::to_string);
                    let formatted = m.s("formatted_amount").or(m.s("formattedAmount")).map(str::to_string).unwrap_or_else(|| format!("{} {}", amount_text(amount), currency.clone().unwrap_or_default()).trim().to_string());
                    self.add_total(amount, currency);
                    self.publish_last("donation", &name, Some(&formatted), true);
                    Some(StreamEvent::new("donation", &name, Some(amount), None, msg, format!("{name}: {formatted}")))
                }
                "follow" => Some(StreamEvent::new("follow", &name, None, None, None, tr!("{0} ti segue", name))),
                "subscription" => {
                    let months = num(m.get("months"));
                    let text = if months > 1.0 { format!("{name}: {months:.0} mesi") } else { tr!("{0} si è abbonato", name) };
                    Some(StreamEvent::new("sub", &name, Some(months), None, msg, text))
                }
                "bits" => {
                    let bits = num(m.get("amount"));
                    Some(StreamEvent::new("cheer", &name, Some(bits), None, msg, format!("{name}: {bits:.0} bits")))
                }
                "raid" | "raids" => {
                    let viewers = num(m.get("raiders").or(m.get("viewers")).or(m.get("amount")));
                    Some(StreamEvent::new("raid", &name, Some(viewers), None, None, tr!("Raid di {0} ({1})", name, format!("{viewers:.0}"))))
                }
                "superchat" => {
                    // YouTube amounts come in micros; displayString is the formatted value.
                    let micros = num(m.get("amount"));
                    let amount = if micros >= 10_000.0 { micros / 1_000_000.0 } else { micros };
                    let formatted = m.s("displayString").map(str::to_string).unwrap_or_else(|| format!("{} {}", amount_text(amount), m.s("currency").unwrap_or("")).trim().to_string());
                    self.publish_last("donation", &name, Some(&formatted), true);
                    let comment = m.s("comment").map(str::to_string).or(msg);
                    Some(StreamEvent::new("superchat", &name, Some(amount), None, comment, format!("{name}: {formatted}")))
                }
                _ => None,
            };
            let Some(ev) = ev else { continue };
            let from = match platform {
                "twitch_account" => "Twitch",
                "youtube_account" => "YouTube",
                _ => "Streamlabs",
            };
            self.publish_last("event", &ev.text, Some(from), true);
            self.events.emit(&ev);
        }
    }

    fn add_total(&self, amount: f64, currency: Option<String>) {
        {
            let mut t = self.total.lock();
            t.0 += amount;
            if currency.is_some() {
                t.1 = currency;
            }
        }
        self.publish_total();
    }

    pub fn reset_total(&self) {
        self.total.lock().0 = 0.0;
        self.publish_total();
    }

    fn publish_total(&self) {
        let (t, c) = self.total.lock().clone();
        self.live.publish("streamlabs.total", v(format!("{} {}", amount_text(t), c.unwrap_or_default()).trim().to_string()).value(t).j());
    }

    fn publish_last(&self, kind: &str, text: &str, sub: Option<&str>, save: bool) {
        let mut val = v(text);
        if let Some(s) = sub {
            val = val.sub(s);
        }
        self.live.publish(format!("streamlabs.last:{kind}"), val.j());
        if save {
            let (kind, text, sub) = (kind.to_string(), text.to_string(), sub.map(str::to_string));
            self.config.update_settings(|s| {
                let mut o = s.get("streamlabs").and_then(Value::as_object).cloned().unwrap_or_default();
                let mut last = o.get("last").and_then(Value::as_object).cloned().unwrap_or_default();
                last.insert(kind, json!({ "text": text, "sub": sub }));
                o.insert("last".into(), Value::Object(last));
                s.insert("streamlabs".into(), Value::Object(o));
            });
        }
    }

    fn publish_saved(&self) {
        let st = self.settings();
        for k in ["donation", "event"] {
            match st.get("last").and_then(|l| l.get(k)).filter(|x| x.is_object()) {
                Some(x) => self.publish_last(k, x.s("text").unwrap_or("—"), x.s("sub"), false),
                None => self.live.publish(format!("streamlabs.last:{k}"), v("—").j()),
            }
        }
        self.publish_total();
    }

    // ---- REST ---------------------------------------------------------------------------------

    /// POST /alerts: a custom alert (type follow | subscription | donation | host) on the user's alert box.
    async fn send_alert(&self, fields: Value) -> AResult<()> {
        let token = self.secrets.get(ACCESS_SECRET).ok_or_else(|| tr!("Manca l'Access Token di Streamlabs (pannello del profilo → Streamlabs)"))?;
        let res = self
            .http
            .post(format!("{}/alerts", api_base()))
            .bearer_auth(token)
            .json(&fields)
            .send()
            .await
            .map_err(|_| tr!("Streamlabs non risponde: il PC è connesso a Internet?"))?;
        if res.status().is_success() {
            return Ok(());
        }
        let code = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        let msg = serde_json::from_str::<Value>(&text).ok().and_then(|j| j.s("message").map(str::to_string));
        Err(if code == 401 { tr!("Streamlabs: Access Token non valido") } else { format!("Streamlabs: {}", msg.unwrap_or_else(|| tr!("errore {0}", code))) })
    }

    /// "Prova connessione": the socket state, plus a check of the Access Token when present.
    pub async fn test(&self) -> String {
        let mut parts = vec![if self.connected.load(Ordering::SeqCst) {
            tr!("eventi collegati")
        } else if self.secrets.has(SOCKET_SECRET) {
            tr!("eventi non collegati{0}", self.error.lock().clone().map(|e| format!(" ({e})")).unwrap_or_default())
        } else {
            tr!("Socket API Token mancante")
        }];
        if let Some(token) = self.secrets.get(ACCESS_SECRET) {
            parts.push(match self.http.get(format!("{}/user", api_base())).bearer_auth(token).send().await {
                Ok(r) if r.status().is_success() => tr!("Access Token valido"),
                Ok(r) => tr!("Access Token rifiutato ({0})", r.status().as_u16()),
                Err(_) => tr!("API non raggiungibile"),
            });
        }
        parts.join(" · ")
    }

    /// Action "streamlabs": custom alert (POST /alerts) and reset of the session donation total.
    pub async fn action(&self, templating: &Templating, a: &Value) -> AResult<()> {
        match a.s("command").unwrap_or("") {
            "alert" => {
                let kind = a.s("alertType").filter(|t| ALERT_TYPES.contains(t)).unwrap_or("donation");
                let mut body = json!({ "type": kind });
                for (field, key) in [("message", "message"), ("userMessage", "user_message"), ("imageHref", "image_href"), ("soundHref", "sound_href"), ("color", "special_text_color")] {
                    let val = templating.fill(a.s(field), Escape::None)?.trim().to_string();
                    if !val.is_empty() {
                        body[key] = json!(val);
                    }
                }
                if let Some(ms) = a.int("durationMs").filter(|m| *m > 0) {
                    body["duration"] = json!(ms.to_string());
                }
                self.send_alert(body).await
            }
            "resetTotal" => {
                self.reset_total();
                Ok(())
            }
            _ => Err(tr!("Comando Streamlabs non valido")),
        }
    }
}

fn num(n: Option<&Value>) -> f64 {
    match n {
        Some(Value::Number(x)) => x.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// 12.5 → "12,5" (Italian) / "12.5"; whole numbers without decimals.
pub fn amount_text(x: f64) -> String {
    let s = crate::core::i18n::num_dec(x, 2);
    if s.contains([',', '.']) { s.trim_end_matches('0').trim_end_matches([',', '.']).to_string() } else { s }
}
