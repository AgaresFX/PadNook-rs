//! Real-time values shown by dynamic keys ("live sources"). Each value is a small JSON object:
//! { text, value?, state?, sub?, icon? }. Source ids: cpu, ram, vol, mic, audio.out, app.fg,
//! appvol:NAME, weather:LAT,LON, counter:NAME, timer:NAME, var:NAME, obs.*, http:KEYID…

pub mod appvol;
pub mod automations;
pub mod conditions;
pub mod discord;
pub mod events;
pub mod http;
pub mod lightroom;
pub mod obs;
pub mod slider;
pub mod slobs;
pub mod soundboard;
pub mod state;
pub mod streamlabs;
pub mod twitch;
pub mod twitch_action;
pub mod weather;

use crate::core::config::ConfigStore;
use crate::core::paths::AppPaths;
use crate::platform::{self, ForegroundApp};
use crate::util::{Event, JObj, JsonExt};
use crate::{log_error, log_info, tr};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Builds a live value.
pub fn v(text: impl Into<String>) -> LiveValue {
    LiveValue(json!({ "text": text.into() }).as_object().unwrap().clone())
}

pub struct LiveValue(pub JObj);

impl LiveValue {
    pub fn value(mut self, d: f64) -> Self {
        self.0.insert("value".into(), json!((d * 100.0).round() / 100.0));
        self
    }
    pub fn value_opt(self, d: Option<f64>) -> Self {
        match d {
            Some(d) => self.value(d),
            None => self,
        }
    }
    pub fn state(mut self, b: bool) -> Self {
        self.0.insert("state".into(), json!(b));
        self
    }
    pub fn sub(mut self, s: impl Into<String>) -> Self {
        self.0.insert("sub".into(), json!(s.into()));
        self
    }
    pub fn icon(mut self, s: impl Into<String>) -> Self {
        self.0.insert("icon".into(), json!(s.into()));
        self
    }
    pub fn set(mut self, k: &str, val: Value) -> Self {
        self.0.insert(k.into(), val);
        self
    }
    pub fn j(self) -> Value {
        Value::Object(self.0)
    }
}

pub fn volume_value(vol: f32, muted: bool) -> Value {
    let pct = (vol as f64 * 100.0).round();
    v(if muted { tr!("Muto") } else { format!("{pct:.0}%") }).value(pct).state(muted).j()
}

pub fn app_idle_value() -> Value {
    v("—").sub(tr!("non in riproduzione")).j()
}

pub fn brightness_value(pct: i32) -> Value {
    v(format!("{pct}%")).value(pct as f64).j()
}

pub struct LiveService {
    values: Mutex<HashMap<String, (Value, String)>>,
    referenced: Mutex<Arc<HashSet<String>>>,
    fg: Mutex<Option<ForegroundApp>>,
    recent: Mutex<Vec<ForegroundApp>>,
    pub clients: AtomicUsize,
    pub state: Arc<state::LiveStateStore>,
    pub app_volumes: appvol::AppVolumeMemory,
    /// Changed values (key -> value, null = removed), batched.
    pub changed: Event<JObj>,
    pub foreground_changed: Event<ForegroundApp>,
    pub referenced_changed: Event<HashSet<String>>,
    in_flight: Mutex<HashSet<String>>,
    last_problem: Mutex<HashMap<String, Instant>>,
}

