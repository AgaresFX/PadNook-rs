//! Conditions of "if" actions and automations: { subject, op, value?, value2? }.
//! Subjects: var:NAME, counter:NAME, toggle:KEYID, mic (muted), vol (%), appvol:NAME (%), app.fg,
//! app.open:NAME, time (HH:MM), weekday (1 = Monday … 7 = Sunday), or any other live source.
//! Ops: on, off, eq, ne, gt, lt, contains, between, in.

use super::LiveService;
use super::state::{truthy, try_number};
use crate::core::toggles::ToggleStore;
use crate::platform::{self, audio, normalize_app};
use crate::util::JsonExt;
use chrono::{Datelike, Timelike};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone)]
struct Val {
    text: Option<String>,
    num: Option<f64>,
    b: Option<bool>,
}

pub struct Conditions {
    live: Arc<LiveService>,
    toggles: Arc<ToggleStore>,
    open_apps: Mutex<Option<(Instant, HashSet<String>)>>,
}

fn from_text(s: Option<String>) -> Val {
    let num = try_number(s.as_deref());
    let b = truthy(s.as_deref());
    Val { text: s, num, b }
}

fn from_live(v: Option<Value>) -> Val {
    let Some(v) = v else { return Val { text: None, num: None, b: None } };
    let text = v.s("text").map(str::to_string);
    let num = v.num("value");
    let st = v.bool_("state");
    let n2 = num.or_else(|| try_number(text.as_deref()));
    let b = st.or(num.map(|n| n != 0.0)).or_else(|| truthy(text.as_deref()));
    Val { text, num: n2, b }
}

fn bool_val(on: bool) -> Val {
    Val { text: Some(if on { "true" } else { "false" }.into()), num: Some(if on { 1.0 } else { 0.0 }), b: Some(on) }
}

/// "HH:MM" -> minutes of the day.
fn minutes(s: Option<&str>) -> Option<f64> {
    let s = s?.trim();
    let mut parts = s.split(':');
    let h: f64 = parts.next()?.trim().parse().ok()?;
    let m: f64 = parts.next().unwrap_or("0").trim().parse().ok()?;
    Some(h * 60.0 + m)
}

impl Conditions {
    pub fn new(live: Arc<LiveService>, toggles: Arc<ToggleStore>) -> Self {
        Self { live, toggles, open_apps: Mutex::new(None) }
    }

    fn open_apps(&self) -> HashSet<String> {
        let mut g = self.open_apps.lock();
        if let Some((t, set)) = g.as_ref() {
            if t.elapsed() < Duration::from_millis(250) {
                return set.clone();
            }
        }
        let set: HashSet<String> = platform::windowed_apps().into_iter().collect();
        *g = Some((Instant::now(), set.clone()));
        set
    }

    fn read(&self, subject: &str) -> Val {
        let state = &self.live.state;
        if let Some(n) = subject.strip_prefix("var:") {
            return from_text(state.variable(n));
        }
        if let Some(n) = subject.strip_prefix("counter:") {
            let c = state.counter_value_of(n);
            return Val { text: Some(crate::core::i18n::num(c)), num: Some(c), b: Some(c != 0.0) };
        }
        if let Some(k) = subject.strip_prefix("toggle:") {
            return bool_val(self.toggles.get(k));
        }
        if let Some(a) = subject.strip_prefix("app.open:") {
            return bool_val(self.open_apps().contains(&normalize_app(a)));
        }
        match subject {
            "mic" => {
                let m = audio::mic_state().map(|s| s.1);
                return Val { text: m.map(|b| if b { "true".into() } else { "false".into() }), num: None, b: m };
            }
            "vol" => {
                return match audio::master_state() {
                    Some((v, m)) => {
                        let p = (v as f64 * 100.0).round();
                        Val { text: Some(format!("{p}")), num: Some(p), b: Some(!m) }
                    }
                    None => Val { text: None, num: None, b: None },
                };
            }
            "app.fg" => {
                let fg = self.live.foreground().map(|f| f.exe);
                let has = fg.is_some();
                return Val { text: fg, num: None, b: Some(has) };
            }
            "time" => {
                let n = chrono::Local::now();
                return Val { text: Some(n.format("%H:%M").to_string()), num: Some((n.hour() * 60 + n.minute()) as f64), b: None };
            }
            "weekday" => {
                let wd = chrono::Local::now().weekday().number_from_monday();
                return Val { text: Some(wd.to_string()), num: Some(wd as f64), b: None };
            }
            _ => {}
        }
        if let Some(a) = subject.strip_prefix("appvol:") {
            let key = normalize_app(a);
            let states = audio::app_states(&HashSet::from([key.clone()]));
            return match states.get(&key) {
                Some(&(v, m)) => {
                    let p = (v as f64 * 100.0).round();
                    Val { text: Some(format!("{p}")), num: Some(p), b: Some(!m) }
                }
                None => Val { text: None, num: None, b: None },
            };
        }
        from_live(self.live.get(subject))
    }

    pub fn test(&self, c: Option<&Value>) -> bool {
        let Some(c) = c.filter(|c| !c.is_null()) else { return true };
        let subject = c.s("subject").unwrap_or("");
        let op = c.s("op").unwrap_or("on");
        let value = c.s("value");
        let v = self.read(subject);
        let is_time = subject == "time";
        let arg = |s: Option<&str>| if is_time { minutes(s) } else { try_number(s) };
        match op {
            "on" => v.b == Some(true),
            "off" => v.b == Some(false),
            "gt" => matches!((v.num, arg(value)), (Some(a), Some(b)) if a > b),
            "lt" => matches!((v.num, arg(value)), (Some(a), Some(b)) if a < b),
            "between" => {
                let (Some(x), Some(lo), Some(hi)) = (v.num, arg(value), arg(c.s("value2"))) else { return false };
                // Time ranges may cross midnight (22:00 – 06:00).
                if lo <= hi { x >= lo && x <= hi } else { x >= lo || x <= hi }
            }
            "in" => value.unwrap_or("").split(',').map(str::trim).filter(|p| !p.is_empty()).any(|p| same(&v, Some(p))),
            "contains" => match (&v.text, value) {
                (Some(t), Some(val)) if !val.is_empty() => t.to_lowercase().contains(&val.to_lowercase()),
                _ => false,
            },
            "ne" => !same(&v, value),
            _ => same(&v, value),
        }
    }

    /// A list of conditions with match = all (default) or any. An empty list is true.
    pub fn test_all(&self, conditions: Option<&Value>, mode: Option<&str>) -> bool {
        let list: Vec<&Value> = conditions.and_then(Value::as_array).map(|a| a.iter().filter(|c| c.is_object()).collect()).unwrap_or_default();
        if list.is_empty() {
            return true;
        }
        if mode == Some("any") { list.iter().any(|c| self.test(Some(c))) } else { list.iter().all(|c| self.test(Some(c))) }
    }
}

/// Equality: numbers as numbers, yes/no as yes/no, app names without .exe, text ignoring case.
fn same(v: &Val, value: Option<&str>) -> bool {
    let Some(value) = value else { return v.text.is_none() };
    if let (Some(n), Some(d)) = (v.num, try_number(Some(value))) {
        return (n - d).abs() < 1e-9;
    }
    if let (Some(b), Some(bb)) = (v.b, truthy(Some(value))) {
        if try_number(Some(value)).is_none() {
            return b == bb;
        }
    }
    let a = v.text.clone().unwrap_or_default();
    normalize_app(&a) == normalize_app(value) || a.trim().to_lowercase() == value.trim().to_lowercase()
}
