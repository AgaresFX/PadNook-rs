//! A plugin process that stays running ("service" in plugin.json). PadNook and the plugin exchange
//! one JSON object per line over stdin/stdout (protocol 1, see PLUGIN.md); stderr goes to the log.
//! Restarts after a crash (1 s, 5 s, 30 s) and gives up after MAX_CRASHES crashes in 10 minutes.

use super::{Plugin, PluginHost, PROTOCOL};
use crate::live::{LiveService, v};
use crate::util::JsonExt;
use crate::{log_info, tr};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Child;
use tokio::sync::{Notify, mpsc, oneshot};

const MAX_CRASHES: usize = 5;
const CRASH_WINDOW: Duration = Duration::from_secs(600);
const RESTART_DELAYS_SEC: [u64; 3] = [1, 5, 30];
const MAX_LINE: usize = 64 * 1024;
const MAX_QUEUED: usize = 1000;
const SET_FLUSH_MS: u64 = 50;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Starting,
    Running,
    Restarting,
    Stopped,
    Failed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Starting => "starting",
            Status::Running => "running",
            Status::Restarting => "restarting",
            Status::Stopped => "stopped",
            Status::Failed => "failed",
        }
    }
}

struct Run {
    child: Mutex<Child>,
    pid: Option<u32>,
    outbox: Mutex<Option<mpsc::Sender<String>>>,
    last_stderr: Mutex<Option<String>>,
    invalid_logged: AtomicU32,
}

impl Run {
    /// Some(exit code) once the process is gone.
    fn exited(&self) -> Option<Option<i32>> {
        match self.child.lock().try_wait() {
            Ok(Some(st)) => Some(st.code()),
            Ok(None) => None,
            Err(_) => Some(None),
        }
    }

    async fn wait_exit(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if self.exited().is_some() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.exited().is_some()
    }

    fn kill(&self) {
        super::kill_tree(self.pid);
        let _ = self.child.lock().start_kill();
    }

    fn close_outbox(&self) {
        self.outbox.lock().take();
    }
}

struct Inner {
    status: Status,
    last_error: Option<String>,
    run: Option<Arc<Run>>,
    pending: HashMap<String, oneshot::Sender<Option<String>>>,
    pending_sets: HashMap<String, Value>,
    flush_scheduled: bool,
    crashes: Vec<Instant>,
    unknown_logged: HashSet<String>,
}

pub struct PluginService {
    plugin: Arc<Plugin>,
    source_ids: HashSet<String>,
    host: Weak<PluginHost>,
    live: Arc<LiveService>,
    inner: Mutex<Inner>,
    stopped: AtomicBool,
    stop_notify: Notify,
    next_id: AtomicU64,
}

impl PluginService {
    pub fn new(plugin: Arc<Plugin>, source_ids: HashSet<String>, host: Weak<PluginHost>, live: Arc<LiveService>) -> Arc<Self> {
        Arc::new(Self {
            plugin,
            source_ids,
            host,
            live,
            inner: Mutex::new(Inner {
                status: Status::Stopped,
                last_error: None,
                run: None,
                pending: HashMap::new(),
                pending_sets: HashMap::new(),
                flush_scheduled: false,
                crashes: Vec::new(),
                unknown_logged: HashSet::new(),
            }),
            stopped: AtomicBool::new(false),
            stop_notify: Notify::new(),
            next_id: AtomicU64::new(0),
        })
    }

    fn name(&self) -> String {
        self.plugin.manifest.s("name").unwrap_or(&self.plugin.id).to_string()
    }

    pub fn status(&self) -> (Status, Option<String>) {
        let g = self.inner.lock();
        (g.status, g.last_error.clone())
    }

    fn set_status(&self, s: Status, error: Option<String>) {
        {
            let mut g = self.inner.lock();
            if g.status == s && g.last_error == error {
                return;
            }
            g.status = s;
            g.last_error = error;
        }
        if let Some(h) = self.host.upgrade() {
            h.reloaded.emit(&());
        }
    }

    // ---- Lifecycle ----------------------------------------------------------------------------

