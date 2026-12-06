//! Automations (settings.automations): actions the PC runs by itself, without pressing a key.
//! { id, name, enabled, trigger: { kind: condition|time|startup, condition?, time? "HH:MM", days? [1..7] },
//!   conditions?: [...], match?: all|any, action }.
//! A "condition" trigger fires when its condition becomes true. Each automation runs at most once
//! every MIN_GAP, so two automations feeding each other can't loop fast.

use crate::app::App;
use crate::util::{JObj, JsonExt};
use crate::log_info;
use chrono::{Datelike, Timelike};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

const TICK: Duration = Duration::from_millis(300);
const MIN_GAP: Duration = Duration::from_millis(1500);
const STARTUP_DELAY: Duration = Duration::from_millis(4000);

#[derive(Default)]
struct State {
    last_state: HashMap<String, bool>,
    last_minute: HashMap<String, String>,
    started_once: HashSet<String>,
    last_run: HashMap<String, Instant>,
}

pub struct AutomationEngine {
    app: Mutex<Weak<App>>,
    wake: Notify,
    state: Mutex<State>,
    started: Instant,
    /// Last run of each automation (for the editor): when and the error, if any.
    last_result: Mutex<HashMap<String, (chrono::DateTime<chrono::Local>, Option<String>)>>,
}

impl AutomationEngine {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            app: Mutex::new(Weak::new()),
            wake: Notify::new(),
            state: Mutex::new(State::default()),
            started: Instant::now(),
            last_result: Mutex::new(HashMap::new()),
        })
    }

    pub fn start(self: &Arc<Self>, app: &Arc<App>) {
        *self.app.lock() = Arc::downgrade(app);
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let _ = tokio::time::timeout(TICK, me.wake.notified()).await;
                let m = me.clone();
                let _ = tokio::task::spawn_blocking(move || m.tick()).await;
            }
        });
    }

    /// Re-check now (e.g. a variable just changed) instead of waiting for the next tick.
    pub fn kick(&self) {
        self.wake.notify_one();
    }

    fn tick(self: &Arc<Self>) {
        let Some(app) = self.app.lock().upgrade() else { return };
        let list: Vec<Value> = app.config.setting("automations").as_array().cloned().unwrap_or_default();
        if list.is_empty() {
            return;
        }
        let now = chrono::Local::now();
        let minute = now.format("%Y-%m-%d %H:%M").to_string();
        let today = now.weekday().number_from_monday() as i64;
        for a in &list {
            let id = a.s("id").unwrap_or("").to_string();
            if id.is_empty() || a.bool_("enabled") == Some(false) {
                continue;
            }
            let trigger = a.get("trigger");
            let mut fire = false;
            match trigger.and_then(|t| t.s("kind")) {
                Some("condition") => {
                    let cur = app.conditions.test(trigger.and_then(|t| t.get("condition")));
                    let mut st = self.state.lock();
                    // First look after start / after editing: remember the state without firing.
                    fire = st.last_state.get(&id).is_some_and(|prev| !prev) && cur;
                    st.last_state.insert(id.clone(), cur);
                }
                Some("time") => {
                    let at = trigger.and_then(|t| t.s("time")).map(str::trim).unwrap_or("");
                    let mut parts = at.split(':');
                    let (Some(Ok(h)), Ok(m)) = (parts.next().map(|h| h.trim().parse::<u32>()), parts.next().unwrap_or("0").trim().parse::<u32>()) else { continue };
                    if now.hour() != h || now.minute() != m {
                        continue;
                    }
                    let days: Vec<i64> = trigger.and_then(|t| t.arr("days")).map(|d| d.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
                    if !days.is_empty() && !days.contains(&today) {
                        continue;
                    }
                    let mut st = self.state.lock();
                    fire = st.last_minute.get(&id) != Some(&minute);
                    st.last_minute.insert(id.clone(), minute.clone());
                }
                Some("startup") => {
                    fire = self.started.elapsed() > STARTUP_DELAY && self.state.lock().started_once.insert(id.clone());
                }
                _ => {}
            }
            if !fire {
                continue;
            }
            if self.state.lock().last_run.get(&id).is_some_and(|t| t.elapsed() < MIN_GAP) {
                continue;
            }
            if !app.conditions.test_all(a.get("conditions"), a.s("match")) {
                continue;
            }
            self.state.lock().last_run.insert(id.clone(), Instant::now());
            self.run(&app, &id, a.s("name").unwrap_or(&id), a.get("action").cloned());
        }
    }

    /// Runs an automation's action now (also the editor's "Prova").
    pub fn run(self: &Arc<Self>, app: &Arc<App>, id: &str, name: &str, action: Option<Value>) {
        let Some(action) = action.filter(Value::is_object) else { return };
        let me = self.clone();
        let app = app.clone();
        let id = id.to_string();
        let name = name.to_string();
        tokio::spawn(async move {
            let err = crate::actions::execute(&app, &action, &crate::actions::Ctx::new("automation")).await;
            match &err {
                None => log_info!("Automation '{name}' ran"),
                Some(e) => log_info!("Automation '{name}' failed: {e}"),
            }
            me.last_result.lock().insert(id, (chrono::Local::now(), err));
        });
    }

    pub fn status(&self) -> JObj {
        self.last_result.lock().iter().map(|(id, (at, err))| (id.clone(), json!({ "at": at.to_rfc3339(), "error": err }))).collect()
    }
}
