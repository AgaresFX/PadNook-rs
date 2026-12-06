//! Named credentials (tokens, webhook URLs, passwords) kept only on this PC, encrypted with the
//! platform's user-bound protection (DPAPI on Windows) inside settings.secrets. Profiles reference
//! them as {segreto:NAME}, so they never reach the devices nor exported profiles.
//! Names starting with "__" are internal (e.g. OBS).

use crate::core::config::ConfigStore;
use crate::platform;
use crate::util::JsonExt;
use crate::{log_info, tr};
use base64::Engine;
use serde_json::{Value, json};
use std::sync::Arc;

pub struct SecretStore {
    config: Arc<ConfigStore>,
}

fn decrypt(stored: Option<&str>) -> Option<String> {
    let rest = stored?.strip_prefix(platform::SECRET_PREFIX)?;
    let raw = base64::engine::general_purpose::STANDARD.decode(rest).ok()?;
    let plain = platform::unprotect(&raw)?;
    String::from_utf8(plain).ok()
}

impl SecretStore {
    pub fn new(config: Arc<ConfigStore>) -> Self {
        let s = Self { config };
        s.remove_unreadable();
        s
    }

    /// Drops the entries this user cannot decrypt (other user, config copied from another PC).
    fn remove_unreadable(&self) {
        let Some(o) = self.config.setting("secrets").as_object().cloned() else { return };
        let bad: Vec<String> = o.iter().filter(|(_, v)| decrypt(v.as_str()).is_none()).map(|(k, _)| k.clone()).collect();
        if bad.is_empty() {
            return;
        }
        self.config.update_settings(|s| {
            if let Some(so) = s.get_mut("secrets").and_then(Value::as_object_mut) {
                for k in &bad {
                    so.remove(k);
                }
            }
        });
        self.config.flush();
        log_info!("Removed {} saved secret(s) that cannot be decrypted: {}", bad.len(), bad.join(", "));
    }

    pub fn clean_name(name: Option<&str>) -> Result<String, String> {
        let n = name.unwrap_or("").trim();
        if n.is_empty() {
            return Err(tr!("Nome della credenziale mancante"));
        }
        if n.chars().count() > 40 {
            return Err(tr!("Nome troppo lungo (max 40 caratteri)"));
        }
        if n.contains(['{', '}', ':']) {
            return Err(tr!("Il nome non può contenere { } :"));
        }
        Ok(n.to_string())
    }

    /// Names visible to the editor (internal ones excluded).
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .config
            .setting("secrets")
            .as_object()
            .map(|o| o.keys().filter(|k| !k.starts_with("__")).cloned().collect())
            .unwrap_or_default();
        v.sort_by_key(|s| s.to_lowercase());
        v
    }

    fn find(&self, name: &str) -> Option<String> {
        let s = self.config.setting("secrets");
        let o = s.as_object()?;
        o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).and_then(|(_, v)| v.as_str().map(str::to_string))
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let stored = self.find(name)?;
        let v = decrypt(Some(&stored));
        if v.is_none() {
            log_info!("Secret '{name}' cannot be decrypted");
        }
        v
    }

    pub fn set(&self, name: &str, value: &str) -> Result<(), String> {
        if value.chars().count() > 8192 {
            return Err(tr!("Valore troppo lungo"));
        }
        let enc = platform::protect(value.as_bytes()).ok_or_else(|| tr!("Impossibile cifrare la credenziale"))?;
        let stored = format!("{}{}", platform::SECRET_PREFIX, base64::engine::general_purpose::STANDARD.encode(enc));
        let name = name.to_string();
        self.config.update_settings(move |s| {
            let mut o = s.get("secrets").and_then(Value::as_object).cloned().unwrap_or_default();
            o.retain(|k, _| !k.eq_ignore_ascii_case(&name));
            o.insert(name, json!(stored));
            s.insert("secrets".into(), Value::Object(o));
        });
        self.config.flush();
        Ok(())
    }

    pub fn delete(&self, name: &str) -> bool {
        let mut removed = false;
        self.config.update_settings(|s| {
            if let Some(o) = s.get_mut("secrets").and_then(Value::as_object_mut) {
                let before = o.len();
                o.retain(|k, _| !k.eq_ignore_ascii_case(name));
                removed = o.len() != before;
            }
        });
        self.config.flush();
        removed
    }

    pub fn has(&self, name: &str) -> bool {
        self.find(name).is_some()
    }
}

#[allow(dead_code)]
fn _unused(v: &Value) -> Option<&str> {
    v.s("x")
}