    pub fn start(self: &Arc<Self>) {
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let Some(host) = self.host.upgrade() else { return };
        self.set_status(Status::Starting, None);
        let program = self.plugin.manifest.get("service").and_then(|s| s.s("file")).unwrap_or("?").to_string();
        let service = self.plugin.manifest.get("service").cloned().unwrap_or(Value::Null);
        let spawned = host.build_command(&self.plugin, &service, &HashMap::new(), true, true).and_then(|mut cmd| {
            cmd.stdin(std::process::Stdio::piped())
                .env("PADNOOK_PROTOCOL", PROTOCOL.to_string())
                // Python on Windows reads/writes the console code page and buffers stdout unless told otherwise.
                .env("PYTHONUTF8", "1")
                .env("PYTHONIOENCODING", "utf-8")
                .env("PYTHONUNBUFFERED", "1");
            cmd.spawn().map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => tr!("programma «{0}» non trovato: è installato?", program),
                _ => tr!("impossibile avviare «{0}»: {1}", program, e),
            })
        });
        let mut child = match spawned {
            Ok(c) => c,
            Err(msg) => {
                log_info!("Plugin {}: service not started: {msg}", self.plugin.id);
                self.set_status(Status::Failed, Some(msg));
                return;
            }
        };
        super::kill_with_app(&child);
        let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let (tx, rx) = mpsc::channel::<String>(MAX_QUEUED);
        let pid = child.id();
        let run = Arc::new(Run {
            child: Mutex::new(child),
            pid,
            outbox: Mutex::new(Some(tx)),
            last_stderr: Mutex::new(None),
            invalid_logged: AtomicU32::new(0),
        });
        self.inner.lock().run = Some(run.clone());
        log_info!("Plugin {}: service started (pid {})", self.plugin.id, pid.unwrap_or(0));

        if let Some(stdin) = stdin {
            tokio::spawn(write_loop(stdin, rx));
        }
        if let Some(stderr) = stderr {
            let (me, run) = (self.clone(), run.clone());
            tokio::spawn(async move { me.stderr_loop(stderr, run).await });
        }
        if let Some(stdout) = stdout {
            let (me, run) = (self.clone(), run.clone());
            tokio::spawn(async move { me.read_loop(stdout, run).await });
        }

        let hello = json!({
            "t": "hello",
            "protocol": PROTOCOL,
            "padnook": env!("CARGO_PKG_VERSION"),
            "lang": if crate::core::i18n::english() { "en" } else { "it" },
            "pluginDir": self.plugin.dir.to_string_lossy(),
            "settings": host.settings_values(&self.plugin),
        });
        self.send(&run, &hello);
        self.send(&run, &json!({ "t": "visible", "sources": host.visible_sources(&self.plugin.id) }));
        self.set_status(Status::Running, None);
    }

    /// Asks the plugin to quit ("bye"), waits up to 3 s, then kills it.
    pub async fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.stop_notify.notify_waiters();
        let run = self.inner.lock().run.clone();
        if let Some(run) = run.filter(|r| r.exited().is_none()) {
            self.send(&run, &json!({ "t": "bye" }));
            run.close_outbox();
            if !run.wait_exit(Duration::from_secs(3)).await {
                run.kill();
            }
        }
        self.fail_pending(&tr!("il plugin è stato fermato"));
        self.set_status(Status::Stopped, None);
    }

    /// Kills the process right away (PadNook is closing).
    pub fn kill_now(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(run) = self.inner.lock().run.clone() {
            run.kill();
        }
    }

    fn on_exited(self: &Arc<Self>, run: &Arc<Run>, code: Option<i32>) {
        {
            let mut g = self.inner.lock();
            if !g.run.as_ref().is_some_and(|r| Arc::ptr_eq(r, run)) {
                return;
            }
            g.run = None;
        }
        run.close_outbox();
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let code_text = code.map(|c| c.to_string()).unwrap_or_else(|| "?".into());
        let why = match run.last_stderr.lock().clone().filter(|s| !s.is_empty()) {
            Some(last) => tr!("si è chiuso (codice {0}): {1}", code_text, last),
            None => tr!("si è chiuso (codice {0})", code_text),
        };
        log_info!("Plugin {}: service exited ({code_text})", self.plugin.id);
        self.fail_pending(&why);

        let crashes = {
            let mut g = self.inner.lock();
            let now = Instant::now();
            g.crashes.push(now);
            g.crashes.retain(|t| now.duration_since(*t) <= CRASH_WINDOW);
            g.crashes.len()
        };
        if crashes >= MAX_CRASHES {
            self.set_status(Status::Failed, Some(tr!("fermato dopo {0} chiusure in 10 minuti. Ultima: {1}", crashes, why)));
            let items = self.source_ids.iter().map(|id| (self.source_key(id), v("—").sub(tr!("Plugin fermo")).j())).collect();
            self.live.publish_many(items);
            return;
        }
        self.set_status(Status::Restarting, Some(why));
        let delay = RESTART_DELAYS_SEC[(crashes - 1).min(RESTART_DELAYS_SEC.len() - 1)];
        let me = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
                _ = me.stop_notify.notified() => return,
            }
            me.start();
        });
    }

    /// Starts again after "failed" (editor button). Clears the crash history.
    pub fn restart(self: &Arc<Self>) {
        let run = {
            let mut g = self.inner.lock();
            g.crashes.clear();
            g.run.clone()
        };
        match run {
            // Killing it makes on_exited schedule a restart after 1 s.
            Some(run) => run.kill(),
            None => self.start(),
        }
    }

    // ---- Messages to the plugin ---------------------------------------------------------------

    fn send(&self, run: &Run, msg: &Value) {
        let sent = run.outbox.lock().as_ref().is_some_and(|tx| tx.try_send(msg.to_string()).is_ok());
        if !sent {
            log_info!("Plugin {}: message dropped (the plugin is not reading its input)", self.plugin.id);
        }
    }

    fn try_send(&self, msg: &Value) {
        let run = self.inner.lock().run.clone();
        if let Some(run) = run {
            self.send(&run, msg);
        }
    }

    pub fn send_settings(&self, settings: Value) {
        self.try_send(&json!({ "t": "settings", "settings": settings }));
    }

    pub fn send_visible(&self, sources: Vec<String>) {
        self.try_send(&json!({ "t": "visible", "sources": sources }));
    }

    /// Sends a key press. With `wait` it waits for the plugin's "result" (up to the timeout)
    /// and returns its error; otherwise it returns at once.
    pub async fn run_action(&self, action_id: &str, fields: Value, wait: bool, timeout_sec: u64) -> Result<(), String> {
        let run = {
            let g = self.inner.lock();
            if g.status == Status::Running { g.run.clone() } else { None }
        };
        let Some(run) = run else {
            let why = self.status().1.filter(|e| !e.is_empty()).map(|e| format!(": {e}")).unwrap_or_default();
            return Err(tr!("Il plugin «{0}» non è in esecuzione", self.name()) + &why);
        };
        let id = format!("a{}", self.next_id.fetch_add(1, Ordering::Relaxed) + 1);
        let msg = json!({ "t": "action", "id": id, "action": action_id, "fields": fields });
        if !wait {
            self.send(&run, &msg);
            return Ok(());
        }
        let (tx, rx) = oneshot::channel();
        self.inner.lock().pending.insert(id.clone(), tx);
        self.send(&run, &msg);
        let res = tokio::time::timeout(Duration::from_secs(timeout_sec), rx).await;
        self.inner.lock().pending.remove(&id);
        match res {
            Err(_) => Err(tr!("Plugin: «{0}» non ha risposto entro {1} s", action_id, timeout_sec)),
            Ok(Ok(Some(error))) => Err(format!("{}: {error}", self.name())),
            Ok(_) => Ok(()),
        }
    }

    fn fail_pending(&self, error: &str) {
        let list: Vec<_> = self.inner.lock().pending.drain().map(|(_, t)| t).collect();
        for t in list {
            let _ = t.send(Some(error.to_string()));
        }
    }

    // ---- Messages from the plugin -------------------------------------------------------------

    async fn read_loop(self: Arc<Self>, stdout: tokio::process::ChildStdout, run: Arc<Run>) {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let line = String::from_utf8_lossy(&buf);
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                continue;
            }
            if line.len() > MAX_LINE {
                self.log_invalid(&run, &format!("line too long ({} chars), ignored", line.len()));
                continue;
            }
            match serde_json::from_str::<Value>(line) {
                Ok(msg) if msg.is_object() => self.handle(&msg),
                _ => self.log_invalid(&run, &format!("not a JSON object: {}", trim(line, 200))),
            }
        }
        // stdout closed: the process is exiting (or closed its output, which is the same for us).
        if !run.wait_exit(Duration::from_secs(5)).await {
            run.kill();
            run.wait_exit(Duration::from_secs(2)).await;
        }
        let code = run.exited().flatten();
        self.on_exited(&run, code);
    }

    fn log_invalid(&self, run: &Run, what: &str) {
        if run.invalid_logged.fetch_add(1, Ordering::Relaxed) < 20 {
            log_info!("Plugin {}: {what}", self.plugin.id);
        }
    }

    async fn stderr_loop(self: Arc<Self>, stderr: tokio::process::ChildStderr, run: Arc<Run>) {
        let mut lines = BufReader::new(stderr).lines();
        let mut window = Instant::now();
        let mut logged = 0;
        while let Ok(Some(line)) = lines.next_line().await {
            let line = trim(line.trim(), 300);
            if line.is_empty() {
                continue;
            }
            *run.last_stderr.lock() = Some(line.clone());
            if window.elapsed() > Duration::from_secs(60) {
                window = Instant::now();
                logged = 0;
            }
            logged += 1;
            if logged <= 50 {
                log_info!("Plugin {} stderr: {line}", self.plugin.id);
            }
        }
    }

    fn handle(self: &Arc<Self>, msg: &Value) {
        match msg.s("t") {
            Some("ready") => log_info!("Plugin {}: ready", self.plugin.id),
            Some("log") => log_info!("Plugin {} [{}]: {}", self.plugin.id, msg.s("level").unwrap_or("info"), trim(msg.s("msg").unwrap_or(""), 500)),
            Some("result") => {
                let id = msg.s("id").unwrap_or("");
                let ok = msg.bool_("ok").unwrap_or(true);
                let error = (!ok).then(|| trim(msg.s("error").map(str::to_string).unwrap_or_else(|| tr!("errore")).as_str(), 300));
                let tx = self.inner.lock().pending.remove(id);
                match tx {
                    Some(tx) => {
                        let _ = tx.send(error);
                    }
                    None => {
                        if let Some(e) = error {
                            log_info!("Plugin {}: action {id} failed: {e}", self.plugin.id);
                        }
                    }
                }
            }
            Some("set") => {
                let source = msg.s("source").unwrap_or("");
                if !self.source_ids.contains(source) {
                    if self.inner.lock().unknown_logged.insert(source.to_string()) {
                        log_info!("Plugin {}: 'set' for undeclared source '{source}' ignored", self.plugin.id);
                    }
                    return;
                }
                self.queue_set(self.source_key(source), super::normalize(msg));
            }
            other => log_info!("Plugin {}: unknown message '{}'", self.plugin.id, other.unwrap_or("")),
        }
    }

    /// Coalesces fast updates: at most one publish per source every SET_FLUSH_MS ms.
    fn queue_set(self: &Arc<Self>, key: String, value: Value) {
        {
            let mut g = self.inner.lock();
            g.pending_sets.insert(key, value);
            if g.flush_scheduled {
                return;
            }
            g.flush_scheduled = true;
        }
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(SET_FLUSH_MS)).await;
            let items: Vec<(String, Value)> = {
                let mut g = me.inner.lock();
                g.flush_scheduled = false;
                g.pending_sets.drain().collect()
            };
            me.live.publish_many(items);
        });
    }

    fn source_key(&self, source_id: &str) -> String {
        format!("plugin:{}/{source_id}", self.plugin.id)
    }
}

async fn write_loop(mut stdin: tokio::process::ChildStdin, mut rx: mpsc::Receiver<String>) {
    while let Some(line) = rx.recv().await {
        if stdin.write_all(format!("{line}\n").as_bytes()).await.is_err() || stdin.flush().await.is_err() {
            return;
        }
    }
    let _ = stdin.shutdown().await;
}

fn trim(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max).collect::<String>()) }
}
