//! Owns config.json. Profiles are kept as raw JSON (the webapp defines their exact shape);
//! the server only navigates them to resolve key actions. Same format as the classic PadNook.

use crate::core::paths::AppPaths;
use crate::util::{Event, JObj, JsonExt, SaveTimer, write_atomic};
use crate::{log_error, log_info, tr};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// 8765 is the classic (C#) PadNook's port: the two editions can run side by side.
pub const DEFAULT_PORT: u16 = 8766;

struct Inner {
    root: Value,
    dirty: bool,
}

pub struct ConfigStore {
    file: PathBuf,
    inner: Arc<Mutex<Inner>>,
    io_gate: Arc<Mutex<()>>,
    save: SaveTimer,
    pub is_first_run: bool,
    /// Raised after a profile was added, replaced or deleted.
    pub profiles_changed: Event<()>,
}

impl ConfigStore {
    pub fn load(paths: &AppPaths) -> Self {
        let file = paths.config_file();
        let mut is_first_run = false;
        let mut dirty = false;
        let root = if file.exists() {
            match std::fs::read_to_string(&file).ok().and_then(|s| serde_json::from_str::<Value>(s.trim_start_matches('\u{feff}')).ok()) {
                Some(v) if v.is_object() => v,
                _ => {
                    log_error!("config.json is invalid, creating a new one");
                    let _ = std::fs::copy(&file, file.with_extension(format!("json.broken-{}", chrono::Local::now().format("%Y%m%d%H%M%S"))));
                    dirty = true;
                    default_config()
                }
            }
        } else {
            is_first_run = true;
            dirty = true;
            default_config()
        };
        let inner = Arc::new(Mutex::new(Inner { root, dirty }));
        let io_gate = Arc::new(Mutex::new(()));
        let save = {
            let inner = inner.clone();
            let io = io_gate.clone();
            let file = file.clone();
            SaveTimer::new(Duration::from_millis(400), move || flush_impl(&inner, &io, &file))
        };
        let store = Self { file, inner, io_gate, save, is_first_run, profiles_changed: Event::default() };
        store.normalize();
        store.flush();
        store
    }

