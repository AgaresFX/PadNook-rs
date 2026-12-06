//! Streaming events (Twitch, Streamlabs) and the event rules of settings.twitch.rules /
//! settings.streamlabs.rules: when an event happens, flash a key on the devices and/or run an action.
//! Rule: { event, filter?, flashKeyId?, flashColor?, flashSec?, action? }.

use crate::actions::{Ctx, execute};
use crate::app::App;
use crate::log_info;
use crate::util::JsonExt;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

/// kind: follow, sub, gift, resub, raid, cheer, redeem, online, offline, donation…
#[derive(Clone, Debug)]
pub struct StreamEvent {
    pub kind: String,
    pub user: String,
    pub amount: Option<f64>,
    pub reward: Option<String>,
    pub message: Option<String>,
    #[allow(dead_code)]
    pub text: String,
}

impl StreamEvent {
    pub fn new(kind: &str, user: &str, amount: Option<f64>, reward: Option<String>, message: Option<String>, text: String) -> Self {
        Self { kind: kind.into(), user: user.into(), amount, reward, message, text }
    }
}

tokio::task_local! {
    /// Variables of the streaming event that started the current action ({utente} {importo} {premio} {messaggio}).
    pub static EVENT_VARS: HashMap<String, String>;
}

/// The value of an event variable for the running action, if it was started by an event rule.
pub fn event_var(name: &str) -> Option<String> {
    EVENT_VARS.try_with(|m| m.get(name).cloned()).ok().flatten()
}

pub fn handle(app: &Arc<App>, ev: &StreamEvent, rules: &[Value]) {
    for rule in rules.iter().filter(|r| r.is_object()) {
        if rule.s("event") != Some(ev.kind.as_str()) || !filter_matches(ev, rule.s("filter")) {
            continue;
        }
        if let Some(key_id) = rule.s("flashKeyId").filter(|k| !k.is_empty()) {
            let ms = ((rule.num("flashSec").unwrap_or(3.0) * 1000.0) as i64).clamp(500, 30_000);
            app.hub.flash(key_id, rule.s("flashColor").unwrap_or("#9146ff"), ms);
        }
        if let Some(action) = rule.get("action").filter(|a| a.is_object()).cloned() {
            let vars = HashMap::from([
                ("utente".to_string(), ev.user.clone()),
                ("importo".to_string(), ev.amount.map(|a| crate::core::i18n::num_dec(a, 2).trim_end_matches(['0']).trim_end_matches([',', '.']).to_string()).unwrap_or_default()),
                ("premio".to_string(), ev.reward.clone().unwrap_or_default()),
                ("messaggio".to_string(), ev.message.clone().unwrap_or_default()),
            ]);
            let (app, kind) = (app.clone(), ev.kind.clone());
            tokio::spawn(EVENT_VARS.scope(vars, async move {
                if let Some(e) = execute(&app, &action, &Ctx::new("events")).await {
                    log_info!("Event rule '{kind}' action failed: {e}");
                }
            }));
        }
    }
}

fn filter_matches(ev: &StreamEvent, filter: Option<&str>) -> bool {
    let Some(filter) = filter.map(str::trim).filter(|f| !f.is_empty()) else { return true };
    match ev.kind.as_str() {
        "redeem" => ev.reward.as_deref().unwrap_or("").to_lowercase().contains(&filter.to_lowercase()),
        "cheer" | "raid" | "gift" | "resub" | "donation" => match filter.replace(',', ".").parse::<f64>() {
            Ok(min) => ev.amount.unwrap_or(0.0) >= min,
            Err(_) => true,
        },
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters() {
        let ev = StreamEvent::new("cheer", "a", Some(100.0), None, None, String::new());
        assert!(filter_matches(&ev, Some("100")));
        assert!(!filter_matches(&ev, Some("101")));
        assert!(filter_matches(&ev, Some("")));
        let r = StreamEvent::new("redeem", "a", None, Some("Idrata".into()), None, String::new());
        assert!(filter_matches(&r, Some("idr")));
        assert!(!filter_matches(&r, Some("ballo")));
    }
}
