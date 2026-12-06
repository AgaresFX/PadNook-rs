//! WebSocket endpoint: authentication, key presses and live editing.
//! Message format: { "t": "type", "rid"?: "request id", ...payload } (same protocol as the C# app).

use crate::actions::{Ctx, execute};
use crate::app::App;
use crate::core::security::{DeviceRecord, SecurityStore};
use crate::core::secrets::SecretStore;
use crate::live::state::{timer_title, variable_value};
use crate::platform;
use crate::util::{Event, JObj, JsonExt, fixed_eq, random_bytes};
use crate::{log_error, log_info, tr};
use axum::extract::ws::{Message, Utf8Bytes, WebSocket};
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const EDIT_TOKEN_TTL: Duration = Duration::from_secs(12 * 3600);
const HOME_APP_CODE_TTL: Duration = Duration::from_secs(600);
pub const DESKTOP_DEVICE_ID: &str = "desktop-editor";
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// Key of the desktop editor window: random per process, injected only into the page of the editor
/// window, so that window can edit without pairing or PIN.
pub static DESKTOP_KEY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| hex::encode(random_bytes(24)));

#[derive(Default)]
struct SessionState {
    device_id: Option<String>,
    edit: bool,
    edit_token: Option<String>,
    pin_failures: u32,
    pin_locked_until: Option<Instant>,
}

pub struct Session {
    id: u64,
    remote: IpAddr,
    tx: mpsc::UnboundedSender<Message>,
    st: Mutex<SessionState>,
}

impl Session {
    fn send(&self, v: Value) {
        self.send_raw(v.to_string());
    }
    fn send_raw(&self, s: String) {
        let _ = self.tx.send(Message::Text(Utf8Bytes::from(s)));
    }
    fn device_id(&self) -> Option<String> {
        self.st.lock().device_id.clone()
    }
    fn edit(&self) -> bool {
        self.st.lock().edit
    }
    fn error(&self, rid: Option<&str>, code: &str, message: impl Into<String>) {
        self.send(json!({ "t": "error", "rid": rid, "code": code, "message": message.into() }));
    }
}

pub struct Hub {
    app: OnceLock<Weak<App>>,
    sessions: Mutex<HashMap<u64, Arc<Session>>>,
    edit_tokens: Mutex<HashMap<String, (String, Instant)>>,
    next_id: AtomicU64,
    /// Raised when an authenticated client connects or disconnects (argument: online count).
    pub connections_changed: Event<usize>,
}

/// An error answered to the device: (code, message).
type HubResult = Result<(), (String, String)>;

fn invalid(msg: impl Into<String>) -> (String, String) {
    ("invalid".into(), msg.into())
}


