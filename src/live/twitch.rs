//! Twitch: login with the Device Code Flow as a public client (no secret in the exe), tokens in the
//! secret store, hourly /validate, Helix calls with refresh on 401, live sources twitch.* and the
//! EventSub WebSocket (events for the rules).

use super::events::StreamEvent;
use super::{LiveService, v};
use crate::core::config::ConfigStore;
use crate::core::secrets::SecretStore;
use crate::live::state::format_ms;
use crate::util::{AResult, Event, JsonExt, now_ms};
use crate::{log_info, tr};
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

/// Client ID of the PadNook app registered on dev.twitch.tv (public client). Overridable in the editor.
pub const DEFAULT_CLIENT_ID: &str = "";

pub const SCOPES: &[&str] = &[
    "channel:manage:broadcast",
    "clips:edit",
    "channel:edit:commercial",
    "channel:manage:raids",
    "channel:manage:polls",
    "channel:manage:predictions",
    "user:write:chat",
    "user:read:chat",
    "moderator:manage:announcements",
    "moderator:manage:shoutouts",
    "moderator:manage:chat_settings",
    "moderator:read:followers",
    "channel:read:subscriptions",
    "bits:read",
    "channel:read:redemptions",
];

const ACCESS_SECRET: &str = "__twitch.access";
const REFRESH_SECRET: &str = "__twitch.refresh";

/// Development only (PADNOOK_DEV=1): a local mock of Twitch for automated tests.
fn dev_url(name: &str) -> Option<String> {
    if std::env::var("PADNOOK_DEV").as_deref() != Ok("1") {
        return None;
    }
    std::env::var(name).ok().filter(|u| !u.is_empty()).map(|u| u.trim_end_matches('/').to_string())
}
fn id_base() -> String {
    dev_url("PADNOOK_DEV_TWITCH_ID").unwrap_or_else(|| "https://id.twitch.tv".into())
}
fn api_base() -> String {
    dev_url("PADNOOK_DEV_TWITCH_API").unwrap_or_else(|| "https://api.twitch.tv".into())
}
fn eventsub_url() -> String {
    dev_url("PADNOOK_DEV_TWITCH_WS").unwrap_or_else(|| "wss://eventsub.wss.twitch.tv/ws?keepalive_timeout_seconds=30".into())
}

fn offline() -> String {
    tr!("Twitch non risponde: il PC è connesso a Internet?")
}

#[derive(Default)]
struct EsState {
    connected: AtomicBool,
    error: Mutex<Option<String>>,
    failed: Mutex<Vec<String>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

pub struct Twitch {
    config: Arc<ConfigStore>,
    secrets: Arc<SecretStore>,
    live: Arc<LiveService>,
    http: reqwest::Client,
    refresh_gate: tokio::sync::Mutex<()>,
    login: Mutex<Option<Value>>,
    login_task: Mutex<Option<JoinHandle<()>>>,
    error: Mutex<Option<String>>,
    granted: Mutex<Vec<String>>,
    next_validate: Mutex<Instant>,
    next_poll: Mutex<Instant>,
    es: EsState,
    /// Every notification turned into a rule event.
    pub events: Event<StreamEvent>,
}

impl Twitch {
    pub fn new(config: Arc<ConfigStore>, secrets: Arc<SecretStore>, live: Arc<LiveService>) -> Arc<Self> {
        Arc::new(Self {
            config,
            secrets,
            live,
            http: reqwest::Client::builder().timeout(Duration::from_secs(15)).build().unwrap_or_default(),
            refresh_gate: tokio::sync::Mutex::new(()),
            login: Mutex::new(None),
            login_task: Mutex::new(None),
            error: Mutex::new(None),
            granted: Mutex::new(Vec::new()),
            next_validate: Mutex::new(Instant::now()),
            next_poll: Mutex::new(Instant::now()),
            es: EsState::default(),
            events: Event::default(),
        })
    }

    // ---- Settings -----------------------------------------------------------------------------

    fn settings(&self) -> Value {
        let s = self.config.setting("twitch");
        if s.is_object() { s } else { json!({}) }
    }

    pub fn update_settings(&self, mutate: impl FnOnce(&mut serde_json::Map<String, Value>)) {
        self.config.update_settings(|s| {
            let mut o = s.get("twitch").and_then(Value::as_object).cloned().unwrap_or_default();
            mutate(&mut o);
            s.insert("twitch".into(), Value::Object(o));
        });
    }

    pub fn client_id(&self) -> String {
        match self.settings().s("clientId").map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => id.to_string(),
            None => DEFAULT_CLIENT_ID.to_string(),
        }
    }

