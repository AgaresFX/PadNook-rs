//! Streamlabs Desktop (an OBS alternative, no obs-websocket) through its Remote Control API: JSON-RPC 2.0,
//! one JSON per line. Default transport: the named pipe "slobs" (Windows, on by default, no token for local
//! programs); alternative: the SockJS server on 127.0.0.1:59650 (/api/websocket) with TcpServerService.auth(token).
//! Live sources: slobs.conn, slobs.stream, slobs.rec, slobs.replay, slobs.scene, slobs.mute:SOURCE.

use super::{LiveService, v};
use crate::core::config::ConfigStore;
use crate::core::secrets::SecretStore;
use crate::util::{AResult, JsonExt};
use crate::{log_info, tr};
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

const TOKEN_SECRET: &str = "__slobs";

type Reply = Result<Value, String>;

pub struct Slobs {
    config: Arc<ConfigStore>,
    secrets: Arc<SecretStore>,
    live: Arc<LiveService>,
    pending: Mutex<HashMap<String, oneshot::Sender<Reply>>>,
    tx: Mutex<Option<mpsc::UnboundedSender<String>>>,
    connected: AtomicBool,
    last_error: Mutex<Option<String>>,
    seq: AtomicU64,
    next_mute_poll: Mutex<Instant>,
    reconnect: Notify,
}

struct Source {
    id: Option<String>,
    name: String,
    muted: bool,
}

impl Slobs {
    pub fn new(config: Arc<ConfigStore>, secrets: Arc<SecretStore>, live: Arc<LiveService>) -> Arc<Self> {
        Arc::new(Self {
            config,
            secrets,
            live,
            pending: Mutex::new(HashMap::new()),
            tx: Mutex::new(None),
            connected: AtomicBool::new(false),
            last_error: Mutex::new(None),
            seq: AtomicU64::new(0),
            next_mute_poll: Mutex::new(Instant::now()),
            reconnect: Notify::new(),
        })
    }

    /// The set of live sources changed: poll the mutes right away.
    pub fn referenced_changed(&self) {
        *self.next_mute_poll.lock() = Instant::now();
    }

    fn settings(&self) -> (bool, &'static str, u16) {
        let o = self.config.setting("slobs");
        let port = o.int("port").filter(|p| (1..65536).contains(p)).unwrap_or(59650) as u16;
        // The named pipe exists only on Windows.
        let mode = if o.s("mode") == Some("ws") || !cfg!(windows) { "ws" } else { "pipe" };
        (o.bool_("enabled").unwrap_or(true), mode, port)
    }

    fn public_settings(&self) -> Value {
        let (enabled, mode, port) = self.settings();
        json!({ "enabled": enabled, "mode": mode, "port": port, "hasToken": self.secrets.has(TOKEN_SECRET) })
    }