impl LiveService {
    pub fn new(paths: &AppPaths) -> Arc<Self> {
        Arc::new_cyclic(|weak: &std::sync::Weak<LiveService>| {
            let w = weak.clone();
            let publisher: state::Publisher = Arc::new(move |items: Vec<(String, Value)>| {
                if let Some(live) = w.upgrade() {
                    live.publish_many(items);
                }
            });
            let w2 = weak.clone();
            let remover: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |k: &str| {
                if let Some(live) = w2.upgrade() {
                    live.remove(k);
                }
            });
            Self {
                values: Mutex::new(HashMap::new()),
                referenced: Mutex::new(Arc::new(HashSet::new())),
                fg: Mutex::new(None),
                recent: Mutex::new(Vec::new()),
                clients: AtomicUsize::new(0),
                state: Arc::new(state::LiveStateStore::load(paths, publisher, remover)),
                app_volumes: appvol::AppVolumeMemory::load(paths),
                changed: Event::default(),
                foreground_changed: Event::default(),
                referenced_changed: Event::default(),
                in_flight: Mutex::new(HashSet::new()),
                last_problem: Mutex::new(HashMap::new()),
            }
        })
    }

    pub fn has_clients(&self) -> bool {
        self.clients.load(Ordering::Relaxed) > 0
    }

    pub fn foreground(&self) -> Option<ForegroundApp> {
        self.fg.lock().clone()
    }

    pub fn recent_apps(&self) -> Vec<ForegroundApp> {
        self.recent.lock().clone()
    }

    pub fn referenced(&self) -> Arc<HashSet<String>> {
        self.referenced.lock().clone()
    }

    pub fn snapshot(&self) -> JObj {
        self.values.lock().iter().map(|(k, (v, _))| (k.clone(), v.clone())).collect()
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        self.values.lock().get(key).map(|(v, _)| v.clone())
    }

    pub fn publish(&self, key: impl Into<String>, value: Value) {
        self.publish_many(vec![(key.into(), value)]);
    }

    pub fn publish_many(&self, items: Vec<(String, Value)>) {
        let mut changed = JObj::new();
        {
            let mut g = self.values.lock();
            for (k, val) in items {
                let s = val.to_string();
                if g.get(&k).is_some_and(|(_, old)| *old == s) {
                    continue;
                }
                changed.insert(k.clone(), val.clone());
                g.insert(k, (val, s));
            }
        }
        if !changed.is_empty() {
            self.changed.emit(&changed);
        }
    }

    pub fn remove(&self, key: &str) {
        if self.values.lock().remove(key).is_some() {
            let mut o = JObj::new();
            o.insert(key.into(), Value::Null);
            self.changed.emit(&o);
        }
    }

    // ---- Configuration scan --------------------------------------------------------------

    pub fn rescan(&self, config: &ConfigStore) {
        let mut set = HashSet::new();
        for p in config.profiles() {
            walk(&p, &mut set);
        }
        {
            let mut g = self.referenced.lock();
            if **g == set {
                return;
            }
            *g = Arc::new(set.clone());
        }
        for src in &set {
            let known = self.values.lock().contains_key(src);
            if !known {
                if let Some(def) = self.state.default_for(src) {
                    self.publish(src.clone(), def);
                }
            }
        }
        self.referenced_changed.emit(&set);
    }

    // ---- Loops ---------------------------------------------------------------------------

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move { me.slow_loop().await });
        let me = self.clone();
        std::thread::Builder::new().name("foreground".into()).spawn(move || me.foreground_loop()).ok();
        let me = self.clone();
        tokio::spawn(async move { me.pending_app_volume_loop().await });
        self.state.publish_all();
    }

    async fn slow_loop(self: Arc<Self>) {
        platform::cpu_usage(); // prime the counters
        let mut brightness_tick = 0u32;
        let mut next_wmi = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            // Timers end (and alert) even when no device is connected.
            self.state.tick();
            if !self.has_clients() {
                continue;
            }
            self.poll_system(&mut brightness_tick, &mut next_wmi);
        }
    }

    fn poll_system(self: &Arc<Self>, brightness_tick: &mut u32, next_wmi: &mut Instant) {
        let cpu = platform::cpu_usage();
        let (ram_pct, used, total) = platform::ram_usage();
        self.publish_many(vec![
            ("cpu".into(), v(format!("{cpu:.0}%")).value(cpu).j()),
            ("ram".into(), v(format!("{ram_pct:.0}%")).value(ram_pct).sub(format!("{}/{:.0} GB", crate::core::i18n::num_dec(used, 1), total)).j()),
        ]);

        // Each audio reading runs on its own: a stuck call only delays that reading.
        let refs = self.referenced();
        self.guarded("vol", |_| {
            vec![(
                "vol".into(),
                match platform::audio::master_state() {
                    Some((vol, m)) => volume_value(vol, m),
                    None => v("—").sub(tr!("nessuna uscita audio")).j(),
                },
            )]
        });
        let r2 = refs.clone();
        self.guarded("mic", move |_| {
            let st = platform::audio::mic_state();
            let mut list = vec![(
                "mic".into(),
                match st {
                    None => v(tr!("Nessun mic")).state(false).j(),
                    Some((_, m)) => v(if m { tr!("Muto") } else { tr!("Attivo") }).state(m).j(),
                },
            )];
            if r2.contains("micvol") {
                list.push((
                    "micvol".into(),
                    match st {
                        Some((vol, m)) => volume_value(vol, m),
                        None => v(tr!("Nessun mic")).sub(tr!("nessun microfono")).j(),
                    },
                ));
            }
            list
        });
        if refs.contains("brightness") {
            *brightness_tick += 1;
            if *brightness_tick % 5 == 1 {
                let wmi_due = Instant::now() >= *next_wmi;
                if wmi_due {
                    *next_wmi = Instant::now() + Duration::from_secs(60);
                }
                self.guarded("brightness", move |_| match platform::get_brightness() {
                    Some(p) => vec![("brightness".into(), brightness_value(p))],
                    None if wmi_due => vec![(
                        "brightness".into(),
                        match platform::get_brightness_slow() {
                            Some(p) => brightness_value(p),
                            None => v("—").sub(tr!("non regolabile")).j(),
                        },
                    )],
                    None => vec![],
                });
            }
        }
        for r in refs.iter().filter(|r| r.starts_with("devvol:")) {
            let r = r.clone();
            self.guarded(&r.clone(), move |_| vec![(r.clone(), slider::device_value(&r[7..]))]);
        }
        if refs.contains("audio.out") {
            self.guarded("audio.out", |_| {
                let name = platform::audio::list_outputs().into_iter().find(|d| d.is_default).map(|d| d.name).unwrap_or_else(|| "—".into());
                vec![("audio.out".into(), v(name).j())]
            });
        }
        let apps: Vec<String> = refs.iter().filter_map(|r| r.strip_prefix("appvol:")).map(str::to_string).collect();
        if !apps.is_empty() {
            self.guarded("appvol", move |me| {
                let keys: HashSet<String> = apps.iter().map(|a| platform::normalize_app(a)).collect();
                let states = platform::audio::app_states(&keys);
                let mut list = Vec::new();
                for app in &apps {
                    let key = platform::normalize_app(app);
                    let Some(&st) = states.get(&key) else {
                        list.push((format!("appvol:{app}"), me.app_volumes.idle_value(app)));
                        continue;
                    };
                    let mut st = st;
                    if let Some(want) = me.app_volumes.observe(&key, st) {
                        if let Some(now) = apply_pending(&key, want) {
                            st = now;
                        }
                    }
                    list.push((format!("appvol:{app}"), volume_value(st.0, st.1)));
                }
                list
            });
        }
    }

    /// Runs one live reading on a blocking thread and publishes its values. A reading still running
    /// from a previous tick is not started again; slow or failing readings are logged (once a minute).
    fn guarded(self: &Arc<Self>, name: &str, read: impl FnOnce(&Arc<Self>) -> Vec<(String, Value)> + Send + 'static) {
        if !self.in_flight.lock().insert(name.to_string()) {
            return;
        }
        let me = self.clone();
        let name = name.to_string();
        tokio::task::spawn_blocking(move || {
            let t = Instant::now();
            let items = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(&me)));
            match items {
                Ok(items) => {
                    let ms = t.elapsed().as_millis();
                    if ms > 1500 {
                        me.log_problem(&name, &format!("Live reading '{name}' took {ms} ms"));
                    }
                    me.publish_many(items);
                }
                Err(_) => me.log_problem(&name, &format!("Live reading '{name}' failed")),
            }
            me.in_flight.lock().remove(&name);
        });
    }

    fn log_problem(&self, name: &str, message: &str) {
        {
            let mut g = self.last_problem.lock();
            if g.get(name).is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
                return;
            }
            g.insert(name.to_string(), Instant::now());
        }
        log_info!("{message}");
    }

    /// Applies volumes set while an app was closed, as soon as its audio session appears.
    async fn pending_app_volume_loop(self: Arc<Self>) {
        loop {
            let wait = if self.app_volumes.has_pending() { 150 } else { 1000 };
            tokio::time::sleep(Duration::from_millis(wait)).await;
            if !self.app_volumes.has_pending() {
                continue;
            }
            let me = self.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let states = platform::audio::app_states(&me.app_volumes.pending_apps());
                for (key, st) in states {
                    if let Some(want) = me.app_volumes.observe(&key, st) {
                        if let Some(now) = apply_pending(&key, want) {
                            for r in me.referenced().iter().filter(|r| r.strip_prefix("appvol:").is_some_and(|a| platform::normalize_app(a) == key)) {
                                me.publish(r.clone(), volume_value(now.0, now.1));
                            }
                        }
                    }
                }
            })
            .await;
        }
    }

    /// Foreground app: the platform signals each change; a window must stay in front for 60 ms to count.
    fn foreground_loop(self: Arc<Self>) {
        let watcher = platform::ForegroundWatcher::new();
        let fallback = if watcher.active() { 500 } else { 40 };
        const SETTLE_MS: u128 = 60;
        const TITLE_REFRESH_MS: u128 = 1000;
        let self_name = platform::self_process_name();
        let clock = Instant::now();
        let mut last = 0isize;
        let mut changed_at = 0u128;
        let mut title_at = 0u128;
        let mut pending = false;
        loop {
            let wait = if pending { (changed_at + SETTLE_MS).saturating_sub(clock.elapsed().as_millis()).max(1) as u64 } else { fallback };
            watcher.wait(Duration::from_millis(wait));
            let now = clock.elapsed().as_millis();
            let hwnd = platform::foreground_handle();
            if hwnd != last {
                last = hwnd;
                changed_at = now;
                pending = true;
                continue;
            }
            if !pending {
                if now - title_at >= TITLE_REFRESH_MS && hwnd != 0 {
                    title_at = now;
                    let t = platform::window_title(hwnd);
                    let mut g = self.fg.lock();
                    if let Some(cur) = g.as_mut() {
                        if cur.title != t {
                            cur.title = t;
                        }
                    }
                }
                continue;
            }
            if now - changed_at < SETTLE_MS {
                continue;
            }
            pending = false;
            title_at = now;
            let Some(fg) = platform::foreground_app(hwnd) else { continue };
            if fg.exe == self_name {
                continue;
            }
            {
                let mut g = self.fg.lock();
                if g.as_ref().is_some_and(|c| c.exe == fg.exe) {
                    *g = Some(fg);
                    continue;
                }
                *g = Some(fg.clone());
            }
            if !platform::is_shell_app(&fg.exe) {
                let mut r = self.recent.lock();
                r.retain(|a| a.exe != fg.exe);
                r.insert(0, fg.clone());
                r.truncate(15);
            }
            self.publish("app.fg", v(fg.exe.clone()).sub(fg.title.clone()).j());
            self.foreground_changed.emit(&fg);
        }
    }
}

fn apply_pending(key: &str, want: (f32, bool)) -> Option<(f32, bool)> {
    let now = platform::audio::try_change_app(key, None, Some(want.0), false, Some(want.1)).ok().flatten();
    if now.is_some() {
        log_info!("Applied saved volume {:.0}% to {key}", want.0 * 100.0);
    }
    now
}

fn walk(node: &Value, set: &mut HashSet<String>) {
    match node {
        Value::Object(o) => {
            if let Some(src) = o.get("live").and_then(|l| l.s("source")).filter(|s| !s.is_empty()) {
                set.insert(src.to_string());
            }
            if let Some(s) = o.get("slider").filter(|s| s.is_object()).and_then(slider::source_of) {
                set.insert(s);
            }
            if let Some(chs) = o.get("mixer").and_then(|m| m.arr("channels")) {
                for ch in chs {
                    if let Some(s) = slider::source_of(ch) {
                        set.insert(s);
                    }
                }
            }
            for child in o.values() {
                walk(child, set);
            }
        }
        Value::Array(a) => {
            for c in a {
                walk(c, set);
            }
        }
        _ => {}
    }
}

#[allow(dead_code)]
fn _log(e: &str) {
    log_error!("{e}");
}
