//! Slider keys: { target: vol | mic | app | brightness, device?, app? }. vol/mic without a device
//! follow the default device; with one they control that device (devvol:ID). While a finger drags,
//! values arrive faster than some targets can apply them, so each target applies only the latest
//! value and drops the ones in between.

use super::lightroom::{Lightroom, check_param};
use super::{LiveService, brightness_value, v, volume_value};
use crate::platform::{self, audio};
use crate::util::JsonExt;
use crate::{log_error, tr};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub type OnError = Arc<dyn Fn(String) + Send + Sync>;

pub struct SliderControl {
    live: Arc<LiveService>,
    lightroom: Arc<Lightroom>,
    pending: Mutex<HashMap<String, (Value, f64, OnError)>>,
    busy: Mutex<HashSet<String>>,
    mute_gate: Mutex<()>,
}

fn device(cfg: &Value) -> Option<&str> {
    cfg.s("device").filter(|d| !d.is_empty())
}

/// Live source that shows the slider's current value (also used by the config scan).
pub fn source_of(cfg: &Value) -> Option<String> {
    let target = cfg.s("target").unwrap_or("vol");
    match target {
        "vol" | "mic" if device(cfg).is_some() => Some(format!("devvol:{}", device(cfg).unwrap())),
        "vol" => Some("vol".into()),
        "mic" => Some("micvol".into()),
        "app" => cfg.s("app").filter(|a| !a.is_empty()).map(|a| format!("appvol:{}", a.trim())),
        "brightness" => Some("brightness".into()),
        "lightroom" => cfg.s("param").filter(|p| !p.is_empty()).map(|p| format!("lr.pct:{p}")),
        _ => None,
    }
}

pub fn device_value(id: &str) -> Value {
    match audio::device_state(id) {
        Some((vol, m)) => volume_value(vol, m),
        None => v("—").sub(tr!("dispositivo non collegato")).j(),
    }
}

impl SliderControl {
    pub fn new(live: Arc<LiveService>, lightroom: Arc<Lightroom>) -> Arc<Self> {
        Arc::new(Self { live, lightroom, pending: Mutex::new(HashMap::new()), busy: Mutex::new(HashSet::new()), mute_gate: Mutex::new(()) })
    }

    /// Sets the target to value (0..100). Errors are reported through on_error.
    pub fn set(self: &Arc<Self>, cfg: Value, value: f64, on_error: OnError) -> Result<(), String> {
        let source = source_of(&cfg).ok_or_else(|| tr!("Slider non configurato: scegli cosa controllare"))?;
        self.pending.lock().insert(source.clone(), (cfg, value.clamp(0.0, 100.0), on_error));
        if !self.busy.lock().insert(source.clone()) {
            return Ok(()); // the running worker picks up the new value
        }
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.drain(&source));
        Ok(())
    }

    fn drain(&self, source: &str) {
        loop {
            let job = {
                let mut p = self.pending.lock();
                match p.remove(source) {
                    Some(j) => j,
                    None => {
                        self.busy.lock().remove(source);
                        return;
                    }
                }
            };
            match self.apply(&job.0, job.1) {
                Ok(val) => self.live.publish(source.to_string(), val),
                Err(e) => (job.2)(e),
            }
        }
    }

    fn apply(&self, cfg: &Value, exact: f64) -> Result<Value, String> {
        let target = cfg.s("target").unwrap_or("vol");
        if target == "lightroom" {
            let result = self.lightroom.set_percent(check_param(cfg.s("param"))?, exact)?;
            std::thread::sleep(std::time::Duration::from_millis(40)); // at most ~25 updates/s: Lightroom re-renders the photo at every change
            return Ok(result);
        }
        let value = exact.round() as i32;
        let level = value as f32 / 100.0;
        if matches!(target, "vol" | "mic") {
            if let Some(dev) = device(cfg) {
                audio::set_device_volume(dev, level)?;
                return Ok(device_value(dev));
            }
        }
        match target {
            "mic" => {
                audio::set_mic_volume(level)?;
                Ok(audio::mic_state().map(|(v, m)| volume_value(v, m)).unwrap_or_else(|| v(format!("{value}%")).value(value as f64).j()))
            }
            "app" => {
                let app = cfg.s("app").unwrap_or("");
                match audio::try_change_app(app, None, Some(level), false, None)? {
                    Some(st) => Ok(volume_value(st.0, st.1)),
                    // App closed or silent: remember the level, applied as soon as the app opens its audio.
                    None => self.live.app_volumes.set_pending(app, Some(level), false),
                }
            }
            "brightness" => Ok(brightness_value(platform::change_brightness(None, Some(value))?)),
            _ => {
                audio::set_volume(level)?;
                Ok(audio::master_state().map(|(v, m)| volume_value(v, m)).unwrap_or_else(|| v(format!("{value}%")).value(value as f64).j()))
            }
        }
    }

    /// Tap on an audio slider: mute / unmute. Returns false for targets without mute.
    pub fn toggle_mute(&self, cfg: &Value) -> Result<bool, String> {
        let Some(source) = source_of(cfg) else { return Ok(false) };
        let target = cfg.s("target").unwrap_or("vol");
        let _g = self.mute_gate.lock();
        if matches!(target, "vol" | "mic") {
            if let Some(dev) = device(cfg) {
                audio::toggle_device_mute(dev)?;
                self.live.publish(source, device_value(dev));
                return Ok(true);
            }
        }
        match target {
            "vol" => {
                audio::toggle_mute()?;
                if let Some((v, m)) = audio::master_state() {
                    self.live.publish(source, volume_value(v, m));
                }
                Ok(true)
            }
            "mic" => {
                audio::set_mic_mute(None)?;
                if let Some((v, m)) = audio::mic_state() {
                    self.live.publish(source, volume_value(v, m));
                }
                Ok(true)
            }
            "app" => {
                let app = cfg.s("app").unwrap_or("");
                let val = match audio::try_change_app(app, None, None, true, None)? {
                    Some(st) => volume_value(st.0, st.1),
                    None => self.live.app_volumes.set_pending(app, None, true)?,
                };
                self.live.publish(source, val);
                Ok(true)
            }
            "lightroom" => {
                // Tap on a Lightroom slider: back to the default value.
                self.lightroom.send(&format!("reset	{}", check_param(cfg.s("param"))?))?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[allow(dead_code)]
fn _l(e: &str) {
    log_error!("{e}");
}
