//! Discord desktop app through its local RPC: the named pipe "discord-ipc-N" (Windows) or the Unix socket
//! of the same name (macOS, Linux), frames of [opcode i32 LE][length i32 LE][JSON]. Voice control needs the
//! rpc.voice.* scopes, which Discord only grants to the owner (and testers) of an application: the user
//! creates their own app on the Developer Portal and enters its Client ID and Client Secret. Login =
//! AUTHORIZE (popup in Discord) → code exchanged for tokens → AUTHENTICATE. Tokens stay in the secret store.
//! Live sources: discord.conn, discord.mute, discord.deaf, discord.invol, discord.outvol, discord.channel, discord.ptt.

use super::{LiveService, v};
use crate::core::config::ConfigStore;
use crate::core::secrets::SecretStore;
use crate::util::{AResult, JsonExt, random_bytes};
use crate::{log_info, tr};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Notify, mpsc, oneshot};

pub const REDIRECT_URI: &str = "http://localhost";
const SECRET_NAME: &str = "__discord.secret";
const REFRESH_NAME: &str = "__discord.refresh";
const ACCESS_NAME: &str = "__discord.access";
const SCOPES: &[&str] = &["rpc", "rpc.voice.read", "rpc.voice.write", "identify"];

const OP_HANDSHAKE: i32 = 0;
const OP_FRAME: i32 = 1;
const OP_CLOSE: i32 = 2;
const OP_PING: i32 = 3;
const OP_PONG: i32 = 4;

fn dev_env(name: &str) -> Option<String> {
    if std::env::var("PADNOOK_DEV").as_deref() != Ok("1") {
        return None;
    }
    std::env::var(name).ok().filter(|u| !u.is_empty())
}
fn pipe_prefix() -> String {
    dev_env("PADNOOK_DEV_DISCORD_PIPE").unwrap_or_else(|| "discord-ipc-".into())
}
fn api_base() -> String {
    dev_env("PADNOOK_DEV_DISCORD_API").map(|a| a.trim_end_matches('/').to_string()).unwrap_or_else(|| "https://discord.com/api".into())
}

type Reply = Result<Value, String>;

pub struct Discord {
    config: Arc<ConfigStore>,
    secrets: Arc<SecretStore>,
    live: Arc<LiveService>,
    http: reqwest::Client,
    pending: Mutex<HashMap<String, oneshot::Sender<Reply>>>,
    tx: Mutex<Option<mpsc::UnboundedSender<(i32, Value)>>>,
    ready: Notify,
    connected: AtomicBool,
    authorized: AtomicBool,
    login_pending: AtomicBool,
    user: Mutex<Option<String>>,
    last_error: Mutex<Option<String>>,
    voice: Mutex<Option<Value>>,
    reconnect: Notify,
}

impl Discord {
    pub fn new(config: Arc<ConfigStore>, secrets: Arc<SecretStore>, live: Arc<LiveService>) -> Arc<Self> {
        Arc::new(Self {
            config,
            secrets,
            live,
            http: reqwest::Client::builder().timeout(Duration::from_secs(15)).build().unwrap_or_default(),
            pending: Mutex::new(HashMap::new()),
            tx: Mutex::new(None),
            ready: Notify::new(),
            connected: AtomicBool::new(false),
            authorized: AtomicBool::new(false),
            login_pending: AtomicBool::new(false),
            user: Mutex::new(None),
            last_error: Mutex::new(None),
            voice: Mutex::new(None),
            reconnect: Notify::new(),
        })
    }

    // ---- Settings -----------------------------------------------------------------------------

    fn settings(&self) -> (bool, String) {
        let o = self.config.setting("discord");
        (o.bool_("enabled").unwrap_or(true), o.s("clientId").unwrap_or("").trim().to_string())
    }

    fn expires_at(&self) -> i64 {
        self.config.setting("discord").int("expiresAt").unwrap_or(0)
    }

