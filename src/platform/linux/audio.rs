//! Volume, mute and devices through pactl, which talks to PipeWire (pipewire-pulse) and PulseAudio
//! alike. Device ids are sink/source names, stable across restarts. Per-app volume works on the
//! streams ("sink inputs") of each app.

use super::process;
use crate::platform::{normalize_app, unix::run_output};
use crate::tr;
use crate::util::AResult;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

static GATE: Mutex<()> = Mutex::new(());

fn pactl(args: &[&str]) -> AResult<String> {
    match run_output("pactl", args, Duration::from_secs(4)) {
        Some((0, out)) => Ok(out),
        Some((_, out)) => {
            crate::log_error!("pactl {}: {}", args.join(" "), out.trim());
            Err(tr!("Il sistema audio ha rifiutato il comando"))
        }
        None => Err(tr!("Audio non disponibile: manca pactl (pacchetto pulseaudio-utils)")),
    }
}

fn list(kind: &str) -> Vec<Value> {
    pactl(&["-f", "json", "list", kind]).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).and_then(|v| v.as_array().cloned()).unwrap_or_default()
}

/// Average channel volume, 0..1 (100% = 65536).
fn volume_of(v: &Value) -> f32 {
    let Some(ch) = v.get("volume").and_then(Value::as_object) else { return 0.0 };
    let vals: Vec<f64> = ch.values().filter_map(|c| c.get("value").and_then(Value::as_f64)).collect();
    if vals.is_empty() {
        return 0.0;
    }
    ((vals.iter().sum::<f64>() / vals.len() as f64) / 65536.0).clamp(0.0, 1.5) as f32
}

fn mute_of(v: &Value) -> bool {
    v.get("mute").and_then(Value::as_bool).unwrap_or(false)
}

fn name_of(v: &Value) -> String {
    v.get("name").and_then(Value::as_str).unwrap_or("").to_string()
}

fn pct(level: f32) -> String {
    format!("{}%", (level.clamp(0.0, 1.0) * 100.0).round() as i32)
}

fn default_name(input: bool) -> Option<String> {
    pactl(&[if input { "get-default-source" } else { "get-default-sink" }]).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn find(kind: &str, name: &str) -> Option<Value> {
    list(kind).into_iter().find(|v| name_of(v) == name)
}

fn state_of(kind: &str, name: &str) -> Option<(f32, bool)> {
    find(kind, name).map(|v| (volume_of(&v).min(1.0), mute_of(&v)))
}

// ---- Master output ------------------------------------------------------------------------------

pub fn step_volume(delta: f32) -> AResult<f32> {
    let _g = GATE.lock();
    let (cur, muted) = default_name(false).and_then(|n| state_of("sinks", &n)).unwrap_or((0.5, false));
    let now = (cur + delta).clamp(0.0, 1.0);
    pactl(&["set-sink-volume", "@DEFAULT_SINK@", &pct(now)])?;
    if delta > 0.0 && muted {
        pactl(&["set-sink-mute", "@DEFAULT_SINK@", "0"])?;
    }
    Ok(now)
}

pub fn set_volume(level: f32) -> AResult<()> {
    let _g = GATE.lock();
    pactl(&["set-sink-volume", "@DEFAULT_SINK@", &pct(level)])?;
    if level > 0.0 {
        pactl(&["set-sink-mute", "@DEFAULT_SINK@", "0"])?;
    }
    Ok(())
}

pub fn toggle_mute() -> AResult<bool> {
    let _g = GATE.lock();
    pactl(&["set-sink-mute", "@DEFAULT_SINK@", "toggle"])?;
    Ok(default_name(false).and_then(|n| state_of("sinks", &n)).map(|s| s.1).unwrap_or(false))
}

pub fn master_state() -> Option<(f32, bool)> {
    let _g = GATE.lock();
    state_of("sinks", &default_name(false)?)
}

// ---- Microphone ---------------------------------------------------------------------------------

pub fn set_mic_mute(mute: Option<bool>) -> AResult<bool> {
    let _g = GATE.lock();
    let arg = match mute {
        Some(true) => "1",
        Some(false) => "0",
        None => "toggle",
    };
    pactl(&["set-source-mute", "@DEFAULT_SOURCE@", arg])?;
    Ok(default_name(true).and_then(|n| state_of("sources", &n)).map(|s| s.1).unwrap_or(mute.unwrap_or(false)))
}

pub fn mic_state() -> Option<(f32, bool)> {
    let _g = GATE.lock();
    state_of("sources", &default_name(true)?)
}

pub fn set_mic_volume(level: f32) -> AResult<()> {
    let _g = GATE.lock();
    pactl(&["set-source-volume", "@DEFAULT_SOURCE@", &pct(level)]).map(|_| ())
}

// ---- A specific device (slider keys) ------------------------------------------------------------

fn not_found() -> String {
    tr!("Dispositivo audio non trovato (scollegato?)")
}

pub fn device_state(id: &str) -> Option<(f32, bool)> {
    let _g = GATE.lock();
    state_of("sinks", id)
}

pub fn set_device_volume(id: &str, level: f32) -> AResult<()> {
    let _g = GATE.lock();
    find("sinks", id).ok_or_else(not_found)?;
    pactl(&["set-sink-volume", id, &pct(level)]).map(|_| ())
}

pub fn toggle_device_mute(id: &str) -> AResult<bool> {
    let _g = GATE.lock();
    find("sinks", id).ok_or_else(not_found)?;
    pactl(&["set-sink-mute", id, "toggle"])?;
    Ok(state_of("sinks", id).map(|s| s.1).unwrap_or(false))
}

// ---- Devices ------------------------------------------------------------------------------------

fn devices(kind: &str, input: bool) -> Vec<AudioDevice> {
    let _g = GATE.lock();
    let def = default_name(input);
    list(kind)
        .into_iter()
        .filter(|v| {
            // Monitor sources (what a sink plays) aren't microphones.
            let n = name_of(v);
            !n.is_empty() && !(input && (n.ends_with(".monitor") || v.get("monitor_of_sink").and_then(Value::as_str).is_some_and(|m| m != "n/a")))
        })
        .map(|v| {
            let id = name_of(&v);
            let name = v.get("description").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&id).to_string();
            AudioDevice { is_default: def.as_deref() == Some(id.as_str()), id, name }
        })
        .collect()
}

