//! Named counters, timers and variables (live-state.json), shared by all devices.
//! Same file format as the classic PadNook.

use super::v;
use crate::core::i18n;
use crate::core::paths::AppPaths;
use crate::util::{Event, JsonExt, SaveTimer, now_ms, write_atomic};
use crate::{log_error, tr};
use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

pub type Publisher = Arc<dyn Fn(Vec<(String, Value)>) + Send + Sync>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TimerState {
    #[serde(default = "countdown")]
    pub mode: String,
    #[serde(default = "five_min")]
    pub duration_ms: i64,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub elapsed_ms: i64,
    #[serde(default)]
    pub started_at_ms: i64,
    #[serde(default = "yes")]
    pub alert_pc: bool,
    #[serde(default = "yes")]
    pub alert_phone: bool,
}

fn countdown() -> String {
    "countdown".into()
}
fn five_min() -> i64 {
    5 * 60_000
}
fn yes() -> bool {
    true
}

impl Default for TimerState {
    fn default() -> Self {
        Self { mode: countdown(), duration_ms: five_min(), running: false, elapsed_ms: 0, started_at_ms: 0, alert_pc: true, alert_phone: true }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Data {
    #[serde(default)]
    counters: BTreeMap<String, f64>,
    #[serde(default)]
    timers: BTreeMap<String, TimerState>,
    #[serde(default)]
    variables: BTreeMap<String, String>,
}

/// A countdown reached zero.
pub struct TimerDone {
    pub name: String,
    pub pc: bool,
    pub phone: bool,
}

pub struct LiveStateStore {
    data: Arc<Mutex<Data>>,
    save: SaveTimer,
    publish: Publisher,
    remove: Arc<dyn Fn(&str) + Send + Sync>,
    pub timer_finished: Event<TimerDone>,
    pub variable_changed: Event<String>,
}

pub fn try_number(s: Option<&str>) -> Option<f64> {
    let t = s?.trim().replace(',', ".");
    if t.is_empty() {
        return None;
    }
    t.parse::<f64>().ok().filter(|d| d.is_finite())
}

/// Yes/no meaning of a text: sì, si, yes, true, on, 1 (or any non-zero number).
pub fn truthy(s: Option<&str>) -> Option<bool> {
    let t = s?.trim().to_lowercase();
    if t.is_empty() {
        return None;
    }
    match t.as_str() {
        "true" | "sì" | "si" | "yes" | "on" | "acceso" => Some(true),
        "false" | "no" | "off" | "spento" => Some(false),
        _ => try_number(Some(&t)).map(|d| d != 0.0),
    }
}

fn fmt_invariant(d: f64) -> String {
    let mut s = format!("{d:.6}");
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s == "-0" { "0".into() } else { s }
}

fn counter_value(d: f64) -> Value {
    v(i18n::num(d)).value(d).j()
}

pub fn variable_value(val: Option<&str>) -> Value {
    match val {
        None => v("—").j(),
        Some("true") => v(tr!("Sì")).value(1.0).state(true).j(),
        Some("false") => v(tr!("No")).value(0.0).state(false).j(),
        Some(s) => match try_number(Some(s)) {
            Some(d) => v(i18n::num(d)).value(d).j(),
            None => v(s).j(),
        },
    }
}

fn normalize(val: Option<&str>) -> String {
    let t = val.unwrap_or("").trim();
    match t.to_lowercase().as_str() {
        "true" | "sì" | "si" | "yes" | "on" => "true".into(),
        "false" | "no" | "off" => "false".into(),
        _ => try_number(Some(t)).map(fmt_invariant).unwrap_or_else(|| t.to_string()),
    }
}

fn clean(name: &str) -> Result<String, String> {
    let n = name.trim();
    if n.is_empty() {
        return Err(tr!("Nome del contatore/timer mancante"));
    }
    Ok(crate::util::truncate_chars(n, 60))
}

fn clean_var(name: &str) -> Result<String, String> {
    let n = name.trim();
    if n.is_empty() {
        return Err(tr!("Nome della variabile mancante"));
    }
    Ok(crate::util::truncate_chars(n, 60))
}

fn elapsed(t: &TimerState) -> i64 {
    t.elapsed_ms + if t.running { (now_ms() - t.started_at_ms).max(0) } else { 0 }
}

/// Countdowns round up, stopwatches round down (same as the webapp).
pub fn format_ms(ms: i64, round_up: bool) -> String {
    let s = if round_up { (ms as f64 / 1000.0).ceil() } else { (ms as f64 / 1000.0).floor() } as i64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{:02}:{:02}", s / 60, s % 60) }
}

/// The client extrapolates the elapsed time while running, so no per-second broadcast is needed.
fn timer_value(t: &TimerState) -> Value {
    let down = t.mode == "countdown";
    let mut el = elapsed(t);
    if down {
        el = el.min(t.duration_ms);
    }
    let shown = if down { t.duration_ms - el } else { el };
    json!({
        "text": format_ms(shown, down),
        "value": if down { (shown as f64 / 1000.0).ceil() } else { (shown as f64 / 1000.0).floor() },
        "state": t.running,
        "timer": { "mode": t.mode, "durationMs": t.duration_ms, "elapsedMs": el, "running": t.running }
    })
}

impl LiveStateStore {
    pub fn load(paths: &AppPaths, publish: Publisher, remove: Arc<dyn Fn(&str) + Send + Sync>) -> Self {
        let file = paths.root.join("live-state.json");
        let data: Data = match std::fs::read_to_string(&file) {
            Ok(s) => serde_json::from_str(s.trim_start_matches('\u{feff}')).unwrap_or_else(|e| {
                log_error!("live-state.json is invalid, counters reset: {e}");
                Data::default()
            }),
            Err(_) => Data::default(),
        };
        let data = Arc::new(Mutex::new(data));
        let save = {
            let data = data.clone();
            SaveTimer::new(Duration::from_millis(1000), move || {
                let json = serde_json::to_string(&*data.lock()).unwrap_or_default();
                if let Err(e) = write_atomic(&file, &json) {
                    log_error!("Unable to save live-state.json: {e}");
                }
            })
        };
        Self { data, save, publish, remove, timer_finished: Event::default(), variable_changed: Event::default() }
    }

    fn publish1(&self, k: String, val: Value) {
        (self.publish)(vec![(k, val)]);
    }

    // ---- Counters ------------------------------------------------------------------------

    pub fn counter(&self, name: &str, op: &str, step: f64, set: Option<f64>) -> Result<f64, String> {
        let name = clean(name)?;
        let val = {
            let mut g = self.data.lock();
            let cur = g.counters.get(&name).copied().unwrap_or(0.0);
            let next = match op {
                "inc" => cur + step,
                "dec" => cur - step,
                "reset" => 0.0,
                "set" => set.unwrap_or(0.0),
                _ => cur,
            };
            if next == 0.0 {
                g.counters.remove(&name);
            } else {
                g.counters.insert(name.clone(), next);
            }
            next
        };
        self.save.kick();
        self.publish1(format!("counter:{name}"), counter_value(val));
        Ok(val)
    }

    pub fn counter_value_of(&self, name: &str) -> f64 {
        self.data.lock().counters.get(name.trim()).copied().unwrap_or(0.0)
    }

    pub fn counter_text(&self, name: &str) -> String {
        i18n::num(self.counter_value_of(name))
    }

    // ---- Variables -----------------------------------------------------------------------

    pub fn variable(&self, name: &str) -> Option<String> {
        self.data.lock().variables.get(name.trim()).cloned()
    }

    pub fn variables(&self) -> BTreeMap<String, String> {
        self.data.lock().variables.clone()
    }

    /// op: set | add | sub | toggle | reset | delete
    pub fn set_variable(&self, name: &str, op: &str, value: Option<&str>) -> Result<Option<String>, String> {
        let name = clean_var(name)?;
        let next = {
            let mut g = self.data.lock();
            let cur = g.variables.get(&name).cloned();
            let n = try_number(cur.as_deref()).unwrap_or(0.0);
            let step = try_number(value).unwrap_or(0.0);
            let next = match op {
                "add" => Some(fmt_invariant(n + if value.is_none() { 1.0 } else { step })),
                "sub" => Some(fmt_invariant(n - if value.is_none() { 1.0 } else { step })),
                "toggle" => Some(if truthy(cur.as_deref()) == Some(true) { "false".into() } else { "true".into() }),
                "reset" | "delete" => None,
                _ => Some(normalize(value)),
            };
            match &next {
                Some(n) => {
                    g.variables.insert(name.clone(), n.clone());
                }
                None => {
                    g.variables.remove(&name);
                }
            }
            next
        };
        self.save.kick();
        if next.is_none() && op == "delete" {
            (self.remove)(&format!("var:{name}"));
        } else {
            self.publish1(format!("var:{name}"), variable_value(next.as_deref()));
        }
        self.variable_changed.emit(&name);
        Ok(next)
    }

    // ---- Timers --------------------------------------------------------------------------

    /// op: toggle | start | pause | reset | config (only applies the settings)
    pub fn timer(&self, name: &str, op: &str, mode: Option<&str>, duration_sec: Option<f64>, alert_pc: Option<bool>, alert_phone: Option<bool>) -> Result<(), String> {
        let name = clean(name)?;
        let val = {
            let mut g = self.data.lock();
            let t = g.timers.entry(name.clone()).or_default();
            if let Some(m) = mode.filter(|m| *m == "countdown" || *m == "stopwatch") {
                t.mode = m.to_string();
            }
            if let Some(d) = duration_sec.filter(|d| *d > 0.0) {
                t.duration_ms = (d * 1000.0) as i64;
            }
            if let Some(b) = alert_pc {
                t.alert_pc = b;
            }
            if let Some(b) = alert_phone {
                t.alert_phone = b;
            }
            let el = elapsed(t);
            let finished = t.mode == "countdown" && el >= t.duration_ms;
            match op {
                "toggle" if finished => {
                    // Tapping a finished countdown only clears it; the next tap starts it.
                    t.running = false;
                    t.elapsed_ms = 0;
                }
                "start" | "toggle" if !t.running => {
                    if finished {
                        t.elapsed_ms = 0;
                    }
                    t.running = true;
                    t.started_at_ms = now_ms();
                }
                "pause" | "toggle" if t.running => {
                    t.elapsed_ms = el;
                    t.running = false;
                }
                "reset" => {
                    t.running = false;
                    t.elapsed_ms = 0;
                }
                _ => {}
            }
            timer_value(t)
        };
        self.save.kick();
        self.publish1(format!("timer:{name}"), val);
        Ok(())
    }

    pub fn timer_names(&self) -> Vec<String> {
        self.data.lock().timers.keys().cloned().collect()
    }

    pub fn timer_text(&self, name: &str) -> String {
        let g = self.data.lock();
        let t = g.timers.get(name.trim()).cloned().unwrap_or_default();
        timer_value(&t).s("text").unwrap_or("").to_string()
    }

    /// Stops countdowns that reached zero and raises timer_finished.
    pub fn tick(&self) {
        let mut done = Vec::new();
        let mut alerts = Vec::new();
        {
            let mut g = self.data.lock();
            for (name, t) in g.timers.iter_mut() {
                if !t.running || t.mode != "countdown" {
                    continue;
                }
                let overdue = elapsed(t) - t.duration_ms;
                if overdue < 0 {
                    continue;
                }
                t.running = false;
                t.elapsed_ms = t.duration_ms;
                done.push((format!("timer:{name}"), timer_value(t)));
                // A countdown that ended long ago (PC off or PadNook closed) is stopped silently.
                if overdue < 60_000 {
                    alerts.push(TimerDone { name: name.clone(), pc: t.alert_pc, phone: t.alert_phone });
                }
            }
        }
        if !done.is_empty() {
            self.save.kick();
            (self.publish)(done);
        }
        for a in alerts {
            self.timer_finished.emit(&a);
        }
    }

    pub fn publish_all(&self) {
        let items: Vec<(String, Value)> = {
            let g = self.data.lock();
            g.counters
                .iter()
                .map(|(n, v)| (format!("counter:{n}"), counter_value(*v)))
                .chain(g.timers.iter().map(|(n, t)| (format!("timer:{n}"), timer_value(t))))
                .chain(g.variables.iter().map(|(n, v)| (format!("var:{n}"), variable_value(Some(v)))))
                .collect()
        };
        (self.publish)(items);
    }

    /// Default values for referenced counters/timers/variables that were never used.
    pub fn default_for(&self, source: &str) -> Option<Value> {
        if source.starts_with("counter:") {
            Some(counter_value(0.0))
        } else if source.starts_with("timer:") {
            Some(timer_value(&TimerState::default()))
        } else if source.starts_with("var:") {
            Some(variable_value(None))
        } else {
            None
        }
    }
}

static PLACEHOLDER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[a-zA-Z]+\}").unwrap());
static SPACES_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

/// Name shown in the "timer finished" alerts: the label of a key showing the timer (without
/// {placeholders}), else the name of its page/folder, else "Timer".
pub fn timer_title(profiles: &[Value], name: &str) -> String {
    let source = format!("timer:{name}");
    let mut page_name: Option<String> = None;
    for profile in profiles {
        for page in profile.arr("pages").into_iter().flatten() {
            for key in page.arr("keys").into_iter().flatten() {
                let shows = key.get("live").and_then(|l| l.s("source")) == Some(source.as_str());
                let press = key.get("onPress");
                let presses = press.and_then(|p| p.s("type")) == Some("timer") && press.and_then(|p| p.s("name")) == Some(name);
                if !shows && !presses {
                    continue;
                }
                let raw = key.get("style").and_then(|s| s.get("label")).and_then(|l| l.s("text")).unwrap_or("");
                let label = PLACEHOLDER_RE.replace_all(raw, " ");
                let label = SPACES_RE.replace_all(&label, " ").trim().to_string();
                if !label.is_empty() {
                    return label;
                }
                if page_name.is_none() {
                    page_name = page.s("name").map(str::to_string);
                }
            }
        }
    }
    match page_name {
        Some(p) if !p.trim().is_empty() => p.trim().to_string(),
        _ => "Timer".into(),
    }
}