    pub fn info(&self) -> Value {
        let (enabled, client_id) = self.settings();
        json!({
            "enabled": enabled,
            "clientId": client_id,
            "hasSecret": self.secrets.has(SECRET_NAME),
            "hasToken": self.secrets.has(REFRESH_NAME),
            "connected": self.connected.load(Ordering::SeqCst),
            "authorized": self.authorized.load(Ordering::SeqCst),
            "loginPending": self.login_pending.load(Ordering::SeqCst),
            "user": self.user.lock().clone(),
            "error": self.last_error.lock().clone(),
            "redirectUri": REDIRECT_URI,
        })
    }

    pub fn update_settings(&self, enabled: bool, client_id: &str, secret: Option<&str>) -> AResult<()> {
        let client_id = client_id.trim().to_string();
        if !client_id.chars().all(|c| c.is_ascii_digit()) {
            return Err(tr!("Il Client ID è fatto solo di cifre"));
        }
        let old = self.settings().1;
        let cid = client_id.clone();
        self.config.update_settings(|s| {
            let mut o = s.get("discord").and_then(Value::as_object).cloned().unwrap_or_default();
            o.insert("enabled".into(), json!(enabled));
            o.insert("clientId".into(), json!(cid));
            s.insert("discord".into(), Value::Object(o));
        });
        if let Some(sec) = secret.map(str::trim).filter(|s| !s.is_empty()) {
            self.secrets.set(SECRET_NAME, sec)?;
        }
        // Another application: its tokens are not valid any more.
        if old != client_id {
            self.clear_tokens();
        }
        self.reconnect.notify_waiters();
        Ok(())
    }

    pub fn logout(&self) {
        self.clear_tokens();
        self.reconnect.notify_waiters();
    }

    fn clear_tokens(&self) {
        self.secrets.delete(REFRESH_NAME);
        self.secrets.delete(ACCESS_NAME);
        *self.user.lock() = None;
    }