impl Hub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            app: OnceLock::new(),
            sessions: Mutex::new(HashMap::new()),
            edit_tokens: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            connections_changed: Event::default(),
        })
    }

    fn app(&self) -> Option<Arc<App>> {
        self.app.get().and_then(Weak::upgrade)
    }

    /// Connects the hub to the services' events.
    pub fn attach(self: &Arc<Self>, app: &Arc<App>) {
        let _ = self.app.set(Arc::downgrade(app));
        let me = Arc::downgrade(self);
        app.live.changed.subscribe({
            let me = me.clone();
            move |values| {
                if let Some(h) = me.upgrade() {
                    h.broadcast_raw(json!({ "t": "live", "values": values }).to_string(), None);
                }
            }
        });
        app.live.state.timer_finished.subscribe({
            let me = me.clone();
            let config = app.config.clone();
            move |done| {
                if !done.phone {
                    return;
                }
                if let Some(h) = me.upgrade() {
                    let title = timer_title(&config.profiles(), &done.name);
                    h.broadcast_raw(json!({ "t": "timer.done", "name": done.name, "title": title }).to_string(), None);
                }
            }
        });
        app.live.foreground_changed.subscribe({
            let me = me.clone();
            move |fg| {
                if let Some(h) = me.upgrade() {
                    h.broadcast_raw(json!({ "t": "fg", "exe": fg.exe, "title": fg.title }).to_string(), None);
                }
            }
        });
        app.security.devices_changed.subscribe({
            let me = me.clone();
            move |_| {
                if let Some(h) = me.upgrade() {
                    h.broadcast_devices();
                }
            }
        });
    }

    pub fn is_edit_token_valid(&self, token: Option<&str>, device_id: &str) -> bool {
        let Some(t) = token.filter(|t| !t.is_empty()) else { return false };
        self.edit_tokens.lock().get(t).is_some_and(|(d, exp)| d == device_id && *exp > Instant::now())
    }

    pub fn is_online_pub(&self, device_id: &str) -> bool {
        self.is_online(device_id)
    }

    fn is_online(&self, device_id: &str) -> bool {
        self.sessions.lock().values().any(|s| s.device_id().as_deref() == Some(device_id))
    }

    pub fn online_count(&self) -> usize {
        self.sessions.lock().values().filter(|s| s.device_id().is_some_and(|d| d != DESKTOP_DEVICE_ID)).count()
    }

    fn notify_connections(&self) {
        let all = self.sessions.lock().values().filter(|s| s.device_id().is_some()).count();
        if let Some(app) = self.app() {
            app.live.clients.store(all, Ordering::Relaxed);
        }
        self.connections_changed.emit(&self.online_count());
    }

    // ---- Connection ---------------------------------------------------------------------------

    pub async fn handle(self: Arc<Self>, socket: WebSocket, remote: IpAddr) {
        let (mut sink, mut stream) = socket.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
        let session = Arc::new(Session { id: self.next_id.fetch_add(1, Ordering::Relaxed), remote, tx, st: Mutex::new(SessionState::default()) });
        self.sessions.lock().insert(session.id, session.clone());
        let writer = tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                let close = matches!(m, Message::Close(_));
                if sink.send(m).await.is_err() || close {
                    break;
                }
            }
        });
        while let Some(Ok(m)) = stream.next().await {
            match m {
                Message::Text(t) => {
                    let Ok(msg) = serde_json::from_str::<Value>(t.as_str()) else { continue };
                    if msg.is_object() {
                        self.dispatch(&session, msg).await;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        self.sessions.lock().remove(&session.id);
        writer.abort();
        if session.device_id().is_some() {
            self.notify_connections();
            self.broadcast_devices();
        }
    }

    // ---- Dispatch -----------------------------------------------------------------------------

    async fn dispatch(self: &Arc<Self>, s: &Arc<Session>, msg: Value) {
        let Some(app) = self.app() else { return };
        let t = msg.s("t").unwrap_or("").to_string();
        let rid = msg.s("rid").map(str::to_string);
        let r = self.route(&app, s, &t, rid.as_deref(), &msg).await;
        if let Err((code, message)) = r {
            s.error(rid.as_deref(), &code, message);
        }
    }

    async fn route(self: &Arc<Self>, app: &Arc<App>, s: &Arc<Session>, t: &str, rid: Option<&str>, msg: &Value) -> HubResult {
        match t {
            // The config revision rides on every pong: a device that missed a profile.changed notices
            // the gap and asks for a full resync.
            "ping" => {
                s.send(json!({ "t": "pong", "rev": app.config.rev() }));
                return Ok(());
            }
            "hello" => return self.hello(app, s, msg),
            "pair" => return self.pair(app, s, msg, rid),
            _ => {}
        }
        let Some(device_id) = s.device_id() else {
            return Err(("auth".into(), tr!("Dispositivo non associato")));
        };
        match t {
            "press" => return self.press(app, s, msg, rid),
            "slider" => return self.slider(app, s, msg, rid, false),
            "slider.tap" => return self.slider(app, s, msg, rid, true),
            "pair.code.request" => {
                let (code, expires) = app.pairing.create_code(HOME_APP_CODE_TTL);
                s.send(json!({ "t": "pair.code", "rid": rid, "code": code, "expiresInSec": expires.saturating_duration_since(Instant::now()).as_secs() }));
                return Ok(());
            }
            "edit.unlock" => return self.unlock(app, s, msg, rid),
            "edit.pin.set" => return self.set_pin(app, s, msg, rid),
            "edit.lock" => {
                let mut st = s.st.lock();
                if let Some(tok) = st.edit_token.take() {
                    self.edit_tokens.lock().remove(&tok);
                }
                st.edit = false;
                drop(st);
                s.send(json!({ "t": "edit.locked", "rid": rid }));
                return Ok(());
            }
            _ => {}
        }
        if t.starts_with("edit.") && !s.edit() {
            return Err(("locked".into(), tr!("Modalità modifica bloccata: inserisci il PIN")));
        }
        let ctx = Ctx::new(&device_id);
        match t {
            "edit.profile.put" => {
                let profile = msg.get("profile").filter(|p| p.is_object()).ok_or_else(|| invalid(tr!("Profilo mancante")))?;
                let rev = app.config.put_profile(profile, false).map_err(invalid)?;
                s.send(json!({ "t": "profile.saved", "rid": rid, "rev": rev }));
                self.broadcast_raw(json!({ "t": "profile.changed", "rev": rev, "profile": profile }).to_string(), Some(s.id));
            }
            "edit.profile.delete" => {
                let id = msg.s("id").ok_or_else(|| invalid(tr!("Id profilo mancante")))?;
                let rev = app.config.delete_profile(id).map_err(invalid)?;
                self.broadcast_raw(json!({ "t": "profile.deleted", "rid": rid, "rev": rev, "id": id }).to_string(), None);
            }
            "edit.mcp.info" => s.send(mcp_info(app, s, rid)),
            "edit.mcp.set" => {
                let enabled = msg.bool_("enabled");
                let http = msg.bool_("http");
                app.config.update_settings(|st| {
                    let mut m = st.get("mcp").and_then(Value::as_object).cloned().unwrap_or_default();
                    if let Some(e) = enabled {
                        m.insert("enabled".into(), json!(e));
                    }
                    if let Some(h) = http {
                        m.insert("http".into(), json!(h));
                    }
                    st.insert("mcp".into(), Value::Object(m));
                });
                app.config.flush();
                if enabled == Some(true) && crate::mcp::token::get(&app.paths.root).is_none() {
                    return Err(invalid(tr!("Impossibile creare il token del server MCP")));
                }
                log_info!("MCP server: enabled={enabled:?} http={http:?}");
                s.send(mcp_info(app, s, rid));
            }
            "edit.mcp.regenerate" => {
                crate::mcp::token::regenerate(&app.paths.root).ok_or_else(|| invalid(tr!("Impossibile creare il token del server MCP")))?;
                s.send(mcp_info(app, s, rid));
            }
            "edit.mcp.undo" => {
                let res = crate::mcp::tools::undo(app).await.map_err(invalid)?;
                s.send(json!({ "t": "mcp.undone", "rid": rid, "summary": res["summary"] }));
            }
            "edit.themes" => s.send(json!({ "t": "themes", "rid": rid, "themes": crate::core::themes::describe() })),
            "edit.theme.preview" => {
                let profile = msg.get("profile").filter(|p| p.is_object()).ok_or_else(|| invalid(tr!("Profilo mancante")))?;
                let theme = crate::core::themes::find(msg.s("themeId")).ok_or_else(|| invalid(tr!("Tema non trovato")))?;
                s.send(json!({ "t": "theme.preview", "rid": rid, "profile": crate::core::themes::apply(profile, theme) }));
            }
            "edit.devices.list" => s.send(self.devices_message(app)),
            "edit.device.update" => {
                let id = msg.s("deviceId").ok_or_else(|| invalid(tr!("Id dispositivo mancante")))?;
                let set_default = msg.get("defaultProfileId").is_some();
                let d = app.security.update(id, msg.s("name"), set_default, msg.s("defaultProfileId")).ok_or_else(|| invalid(tr!("Dispositivo non trovato")))?;
                let j = json!({ "t": "device.updated", "deviceName": d.name, "defaultProfileId": d.default_profile_id }).to_string();
                for x in self.sessions_of(id) {
                    x.send_raw(j.clone());
                }
            }
            "edit.device.revoke" => {
                let id = msg.s("deviceId").ok_or_else(|| invalid(tr!("Id dispositivo mancante")))?;
                self.kick_device(id);
                if !app.security.revoke(id) {
                    return Err(invalid(tr!("Dispositivo non trovato")));
                }
            }
            "edit.toggle.set" => {
                let key_id = msg.s("keyId").ok_or_else(|| invalid(tr!("Id tasto mancante")))?;
                let on = msg.bool_("on").unwrap_or(false);
                app.toggles.set(key_id, on);
                self.broadcast_toggle(app, key_id, on);
                // Groups and links stay consistent when the state is set from the editor too
                // (state only: the editor never runs actions from here).
                if let Some(pid) = msg.s("profileId") {
                    let all = profile_toggles(app, pid);
                    if let Some(mut me) = all.iter().find(|k| k.s("id") == Some(key_id)).and_then(|k| k.get("toggle")).filter(|t| t.is_object()).cloned() {
                        if let Some(o) = me.as_object_mut() {
                            o.remove("linksRun");
                        }
                        self.apply_toggle_links(app, &ctx, key_id, Some(&me), on, &all, &mut HashSet::from([key_id.to_string()]));
                    }
                }
            }
            "edit.timer" => {
                let action = json!({
                    "type": "timer",
                    "name": msg.s("name").unwrap_or(""),
                    "op": msg.s("op").unwrap_or("toggle"),
                    "mode": msg.s("mode"),
                    "durationSec": msg.num("durationSec"),
                    "alertPc": msg.bool_("alertPc"),
                    "alertPhone": msg.bool_("alertPhone"),
                });
                if let Some(e) = execute(app, &action, &ctx).await {
                    return Err(("timer".into(), e));
                }
            }
            "edit.info" => {
                let info = self.info(app, rid).await;
                s.send(info);
            }
            "edit.weather.search" => {
                let q = msg.s("q").unwrap_or("").trim();
                if q.chars().count() < 2 {
                    return Err(invalid(tr!("Scrivi almeno 2 lettere")));
                }
                let results = crate::live::weather::search(q).await.map_err(|_| invalid(tr!("Ricerca non riuscita: il PC è connesso a Internet?")))?;
                s.send(json!({ "t": "weather.results", "rid": rid, "results": results }));
            }
            "edit.obs.set" => {
                let port = msg.int("port").unwrap_or(4455);
                if !(1..=65535).contains(&port) {
                    return Err(invalid(tr!("Porta non valida")));
                }
                app.obs.update_settings(msg.bool_("enabled").unwrap_or(true), port as u16, msg.s("password"));
                s.send(json!({ "t": "obs.saved", "rid": rid }));
            }
            "edit.secrets.list" => s.send(secrets_message(app, rid)),
            "edit.secrets.set" => {
                let name = SecretStore::clean_name(msg.s("name")).map_err(invalid)?;
                let value = msg.s("value").unwrap_or("");
                if value.is_empty() {
                    return Err(invalid(tr!("Valore della credenziale mancante")));
                }
                app.secrets.set(&name, value).map_err(invalid)?;
                s.send(secrets_message(app, rid));
            }
            "edit.secrets.delete" => {
                app.secrets.delete(msg.s("name").unwrap_or(""));
                s.send(secrets_message(app, rid));
            }
            "edit.http.test" => {
                let spec = msg.get("request").filter(|r| r.is_object()).ok_or_else(|| invalid(tr!("Richiesta mancante")))?;
                let mut res = app.poller.test(spec).await;
                if let Some(o) = res.as_object_mut() {
                    o.insert("t".into(), json!("http.result"));
                    o.insert("rid".into(), json!(rid));
                }
                s.send(res);
            }
            "edit.action.test" => {
                // Editor "Prova": runs an action as if pressed, off the receive loop (macros can be long).
                let action = msg.get("action").filter(|a| a.is_object()).cloned().ok_or_else(|| invalid(tr!("Azione mancante")))?;
                let (app, s, rid) = (app.clone(), s.clone(), rid.map(str::to_string));
                tokio::spawn(async move {
                    let error = execute(&app, &action, &ctx).await;
                    s.send(json!({ "t": "action.test", "rid": rid, "ok": error.is_none(), "error": error }));
                });
            }
            "edit.automations.get" => s.send(automations_message(app, rid)),
            "edit.automations.put" => {
                let list = msg.get("automations").filter(|a| a.is_array()).cloned().ok_or_else(|| invalid(tr!("Automazioni mancanti")))?;
                app.config.update_settings(|st| {
                    st.insert("automations".into(), list);
                });
                app.automations.kick();
                s.send(automations_message(app, rid));
            }
            "edit.automation.run" => {
                let id = msg.s("id").unwrap_or("");
                let settings = app.config.settings();
                let a = settings
                    .get("automations")
                    .and_then(Value::as_array)
                    .and_then(|l| l.iter().find(|x| x.s("id") == Some(id)))
                    .cloned()
                    .ok_or_else(|| invalid(tr!("Automazione non trovata")))?;
                app.automations.run(app, id, a.s("name").unwrap_or(id), a.get("action").filter(|x| x.is_object()).cloned());
                tokio::time::sleep(Duration::from_millis(400)).await;
                s.send(automations_message(app, rid));
            }
            "edit.var.set" => {
                let value = msg.get("value").map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()));
                let _ = app.live.state.set_variable(msg.s("name").unwrap_or(""), msg.s("op").unwrap_or("set"), value.as_deref());
                s.send(automations_message(app, rid));
            }
            "edit.processes" => {
                let all = msg.bool_("all") == Some(true);
                let items = tokio::task::spawn_blocking(move || {
                    platform::com_init();
                    platform::process_list(all)
                })
                .await
                .unwrap_or(json!([]));
                s.send(json!({ "t": "processes", "rid": rid, "items": items }));
            }
            "edit.window.bounds" => {
                let a = msg.s("app").unwrap_or("").to_string();
                let (p, mons) = tokio::task::spawn_blocking(move || (platform::current_placement(&a), platform::monitors())).await.unwrap_or((None, vec![]));
                let monitors: Vec<Value> = mons.into_iter().map(|(i, n, w, h, p)| json!({ "index": i, "name": n, "w": w, "h": h, "primary": p })).collect();
                let mut reply = json!({ "t": "window.bounds", "rid": rid, "monitors": monitors });
                if let Some(p) = p {
                    reply["bounds"] = json!({ "monitor": p.monitor, "x": p.x, "y": p.y, "w": p.w, "h": p.h });
                }
                s.send(reply);
            }
            "edit.mouse.pos" => {
                let (x, y) = platform::input::cursor_position().map_err(invalid)?;
                s.send(json!({ "t": "mouse.pos", "rid": rid, "x": x, "y": y }));
            }
            "edit.slobs.set" => {
                let port = msg.int("port").unwrap_or(59650);
                if !(1..=65535).contains(&port) {
                    return Err(invalid(tr!("Porta non valida")));
                }
                app.slobs.update_settings(msg.bool_("enabled").unwrap_or(true), msg.s("mode").unwrap_or("pipe"), port as u16, msg.s("token"));
                s.send(json!({ "t": "slobs.saved", "rid": rid }));
            }
            "edit.streamlabs.info" => s.send(streamlabs_message(app, rid)),
            "edit.streamlabs.set" => {
                app.streamlabs.update(msg);
                s.send(streamlabs_message(app, rid));
            }
            "edit.streamlabs.test" => {
                let text = app.streamlabs.test().await;
                let mut o = streamlabs_message(app, rid);
                o["test"] = json!(text);
                s.send(o);
            }
            "edit.soundpad.get" => s.send(soundpad_message(app, rid).await),
            "edit.soundpad.set" => {
                let settings = msg.get("settings").filter(|x| x.is_object()).ok_or_else(|| invalid(tr!("Impostazioni mancanti")))?;
                app.sound.update_settings(settings);
                s.send(soundpad_message(app, rid).await);
            }
            "edit.soundpad.refresh" => {
                app.sound.refresh();
                s.send(soundpad_message(app, rid).await);
            }
            "edit.soundpad.installCable" => match crate::live::soundboard::cable::install().await {
                Ok(()) => s.send(json!({ "t": "soundpad.installing", "rid": rid })),
                Err(e) => return Err(("soundpad".into(), e)),
            },
            "edit.soundpad.cablePage" => crate::live::soundboard::cable::open_home_page(),
            "edit.sound.test" => {
                let action = json!({
                    "type": "sound",
                    "command": msg.s("command").unwrap_or("play"),
                    "file": msg.s("file").unwrap_or(""),
                    "volume": msg.int("volume").unwrap_or(100),
                    "mode": msg.s("mode").unwrap_or("restart"),
                });
                match execute(app, &action, &ctx).await {
                    None => s.send(json!({ "t": "sound.ok", "rid": rid })),
                    Some(e) => return Err(("sound".into(), e)),
                }
            }
            "edit.twitch.info" => s.send(twitch_message(app, rid)),
            "edit.twitch.set" => {
                let client_id = msg.s("clientId").map(|c| c.trim().to_string());
                let rules = msg.get("rules").filter(|r| r.is_array()).cloned();
                app.twitch.update_settings(|o| {
                    if let Some(c) = client_id {
                        o.insert("clientId".into(), json!(c));
                    }
                    if let Some(r) = rules {
                        o.insert("rules".into(), r);
                    }
                });
                s.send(twitch_message(app, rid));
            }
            "edit.twitch.login" => {
                app.twitch.start_login().await.map_err(invalid)?;
                s.send(twitch_message(app, rid));
            }
            "edit.twitch.cancel" => {
                app.twitch.cancel_login();
                s.send(twitch_message(app, rid));
            }
            "edit.twitch.logout" => {
                app.twitch.logout();
                s.send(twitch_message(app, rid));
            }
            "edit.twitch.test" => {
                app.twitch.test().await.map_err(invalid)?;
                s.send(twitch_message(app, rid));
            }
            "edit.twitch.categories" => {
                let q = msg.s("q").unwrap_or("").trim();
                if q.chars().count() < 2 {
                    return Err(invalid(tr!("Scrivi almeno 2 lettere")));
                }
                let results = app.twitch.search_categories(q).await.map_err(invalid)?;
                s.send(json!({ "t": "twitch.categories", "rid": rid, "results": results }));
            }
            "edit.plugins.reload" => app.plugins.reload(),
            "edit.plugins.restart" => {
                app.plugins.restart_service(msg.s("plugin").unwrap_or("")).map_err(invalid)?;
                s.send(json!({ "t": "plugins.done", "rid": rid }));
            }
            "edit.plugins.settings" => {
                let empty = JObj::new();
                app.plugins.save_settings(msg.s("plugin").unwrap_or(""), msg.obj("values").unwrap_or(&empty)).map_err(invalid)?;
                s.send(json!({ "t": "plugins.done", "rid": rid }));
            }
            "edit.plugins.enable" => {
                app.plugins.set_enabled(msg.s("plugin").unwrap_or(""), msg.bool_("enabled").unwrap_or(true)).map_err(invalid)?;
                s.send(json!({ "t": "plugins.done", "rid": rid }));
            }
            "edit.plugins.inspect" => {
                let (plugins, path) = (app.plugins.clone(), msg.s("path").unwrap_or("").to_string());
                let info = tokio::task::spawn_blocking(move || plugins.inspect_package(&path))
                    .await
                    .map_err(|_| invalid(tr!("Errore interno del server")))?
                    .map_err(|e| ("plugin".to_string(), e))?;
                s.send(json!({ "t": "plugins.inspect", "rid": rid, "info": info }));
            }
            "edit.plugins.install" | "edit.plugins.uninstall" => {
                // Off the receive loop: stopping the old process can take a few seconds.
                let install = t == "edit.plugins.install";
                let arg = msg.s(if install { "path" } else { "plugin" }).unwrap_or("").to_string();
                let (app, s, rid) = (app.clone(), s.clone(), rid.map(str::to_string));
                tokio::spawn(async move {
                    let res = if install { app.plugins.install_package(&arg).await } else { app.plugins.uninstall(&arg).await.map(|_| arg.clone()) };
                    match res {
                        Ok(id) => s.send(json!({ "t": "plugins.done", "rid": rid, "id": id })),
                        Err(e) => s.error(rid.as_deref(), "plugin", e),
                    }
                });
            }
            "edit.plugins.openFolder" => {
                let _ = platform::launch(&app.plugins.folder().to_string_lossy(), None, None);
            }
            "edit.discord.info" => s.send(json!({ "t": "discord.info", "rid": rid, "discord": app.discord.info() })),
            "edit.discord.set" => {
                app.discord.update_settings(msg.bool_("enabled").unwrap_or(true), msg.s("clientId").unwrap_or(""), msg.s("secret")).map_err(invalid)?;
                s.send(json!({ "t": "discord.info", "rid": rid, "discord": app.discord.info() }));
            }
            "edit.discord.logout" => {
                app.discord.logout();
                s.send(json!({ "t": "discord.info", "rid": rid, "discord": app.discord.info() }));
            }
            "edit.discord.login" => {
                // The user has up to 2 minutes to confirm in Discord: answer later, off the receive loop.
                let (app, s, rid) = (app.clone(), s.clone(), rid.map(str::to_string));
                tokio::spawn(async move {
                    match app.discord.login().await {
                        Ok(()) => s.send(json!({ "t": "discord.info", "rid": rid, "discord": app.discord.info() })),
                        Err(e) => s.error(rid.as_deref(), "invalid", e),
                    }
                });
            }
            "edit.lightroom.info" => s.send(json!({ "t": "lightroom.info", "rid": rid, "lightroom": app.lightroom.info() })),
            "edit.lightroom.install" => {
                tokio::task::spawn_blocking(crate::live::lightroom::install_plugin).await.map_err(|_| invalid(tr!("Errore interno del server")))?.map_err(invalid)?;
                s.send(json!({ "t": "lightroom.info", "rid": rid, "lightroom": app.lightroom.info() }));
            }
            "edit.lightroom.openFolder" => {
                let dir = crate::live::lightroom::plugin_folder();
                let folder = if dir.is_dir() { dir } else { dir.parent().map(|p| p.to_path_buf()).unwrap_or(dir) };
                let _ = std::fs::create_dir_all(&folder);
                let _ = platform::launch(&folder.to_string_lossy(), None, None);
            }
            "edit.lightroom.presets" => {
                let names = app.lightroom.presets().await.map_err(invalid)?;
                s.send(json!({ "t": "lightroom.presets", "rid": rid, "presets": names }));
            }
            _ => return Err(("unknown".into(), tr!("Messaggio sconosciuto: {0}", t))),
        }
        Ok(())
    }

    // ---- Auth & pairing -----------------------------------------------------------------------

    fn hello(self: &Arc<Self>, app: &Arc<App>, s: &Arc<Session>, msg: &Value) -> HubResult {
        // The desktop editor window gets a per-process key injected into its page: it is always
        // allowed to edit, without pairing or PIN. Loopback only.
        if let Some(dk) = msg.s("desktopKey") {
            if !fixed_eq(dk.as_bytes(), DESKTOP_KEY.as_bytes()) || !s.remote.is_loopback() {
                return Err(("auth".into(), tr!("Editor non autorizzato")));
            }
            {
                let mut st = s.st.lock();
                st.device_id = Some(DESKTOP_DEVICE_ID.into());
                st.edit = true;
            }
            let rec = DeviceRecord {
                id: DESKTOP_DEVICE_ID.into(),
                name: "Editor PC".into(),
                token_hash: String::new(),
                default_profile_id: None,
                paired_at: chrono::Local::now().fixed_offset(),
                last_seen: chrono::Local::now().fixed_offset(),
            };
            self.send_welcome(app, s, &rec);
            self.notify_connections();
            return Ok(());
        }
        let device = msg.s("token").and_then(|t| app.security.authenticate(t));
        let Some(device) = device else {
            return Err(("auth".into(), tr!("Dispositivo non riconosciuto: associalo di nuovo")));
        };
        {
            let mut st = s.st.lock();
            st.device_id = Some(device.id.clone());
            if let Some(et) = msg.s("editToken") {
                if self.is_edit_token_valid(Some(et), &device.id) {
                    st.edit = true;
                    st.edit_token = Some(et.to_string());
                }
            }
        }
        self.send_welcome(app, s, &device);
        self.notify_connections();
        self.broadcast_devices();
        Ok(())
    }

    fn pair(self: &Arc<Self>, app: &Arc<App>, s: &Arc<Session>, msg: &Value, rid: Option<&str>) -> HubResult {
        use crate::core::pairing::PairResult;
        match app.pairing.try_consume(msg.s("code")) {
            PairResult::RateLimited => return Err(("rateLimited".into(), tr!("Troppi tentativi: riprova tra un minuto"))),
            PairResult::Invalid => return Err(("pairInvalid".into(), tr!("Codice non valido o scaduto"))),
            PairResult::Ok => {}
        }
        let name = msg.s("deviceName").map(str::to_string).unwrap_or_else(|| tr!("Dispositivo"));
        let (device, token) = app.security.create_device(&name);
        s.st.lock().device_id = Some(device.id.clone());
        s.send(json!({ "t": "paired", "rid": rid, "deviceId": device.id, "deviceName": device.name, "token": token }));
        self.send_welcome(app, s, &device);
        self.notify_connections();
        self.broadcast_devices(); // now the new device shows as online
        Ok(())
    }

    fn send_welcome(&self, app: &Arc<App>, s: &Session, device: &DeviceRecord) {
        let (rev, profiles) = app.config.snapshot();
        let fg = app.live.foreground().map(|f| json!({ "exe": f.exe, "title": f.title }));
        s.send(json!({
            "t": "welcome",
            "deviceId": device.id,
            "deviceName": device.name,
            "defaultProfileId": device.default_profile_id,
            "rev": rev,
            "profiles": profiles,
            "toggles": app.toggles.snapshot(),
            "edit": s.edit(),
            "hasPin": app.security.has_pin(),
            "serverVersion": env!("CARGO_PKG_VERSION"),
            "os": platform::OS,
            "live": app.live.snapshot(),
            "fg": fg,
            "plugins": app.plugins.describe(),
            "features": ["mcp", "themes"],
        }));
    }

    /// Lists for the editor: audio devices and apps, recent foreground apps, OBS scenes.
    async fn info(&self, app: &Arc<App>, rid: Option<&str>) -> Value {
        let live = app.live.clone();
        let mut msg = tokio::task::spawn_blocking(move || {
            let dev = |d: platform::audio::AudioDevice| json!({ "id": d.id, "name": d.name, "isDefault": d.is_default });
            let outputs: Vec<Value> = platform::audio::list_outputs().into_iter().map(dev).collect();
            let inputs: Vec<Value> = platform::audio::list_inputs().into_iter().map(dev).collect();
            let names = platform::audio::list_session_apps();
            let states = platform::audio::app_states(&names.iter().cloned().collect());
            let audio_apps: Vec<Value> = names
                .iter()
                .map(|n| {
                    let st = states.get(n);
                    json!({
                        "name": n,
                        "volume": st.map(|s| (s.0 as f64 * 100.0).round()),
                        "muted": st.map(|s| s.1).unwrap_or(false),
                        "icon": platform::app_icon_data_url(n),
                    })
                })
                .collect();
            let me = platform::self_process_name();
            let mut apps: Vec<String> = Vec::new();
            for a in live.recent_apps().into_iter().map(|a| a.exe).chain(platform::windowed_apps()) {
                if a != me && !apps.contains(&a) {
                    apps.push(a);
                }
            }
            json!({
                "t": "info",
                "outputs": outputs,
                "inputs": inputs,
                "sessions": names,
                "audioApps": audio_apps,
                "apps": apps,
                "screenshotFolder": platform::default_screenshot_folder().to_string_lossy(),
                "version": env!("CARGO_PKG_VERSION"),
                "windows": platform::os_version(),
                "os": platform::OS,
            })
        })
        .await
        .unwrap_or_else(|_| json!({ "t": "info" }));
        msg["rid"] = json!(rid);
        msg["obs"] = app.obs.info().await;
        msg["secrets"] = json!(app.secrets.names());
        msg["twitch"] = app.twitch.info();
        msg["slobs"] = app.slobs.info().await;
        msg["streamlabs"] = app.streamlabs.info();
        msg["discord"] = app.discord.info();
        msg["lightroom"] = app.lightroom.info();
        msg
    }

    // ---- Edit mode ----------------------------------------------------------------------------

    fn unlock(&self, app: &Arc<App>, s: &Arc<Session>, msg: &Value, rid: Option<&str>) -> HubResult {
        if !app.security.has_pin() {
            return Err(("noPin".into(), tr!("Nessun PIN impostato")));
        }
        {
            let mut st = s.st.lock();
            if st.pin_locked_until.is_some_and(|t| t > Instant::now()) {
                return Err(("rateLimited".into(), tr!("Troppi tentativi: attendi qualche secondo")));
            }
            if !app.security.verify_pin(msg.s("pin").unwrap_or("")) {
                st.pin_failures += 1;
                if st.pin_failures >= 5 {
                    st.pin_failures = 0;
                    st.pin_locked_until = Some(Instant::now() + Duration::from_secs(30));
                }
                return Err(("wrongPin".into(), tr!("PIN errato")));
            }
            st.pin_failures = 0;
        }
        self.grant_edit(app, s, rid);
        Ok(())
    }

    fn set_pin(&self, app: &Arc<App>, s: &Arc<Session>, msg: &Value, rid: Option<&str>) -> HubResult {
        // The first PIN can be set by any paired device; changing it requires edit mode.
        if app.security.has_pin() && !s.edit() {
            return Err(("locked".into(), tr!("Sblocca la modalità modifica per cambiare il PIN")));
        }
        let pin = msg.s("pin");
        if !SecurityStore::is_valid_pin(pin) {
            return Err(("invalidPin".into(), tr!("Il PIN deve avere da 4 a 8 cifre")));
        }
        app.security.set_pin(pin.unwrap_or("")).map_err(invalid)?;
        self.grant_edit(app, s, rid);
        Ok(())
    }

    fn grant_edit(&self, app: &Arc<App>, s: &Arc<Session>, rid: Option<&str>) {
        let token = hex::encode_upper(random_bytes(16));
        let device = s.device_id().unwrap_or_default();
        self.edit_tokens.lock().insert(token.clone(), (device, Instant::now() + EDIT_TOKEN_TTL));
        {
            let mut st = s.st.lock();
            st.edit = true;
            st.edit_token = Some(token.clone());
        }
        s.send(json!({ "t": "edit.unlocked", "rid": rid, "editToken": token }));
        s.send(self.devices_message(app));
    }

    // ---- Presses ------------------------------------------------------------------------------

    fn press(self: &Arc<Self>, app: &Arc<App>, s: &Arc<Session>, msg: &Value, rid: Option<&str>) -> HubResult {
        let profile_id = msg.s("profileId").unwrap_or("");
        let key_id = msg.s("keyId").unwrap_or("").to_string();
        let gesture = msg.s("gesture").unwrap_or("press");
        let Some(key) = app.config.find_key(profile_id, msg.s("pageId").unwrap_or(""), &key_id) else {
            return Err(("notFound".into(), tr!("Tasto non trovato (configurazione cambiata?)")));
        };
        let device_id = s.device_id().unwrap_or_default();
        let ctx = Ctx::new(&device_id);
        let action = match gesture {
            "long" => key.get("onLongPress").cloned(),
            "double" => key.get("onDoubleTap").cloned(),
            _ if key.s("kind") == Some("toggle") => {
                // Toggle: flip the shared state, then run the action for the new state.
                let toggle = key.get("toggle");
                let group = toggle.and_then(|t| t.s("group")).map(str::trim).unwrap_or("");
                // Radio group: pressing the key that is already ON keeps it ON (runs its action
                // again), unless the group allows turning everything off.
                let on = if !group.is_empty() && app.toggles.get(&key_id) && toggle.and_then(|t| t.bool_("groupAllowOff")) != Some(true) {
                    true
                } else {
                    app.toggles.flip(&key_id)
                };
                self.broadcast_toggle(app, &key_id, on);
                let same = toggle.and_then(|t| t.bool_("sameAction")).unwrap_or(true);
                let a = toggle.and_then(|t| if on || same { t.get("onAction") } else { t.get("offAction") }).cloned();
                let all = profile_toggles(app, profile_id);
                self.apply_toggle_links(app, &ctx, &key_id, toggle, on, &all, &mut HashSet::from([key_id.clone()]));
                a
            }
            _ => key.get("onPress").cloned(),
        };
        let Some(action) = action.filter(|a| a.is_object()) else { return Ok(()) };
        // Run off the receive loop so the next press is never delayed by a slow action.
        let (app, s, rid) = (app.clone(), s.clone(), rid.map(str::to_string));
        tokio::spawn(async move {
            if let Some(error) = execute(&app, &action, &ctx).await {
                s.send(json!({ "t": "press.result", "rid": rid, "keyId": key_id, "ok": false, "error": error }));
            }
        });
        Ok(())
    }

    fn broadcast_toggle(&self, app: &Arc<App>, key_id: &str, on: bool) {
        self.broadcast_raw(json!({ "t": "toggle.state", "keyId": key_id, "on": on }).to_string(), None);
        app.automations.kick(); // automations watching this toggle react at once
    }

    /// After a toggle changed: turns OFF the other keys of its radio group (state only) and moves its
    /// linked toggles to the same state, optionally running their actions too.
    #[allow(clippy::too_many_arguments)]
    fn apply_toggle_links(&self, app: &Arc<App>, ctx: &Ctx, _key_id: &str, toggle: Option<&Value>, on: bool, all: &[Value], visited: &mut HashSet<String>) {
        let group = toggle.and_then(|t| t.s("group")).map(str::trim).unwrap_or("").to_string();
        let links: HashSet<String> = toggle.and_then(|t| t.arr("links")).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        if group.is_empty() && links.is_empty() {
            return;
        }
        let run_linked = toggle.and_then(|t| t.bool_("linksRun")) == Some(true);
        for k in all {
            let id = k.s("id").unwrap_or("").to_string();
            if visited.contains(&id) {
                continue;
            }
            let t = k.get("toggle");
            let to = if links.contains(&id) {
                Some(on)
            } else if on && !group.is_empty() && t.and_then(|t| t.s("group")).map(str::trim) == Some(group.as_str()) {
                Some(false)
            } else {
                None
            };
            let Some(target) = to else { continue };
            if app.toggles.get(&id) == target {
                continue;
            }
            visited.insert(id.clone());
            app.toggles.set(&id, target);
            self.broadcast_toggle(app, &id, target);
            if run_linked && links.contains(&id) {
                let same = t.and_then(|t| t.bool_("sameAction")).unwrap_or(true);
                if let Some(a) = t.and_then(|t| if target || same { t.get("onAction") } else { t.get("offAction") }).filter(|a| a.is_object()).cloned() {
                    let (app2, ctx2) = (app.clone(), ctx.clone());
                    tokio::spawn(async move {
                        execute(&app2, &a, &ctx2).await;
                    });
                }
            }
            // The key that just changed carries its own links along (e.g. turned off by a radio group).
            self.apply_toggle_links(app, ctx, &id, t, target, all, visited);
        }
    }

    /// Slider keys: "slider" sets the value (0..100), "slider.tap" toggles mute. Mixer keys send the
    /// same messages with "channel" = index of the bar in key.mixer.channels.
    fn slider(&self, app: &Arc<App>, s: &Arc<Session>, msg: &Value, rid: Option<&str>, tap: bool) -> HubResult {
        let key_id = msg.s("keyId").unwrap_or("").to_string();
        let key = app.config.find_key(msg.s("profileId").unwrap_or(""), msg.s("pageId").unwrap_or(""), &key_id);
        let cfg = match msg.int("channel") {
            Some(ch) => key.as_ref().and_then(|k| k.get("mixer")).and_then(|m| m.arr("channels")).and_then(|c| usize::try_from(ch).ok().and_then(|i| c.get(i))).cloned(),
            None => key.as_ref().and_then(|k| k.get("slider")).cloned(),
        };
        let Some(cfg) = cfg.filter(|c| c.is_object()) else {
            return Err(("notFound".into(), tr!("Slider non trovato (configurazione cambiata?)")));
        };
        let fail: crate::live::slider::OnError = {
            let (s, rid, key_id) = (s.clone(), rid.map(str::to_string), key_id.clone());
            Arc::new(move |error: String| s.send(json!({ "t": "press.result", "rid": rid, "keyId": key_id, "ok": false, "error": error })))
        };
        if !tap {
            return app.sliders.set(cfg, msg.num("value").unwrap_or(0.0), fail).map_err(invalid);
        }
        let sliders = app.sliders.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = sliders.toggle_mute(&cfg) {
                fail(e);
            }
        });
        Ok(())
    }

    // ---- Devices & broadcast ------------------------------------------------------------------

    fn devices_message(&self, app: &App) -> Value {
        let devices: Vec<Value> = app
            .security
            .devices()
            .into_iter()
            .map(|d| {
                json!({
                    "id": d.id,
                    "name": d.name,
                    "defaultProfileId": d.default_profile_id,
                    "pairedAt": d.paired_at.to_rfc3339(),
                    "lastSeen": d.last_seen.to_rfc3339(),
                    "online": self.is_online(&d.id),
                })
            })
            .collect();
        json!({ "t": "devices", "devices": devices })
    }

    fn broadcast_devices(&self) {
        let editors: Vec<Arc<Session>> = self.sessions.lock().values().filter(|s| s.edit()).cloned().collect();
        if editors.is_empty() {
            return;
        }
        let Some(app) = self.app() else { return };
        let j = self.devices_message(&app).to_string();
        for s in editors {
            s.send_raw(j.clone());
        }
    }

    fn broadcast_raw(&self, j: String, except: Option<u64>) {
        let targets: Vec<Arc<Session>> = self.sessions.lock().values().filter(|s| Some(s.id) != except && s.device_id().is_some()).cloned().collect();
        for s in targets {
            s.send_raw(j.clone());
        }
    }

    /// A profile changed outside the editors (MCP): every device and editor gets it.
    pub fn profile_changed(&self, profile: &Value, rev: i64) {
        self.broadcast_raw(json!({ "t": "profile.changed", "rev": rev, "profile": profile }).to_string(), None);
    }

    pub fn profile_deleted(&self, id: &str, rev: i64) {
        self.broadcast_raw(json!({ "t": "profile.deleted", "rev": rev, "id": id }).to_string(), None);
    }

    /// Tells the editors that the list of AI changes (and so the undo button) changed.
    pub fn mcp_changed(&self) {
        let editors: Vec<Arc<Session>> = self.sessions.lock().values().filter(|s| s.edit()).cloned().collect();
        if editors.is_empty() {
            return;
        }
        let Some(app) = self.app() else { return };
        let j = json!({ "t": "mcp.changed", "backups": app.mcp.backups.list_json() }).to_string();
        for s in editors {
            s.send_raw(j.clone());
        }
    }

    /// The plugins changed (reload, install, service status): every device and editor gets the list.
    pub fn plugins_changed(&self, mut msg: Value) {
        msg["t"] = json!("plugins");
        self.broadcast_raw(msg.to_string(), None);
    }

    /// Makes a key blink on every device (automations).
    pub fn flash(&self, key_id: &str, color: &str, ms: i64) {
        self.broadcast_raw(json!({ "t": "flash", "keyId": key_id, "color": color, "ms": ms }).to_string(), None);
    }

    fn sessions_of(&self, device_id: &str) -> Vec<Arc<Session>> {
        self.sessions.lock().values().filter(|s| s.device_id().as_deref() == Some(device_id)).cloned().collect()
    }

    /// Disconnects every session of a revoked device.
    pub fn kick_device(&self, device_id: &str) {
        for s in self.sessions_of(device_id) {
            {
                let mut st = s.st.lock();
                st.device_id = None;
                st.edit = false;
            }
            s.send(json!({ "t": "revoked" }));
            let _ = s.tx.send(Message::Close(Some(axum::extract::ws::CloseFrame { code: 1008, reason: "revoked".into() })));
        }
        self.edit_tokens.lock().retain(|_, (d, _)| d != device_id);
    }
}