    fn user(&self, field: &str) -> Option<String> {
        self.settings().get("user").and_then(|u| u.s(field)).map(str::to_string)
    }
    pub fn user_id(&self) -> Option<String> {
        self.user("id")
    }
    fn user_login(&self) -> Option<String> {
        self.user("login")
    }
    fn user_name(&self) -> Option<String> {
        self.user("name")
    }
    pub fn logged_in(&self) -> bool {
        self.secrets.has(REFRESH_SECRET) && self.user_id().is_some()
    }
    pub fn rules(&self) -> Vec<Value> {
        self.settings().arr("rules").cloned().unwrap_or_default()
    }

    pub fn info(&self) -> Value {
        let logged = self.logged_in();
        let granted = self.granted.lock().clone();
        let missing: Vec<&str> = if logged { SCOPES.iter().copied().filter(|s| !granted.iter().any(|g| g == s)).collect() } else { vec![] };
        let st = self.settings();
        json!({
            "clientId": st.s("clientId").unwrap_or(""),
            "hasDefaultClientId": !DEFAULT_CLIENT_ID.is_empty(),
            "connected": logged,
            "login": self.user_login(),
            "name": self.user_name(),
            "error": self.error.lock().clone(),
            "pending": self.login.lock().clone(),
            "missingScopes": missing,
            "eventsub": {
                "connected": self.es.connected.load(Ordering::SeqCst),
                "error": self.es.error.lock().clone(),
                "failed": self.es.failed.lock().clone(),
            },
            "rules": st.get("rules").cloned().unwrap_or(json!([])),
        })
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move { me.main_loop().await });
    }

    // ---- Device Code Flow ---------------------------------------------------------------------

    pub async fn start_login(self: &Arc<Self>) -> AResult<()> {
        let client_id = self.client_id();
        if client_id.is_empty() {
            return Err(tr!("Manca il Client ID: registra l'app su dev.twitch.tv/console e inseriscilo qui sotto"));
        }
        if let Some(t) = self.login_task.lock().take() {
            t.abort();
        }
        let scopes = SCOPES.join(" ");
        let res = self.post_form_ok(&format!("{}/oauth2/device", id_base()), &[("client_id", &client_id), ("scopes", &scopes)]).await?;
        let device_code = res.s("device_code").ok_or_else(|| tr!("Twitch non ha restituito un codice"))?.to_string();
        let interval = res.int("interval").unwrap_or(5).max(1) as u64;
        let expires_in = res.int("expires_in").unwrap_or(1800).max(1) as u64;
        let uri = res.s("verification_uri").unwrap_or("https://www.twitch.tv/activate").to_string();
        *self.login.lock() = Some(json!({
            "userCode": res.s("user_code"),
            "uri": uri,
            "expiresAt": now_ms() + expires_in as i64 * 1000,
        }));
        *self.error.lock() = None;
        if dev_url("PADNOOK_DEV_TWITCH_ID").is_none() {
            if let Err(e) = crate::platform::launch(&uri, None, None) {
                log_info!("Unable to open the browser: {e}");
            }
        }
        let me = self.clone();
        let deadline = Instant::now() + Duration::from_secs(expires_in);
        *self.login_task.lock() = Some(tokio::spawn(async move { me.poll_login(client_id, device_code, interval, deadline).await }));
        Ok(())
    }

    pub fn cancel_login(&self) {
        if let Some(t) = self.login_task.lock().take() {
            t.abort();
        }
        *self.login.lock() = None;
    }

    async fn poll_login(self: Arc<Self>, client_id: String, device_code: String, mut interval: u64, deadline: Instant) {
        let scopes = SCOPES.join(" ");
        while Instant::now() < deadline {
            tokio::time::sleep(Duration::from_secs(interval)).await;
            let form = [
                ("client_id", client_id.as_str()),
                ("scopes", scopes.as_str()),
                ("device_code", device_code.as_str()),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ];
            let (status, body) = match self.post_form(&format!("{}/oauth2/token", id_base()), &form).await {
                Ok(r) => r,
                Err(e) => {
                    *self.error.lock() = Some(tr!("Accesso non riuscito: {0}", e));
                    *self.login.lock() = None;
                    return;
                }
            };
            if status == StatusCode::OK {
                if let Err(e) = self.store_tokens(&body).await {
                    *self.error.lock() = Some(tr!("Accesso non riuscito: {0}", e));
                    *self.login.lock() = None;
                    return;
                }
                *self.login.lock() = None;
                log_info!("Twitch: logged in as {}", self.user_login().unwrap_or_default());
                self.kick();
                self.auth_changed();
                return;
            }
            let msg = body.s("message").unwrap_or("").to_lowercase();
            if msg.contains("authorization_pending") {
                continue;
            }
            if msg.contains("slow_down") {
                interval += 5;
                continue;
            }
            *self.error.lock() = Some(if msg.contains("invalid device code") {
                tr!("Accesso non completato o rifiutato: riprova")
            } else {
                tr!("Accesso non riuscito: {0}", body.s("message").unwrap_or(""))
            });
            *self.login.lock() = None;
            return;
        }
        *self.error.lock() = Some(tr!("Il codice è scaduto: premi di nuovo «Accedi con Twitch»"));
        *self.login.lock() = None;
    }

    async fn store_tokens(self: &Arc<Self>, res: &Value) -> AResult<()> {
        let access = res.s("access_token").ok_or("access_token mancante")?;
        let refresh = res.s("refresh_token").ok_or("refresh_token mancante")?;
        self.secrets.set(ACCESS_SECRET, access)?;
        self.secrets.set(REFRESH_SECRET, refresh)?;
        self.validate(access).await.map(|_| ())
    }

    pub fn logout(self: &Arc<Self>) {
        self.secrets.delete(ACCESS_SECRET);
        self.secrets.delete(REFRESH_SECRET);
        self.update_settings(|o| {
            o.remove("user");
        });
        self.granted.lock().clear();
        *self.error.lock() = None;
        self.publish_disconnected();
        self.auth_changed();
    }

    /// GET /validate: required at startup and every hour. Ok(false) if the token is invalid.
    async fn validate(self: &Arc<Self>, access: &str) -> AResult<bool> {
        let res = self.http.get(format!("{}/oauth2/validate", id_base())).header("Authorization", format!("OAuth {access}")).send().await.map_err(|_| offline())?;
        if res.status() == StatusCode::UNAUTHORIZED {
            return Ok(false);
        }
        if !res.status().is_success() {
            return Err(tr!("Twitch: {0}", tr!("errore {0}", res.status().as_u16())));
        }
        let o: Value = res.json().await.unwrap_or(json!({}));
        *self.granted.lock() = o.arr("scopes").into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        let id = o.s("user_id").map(str::to_string);
        let login = o.s("login").map(str::to_string);
        if let Some(id) = &id {
            if Some(id) != self.user_id().as_ref() || login != self.user_login() || self.user_name().is_none() {
                let mut name = login.clone();
                if let Ok(Some(u)) = self.helix(Method::GET, "users", Some(&format!("id={id}")), None, Some(access)).await {
                    if let Some(n) = u.get("data").and_then(|d| d.get(0)).and_then(|d| d.s("display_name")) {
                        name = Some(n.to_string());
                    }
                }
                let (id, login) = (id.clone(), login.clone());
                self.update_settings(|s| {
                    s.insert("user".into(), json!({ "id": id, "login": login, "name": name }));
                });
            }
        }
        *self.next_validate.lock() = Instant::now() + Duration::from_secs(3600);
        *self.error.lock() = None;
        let shown = self.user_name().or(login).unwrap_or_else(|| tr!("Connesso"));
        self.live.publish("twitch.conn", v(shown).state(true).j());
        Ok(true)
    }

    /// Refresh tokens are single-use: the new one is stored before anything else.
    async fn refresh(self: &Arc<Self>, used_access: &str) -> Option<String> {
        let _g = self.refresh_gate.lock().await;
        let current = self.secrets.get(ACCESS_SECRET);
        if let Some(c) = &current {
            if c != used_access {
                return current; // another call refreshed already
            }
        }
        let refresh = self.secrets.get(REFRESH_SECRET)?;
        let client_id = self.client_id();
        let form = [("client_id", client_id.as_str()), ("grant_type", "refresh_token"), ("refresh_token", refresh.as_str())];
        let (status, body) = self.post_form(&format!("{}/oauth2/token", id_base()), &form).await.ok()?;
        if status != StatusCode::OK {
            if status == StatusCode::BAD_REQUEST || status == StatusCode::UNAUTHORIZED {
                // Expired (public-client refresh tokens last 30 days) or revoked: log in again.
                self.secrets.delete(ACCESS_SECRET);
                self.secrets.delete(REFRESH_SECRET);
                *self.error.lock() = Some(tr!("Accesso a Twitch scaduto: premi «Accedi con Twitch»"));
                self.publish_disconnected();
                self.auth_changed();
            }
            return None;
        }
        if let Some(r) = body.s("refresh_token") {
            let _ = self.secrets.set(REFRESH_SECRET, r);
        }
        let access = body.s("access_token").map(str::to_string);
        if let Some(a) = &access {
            let _ = self.secrets.set(ACCESS_SECRET, a);
        }
        access
    }

    // ---- Helix --------------------------------------------------------------------------------

    /// Calls https://api.twitch.tv/helix/PATH. Refreshes the token once on 401.
    pub fn helix<'a>(
        self: &'a Arc<Self>,
        method: Method,
        path: &'a str,
        query: Option<&'a str>,
        body: Option<Value>,
        token_override: Option<&'a str>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = AResult<Option<Value>>> + Send + 'a>> {
        Box::pin(async move {
            let mut token = match token_override.map(str::to_string).or_else(|| self.secrets.get(ACCESS_SECRET)) {
                Some(t) => t,
                None => {
                    if !self.secrets.has(REFRESH_SECRET) {
                        return Err(tr!("Twitch non collegato: accedi dal pannello del profilo → Twitch"));
                    }
                    self.refresh("").await.ok_or_else(|| tr!("Twitch non collegato: accedi di nuovo"))?
                }
            };
            let url = match query.filter(|q| !q.is_empty()) {
                Some(q) => format!("{}/helix/{path}?{q}", api_base()),
                None => format!("{}/helix/{path}", api_base()),
            };
            let client_id = self.client_id();
            for attempt in 0..2 {
                let mut req = self.http.request(method.clone(), &url).bearer_auth(&token).header("Client-Id", &client_id);
                if let Some(b) = &body {
                    req = req.json(b);
                }
                let res = req.send().await.map_err(|_| offline())?;
                let status = res.status();
                let text = res.text().await.unwrap_or_default();
                if status == StatusCode::UNAUTHORIZED && attempt == 0 && token_override.is_none() {
                    token = self.refresh(&token).await.ok_or_else(|| tr!("Accesso a Twitch scaduto: accedi di nuovo"))?;
                    continue;
                }
                let json: Option<Value> = if text.is_empty() { None } else { serde_json::from_str(&text).ok() };
                if status.is_success() {
                    return Ok(json);
                }
                return Err(error_text(status, json.as_ref().and_then(|j| j.s("message"))));
            }
            Err(tr!("Accesso a Twitch scaduto: accedi di nuovo"))
        })
    }

    pub fn require_user(&self) -> AResult<String> {
        self.user_id().ok_or_else(|| tr!("Twitch non collegato: accedi dal pannello del profilo → Twitch"))
    }

    /// User id from a channel name (login), for raid and shoutout.
    pub async fn user_by_login(self: &Arc<Self>, login: &str) -> AResult<(String, String)> {
        let mut login = login.trim().trim_start_matches('@').to_lowercase();
        if login.contains('/') {
            let t = login.trim_end_matches('/').to_string();
            login = t.rsplit('/').next().unwrap_or("").to_string(); // twitch.tv/name
        }
        if login.is_empty() {
            return Err(tr!("Nome del canale mancante"));
        }
        let q = format!("login={}", urlencoding::encode(&login));
        let r = self.helix(Method::GET, "users", Some(&q), None, None).await?;
        let u = r.as_ref().and_then(|r| r.get("data")).and_then(|d| d.get(0)).ok_or_else(|| tr!("Canale «{0}» non trovato", login))?;
        Ok((u.s("id").unwrap_or("").to_string(), u.s("display_name").map(str::to_string).unwrap_or(login)))
    }

    pub async fn search_categories(self: &Arc<Self>, q: &str) -> AResult<Value> {
        let query = format!("query={}&first=15", urlencoding::encode(q));
        let r = self.helix(Method::GET, "search/categories", Some(&query), None, None).await?;
        let list: Vec<Value> = r
            .as_ref()
            .and_then(|r| r.arr("data"))
            .into_iter()
            .flatten()
            .map(|c| {
                json!({
                    "id": c.s("id"),
                    "name": c.s("name"),
                    "art": c.s("box_art_url").map(|a| a.replace("{width}", "52").replace("{height}", "72")),
                })
            })
            .collect();
        Ok(Value::Array(list))
    }

    // ---- Live sources -------------------------------------------------------------------------

    fn publish_disconnected(&self) {
        self.live.publish("twitch.conn", v(tr!("Non connesso")).state(false).j());
        self.live.publish("twitch.live", v("—").state(false).sub(tr!("Twitch non connesso")).j());
    }

    pub fn publish_live(&self, live: bool, started_at: Option<&str>) {
        self.live.publish("twitch.live", v(if live { tr!("IN DIRETTA") } else { "Offline".into() }).state(live).j());
        let started = if live { started_at.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.timestamp_millis()) } else { None };
        let uptime = match started {
            None => v("Offline").state(false).j(),
            Some(start) => {
                let el = (now_ms() - start).max(0);
                v(format_ms(el, false))
                    .state(true)
                    .set(
                        "timer",
                        // Absolute start: devices compute the time themselves (no per-second broadcast).
                        json!({ "mode": "stopwatch", "durationMs": 0, "elapsedMs": el, "running": true, "startedAtMs": start }),
                    )
                    .j()
            }
        };
        self.live.publish("twitch.uptime", uptime);
    }

    pub fn publish_chat_settings(&self, s: &Value) {
        let p = |mode: &str, on: bool, sub: Option<String>| {
            let mut val = v(if on { "ON" } else { "OFF" }).state(on);
            if let Some(sub) = sub {
                val = val.sub(sub);
            }
            self.live.publish(format!("twitch.chat:{mode}"), val.j());
        };
        let slow = s.bool_("slow_mode").unwrap_or(false);
        let slow_sec = s.int("slow_mode_wait_time").or(s.int("slow_mode_wait_time_seconds"));
        p("slow", slow, slow_sec.filter(|_| slow).map(|x| format!("{x} s")));
        let fol = s.bool_("follower_mode").unwrap_or(false);
        let fol_min = s.int("follower_mode_duration").or(s.int("follower_mode_duration_minutes"));
        p("follower", fol, fol_min.filter(|m| fol && *m > 0).map(|x| format!("{x} min")));
        p("sub", s.bool_("subscriber_mode").unwrap_or(false), None);
        p("emote", s.bool_("emote_mode").unwrap_or(false), None);
    }

    /// Last follower / sub / raid: kept in settings so they survive a restart.
    pub fn publish_last(&self, kind: &str, text: &str, sub: Option<&str>, save: bool) {
        let mut val = v(text);
        if let Some(s) = sub {
            val = val.sub(s);
        }
        self.live.publish(format!("twitch.last:{kind}"), val.j());
        if save {
            let (kind, text, sub) = (kind.to_string(), text.to_string(), sub.map(str::to_string));
            self.update_settings(|o| {
                let mut last = o.get("last").and_then(Value::as_object).cloned().unwrap_or_default();
                last.insert(kind, json!({ "text": text, "sub": sub }));
                o.insert("last".into(), Value::Object(last));
            });
        }
    }

    fn publish_saved(&self) {
        let st = self.settings();
        let last = st.obj("last").cloned().unwrap_or_default();
        for (k, val) in &last {
            self.publish_last(k, val.s("text").unwrap_or("—"), val.s("sub"), false);
        }
        for k in ["follower", "sub", "raid", "cheer", "redeem"] {
            if !last.contains_key(k) {
                self.live.publish(format!("twitch.last:{k}"), v("—").j());
            }
        }
    }

    /// Requests a refresh of the polled values soon (after an action that changes them).
    pub fn kick(&self) {
        *self.next_poll.lock() = Instant::now() + Duration::from_secs(1);
    }

    async fn main_loop(self: Arc<Self>) {
        self.publish_saved();
        if !self.logged_in() {
            self.publish_disconnected();
        } else {
            self.ensure_eventsub();
        }
        loop {
            if self.logged_in() {
                if let Err(e) = self.tick().await {
                    *self.error.lock() = Some(e);
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    async fn tick(self: &Arc<Self>) -> AResult<()> {
        let due = Instant::now() >= *self.next_validate.lock();
        if due {
            *self.next_validate.lock() = Instant::now() + Duration::from_secs(300); // retry soon if offline
            let access = self.secrets.get(ACCESS_SECRET);
            let ok = match &access {
                Some(a) => self.validate(a).await?,
                None => false,
            };
            if !ok {
                if let Some(fresh) = self.refresh(access.as_deref().unwrap_or("")).await {
                    self.validate(&fresh).await?;
                }
            }
        }
        if self.live.has_clients() && Instant::now() >= *self.next_poll.lock() {
            *self.next_poll.lock() = Instant::now() + Duration::from_secs(60);
            self.poll().await?;
        }
        Ok(())
    }

    async fn poll(self: &Arc<Self>) -> AResult<()> {
        let id = self.require_user()?;
        let first = |r: &Option<Value>| r.as_ref().and_then(|r| r.get("data")).and_then(|d| d.get(0)).cloned();
        let streams = self.helix(Method::GET, "streams", Some(&format!("user_id={id}")), None, None).await?;
        let stream = first(&streams);
        self.publish_live(stream.is_some(), stream.as_ref().and_then(|s| s.s("started_at")));
        let viewers = stream.as_ref().and_then(|s| s.int("viewer_count"));
        self.live.publish(
            "twitch.viewers",
            match viewers {
                None => v("—").sub("offline").j(),
                Some(n) => v(n.to_string()).value(n as f64).j(),
            },
        );

        let fol = self.helix(Method::GET, "channels/followers", Some(&format!("broadcaster_id={id}&first=1")), None, None).await?;
        if let Some(total) = fol.as_ref().and_then(|f| f.int("total")) {
            self.live.publish("twitch.followers", v(crate::core::i18n::num(total as f64)).value(total as f64).j());
        }
        if let Some(f) = first(&fol) {
            if self.settings().get("last").and_then(|l| l.get("follower")).is_none() {
                self.publish_last("follower", f.s("user_name").unwrap_or("—"), None, true);
            }
        }

        match self.helix(Method::GET, "subscriptions", Some(&format!("broadcaster_id={id}&first=1")), None, None).await {
            Ok(subs) => {
                if let Some(n) = subs.as_ref().and_then(|s| s.int("total")) {
                    self.live.publish("twitch.subs", v(crate::core::i18n::num(n as f64)).value(n as f64).j());
                }
            }
            Err(_) => self.live.publish("twitch.subs", v("—").sub(tr!("non affiliato")).j()),
        }

        let ch = self.helix(Method::GET, "channels", Some(&format!("broadcaster_id={id}")), None, None).await?;
        if let Some(info) = first(&ch) {
            let mut val = v(info.s("title").unwrap_or(""));
            if let Some(g) = info.s("game_name") {
                val = val.sub(g);
            }
            self.live.publish("twitch.title", val.j());
        }

        let chat = self.helix(Method::GET, "chat/settings", Some(&format!("broadcaster_id={id}&moderator_id={id}")), None, None).await?;
        if let Some(cs) = first(&chat) {
            self.publish_chat_settings(&cs);
        }
        Ok(())
    }

    /// Current chat settings (for the chat-mode toggles).
    pub async fn chat_settings(self: &Arc<Self>) -> AResult<Value> {
        let id = self.require_user()?;
        let r = self.helix(Method::GET, "chat/settings", Some(&format!("broadcaster_id={id}&moderator_id={id}")), None, None).await?;
        Ok(r.as_ref().and_then(|r| r.get("data")).and_then(|d| d.get(0)).cloned().unwrap_or(json!({})))
    }

    /// "Prova connessione": validates the token now.
    pub async fn test(self: &Arc<Self>) -> AResult<()> {
        let access = match self.secrets.get(ACCESS_SECRET) {
            Some(a) => a,
            None => self.refresh("").await.ok_or_else(|| tr!("Twitch non collegato"))?,
        };
        if !self.validate(&access).await? {
            let fresh = self.refresh(&access).await.ok_or_else(|| tr!("Accesso a Twitch scaduto: accedi di nuovo"))?;
            if !self.validate(&fresh).await? {
                return Err(tr!("Token non valido: accedi di nuovo"));
            }
        }
        self.kick();
        self.ensure_eventsub();
        Ok(())
    }

    // ---- HTTP helpers -------------------------------------------------------------------------

    async fn post_form(&self, url: &str, form: &[(&str, &str)]) -> AResult<(StatusCode, Value)> {
        let res = self.http.post(url).form(form).send().await.map_err(|_| offline())?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        let body = serde_json::from_str::<Value>(&text).ok().filter(Value::is_object).unwrap_or_else(|| json!({ "message": crate::util::truncate_chars(&text, 200) }));
        Ok((status, body))
    }

    async fn post_form_ok(&self, url: &str, form: &[(&str, &str)]) -> AResult<Value> {
        let (status, body) = self.post_form(url, form).await?;
        if status != StatusCode::OK {
            return Err(format!("Twitch: {}", body.s("message").map(str::to_string).unwrap_or_else(|| tr!("errore {0}", status.as_u16()))));
        }
        Ok(body)
    }

    // ---- EventSub -----------------------------------------------------------------------------

    /// Login state changed: reconnect with the new user, or stop after logout.
    fn auth_changed(self: &Arc<Self>) {
        if let Some(t) = self.es.task.lock().take() {
            t.abort();
        }
        self.es.connected.store(false, Ordering::SeqCst);
        self.ensure_eventsub();
    }

    fn ensure_eventsub(self: &Arc<Self>) {
        let mut g = self.es.task.lock();
        if g.as_ref().is_some_and(|t| !t.is_finished()) || !self.logged_in() {
            return;
        }
        let me = self.clone();
        *g = Some(tokio::spawn(async move { me.eventsub_loop().await }));
    }

    async fn eventsub_loop(self: Arc<Self>) {
        let mut backoff = 2u64;
        while self.logged_in() {
            let started = Instant::now();
            if let Err(e) = self.eventsub_run().await {
                *self.es.error.lock() = Some(e);
            }
            self.es.connected.store(false, Ordering::SeqCst);
            if started.elapsed() > Duration::from_secs(120) {
                backoff = 2;
            }
            tokio::time::sleep(Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(120);
        }
        self.es.connected.store(false, Ordering::SeqCst);
    }

    async fn eventsub_run(self: &Arc<Self>) -> AResult<()> {
        let lost = || tr!("Connessione agli eventi Twitch persa, riconnessione…");
        let (mut ws, _) = tokio_tungstenite::connect_async(eventsub_url()).await.map_err(|_| lost())?;
        let mut subscribed = false;
        let mut keepalive = 30u64;
        loop {
            // No message (not even a keepalive) within the timeout: the connection is dead.
            let msg = match tokio::time::timeout(Duration::from_secs(keepalive + 10), ws.next()).await {
                Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<Value>(&t).unwrap_or(Value::Null),
                Ok(Some(Ok(Message::Ping(p)))) => {
                    let _ = ws.send(Message::Pong(p)).await;
                    continue;
                }
                Ok(Some(Ok(Message::Close(_)))) | Ok(None) | Ok(Some(Err(_))) | Err(_) => return Err(lost()),
                Ok(Some(Ok(_))) => continue,
            };
            let kind = msg.get("metadata").and_then(|m| m.s("message_type")).unwrap_or("");
            let payload = msg.get("payload").cloned().unwrap_or(Value::Null);
            let session = payload.get("session").cloned().unwrap_or(Value::Null);
            match kind {
                "session_welcome" => {
                    keepalive = session.int("keepalive_timeout_seconds").unwrap_or(keepalive as i64).max(5) as u64;
                    self.es.connected.store(true, Ordering::SeqCst);
                    *self.es.error.lock() = None;
                    if !subscribed {
                        let sid = session.s("id").ok_or_else(lost)?.to_string();
                        self.subscribe_all(&sid).await?;
                        subscribed = true;
                    }
                }
                "session_reconnect" => {
                    // Open the new connection first; subscriptions carry over.
                    let next = session.s("reconnect_url").map(str::to_string).unwrap_or_else(eventsub_url);
                    let (mut new_ws, _) = tokio_tungstenite::connect_async(next).await.map_err(|_| lost())?;
                    let welcome = match tokio::time::timeout(Duration::from_secs(15), new_ws.next()).await {
                        Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<Value>(&t).unwrap_or(Value::Null),
                        _ => return Err(lost()),
                    };
                    if welcome.get("metadata").and_then(|m| m.s("message_type")) != Some("session_welcome") {
                        return Err(lost());
                    }
                    let _ = ws.close(None).await;
                    ws = new_ws;
                }
                "notification" => {
                    let sub_type = msg.get("metadata").and_then(|m| m.s("subscription_type")).unwrap_or("").to_string();
                    let ev = payload.get("event").cloned().unwrap_or(json!({}));
                    self.on_notification(&sub_type, &ev);
                }
                "revocation" => {
                    let sub = payload.get("subscription").cloned().unwrap_or(Value::Null);
                    *self.es.error.lock() = Some(tr!("Twitch ha revocato l'evento {0} ({1})", sub.s("type").unwrap_or(""), sub.s("status").unwrap_or("")));
                }
                _ => {}
            }
        }
    }

    async fn subscribe_all(self: &Arc<Self>, session_id: &str) -> AResult<()> {
        let id = self.require_user()?;
        let b = || json!({ "broadcaster_user_id": id });
        let subs = vec![
            ("channel.follow", "2", json!({ "broadcaster_user_id": id, "moderator_user_id": id })),
            ("channel.subscribe", "1", b()),
            ("channel.subscription.gift", "1", b()),
            ("channel.subscription.message", "1", b()),
            ("channel.raid", "1", json!({ "to_broadcaster_user_id": id })),
            ("channel.cheer", "1", b()),
            ("channel.channel_points_custom_reward_redemption.add", "1", b()),
            ("stream.online", "1", b()),
            ("stream.offline", "1", b()),
            ("channel.update", "2", b()),
            ("channel.chat_settings.update", "1", json!({ "broadcaster_user_id": id, "user_id": id })),
        ];
        self.es.failed.lock().clear();
        // In parallel: Twitch closes the socket if nothing is subscribed within 10 s.
        let calls = subs.into_iter().map(|(kind, version, condition)| {
            let me = self.clone();
            let body = json!({
                "type": kind,
                "version": version,
                "condition": condition,
                "transport": { "method": "websocket", "session_id": session_id },
            });
            async move {
                if let Err(e) = me.helix(Method::POST, "eventsub/subscriptions", None, Some(body), None).await {
                    // e.g. subs/cheers on a channel that is not affiliate, or a missing scope.
                    me.es.failed.lock().push(format!("{kind}: {e}"));
                    log_info!("Twitch EventSub {kind} not subscribed: {e}");
                }
            }
        });
        futures_util::future::join_all(calls).await;
        Ok(())
    }

    fn on_notification(self: &Arc<Self>, kind: &str, e: &Value) {
        let anon = tr!("Anonimo");
        let u = |prefix: &str| e.s(&format!("{prefix}_name")).or(e.s(&format!("{prefix}_login"))).map(str::to_string).unwrap_or_else(|| anon.clone());
        let tier = |t: Option<&str>| match t {
            Some("2000") => "Tier 2",
            Some("3000") => "Tier 3",
            _ => "Tier 1",
        };
        let user = u("user");
        let ev: Option<StreamEvent> = match kind {
            "channel.follow" => {
                self.publish_last("follower", &user, None, true);
                Some(StreamEvent::new("follow", &user, None, None, None, tr!("{0} ti segue", user)))
            }
            "channel.subscribe" => {
                if e.bool_("is_gift") == Some(true) {
                    None // counted by the gift event
                } else {
                    let t = tier(e.s("tier"));
                    self.publish_last("sub", &user, Some(t), true);
                    Some(StreamEvent::new("sub", &user, None, None, None, tr!("{0} si è abbonato ({1})", user, t)))
                }
            }
            "channel.subscription.gift" => {
                let gifter = if e.bool_("is_anonymous") == Some(true) { anon.clone() } else { user.clone() };
                let total = e.num("total").unwrap_or(1.0);
                let text = format!("{gifter} regala {total:.0} sub");
                self.publish_last("sub", &gifter, Some(&format!("regala {total:.0} sub")), true);
                Some(StreamEvent::new("gift", &gifter, Some(total), None, None, text))
            }
            "channel.subscription.message" => {
                let months = e.num("cumulative_months").unwrap_or(1.0);
                let text = e.get("message").and_then(|m| m.s("text")).map(str::to_string);
                self.publish_last("sub", &user, Some(&format!("{months:.0} mesi")), true);
                Some(StreamEvent::new("resub", &user, Some(months), None, text, format!("{user} rinnova ({months:.0} mesi)")))
            }
            "channel.raid" => {
                let viewers = e.num("viewers").unwrap_or(0.0);
                let from = u("from_broadcaster_user");
                self.publish_last("raid", &from, Some(&format!("{viewers:.0} spettatori")), true);
                Some(StreamEvent::new("raid", &from, Some(viewers), None, None, tr!("Raid di {0} con {1} spettatori", from, format!("{viewers:.0}"))))
            }
            "channel.cheer" => {
                let bits = e.num("bits").unwrap_or(0.0);
                let who = if e.bool_("is_anonymous") == Some(true) { anon.clone() } else { user.clone() };
                self.publish_last("cheer", &who, Some(&format!("{bits:.0} bits")), true);
                Some(StreamEvent::new("cheer", &who, Some(bits), None, e.s("message").map(str::to_string), format!("{who}: {bits:.0} bits")))
            }
            "channel.channel_points_custom_reward_redemption.add" => {
                let reward = e.get("reward").and_then(|r| r.s("title")).unwrap_or("").to_string();
                self.publish_last("redeem", &user, Some(&reward), true);
                let cost = e.get("reward").and_then(|r| r.num("cost"));
                Some(StreamEvent::new("redeem", &user, cost, Some(reward.clone()), e.s("user_input").map(str::to_string), format!("{user}: {reward}")))
            }
            "stream.online" => {
                self.publish_live(true, e.s("started_at"));
                self.kick();
                Some(StreamEvent::new("online", &u("broadcaster_user"), None, None, None, tr!("Diretta iniziata")))
            }
            "stream.offline" => {
                self.publish_live(false, None);
                self.kick();
                Some(StreamEvent::new("offline", &u("broadcaster_user"), None, None, None, tr!("Diretta terminata")))
            }
            "channel.update" => {
                let mut val = v(e.s("title").unwrap_or(""));
                if let Some(c) = e.s("category_name") {
                    val = val.sub(c);
                }
                self.live.publish("twitch.title", val.j());
                None
            }
            "channel.chat_settings.update" => {
                self.publish_chat_settings(e);
                None
            }
            _ => None,
        };
        if let Some(ev) = ev {
            self.events.emit(&ev);
        }
    }
}

fn error_text(code: StatusCode, message: Option<&str>) -> String {
    match code.as_u16() {
        403 => tr!("Twitch: permesso mancante ({0}). Accedi di nuovo per concedere i permessi", message.unwrap_or("")),
        429 => tr!("Twitch: troppe richieste, riprova tra poco{0}", message.map(|m| format!(" ({m})")).unwrap_or_default()),
        n => format!("Twitch: {}", message.map(str::to_string).unwrap_or_else(|| tr!("errore {0}", n))),
    }
}
