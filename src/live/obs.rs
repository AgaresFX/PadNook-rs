//! OBS Studio through obs-websocket 5 (built into OBS 28+), on this PC only (127.0.0.1).
//! Live sources: obs.conn, obs.stream, obs.rec, obs.scene, obs.mute:INPUT.

use super::{LiveService, v};
use crate::core::config::ConfigStore;
use crate::core::secrets::SecretStore;
use crate::util::{AResult, JsonExt};
use crate::{log_info, tr};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const SECRET_NAME: &str = "__obs";

pub struct ObsClient {
    config: Arc<ConfigStore>,
    live: Arc<LiveService>,
    secrets: Arc<SecretStore>,
    identified: AtomicBool,
    last_error: Mutex<Option<String>>,
    pending: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    tx: Mutex<Option<mpsc::UnboundedSender<Message>>>,
    reconnect: Notify,
    seq: AtomicU64,
}

impl ObsClient {
    pub fn new(config: Arc<ConfigStore>, live: Arc<LiveService>, secrets: Arc<SecretStore>) -> Arc<Self> {
        let me = Arc::new(Self {
            config,
            live,
            secrets,
            identified: AtomicBool::new(false),
            last_error: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            tx: Mutex::new(None),
            reconnect: Notify::new(),
            seq: AtomicU64::new(0),
        });
        me.migrate_password();
        me
    }

    fn settings(&self) -> (bool, u16, String) {
        let obs = self.config.setting("obs");
        let port = obs.int("port").filter(|p| (1..65536).contains(p)).unwrap_or(4455) as u16;
        (obs.bool_("enabled").unwrap_or(true), port, self.secrets.get(SECRET_NAME).unwrap_or_default())
    }

    /// Up to 1.10 the password was stored in clear text in settings.obs.password.
    fn migrate_password(&self) {
        let Some(plain) = self.config.setting("obs").s("password").map(str::to_string) else { return };
        if !plain.is_empty() {
            let _ = self.secrets.set(SECRET_NAME, &plain);
        }
        self.config.update_settings(|s| {
            if let Some(o) = s.get_mut("obs").and_then(Value::as_object_mut) {
                o.remove("password");
            }
        });
        self.config.flush();
    }

    pub fn public_settings(&self) -> Value {
        let (enabled, port, pw) = self.settings();
        json!({ "enabled": enabled, "port": port, "hasPassword": !pw.is_empty() })
    }