    pub fn update_settings(&self, enabled: bool, mode: &str, port: u16, token: Option<&str>) {
        let mode = if mode == "ws" { "ws" } else { "pipe" };
        self.config.update_settings(|s| {
            s.insert("slobs".into(), json!({ "enabled": enabled, "mode": mode, "port": port }));
        });
        if let Some(t) = token.map(str::trim).filter(|t| !t.is_empty()) {
            let _ = self.secrets.set(TOKEN_SECRET, t);
        }
        self.reconnect.notify_waiters();
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            me.disconnected();
            loop {
                let (enabled, mode, port) = me.settings();
                if enabled {
                    let res = tokio::select! {
                        r = me.run(mode, port) => r,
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
        self.connected.store(false, Ordering::SeqCst);
        *self.tx.lock() = None;
        self.pending.lock().clear();
        self.live.publish("slobs.conn", v(tr!("Non connesso")).state(false).j());
        for k in ["slobs.stream", "slobs.rec", "slobs.replay"] {
            self.live.publish(k, v(tr!("Streamlabs chiuso")).state(false).j());
        }
    }

    // ---- Transports ---------------------------------------------------------------------------

    async fn run(self: &Arc<Self>, mode: &str, port: u16) -> AResult<()> {
        let (tx, rx) = mpsc::unbounded_channel::<String>();
        let (line_tx, mut line_rx) = mpsc::unbounded_channel::<String>();
        let io = if mode == "ws" { self.open_ws(port, rx, line_tx).await? } else { open_pipe(rx, line_tx).await? };
        *self.tx.lock() = Some(tx);
        let me = self.clone();
        let reader = tokio::spawn(async move {
            while let Some(line) = line_rx.recv().await {
                me.on_line(&line);
            }
        });
        let me = self.clone();
        let needs_auth = mode == "ws";
        let setup = tokio::spawn(async move {
            match me.on_connected(needs_auth).await {
                Ok(()) => me.mute_loop().await,
                Err(e) => {
                    *me.last_error.lock() = Some(e);
                    *me.tx.lock() = None; // stops the writer: the connection closes
                }
            }
        });
        let _ = io.await;
        setup.abort();
        reader.abort();
        Ok(())
    }

    async fn open_ws(&self, port: u16, mut rx: mpsc::UnboundedReceiver<String>, lines: mpsc::UnboundedSender<String>) -> AResult<tokio::task::JoinHandle<()>> {
        let fail = || tr!("Streamlabs Desktop non è aperto o il server WebSocket è disattivato (Impostazioni → Remote Control)");
        // SockJS also offers a plain WebSocket endpoint at <prefix>/websocket.
        let ws = match tokio::time::timeout(Duration::from_secs(3), tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/api/websocket"))).await {
            Ok(Ok((ws, _))) => ws,
            _ => return Err(fail()),
        };
        let (mut sink, mut stream) = ws.split();
        Ok(tokio::spawn(async move {
            let writer = async {
                while let Some(line) = rx.recv().await {
                    if sink.send(Message::text(line + "\n")).await.is_err() {
                        break;
                    }
                }
            };
            let reader = async {
                while let Some(Ok(m)) = stream.next().await {
                    match m {
                        Message::Text(t) => {
                            for l in t.split('\n').filter(|l| !l.trim().is_empty()) {
                                let _ = lines.send(l.to_string());
                            }
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            };
            tokio::select! { _ = writer => {}, _ = reader => {} }
        }))
    }

    // ---- JSON-RPC -----------------------------------------------------------------------------

    fn on_line(&self, line: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(line) else { return };
        let result = msg.get("result").cloned().unwrap_or(Value::Null);
        // Events: a response with id null and result {_type:"EVENT", resourceId:"Service.event", data}.
        if result.s("_type") == Some("EVENT") {
            self.on_event(result.s("resourceId").unwrap_or(""), result.get("data").cloned().unwrap_or(Value::Null));
            return;
        }
        let id = match msg.get("id") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => return,
        };
        let Some(tx) = self.pending.lock().remove(&id) else { return };
        let reply = match msg.get("error").filter(|e| e.is_object()) {
            Some(err) => {
                let text = err.s("message").map(str::to_string).unwrap_or_else(|| tr!("errore {0}", err.int("code").unwrap_or(0)));
                Err(if text.to_lowercase().contains("invalid token") {
                    tr!("Streamlabs Desktop: token errato (Impostazioni → Remote Control)")
                } else {
                    format!("Streamlabs Desktop: {text}")
                })
            }
            None => Ok(result),
        };
        let _ = tx.send(reply);
    }

    /// Calls method on resource ("StreamingService", "AudioSource[\"id\"]"…) and returns the result.
    async fn call(&self, resource: &str, method: &str, args: Vec<Value>) -> AResult<Value> {
        let sender = self.tx.lock().clone().ok_or_else(|| match self.last_error.lock().clone() {
            None => tr!("Streamlabs Desktop non connesso"),
            Some(e) => tr!("Streamlabs Desktop non connesso: {0}", e),
        })?;
        let id = (self.seq.fetch_add(1, Ordering::Relaxed) + 1).to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(id.clone(), tx);
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": { "resource": resource, "args": args } });
        sender.send(req.to_string()).map_err(|_| tr!("Streamlabs Desktop non connesso"))?;
        match tokio::time::timeout(Duration::from_secs(5), rx).await {
            Ok(Ok(r)) => r,
            _ => {
                self.pending.lock().remove(&id);
                Err(tr!("Streamlabs Desktop non risponde"))
            }
        }
    }

    async fn on_connected(&self, needs_auth: bool) -> AResult<()> {
        if needs_auth {
            let token = self.secrets.get(TOKEN_SECRET).ok_or_else(|| tr!("Manca il token di Streamlabs Desktop (Impostazioni → Remote Control)"))?;
            self.call("TcpServerService", "auth", vec![json!(token)]).await?;
        }
        // Subscriptions: calling an event property returns a SUBSCRIPTION; events follow.
        for (res, ev) in [
            ("StreamingService", "streamingStatusChange"),
            ("StreamingService", "recordingStatusChange"),
            ("StreamingService", "replayBufferStatusChange"),
            ("ScenesService", "sceneSwitched"),
        ] {
            if let Err(e) = self.call(res, ev, vec![]).await {
                log_info!("Streamlabs Desktop: no {ev} ({e})");
            }
        }
        self.connected.store(true, Ordering::SeqCst);
        *self.last_error.lock() = None;
        self.live.publish("slobs.conn", v(tr!("Connesso")).state(true).j());
        let model = self.call("StreamingService", "getModel", vec![]).await?;
        self.publish_stream(model.s("streamingStatus"));
        self.publish_rec(model.s("recordingStatus"));
        self.publish_replay(model.s("replayBufferStatus"));
        let scene = self.call("ScenesService", "activeScene", vec![]).await?;
        self.publish_scene(scene.s("name"));
        *self.next_mute_poll.lock() = Instant::now();
        Ok(())
    }

    fn on_event(&self, resource_id: &str, data: Value) {
        match resource_id {
            "StreamingService.streamingStatusChange" => self.publish_stream(data.as_str()),
            "StreamingService.recordingStatusChange" => self.publish_rec(data.as_str()),
            "StreamingService.replayBufferStatusChange" => self.publish_replay(data.as_str()),
            "ScenesService.sceneSwitched" => self.publish_scene(data.s("name")),
            _ => {}
        }
    }

    fn publish_stream(&self, s: Option<&str>) {
        let val = match s {
            Some("live") => v(tr!("IN DIRETTA")).state(true),
            Some("starting") => v(tr!("Avvio…")).state(true),
            Some("ending") => v(tr!("Chiusura…")).state(false),
            Some("reconnecting") => v(tr!("Riconnessione…")).state(true),
            _ => v("Offline").state(false),
        };
        self.live.publish("slobs.stream", val.j());
    }

    fn publish_rec(&self, s: Option<&str>) {
        let val = match s {
            Some("recording" | "starting" | "start") => v("REC").state(true),
            Some("stopping" | "writing") => v(tr!("Salvataggio…")).state(false),
            _ => v(tr!("Fermo")).state(false),
        };
        self.live.publish("slobs.rec", val.j());
    }

    fn publish_replay(&self, s: Option<&str>) {
        let val = match s {
            Some("running") => v(tr!("Replay attivo")).state(true),
            Some("saving" | "writing") => v(tr!("Salvataggio…")).state(true),
            Some("wrote") => v(tr!("Salvato")).state(true),
            _ => v(tr!("Replay spento")).state(false),
        };
        self.live.publish("slobs.replay", val.j());
    }

    fn publish_scene(&self, name: Option<&str>) {
        self.live.publish("slobs.scene", v(name.unwrap_or("—")).j());
    }

    /// Streamlabs sends no mute events to API clients: poll every 3 s (the API allows ~2 calls/s).
    async fn mute_loop(&self) {
        while self.connected.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let refs: Vec<String> = self.live.referenced().iter().filter(|s| s.starts_with("slobs.mute:")).cloned().collect();
            if refs.is_empty() || !self.live.has_clients() || Instant::now() < *self.next_mute_poll.lock() {
                continue;
            }
            *self.next_mute_poll.lock() = Instant::now() + Duration::from_secs(3);
            let Ok(sources) = self.audio_sources().await else { continue };
            for r in refs {
                let name = &r[11..];
                let val = match sources.iter().find(|x| x.name.eq_ignore_ascii_case(name) && x.id.is_some()) {
                    None => v("—").state(false).sub(tr!("sorgente non trovata")),
                    Some(s) => v(if s.muted { tr!("Muto") } else { tr!("Attivo") }).state(s.muted),
                };
                self.live.publish(r.clone(), val.j());
            }
        }
    }

    // ---- Commands -----------------------------------------------------------------------------

    async fn audio_sources(&self) -> AResult<Vec<Source>> {
        let arr = self.call("AudioService", "getSources", vec![]).await?;
        Ok(arr
            .as_array()
            .into_iter()
            .flatten()
            .filter(|o| o.is_object())
            .map(|o| {
                // Helpers nested in arrays are sent as plain objects: accept the model fields or the internal ones.
                let inner = o.get("audioSource").filter(|x| x.is_object()).or(o.get("source").filter(|x| x.is_object()));
                let id = o
                    .s("sourceId")
                    .or(o.s("id"))
                    .map(str::to_string)
                    .or_else(|| id_from_resource(o.s("resourceId")))
                    .or_else(|| inner.and_then(|i| i.s("sourceId")).map(str::to_string));
                let name = o.s("name").or(inner.and_then(|i| i.s("name"))).unwrap_or("").to_string();
                let muted = o.bool_("muted").or(inner.and_then(|i| i.bool_("muted"))).unwrap_or(false);
                Source { id, name, muted }
            })
            .collect())
    }

    pub async fn run_command(&self, command: &str, scene: &str, input: &str) -> AResult<()> {
        match command {
            "streamToggle" => self.call("StreamingService", "toggleStreaming", vec![]).await.map(|_| ()),
            "streamStart" | "streamStop" => {
                let model = self.call("StreamingService", "getModel", vec![]).await?;
                let live = matches!(model.s("streamingStatus"), Some("live" | "starting" | "reconnecting"));
                if live != (command == "streamStart") {
                    self.call("StreamingService", "toggleStreaming", vec![]).await?;
                }
                Ok(())
            }
            "recordToggle" => self.call("StreamingService", "toggleRecording", vec![]).await.map(|_| ()),
            "replaySave" => self.call("StreamingService", "saveReplay", vec![]).await.map(|_| ()),
            "replayToggle" => {
                let model = self.call("StreamingService", "getModel", vec![]).await?;
                let running = matches!(model.s("replayBufferStatus"), Some("running" | "saving" | "writing" | "wrote"));
                self.call("StreamingService", if running { "stopReplayBuffer" } else { "startReplayBuffer" }, vec![]).await.map(|_| ())
            }
            "scene" => {
                if scene.is_empty() {
                    return Err(tr!("Nessuna scena scelta"));
                }
                let scenes = self.call("ScenesService", "getScenes", vec![]).await?;
                let m = scenes
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|s| scene_name(s).is_some_and(|n| n.eq_ignore_ascii_case(scene)))
                    .ok_or_else(|| tr!("Scena «{0}» non trovata in Streamlabs Desktop", scene))?;
                self.call("ScenesService", "makeSceneActive", vec![json!(scene_id(m))]).await.map(|_| ())
            }
            "muteToggle" => {
                if input.is_empty() {
                    return Err(tr!("Nessuna sorgente audio scelta"));
                }
                let sources = self.audio_sources().await?;
                let src = sources.iter().find(|s| s.name.eq_ignore_ascii_case(input) && s.id.is_some()).ok_or_else(|| tr!("Sorgente audio «{0}» non trovata in Streamlabs Desktop", input))?;
                // Resource = helper name + JSON array of constructor args, e.g. AudioSource["mic_1"].
                let resource = format!("AudioSource{}", json!([src.id]));
                self.call(&resource, "setMuted", vec![json!(!src.muted)]).await?;
                self.live.publish(format!("slobs.mute:{input}"), v(if !src.muted { tr!("Muto") } else { tr!("Attivo") }).state(!src.muted).j());
                *self.next_mute_poll.lock() = Instant::now() + Duration::from_secs(1);
                Ok(())
            }
            "recordPause" => Err(tr!("Streamlabs Desktop non permette di mettere in pausa la registrazione dall'API")),
            "virtualCam" => Err(tr!("Streamlabs Desktop non permette di comandare la videocamera virtuale dall'API")),
            _ => Err(tr!("Comando non valido per Streamlabs Desktop")),
        }
    }

    /// Scene and audio source names for the editor.
    pub async fn info(&self) -> Value {
        let mut o = self.public_settings();
        let connected = self.connected.load(Ordering::SeqCst);
        o["connected"] = json!(connected);
        o["error"] = json!(self.last_error.lock().clone());
        if !connected {
            return o;
        }
        let r: AResult<()> = async {
            let scenes = self.call("ScenesService", "getScenes", vec![]).await?;
            o["scenes"] = Value::Array(scenes.as_array().into_iter().flatten().map(|s| json!(scene_name(s))).collect());
            o["inputs"] = Value::Array(self.audio_sources().await?.into_iter().map(|s| json!(s.name)).collect());
            Ok(())
        }
        .await;
        if let Err(e) = r {
            o["error"] = json!(e);
        }
        o
    }
}

fn scene_name(s: &Value) -> Option<&str> {
    s.s("name").or(s.get("scene").and_then(|x| x.s("name")))
}

fn scene_id(s: &Value) -> Option<String> {
    s.s("id").or(s.s("sceneId")).or(s.get("scene").and_then(|x| x.s("id"))).map(str::to_string).or_else(|| id_from_resource(s.s("resourceId")))
}

/// e.g. AudioSource["ffmpeg_source_1234"] → ffmpeg_source_1234
fn id_from_resource(resource_id: Option<&str>) -> Option<String> {
    let r = resource_id?;
    let i = r.find('[')?;
    serde_json::from_str::<Value>(&r[i..]).ok()?.get(0)?.as_str().map(str::to_string)
}

#[cfg(windows)]
async fn open_pipe(mut rx: mpsc::UnboundedReceiver<String>, lines: mpsc::UnboundedSender<String>) -> AResult<tokio::task::JoinHandle<()>> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let name = match std::env::var("PADNOOK_DEV_SLOBS_PIPE") {
        Ok(p) if !p.is_empty() && std::env::var("PADNOOK_DEV").as_deref() == Ok("1") => p,
        _ => "slobs".to_string(),
    };
    let pipe = tokio::net::windows::named_pipe::ClientOptions::new().open(format!(r"\\.\pipe\{name}")).map_err(|_| tr!("Streamlabs Desktop non è aperto"))?;
    let (read, mut write) = tokio::io::split(pipe);
    Ok(tokio::spawn(async move {
        let writer = async {
            while let Some(line) = rx.recv().await {
                if write.write_all(format!("{line}\n").as_bytes()).await.is_err() {
                    break;
                }
            }
        };
        let reader = async {
            let mut r = BufReader::new(read).lines();
            while let Ok(Some(l)) = r.next_line().await {
                let _ = lines.send(l);
            }
        };
        tokio::select! { _ = writer => {}, _ = reader => {} }
    }))
}

#[cfg(not(windows))]
async fn open_pipe(_rx: mpsc::UnboundedReceiver<String>, _lines: mpsc::UnboundedSender<String>) -> AResult<tokio::task::JoinHandle<()>> {
    Err(tr!("Streamlabs Desktop non è aperto"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_ids() {
        assert_eq!(id_from_resource(Some(r#"AudioSource["mic_1"]"#)).as_deref(), Some("mic_1"));
        assert_eq!(id_from_resource(Some("Nothing")), None);
    }
}
