//! ON/OFF state of toggle keys (state.json), shared by all devices.

use crate::core::paths::AppPaths;
use crate::util::{JObj, SaveTimer, write_atomic};
use crate::log_error;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

pub struct ToggleStore {
    states: Arc<Mutex<BTreeMap<String, bool>>>,
    save: SaveTimer,
}

impl ToggleStore {
    pub fn load(paths: &AppPaths) -> Self {
        let file = paths.root.join("state.json");
        let states: BTreeMap<String, bool> = std::fs::read_to_string(&file)
            .ok()
            .and_then(|s| serde_json::from_str(s.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default();
        let states = Arc::new(Mutex::new(states));
        let save = {
            let states = states.clone();
            SaveTimer::new(Duration::from_millis(500), move || {
                let json = serde_json::to_string(&*states.lock()).unwrap_or_default();
                if let Err(e) = write_atomic(&file, &json) {
                    log_error!("Unable to save state.json: {e}");
                }
            })
        };
        Self { states, save }
    }

    pub fn get(&self, key: &str) -> bool {
        self.states.lock().get(key).copied().unwrap_or(false)
    }

    /// Flips the state and returns the new value.
    pub fn flip(&self, key: &str) -> bool {
        let mut g = self.states.lock();
        let on = !g.get(key).copied().unwrap_or(false);
        if on {
            g.insert(key.to_string(), true);
        } else {
            g.remove(key);
        }
        drop(g);
        self.save.kick();
        on
    }

    pub fn set(&self, key: &str, on: bool) {
        {
            let mut g = self.states.lock();
            if on {
                g.insert(key.to_string(), true);
            } else {
                g.remove(key);
            }
        }
        self.save.kick();
    }

    pub fn snapshot(&self) -> JObj {
        self.states.lock().iter().map(|(k, v)| (k.clone(), Value::Bool(*v))).collect()
    }
}