    pub fn update_settings(&self, enabled: bool, port: u16, password: Option<&str>) {
        self.config.update_settings(|s| {
            let mut o = s.get("obs").and_then(Value::as_object).cloned().unwrap_or_default();
            o.insert("enabled".into(), json!(enabled));
            o.insert("port".into(), json!(port));
            o.remove("password");
            s.insert("obs".into(), Value::Object(o));
        });
        if let Some(pw) = password {
            if pw.is_empty() {
                self.secrets.delete(SECRET_NAME);
            } else {
                let _ = self.secrets.set(SECRET_NAME, pw);
            }
        }
        self.reconnect.notify_waiters();
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let (enabled, port, password) = me.settings();
                if enabled {
                    let res = tokio::select! {
                        r = me.run_connection(port, &password) => r,
                        _ = me.reconnect.notified() => Ok(()),
                    };
                    if let Err(e) = res {
                        *me.last_error.lock() = Some(e);
                    }
                    me.disconnected();
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {},
                    _ = me.reconnect.notified() => {},
                }
            }
        });
    }

    fn disconnected(&self) {
        self.identified.store(false, Ordering::SeqCst);
        self.pending.lock().clear();
        *self.tx.lock() = None;
        self.live.publish("obs.conn", v(tr!("Non connesso")).state(false).j());
        self.live.publish("obs.stream", v(tr!("OBS chiuso")).state(false).j());
        self.live.publish("obs.rec", v(tr!("OBS chiuso")).state(false).j());
    }

    async fn run_connection(self: &Arc<Self>, port: u16, password: &str) -> Result<(), String> {
        let mut req = format!("ws://127.0.0.1:{port}").into_client_request().map_err(|e| e.to_string())?;
        req.headers_mut().insert("Sec-WebSocket-Protocol", "obswebsocket.json".parse().unwrap());
        let ws = match tokio::time::timeout(Duration::from_secs(3), tokio_tungstenite::connect_async(req)).await {
            Ok(Ok((ws, _))) => ws,
            _ => return Err(tr!("OBS non è aperto o il server WebSocket è disattivato")),
        };
        let (mut sink, mut stream) = ws.split();
        let hello = match stream.next().await {
            Some(Ok(Message::Text(t))) => serde_json::from_str::<Value>(&t).unwrap_or(Value::Null),
            _ => return Err(tr!("Nessuna risposta da OBS")),
        };
        let mut identify = json!({ "rpcVersion": 1, "eventSubscriptions": 1 | 4 | 8 | 64 });
        if let Some(auth) = hello.get("d").and_then(|d| d.get("authentication")).filter(|a| a.is_object()) {
            if password.is_empty() {
                *self.last_error.lock() = Some(tr!("OBS richiede una password: inseriscila nelle impostazioni di PadNook"));
                tokio::time::sleep(Duration::from_secs(25)).await;
                return Ok(());
            }
            identify["authentication"] = json!(auth_string(password, auth.s("salt").unwrap_or(""), auth.s("challenge").unwrap_or("")));
        }
        sink.send(Message::text(json!({ "op": 1, "d": identify }).to_string())).await.map_err(|e| e.to_string())?;

        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
        *self.tx.lock() = Some(tx);
        let writer = tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if sink.send(m).await.is_err() {
                    break;
                }
            }
        });
        let me = self.clone();
        let identify_timeout = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if !me.identified.load(Ordering::SeqCst) {
                *me.last_error.lock() = Some(tr!("OBS ha rifiutato la connessione (password errata?)"));
            }
        });
        while let Some(msg) = stream.next().await {
            let Ok(Message::Text(t)) = msg else {
                if matches!(msg, Ok(Message::Close(_)) | Err(_)) {
                    break;
                }
                continue;
            };
            let Ok(m) = serde_json::from_str::<Value>(&t) else { continue };
            let d = m.get("d").cloned().unwrap_or(Value::Null);
            match m.int("op") {
                Some(2) => {
                    self.identified.store(true, Ordering::SeqCst);
                    *self.last_error.lock() = None;
                    self.live.publish("obs.conn", v(tr!("Connesso")).state(true).j());
                    let me = self.clone();
                    tokio::spawn(async move { me.initial_state().await });
                }
                Some(5) => self.on_event(d.s("eventType"), d.get("eventData")),
                Some(7) => {
                    if let Some(id) = d.s("requestId") {
                        if let Some(tx) = self.pending.lock().remove(id) {
                            let _ = tx.send(d.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        identify_timeout.abort();
        writer.abort();
        Ok(())
    }

    pub fn connected(&self) -> bool {
        self.identified.load(Ordering::SeqCst)
    }

    /// Sends a request and returns responseData (user-facing error on failure).
    pub async fn request(&self, kind: &str, data: Option<Value>) -> AResult<Value> {
        if !self.connected() {
            return Err(match self.last_error.lock().clone() {
                None => tr!("OBS non connesso"),
                Some(e) => tr!("OBS non connesso: {0}", e),
            });
        }
        let id = format!("r{}", self.seq.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(id.clone(), tx);
        let mut d = json!({ "requestType": kind, "requestId": id });
        if let Some(data) = data {
            d["requestData"] = data;
        }
        let sender = self.tx.lock().clone().ok_or_else(|| tr!("OBS non connesso"))?;
        sender.send(Message::text(json!({ "op": 6, "d": d }).to_string())).map_err(|_| tr!("OBS non connesso"))?;
        let res = match tokio::time::timeout(Duration::from_secs(5), rx).await {
            Ok(Ok(r)) => r,
            _ => {
                self.pending.lock().remove(&id);
                return Err(tr!("OBS non risponde"));
            }
        };
        let status = res.get("requestStatus").cloned().unwrap_or(Value::Null);
        if status.bool_("result") != Some(true) {
            let comment = status.s("comment").map(str::to_string).unwrap_or_else(|| tr!("errore {0}", status.int("code").unwrap_or(0)));
            return Err(format!("OBS: {comment}"));
        }
        Ok(res.get("responseData").cloned().unwrap_or(Value::Null))
    }

    async fn initial_state(self: Arc<Self>) {
        let r: AResult<()> = async {
            let s = self.request("GetStreamStatus", None).await?;
            self.publish_stream(s.bool_("outputActive").unwrap_or(false));
            let r = self.request("GetRecordStatus", None).await?;
            self.publish_record(r.bool_("outputActive").unwrap_or(false), r.bool_("outputPaused").unwrap_or(false));
            let sc = self.request("GetCurrentProgramScene", None).await?;
            self.live.publish("obs.scene", v(sc.s("currentProgramSceneName").or(sc.s("sceneName")).unwrap_or("")).j());
            self.refresh_mutes().await;
            Ok(())
        }
        .await;
        if let Err(e) = r {
            log_info!("OBS initial state failed: {e}");
        }
    }

    pub async fn refresh_mutes(&self) {
        if !self.connected() {
            return;
        }
        let refs = self.live.referenced();
        for src in refs.iter().filter(|s| s.starts_with("obs.mute:")) {
            let input = &src[9..];
            match self.request("GetInputMute", Some(json!({ "inputName": input }))).await {
                Ok(r) => self.publish_mute(input, r.bool_("inputMuted").unwrap_or(false)),
                Err(_) => self.live.publish(src.clone(), v("—").state(false).j()),
            }
        }
    }

    fn on_event(&self, kind: Option<&str>, data: Option<&Value>) {
        let d = data.cloned().unwrap_or(Value::Null);
        match kind {
            Some("StreamStateChanged") => self.publish_stream(d.bool_("outputActive").unwrap_or(false)),
            Some("RecordStateChanged") => {
                self.publish_record(d.bool_("outputActive").unwrap_or(false), d.s("outputState") == Some("OBS_WEBSOCKET_OUTPUT_PAUSED"))
            }
            Some("CurrentProgramSceneChanged") => self.live.publish("obs.scene", v(d.s("sceneName").unwrap_or("")).j()),
            Some("InputMuteStateChanged") => {
                if let Some(i) = d.s("inputName") {
                    self.publish_mute(i, d.bool_("inputMuted").unwrap_or(false));
                }
            }
            _ => {}
        }
    }

    fn publish_stream(&self, on: bool) {
        self.live.publish("obs.stream", v(if on { tr!("IN DIRETTA") } else { "Offline".into() }).state(on).j());
    }
    fn publish_record(&self, on: bool, paused: bool) {
        let t = if paused { tr!("In pausa") } else if on { "REC".into() } else { tr!("Fermo") };
        self.live.publish("obs.rec", v(t).state(on && !paused).j());
    }
    fn publish_mute(&self, input: &str, muted: bool) {
        self.live.publish(format!("obs.mute:{input}"), v(if muted { tr!("Muto") } else { tr!("Attivo") }).state(muted).j());
    }

    /// Scene and audio input names for the editor.
    pub async fn info(&self) -> Value {
        let mut o = self.public_settings();
        o["connected"] = json!(self.connected());
        o["error"] = json!(self.last_error.lock().clone());
        if !self.connected() {
            return o;
        }
        let r: AResult<()> = async {
            let scenes = self.request("GetSceneList", None).await?;
            let mut names: Vec<Value> = scenes.arr("scenes").into_iter().flatten().map(|s| json!(s.s("sceneName"))).collect();
            names.reverse();
            o["scenes"] = Value::Array(names);
            let inputs = self.request("GetInputList", None).await?;
            o["inputs"] = Value::Array(inputs.arr("inputs").into_iter().flatten().map(|s| json!(s.s("inputName"))).collect());
            Ok(())
        }
        .await;
        if let Err(e) = r {
            o["error"] = json!(e);
        }
        o
    }
}

fn auth_string(password: &str, salt: &str, challenge: &str) -> String {
    let b64 = base64::engine::general_purpose::STANDARD;
    let secret = b64.encode(Sha256::digest(format!("{password}{salt}").as_bytes()));
    b64.encode(Sha256::digest(format!("{secret}{challenge}").as_bytes()))
}