/// All toggle keys of a profile (any page).
fn profile_toggles(app: &App, profile_id: &str) -> Vec<Value> {
    app.config
        .profiles()
        .into_iter()
        .find(|p| p.s("id") == Some(profile_id))
        .map(|p| {
            p.arr("pages")
                .into_iter()
                .flatten()
                .flat_map(|pg| pg.arr("keys").into_iter().flatten())
                .filter(|k| k.s("kind") == Some("toggle"))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// Claude (MCP) settings for the editor. The token only goes to the editor window of this computer.
fn mcp_info(app: &App, s: &Session, rid: Option<&str>) -> Value {
    let enabled = crate::mcp::enabled(&app.config);
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let mut o = json!({
        "t": "mcp.info",
        "rid": rid,
        "available": true,
        "enabled": enabled,
        "http": crate::mcp::http_enabled(&app.config),
        "exePath": exe,
        "port": app.port(),
        "os": platform::OS,
        "backups": app.mcp.backups.list_json(),
    });
    if enabled && s.device_id().as_deref() == Some(DESKTOP_DEVICE_ID) {
        o["token"] = json!(crate::mcp::token::get(&app.paths.root));
    }
    o
}

async fn soundpad_message(app: &App, rid: Option<&str>) -> Value {
    let mut o = app.sound.status().await;
    o["t"] = json!("soundpad.status");
    o["rid"] = json!(rid);
    o
}

fn streamlabs_message(app: &App, rid: Option<&str>) -> Value {
    let mut o = app.streamlabs.info();
    o["t"] = json!("streamlabs.info");
    o["rid"] = json!(rid);
    o
}

fn twitch_message(app: &App, rid: Option<&str>) -> Value {
    let mut o = app.twitch.info();
    o["t"] = json!("twitch.info");
    o["rid"] = json!(rid);
    o
}

/// Only the names: the values never leave the PC.
fn secrets_message(app: &App, rid: Option<&str>) -> Value {
    json!({ "t": "secrets", "rid": rid, "names": app.secrets.names() })
}

/// Editor: automations, their last run, and the variables with their values.
fn automations_message(app: &App, rid: Option<&str>) -> Value {
    let mut vars = JObj::new();
    for (k, v) in app.live.state.variables() {
        vars.insert(k, variable_value(Some(&v)));
    }
    json!({
        "t": "automations",
        "rid": rid,
        "automations": app.config.setting("automations").as_array().cloned().unwrap_or_default(),
        "status": app.automations.status(),
        "variables": vars,
    })
}