    fn normalize(&self) {
        let mut g = self.inner.lock();
        let root = g.root.as_object_mut().unwrap();
        let mut dirty = false;
        if !root.get("settings").is_some_and(Value::is_object) {
            root.insert("settings".into(), json!({}));
            dirty = true;
        }
        if !root.get("profiles").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
            root.insert("profiles".into(), default_config()["profiles"].clone());
            dirty = true;
        }
        // Claude (MCP): off until the user turns it on in the editor.
        let settings = root.get_mut("settings").and_then(Value::as_object_mut).unwrap();
        if !settings.get("mcp").is_some_and(Value::is_object) {
            settings.insert("mcp".into(), json!({ "enabled": false, "http": false }));
            dirty = true;
        }
        if root.get("schemaVersion").is_none() {
            root.insert("schemaVersion".into(), json!(1));
            dirty = true;
        }
        if root.get("rev").is_none() {
            root.insert("rev".into(), json!(1));
            dirty = true;
        }
        if dirty {
            g.dirty = true;
        }
    }

    pub fn rev(&self) -> i64 {
        self.inner.lock().root.num("rev").unwrap_or(1.0) as i64
    }

    pub fn snapshot(&self) -> (i64, Vec<Value>) {
        let g = self.inner.lock();
        (g.root.num("rev").unwrap_or(1.0) as i64, g.root["profiles"].as_array().cloned().unwrap_or_default())
    }

    pub fn profiles(&self) -> Vec<Value> {
        self.snapshot().1
    }

    pub fn settings(&self) -> JObj {
        self.inner.lock().root["settings"].as_object().cloned().unwrap_or_default()
    }

    pub fn setting(&self, key: &str) -> Value {
        self.inner.lock().root["settings"].get(key).cloned().unwrap_or(Value::Null)
    }

    pub fn update_settings(&self, mutate: impl FnOnce(&mut JObj)) {
        {
            let mut g = self.inner.lock();
            if let Some(s) = g.root["settings"].as_object_mut() {
                mutate(s);
            }
            g.dirty = true;
        }
        self.save.kick();
    }

    pub fn port(&self) -> u16 {
        match self.setting("port").as_i64() {
            Some(p) if (1024..=65535).contains(&p) => p as u16,
            _ => DEFAULT_PORT,
        }
    }

    pub fn profile_names(&self) -> Vec<(String, String)> {
        self.profiles()
            .iter()
            .map(|p| (p.s("id").unwrap_or("").to_string(), p.s("name").map(str::to_string).unwrap_or_else(|| tr!("Profilo"))))
            .collect()
    }

    /// Inserts or replaces a whole profile. Returns the new revision. Strict (MCP): any structural problem
    /// rejects the change. Editor saves are only logged, so a profile with an old inconsistency can still be
    /// opened and fixed.
    pub fn put_profile(&self, profile: &Value, strict: bool) -> Result<i64, String> {
        let id = profile.s("id").unwrap_or("").trim().to_string();
        if id.is_empty() {
            return Err(tr!("Profilo senza id"));
        }
        if !profile.arr("pages").is_some_and(|p| !p.is_empty()) {
            return Err(tr!("Il profilo deve avere almeno una pagina"));
        }
        let problems = crate::core::rules::check_structure(profile);
        if !problems.is_empty() {
            if strict {
                return Err(problems.join("
"));
            }
            log_info!("Profile {id} saved with problems: {}", problems.join("; "));
        }
        let rev = {
            let mut g = self.inner.lock();
            let arr = g.root["profiles"].as_array_mut().unwrap();
            match arr.iter().position(|p| p.s("id") == Some(&id)) {
                Some(i) => arr[i] = profile.clone(),
                None => arr.push(profile.clone()),
            }
            bump_rev(&mut g)
        };
        self.save.kick();
        self.profiles_changed.emit(&());
        Ok(rev)
    }

    pub fn delete_profile(&self, id: &str) -> Result<i64, String> {
        let rev = {
            let mut g = self.inner.lock();
            let arr = g.root["profiles"].as_array_mut().unwrap();
            if arr.len() <= 1 {
                return Err(tr!("Non puoi eliminare l'ultimo profilo"));
            }
            let Some(i) = arr.iter().position(|p| p.s("id") == Some(id)) else {
                return Err(tr!("Profilo non trovato"));
            };
            arr.remove(i);
            bump_rev(&mut g)
        };
        self.save.kick();
        self.profiles_changed.emit(&());
        Ok(rev)
    }

    /// A copy of a key definition, or None.
    pub fn find_key(&self, profile_id: &str, page_id: &str, key_id: &str) -> Option<Value> {
        let g = self.inner.lock();
        let profile = g.root["profiles"].as_array()?.iter().find(|p| p.s("id") == Some(profile_id))?;
        let page = profile.arr("pages")?.iter().find(|p| p.s("id") == Some(page_id))?;
        page.arr("keys")?.iter().find(|k| k.s("id") == Some(key_id)).cloned()
    }

    pub fn flush(&self) {
        flush_impl(&self.inner, &self.io_gate, &self.file);
    }
}

fn bump_rev(g: &mut Inner) -> i64 {
    let rev = g.root.num("rev").unwrap_or(1.0) as i64 + 1;
    g.root["rev"] = json!(rev);
    g.dirty = true;
    rev
}

fn flush_impl(inner: &Mutex<Inner>, io: &Mutex<()>, file: &std::path::Path) {
    let _io = io.lock();
    let text = {
        let mut g = inner.lock();
        if !g.dirty {
            return;
        }
        g.dirty = false;
        serde_json::to_string_pretty(&g.root).unwrap_or_default()
    };
    if let Err(e) = write_atomic(file, &text) {
        log_error!("Unable to save config.json: {e}");
        inner.lock().dirty = true;
    }
}

fn key(id: &str, label: &str, emoji: &str, bg: &str, action: Value) -> Value {
    json!({
        "id": id,
        "span": { "w": 1, "h": 1 },
        "pos": {},
        "style": {
            "label": { "text": label, "size": 13, "color": "#ffffff", "position": "bottom" },
            "icon": { "kind": "emoji", "value": emoji },
            "bg": { "color": bg }
        },
        "kind": "action",
        "onPress": action,
        "onLongPress": null
    })
}

/// Configuration created on first run, with a few ready-to-use keys.
pub fn default_config() -> Value {
    let en = crate::core::i18n::english();
    let notepad = if cfg!(target_os = "macos") {
        key("k_notepad", "TextEdit", "📝", "#2b2f3a", json!({"type":"launch","target":"TextEdit"}))
    } else if cfg!(target_os = "linux") {
        key("k_notepad", &tr!("Editor di testo"), "📝", "#2b2f3a", json!({"type":"launch","target":"gnome-text-editor"}))
    } else {
        key("k_notepad", &tr!("Blocco note"), "📝", "#2b2f3a", json!({"type":"launch","target":"notepad.exe"}))
    };
    let keys = vec![
        key("k_playpause", &tr!("Play/Pausa"), "⏯️", "#3b3f8f", json!({"type":"media","command":"playPause"})),
        key("k_prev", &tr!("Indietro"), "⏮️", "#2b2f3a", json!({"type":"media","command":"prev"})),
        key("k_next", &tr!("Avanti"), "⏭️", "#2b2f3a", json!({"type":"media","command":"next"})),
        key("k_voldown", "Volume -", "🔉", "#1f4d3a", json!({"type":"media","command":"volDown","step":5})),
        key("k_mute", if en { "Mute" } else { "Muto" }, "🔇", "#5a2a2a", json!({"type":"media","command":"mute"})),
        key("k_volup", "Volume +", "🔊", "#1f4d3a", json!({"type":"media","command":"volUp","step":5})),
        key("k_desktop", "Desktop", "🖥️", "#2b2f3a", json!({"type":"hotkey","keys":["Win","KeyD"]})),
        key("k_taskmgr", &tr!("Gestione attività"), "📊", "#2b2f3a", json!({"type":"hotkey","keys":["Ctrl","Shift","Escape"]})),
        notepad,
        key("k_web", "Google", "🌐", "#2b2f3a", json!({"type":"launch","target":"https://www.google.com"})),
    ];
    json!({
        "schemaVersion": 1,
        "rev": 1,
        "settings": { "port": DEFAULT_PORT, "mcp": { "enabled": false, "http": false } },
        "profiles": [{
            "id": "p_main",
            "name": tr!("Principale"),
            "layout": {
                "portrait": { "rows": 4, "cols": 3 },
                "landscape": { "rows": 3, "cols": 5 },
                "gapX": 12, "gapY": 12,
                "margin": { "top": 16, "right": 16, "bottom": 16, "left": 16 },
                "keyShape": "square",
                "cornerRadius": 18,
                "align": { "h": "center", "v": "center" },
                "minKeySize": 56
            },
            "background": { "color": "#0e0f13" },
            "pages": [{ "id": "pg_home", "name": "Home", "kind": "page", "keys": keys }]
        }]
    })
}
