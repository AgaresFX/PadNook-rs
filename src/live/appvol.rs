//! Per-app volume for apps that have no audio session yet. The OS only exposes an app's volume once
//! it opens an audio stream, so a slider moved while the app is closed stores the level here as
//! "pending"; as soon as the app's session appears, the level is applied. Pending entries survive
//! restarts (appvolumes.json); the last observed level is kept in memory only.

use super::{app_idle_value, v};
use crate::core::paths::AppPaths;
use crate::platform::normalize_app;
use crate::util::{JsonExt, write_atomic};
use crate::{log_error, tr};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub struct AppVolumeMemory {
    file: PathBuf,
    inner: Mutex<(HashMap<String, (f32, bool)>, HashMap<String, (f32, bool)>)>, // (pending, last)
}

fn pending_value(e: (f32, bool)) -> Value {
    let pct = (e.0 as f64 * 100.0).round();
    v(if e.1 { tr!("Muto") } else { format!("{pct:.0}%") }).value(pct).state(e.1).sub(tr!("si applica all'avvio")).j()
}

impl AppVolumeMemory {
    pub fn load(paths: &AppPaths) -> Self {
        let file = paths.root.join("appvolumes.json");
        let mut pending = HashMap::new();
        if let Some(Value::Object(root)) = std::fs::read_to_string(&file).ok().and_then(|s| serde_json::from_str(s.trim_start_matches('\u{feff}')).ok()) {
            for (app, o) in root {
                if let Some(vol) = o.num("volume") {
                    pending.insert(app, (vol.clamp(0.0, 1.0) as f32, o.bool_("muted").unwrap_or(false)));
                }
            }
        }
        Self { file, inner: Mutex::new((pending, HashMap::new())) }
    }

    pub fn has_pending(&self) -> bool {
        !self.inner.lock().0.is_empty()
    }

    pub fn pending_apps(&self) -> HashSet<String> {
        self.inner.lock().0.keys().cloned().collect()
    }

    pub fn set_pending(&self, app: &str, volume: Option<f32>, toggle_mute: bool) -> Result<Value, String> {
        let key = normalize_app(app);
        if key.is_empty() {
            return Err(tr!("Nessuna app configurata"));
        }
        let mut g = self.inner.lock();
        let mut e = g.0.get(&key).or_else(|| g.1.get(&key)).copied().unwrap_or((1.0, false));
        if let Some(vol) = volume {
            e = (vol.clamp(0.0, 1.0), if vol > 0.0 { false } else { e.1 });
        }
        if toggle_mute {
            e.1 = !e.1;
        }
        g.0.insert(key, e);
        self.save(&g.0);
        Ok(pending_value(e))
    }

    /// The app has a session with this state: returns a pending level to apply, else records it.
    pub fn observe(&self, key: &str, state: (f32, bool)) -> Option<(f32, bool)> {
        let mut g = self.inner.lock();
        if let Some(want) = g.0.remove(key) {
            self.save(&g.0);
            g.1.insert(key.to_string(), want);
            return Some(want);
        }
        g.1.insert(key.to_string(), state);
        None
    }

    pub fn idle_value(&self, app: &str) -> Value {
        let key = normalize_app(app);
        let g = self.inner.lock();
        if let Some(p) = g.0.get(&key) {
            return pending_value(*p);
        }
        if let Some(l) = g.1.get(&key) {
            let pct = (l.0 as f64 * 100.0).round();
            return v(if l.1 { tr!("Muto") } else { format!("{pct:.0}%") }).value(pct).state(l.1).sub(tr!("non in riproduzione")).j();
        }
        app_idle_value()
    }

    fn save(&self, pending: &HashMap<String, (f32, bool)>) {
        let root: serde_json::Map<String, Value> = pending.iter().map(|(k, e)| (k.clone(), json!({ "volume": e.0, "muted": e.1 }))).collect();
        if let Err(e) = write_atomic(&self.file, &Value::Object(root).to_string()) {
            log_error!("Saving appvolumes.json failed: {e}");
        }
    }
}