pub fn list_outputs() -> Vec<AudioDevice> {
    devices("sinks", false)
}

pub fn list_inputs() -> Vec<AudioDevice> {
    devices("sources", true)
}

pub fn set_default_output(id: &str) -> AResult<()> {
    let _g = GATE.lock();
    find("sinks", id).ok_or_else(|| tr!("Dispositivo non collegato: {0}", id))?;
    pactl(&["set-default-sink", id])?;
    // Move the streams already playing, like Windows does.
    for s in list("sink-inputs") {
        if let Some(i) = s.get("index").and_then(Value::as_u64) {
            let _ = pactl(&["move-sink-input", &i.to_string(), id]);
        }
    }
    Ok(())
}

// ---- Apps ---------------------------------------------------------------------------------------

/// App name of a stream: its process's name, like the foreground app; else the binary.
fn app_of(s: &Value) -> String {
    let p = s.get("properties");
    let prop = |k: &str| p.and_then(|p| p.get(k)).and_then(Value::as_str).unwrap_or("");
    let pid: u32 = prop("application.process.id").parse().unwrap_or(0);
    let n = if pid > 0 { process::cached_name(pid) } else { String::new() };
    if !n.is_empty() {
        return n;
    }
    let bin = normalize_app(prop("application.process.binary"));
    if !bin.is_empty() { bin } else { normalize_app(prop("application.name")) }
}

fn streams() -> Vec<(String, u64, f32, bool)> {
    list("sink-inputs")
        .into_iter()
        .filter_map(|s| {
            let i = s.get("index").and_then(Value::as_u64)?;
            Some((app_of(&s), i, volume_of(&s).min(1.0), mute_of(&s)))
        })
        .filter(|(a, ..)| !a.is_empty())
        .collect()
}

pub fn list_session_apps() -> Vec<String> {
    let _g = GATE.lock();
    let mut seen = HashSet::new();
    let mut v: Vec<String> = streams().into_iter().map(|s| s.0).filter(|a| seen.insert(a.clone())).collect();
    v.sort();
    v
}

pub fn try_change_app(app: &str, delta: Option<f32>, set: Option<f32>, toggle_mute: bool, set_mute: Option<bool>) -> AResult<Option<(f32, bool)>> {
    let _g = GATE.lock();
    let target = normalize_app(app);
    let mine: Vec<(String, u64, f32, bool)> = streams().into_iter().filter(|s| s.0 == target).collect();
    let Some(first) = mine.first() else { return Ok(None) };
    let level = set.or(delta.map(|d| (first.2 + d).clamp(0.0, 1.0))).map(|l| l.clamp(0.0, 1.0));
    let mute = set_mute.or(toggle_mute.then_some(!first.3));
    for (_, i, _, _) in &mine {
        let idx = i.to_string();
        if let Some(l) = level {
            pactl(&["set-sink-input-volume", &idx, &pct(l)])?;
        }
        if let Some(m) = mute {
            pactl(&["set-sink-input-mute", &idx, if m { "1" } else { "0" }])?;
        }
    }
    Ok(Some((level.unwrap_or(first.2), mute.unwrap_or(first.3))))
}

pub fn change_app(app: &str, delta: Option<f32>, set: Option<f32>, toggle_mute: bool) -> AResult<(f32, bool)> {
    try_change_app(app, delta, set, toggle_mute, None)?.ok_or_else(|| tr!("«{0}» non sta riproducendo audio", app))
}

pub fn app_states(apps: &HashSet<String>) -> HashMap<String, (f32, bool)> {
    let _g = GATE.lock();
    let mut out = HashMap::new();
    for (a, _, v, m) in streams() {
        if apps.contains(&a) {
            out.entry(a).or_insert((v, m));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_volume() {
        let v: Value = serde_json::from_str(r#"{"name":"x","mute":true,"volume":{"front-left":{"value":32768},"front-right":{"value":65536}}}"#).unwrap();
        assert!((volume_of(&v) - 0.75).abs() < 0.001);
        assert!(mute_of(&v));
        assert_eq!(pct(0.456), "46%");
    }
}