    // ---- Connection loop ----------------------------------------------------------------------

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            me.disconnected();
            loop {
                let (enabled, client_id) = me.settings();
                if enabled && !client_id.is_empty() {
                    let res = tokio::select! {
                        r = me.run(&client_id) => r,
                        _ = me.reconnect.notified() => Ok(()),
                    };
                    if let Err(e) = res {
                        *me.last_error.lock() = Some(e);
                    }
                    me.disconnected();
                } else {
                    *me.last_error.lock() = None;
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {},
                    _ = me.reconnect.notified() => {},
                }
            }
        });
    }

    fn disconnected(&self) {
        self.connected.store(false, Ordering::SeqCst);
        self.authorized.store(false, Ordering::SeqCst);
        *self.tx.lock() = None;
        *self.voice.lock() = None;
        self.pending.lock().clear();
        self.live.publish("discord.conn", v(tr!("Non connesso")).state(false).j());
        for k in ["discord.mute", "discord.deaf", "discord.ptt"] {
            self.live.publish(k, v(tr!("Discord chiuso")).state(false).j());
        }
        self.live.publish("discord.channel", v("—").state(false).j());
    }

    async fn run(self: &Arc<Self>, client_id: &str) -> AResult<()> {
        let pipe = open_pipe(&pipe_prefix()).await.ok_or_else(|| tr!("Discord non è aperto"))?;
        let (mut read, mut write) = tokio::io::split(pipe);
        let (tx, mut rx) = mpsc::unbounded_channel::<(i32, Value)>();
        let writer = tokio::spawn(async move {
            while let Some((op, payload)) = rx.recv().await {
                let body = payload.to_string().into_bytes();
                let mut frame = Vec::with_capacity(8 + body.len());
                frame.extend_from_slice(&op.to_le_bytes());
                frame.extend_from_slice(&(body.len() as i32).to_le_bytes());
                frame.extend_from_slice(&body);
                if write.write_all(&frame).await.is_err() || write.flush().await.is_err() {
                    break;
                }
            }
        });
        let _ = tx.send((OP_HANDSHAKE, json!({ "v": 1, "client_id": client_id })));
        *self.tx.lock() = Some(tx.clone());
        let ready = self.ready.notified();
        tokio::pin!(ready);
        ready.as_mut().enable();

        let me = self.clone();
        let mut receive = tokio::spawn(async move { me.receive_loop(&mut read, tx).await });
        let first = tokio::select! {
            _ = &mut ready => None,
            r = &mut receive => Some(r.unwrap_or_else(|_| Err(tr!("Discord non è aperto")))),
            _ = tokio::time::sleep(Duration::from_secs(10)) => Some(Err(tr!("Discord non ha risposto alla connessione"))),
        };
        if let Some(r) = first {
            writer.abort();
            receive.abort();
            r?; // surfaces the close reason
            return Err(tr!("Discord non ha risposto alla connessione"));
        }
        self.connected.store(true, Ordering::SeqCst);
        *self.last_error.lock() = None;
        self.live.publish("discord.conn", v(tr!("Accesso richiesto")).state(false).j());

        if self.secrets.has(REFRESH_NAME) {
            let me = self.clone();
            let cid = client_id.to_string();
            tokio::spawn(async move {
                if let Err(e) = me.authenticate(&cid).await {
                    log_info!("Discord authentication failed: {e}");
                    *me.last_error.lock() = Some(e);
                }
            });
        }
        let r = receive.await.unwrap_or(Ok(()));
        writer.abort();
        r
    }

    async fn receive_loop<R: AsyncRead + Unpin>(self: Arc<Self>, read: &mut R, tx: mpsc::UnboundedSender<(i32, Value)>) -> AResult<()> {
        let closed = || tr!("Discord non è aperto");
        let mut header = [0u8; 8];
        loop {
            read.read_exact(&mut header).await.map_err(|_| closed())?;
            let op = i32::from_le_bytes(header[0..4].try_into().unwrap());
            let len = i32::from_le_bytes(header[4..8].try_into().unwrap());
            if !(0..=8 * 1024 * 1024).contains(&len) {
                return Err(tr!("Frame Discord non valido"));
            }
            let mut body = vec![0u8; len as usize];
            read.read_exact(&mut body).await.map_err(|_| closed())?;
            let msg: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            match op {
                OP_FRAME if msg.is_object() => self.on_frame(&msg),
                OP_PING => {
                    let _ = tx.send((OP_PONG, if msg.is_object() { msg } else { json!({}) }));
                }
                OP_CLOSE => {
                    // e.g. code 4000 "Invalid Client ID".
                    return Err(match msg.s("message").filter(|m| !m.is_empty()) {
                        Some(reason) => tr!("Discord ha chiuso la connessione: {0}", reason),
                        None => tr!("Discord ha chiuso la connessione"),
                    });
                }
                _ => {}
            }
        }
    }

    fn on_frame(self: &Arc<Self>, msg: &Value) {
        let cmd = msg.s("cmd");
        let evt = msg.s("evt");
        if cmd == Some("DISPATCH") {
            match evt {
                Some("READY") => self.ready.notify_waiters(),
                Some("VOICE_SETTINGS_UPDATE") => self.publish_voice(msg.get("data")),
                Some("VOICE_CHANNEL_SELECT") => {
                    let me = self.clone();
                    tokio::spawn(async move { me.refresh_channel().await });
                }
                _ => {}
            }
            return;
        }
        let Some(nonce) = msg.s("nonce") else { return };
        let Some(tx) = self.pending.lock().remove(nonce) else { return };
        let reply = if evt == Some("ERROR") {
            Err(msg.get("data").and_then(|d| d.s("message")).map(str::to_string).unwrap_or_else(|| tr!("Errore di Discord")))
        } else {
            Ok(msg.get("data").cloned().unwrap_or(Value::Null))
        };
        let _ = tx.send(reply);
    }

    fn not_connected(&self) -> String {
        match self.last_error.lock().clone() {
            Some(e) => tr!("Discord non connesso: {0}", e),
            None => tr!("Discord non connesso"),
        }
    }

    /// Sends an RPC command and waits for its answer.
    async fn call(&self, cmd: &str, args: Option<Value>, evt: Option<&str>, timeout: Duration) -> AResult<Value> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(self.not_connected());
        }
        let sender = self.tx.lock().clone().ok_or_else(|| self.not_connected())?;
        let nonce = hex::encode(random_bytes(16));
        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(nonce.clone(), tx);
        let mut payload = json!({ "cmd": cmd, "args": args.unwrap_or(json!({})), "nonce": nonce });
        if let Some(e) = evt {
            payload["evt"] = json!(e);
        }
        if sender.send((OP_FRAME, payload)).is_err() {
            self.pending.lock().remove(&nonce);
            return Err(self.not_connected());
        }
        let r = match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(self.not_connected()),
            Err(_) => Err(tr!("Discord non risponde")),
        };
        self.pending.lock().remove(&nonce);
        r
    }

    async fn call8(&self, cmd: &str, args: Option<Value>) -> AResult<Value> {
        self.call(cmd, args, None, Duration::from_secs(8)).await
    }

    async fn authorized_call(&self, cmd: &str, args: Option<Value>) -> AResult<Value> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(self.not_connected());
        }
        if !self.authorized.load(Ordering::SeqCst) {
            return Err(tr!("Discord: accesso non ancora fatto (editor → Servizi → Discord → «Accedi con Discord»)"));
        }
        self.call8(cmd, args).await
    }

    // ---- OAuth --------------------------------------------------------------------------------

    /// Editor «Accedi con Discord»: Discord shows its authorization popup, then tokens are saved.
    pub async fn login(self: &Arc<Self>) -> AResult<()> {
        let (_, client_id) = self.settings();
        if client_id.is_empty() {
            return Err(tr!("Inserisci prima il Client ID"));
        }
        if !self.secrets.has(SECRET_NAME) {
            return Err(tr!("Inserisci prima il Client Secret"));
        }
        if !self.connected.load(Ordering::SeqCst) {
            return Err(self.not_connected());
        }
        if self.login_pending.swap(true, Ordering::SeqCst) {
            return Err(tr!("Accesso già in corso: conferma la finestra in Discord"));
        }
        let r = async {
            let data = self.call("AUTHORIZE", Some(json!({ "client_id": client_id, "scopes": SCOPES })), None, Duration::from_secs(120)).await.map_err(|e| {
                let l = e.to_lowercase();
                if l.contains("cancel") || l.contains("denied") { tr!("Accesso annullato in Discord") } else { e }
            })?;
            let code = data.s("code").ok_or_else(|| tr!("Discord non ha restituito il codice di accesso"))?.to_string();
            self.token_request(&client_id, &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", REDIRECT_URI)]).await?;
            self.authenticate(&client_id).await
        }
        .await;
        self.login_pending.store(false, Ordering::SeqCst);
        r
    }

    async fn token_request(&self, client_id: &str, form: &[(&str, &str)]) -> AResult<()> {
        let secret = self.secrets.get(SECRET_NAME).ok_or_else(|| tr!("Client Secret mancante o non leggibile: inseriscilo di nuovo"))?;
        let mut all: Vec<(&str, &str)> = form.to_vec();
        all.push(("client_id", client_id));
        all.push(("client_secret", &secret));
        let refresh = form.iter().any(|(k, val)| *k == "grant_type" && *val == "refresh_token");
        let res = self
            .http
            .post(format!("{}/oauth2/token", api_base()))
            .form(&all)
            .send()
            .await
            .map_err(|_| tr!("Impossibile contattare discord.com (connessione a Internet?)"))?;
        let status = res.status();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let err = body.s("error");
            let desc = body.s("error_description").or(err);
            return Err(match err {
                Some("invalid_client") => tr!("Client ID o Client Secret non validi"),
                Some("invalid_grant") if refresh => tr!("Accesso scaduto: premi di nuovo «Accedi con Discord»"),
                Some("invalid_grant") => tr!("Codice rifiutato da Discord: controlla di aver aggiunto il redirect {0} nel Developer Portal (OAuth2 → Redirects)", REDIRECT_URI),
                _ => tr!("Discord ha rifiutato l'accesso ({0})", format!("{}{}", status.as_u16(), desc.map(|d| format!(": {d}")).unwrap_or_default())),
            });
        }
        let access = body.s("access_token").ok_or_else(|| tr!("Risposta di Discord senza token"))?;
        self.secrets.set(ACCESS_NAME, access)?;
        if let Some(r) = body.s("refresh_token").filter(|r| !r.is_empty()) {
            self.secrets.set(REFRESH_NAME, r)?;
        }
        let expires = chrono::Utc::now().timestamp() + body.int("expires_in").unwrap_or(604_800);
        self.config.update_settings(|s| {
            let mut o = s.get("discord").and_then(Value::as_object).cloned().unwrap_or_default();
            o.insert("expiresAt".into(), json!(expires));
            s.insert("discord".into(), Value::Object(o));
        });
        Ok(())
    }

    async fn refresh(&self, client_id: &str) -> AResult<()> {
        let refresh = self.secrets.get(REFRESH_NAME).ok_or_else(|| tr!("Accesso a Discord da rifare"))?;
        self.token_request(client_id, &[("grant_type", "refresh_token"), ("refresh_token", &refresh)]).await
    }

    async fn authenticate(self: &Arc<Self>, client_id: &str) -> AResult<()> {
        // Refresh a day before expiry (access tokens last 7 days).
        if self.secrets.get(ACCESS_NAME).is_none() || chrono::Utc::now().timestamp() > self.expires_at() - 86_400 {
            self.refresh(client_id).await?;
        }
        let auth = |me: Arc<Self>| async move { me.call8("AUTHENTICATE", Some(json!({ "access_token": me.secrets.get(ACCESS_NAME) }))).await };
        let data = match auth(self.clone()).await {
            Ok(d) => d,
            Err(_) => {
                // Revoked or stale access token: one refresh, then retry.
                self.refresh(client_id).await?;
                auth(self.clone()).await?
            }
        };
        let u = data.get("user").cloned().unwrap_or(Value::Null);
        let name = u.s("global_name").or(u.s("username")).map(str::to_string);
        *self.user.lock() = name.clone();
        self.authorized.store(true, Ordering::SeqCst);
        *self.last_error.lock() = None;
        let mut val = v(tr!("Connesso")).state(true);
        if let Some(n) = name {
            val = val.sub(n);
        }
        self.live.publish("discord.conn", val.j());

        self.call("SUBSCRIBE", None, Some("VOICE_SETTINGS_UPDATE"), Duration::from_secs(8)).await?;
        self.call("SUBSCRIBE", None, Some("VOICE_CHANNEL_SELECT"), Duration::from_secs(8)).await?;
        let vs = self.call8("GET_VOICE_SETTINGS", None).await?;
        self.publish_voice(Some(&vs));
        self.refresh_channel().await;
        Ok(())
    }

    // ---- Live state ---------------------------------------------------------------------------

    fn publish_voice(&self, val: Option<&Value>) {
        let Some(vs) = val.filter(|x| x.is_object()) else { return };
        *self.voice.lock() = Some(vs.clone());
        let mute = vs.bool_("mute").unwrap_or(false);
        let deaf = vs.bool_("deaf").unwrap_or(false);
        let ptt = vs.get("mode").and_then(|m| m.s("type")) == Some("PUSH_TO_TALK");
        let in_vol = vs.get("input").and_then(|x| x.num("volume")).unwrap_or(100.0).round();
        let out_vol = vs.get("output").and_then(|x| x.num("volume")).unwrap_or(100.0).round();
        self.live.publish_many(vec![
            ("discord.mute".into(), v(if mute { tr!("Muto") } else { tr!("Mic attivo") }).state(mute).j()),
            ("discord.deaf".into(), v(if deaf { tr!("Silenziato") } else { tr!("Audio attivo") }).state(deaf).j()),
            ("discord.ptt".into(), v(if ptt { "Push-to-talk".to_string() } else { tr!("Attività vocale") }).state(ptt).j()),
            ("discord.invol".into(), v(format!("{in_vol}%")).value(in_vol).j()),
            ("discord.outvol".into(), v(format!("{out_vol}%")).value(out_vol).j()),
        ]);
    }

    async fn refresh_channel(&self) {
        if let Ok(ch) = self.call8("GET_SELECTED_VOICE_CHANNEL", None).await {
            let val = match ch.s("name") {
                Some(n) => v(n).state(true),
                None => v(tr!("Nessun canale")).state(false),
            };
            self.live.publish("discord.channel", val.j());
        }
    }

    // ---- Commands -----------------------------------------------------------------------------

    async fn voice(&self) -> AResult<Value> {
        if let Some(vs) = self.voice.lock().clone() {
            return Ok(vs);
        }
        let vs = self.authorized_call("GET_VOICE_SETTINGS", None).await?;
        if vs.is_object() { Ok(vs) } else { Err(tr!("Impostazioni vocali di Discord non disponibili")) }
    }

    async fn set_voice(&self, args: Value) -> AResult<()> {
        let r = self.authorized_call("SET_VOICE_SETTINGS", Some(args)).await?;
        self.publish_voice(Some(&r));
        Ok(())
    }

    /// Action "discord": mute, deafen, volumes, push-to-talk, join/leave a voice channel.
    pub async fn run_action(&self, a: &Value) -> AResult<()> {
        match a.s("command").unwrap_or("") {
            "toggleMute" => {
                let m = self.voice().await?.bool_("mute").unwrap_or(false);
                self.set_voice(json!({ "mute": !m })).await
            }
            "mute" => self.set_voice(json!({ "mute": true })).await,
            "unmute" => self.set_voice(json!({ "mute": false })).await,
            "toggleDeaf" => {
                let d = self.voice().await?.bool_("deaf").unwrap_or(false);
                self.set_voice(json!({ "deaf": !d })).await
            }
            "deaf" => self.set_voice(json!({ "deaf": true })).await,
            "undeaf" => self.set_voice(json!({ "deaf": false })).await,
            "togglePtt" => {
                let ptt = self.voice().await?.get("mode").and_then(|m| m.s("type")) == Some("PUSH_TO_TALK");
                self.set_voice(json!({ "mode": { "type": if ptt { "VOICE_ACTIVITY" } else { "PUSH_TO_TALK" } } })).await
            }
            "inputVolume" => self.set_voice(json!({ "input": { "volume": a.num("level").unwrap_or(100.0).clamp(0.0, 100.0) } })).await,
            "outputVolume" => self.set_voice(json!({ "output": { "volume": a.num("level").unwrap_or(100.0).clamp(0.0, 200.0) } })).await,
            "join" => {
                let id = a.s("channelId").unwrap_or("").trim();
                if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
                    return Err(tr!("ID del canale vocale mancante o non valido"));
                }
                self.authorized_call("SELECT_VOICE_CHANNEL", Some(json!({ "channel_id": id, "force": true }))).await.map(|_| ())
            }
            "leave" => self.authorized_call("SELECT_VOICE_CHANNEL", Some(json!({ "channel_id": null }))).await.map(|_| ()),
            _ => Err(tr!("Comando Discord non valido")),
        }
    }
}

trait Duplex: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Duplex for T {}

/// Discord listens on the first free name, discord-ipc-0 … discord-ipc-9.
#[cfg(windows)]
async fn open_pipe(prefix: &str) -> Option<Box<dyn Duplex>> {
    for i in 0..10 {
        if let Ok(p) = tokio::net::windows::named_pipe::ClientOptions::new().open(format!(r"\\.\pipe\{prefix}{i}")) {
            return Some(Box::new(p));
        }
    }
    None
}

#[cfg(unix)]
async fn open_pipe(prefix: &str) -> Option<Box<dyn Duplex>> {
    let mut dirs: Vec<std::path::PathBuf> = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"].iter().filter_map(|k| std::env::var_os(k)).map(Into::into).collect();
    dirs.push("/tmp".into());
    // Flatpak and Snap builds of Discord put the socket in a subfolder.
    let subs = ["", "app/com.discordapp.Discord", "snap.discord"];
    for d in &dirs {
        for s in subs {
            for i in 0..10 {
                let path = d.join(s).join(format!("{prefix}{i}"));
                if let Ok(sock) = tokio::net::UnixStream::connect(&path).await {
                    return Some(Box::new(sock));
                }
            }
        }
    }
    None
}
