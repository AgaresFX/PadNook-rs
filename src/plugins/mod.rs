//! Script plugins: every folder in <data>/plugins with a plugin.json manifest.
//! A plugin declares actions (run a program/script with the values typed in the editor) and
//! live sources (a program whose output is shown on dynamic keys). A plugin with a "service" also has a
//! program that stays running and talks to PadNook over stdin/stdout (see service.rs).
//! See PLUGIN.md for the format.

pub mod package;
mod service;

use crate::core::config::ConfigStore;
use crate::core::secrets::SecretStore;
use crate::live::{LiveService, v};
use crate::util::{Event, JObj, JsonExt};
use crate::{log_error, log_info, tr};
use package::PluginPackage;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Value, json};
use service::PluginService;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, OnceLock, Weak};
use std::time::{Duration, Instant};

pub const PROTOCOL: i64 = 1;

pub struct Plugin {
    pub id: String,
    pub dir: PathBuf,
    pub manifest: Value,
}

#[derive(Default)]
struct State {
    /// Keyed by lowercase id (ids are case-insensitive).
    plugins: HashMap<String, Arc<Plugin>>,
    errors: Vec<String>,
    services: HashMap<String, Arc<PluginService>>,
    last_run: HashMap<String, Instant>,
    running: HashSet<String>,
}

pub struct PluginHost {
    dir: PathBuf,
    live: Arc<LiveService>,
    config: Arc<ConfigStore>,
    secrets: Arc<SecretStore>,
    state: Mutex<State>,
    /// One install / uninstall / services restart at a time.
    services_gate: Arc<tokio::sync::Mutex<()>>,
    rt: OnceLock<tokio::runtime::Handle>,
    closing: AtomicBool,
    me: Weak<PluginHost>,
    /// The list of plugins or a service status changed.
    pub reloaded: Event<()>,
}

static ID_PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-z0-9][a-z0-9._-]{0,63}$").unwrap());
static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([A-Za-z0-9_.-]+)\}").unwrap());

/// Parses and checks a plugin.json (comments and trailing commas allowed). The id defaults to
/// `fallback_id` (the folder name).
pub fn parse_manifest(text: &str, fallback_id: Option<&str>) -> Result<Value, String> {
    let clean = strip_jsonc(text.trim_start_matches('\u{feff}'));
    let mut m: Value = serde_json::from_str(&clean).map_err(|e| tr!("plugin.json non valido: {0}", e))?;
    if !m.is_object() {
        return Err(tr!("il file non contiene un oggetto JSON"));
    }
    let id = m.s("id").or(fallback_id).ok_or_else(|| tr!("«id» mancante in plugin.json"))?.to_string();
    if !ID_PATTERN.is_match(&id) {
        return Err(tr!("id non valido «{0}» (solo lettere, numeri, . _ -)", id));
    }
    if let Some(svc) = m.get("service").filter(|s| !s.is_null()) {
        if svc.s("file").is_none() {
            return Err(tr!("«service.file» mancante"));
        }
    }
    if let Some(proto) = m.int("protocol").filter(|p| *p > PROTOCOL) {
        return Err(tr!("richiede una versione più recente di PadNook (protocollo {0})", proto));
    }
    m["id"] = json!(id);
    Ok(m)
}

/// Removes // and /* */ comments and trailing commas outside strings.
fn strip_jsonc(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut in_str = false;
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 1;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        } else if c == ',' {
            let mut j = i + 1;
            loop {
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                // A comment between the comma and the bracket.
                if chars.get(j) == Some(&'/') && chars.get(j + 1) == Some(&'/') {
                    while j < chars.len() && chars[j] != '\n' {
                        j += 1;
                    }
                } else if chars.get(j) == Some(&'/') && chars.get(j + 1) == Some(&'*') {
                    j += 2;
                    while j + 1 < chars.len() && !(chars[j] == '*' && chars[j + 1] == '/') {
                        j += 1;
                    }
                    j += 2;
                } else {
                    break;
                }
            }
            if !matches!(chars.get(j), Some('}') | Some(']')) {
                out.push(c);
            }
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

impl PluginHost {
    pub fn new(root: &Path, live: Arc<LiveService>, config: Arc<ConfigStore>, secrets: Arc<SecretStore>) -> Arc<Self> {
        let dir = root.join("plugins");
        let first_time = !dir.is_dir();
        let _ = std::fs::create_dir_all(&dir);
        if first_time {
            write_examples(&dir);
        } else {
            update_guide(&dir);
        }
        // Leftovers of an install interrupted by a crash.
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with(".install-") {
                if let Err(err) = std::fs::remove_dir_all(e.path()) {
                    log_info!("Cannot remove {}: {err}", e.path().display());
                }
            }
        }
        Arc::new_cyclic(|me| Self {
            dir,
            live,
            config,
            secrets,
            state: Mutex::new(State::default()),
            services_gate: Arc::new(tokio::sync::Mutex::new(())),
            rt: OnceLock::new(),
            closing: AtomicBool::new(false),
            me: me.clone(),
            reloaded: Event::default(),
        })
    }

    pub fn folder(&self) -> &Path {
        &self.dir
    }

    /// Loads the plugins and starts their services and the live sources loop (inside the runtime).
    pub fn start(self: &Arc<Self>) {
        let _ = self.rt.set(tokio::runtime::Handle::current());
        let me = Arc::downgrade(self);
        self.live.referenced_changed.subscribe(move |_| {
            if let Some(host) = me.upgrade() {
                for (id, svc) in host.services_snapshot() {
                    svc.send_visible(host.visible_sources(&id));
                }
            }
        });
        self.reload();
        let me = self.clone();
        tokio::spawn(async move { me.source_loop().await });
    }

    fn spawn<F: std::future::Future<Output = ()> + Send + 'static>(&self, f: F) {
        match self.rt.get() {
            Some(rt) => {
                rt.spawn(f);
            }
            None => {
                tokio::spawn(f);
            }
        }
    }

    fn services_snapshot(&self) -> Vec<(String, Arc<PluginService>)> {
        let g = self.state.lock();
        g.services.iter().map(|(k, s)| (self.id_of(&g, k), s.clone())).collect()
    }

    fn id_of(&self, g: &State, key: &str) -> String {
        g.plugins.get(key).map(|p| p.id.clone()).unwrap_or_else(|| key.to_string())
    }

    /// The sources of a plugin used by the keys right now (ids without the "plugin:id/" prefix).
    pub fn visible_sources(&self, plugin_id: &str) -> Vec<String> {
        let prefix = format!("plugin:{}/", plugin_id.to_lowercase());
        self.live
            .referenced()
            .iter()
            .filter(|r| r.len() > prefix.len() && r.is_char_boundary(prefix.len()) && r[..prefix.len()].to_lowercase() == prefix)
            .map(|r| r[prefix.len()..].to_string())
            .collect()
    }

    fn plugin_settings(&self, plugin_id: &str) -> Value {
        self.config.setting("plugins").get(plugin_id).cloned().unwrap_or(Value::Null)
    }

    fn is_enabled(&self, plugin_id: &str) -> bool {
        self.plugin_settings(plugin_id).bool_("enabled").unwrap_or(true)
    }

    pub fn reload(&self) {
        let mut plugins: HashMap<String, Arc<Plugin>> = HashMap::new();
        let mut errors = Vec::new();
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&self.dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        dirs.sort();
        for dir in dirs {
            let folder = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            if folder.starts_with('.') {
                continue; // .install-* in progress
            }
            let file = dir.join("plugin.json");
            if !file.is_file() {
                continue;
            }
            let loaded = std::fs::read_to_string(&file).map_err(|e| e.to_string()).and_then(|t| parse_manifest(&t, Some(&folder))).and_then(|m| {
                let id = m.s("id").unwrap_or_default().to_string();
                if plugins.contains_key(&id.to_lowercase()) {
                    return Err(tr!("id «{0}» già usato da un altro plugin", id));
                }
                Ok(Plugin { id, dir: dir.clone(), manifest: m })
            });
            match loaded {
                Ok(p) => {
                    plugins.insert(p.id.to_lowercase(), Arc::new(p));
                }
                Err(e) => {
                    log_info!("Plugin {} not loaded: {e}", dir.display());
                    errors.push(format!("{folder}: {e}"));
                }
            }
        }
        let mut new_services: HashMap<String, Arc<PluginService>> = HashMap::new();
        for (key, p) in &plugins {
            if !p.manifest.get("service").is_some_and(Value::is_object) || !self.is_enabled(&p.id) {
                continue;
            }
            let sources: HashSet<String> = p.manifest.arr("sources").into_iter().flatten().filter_map(|s| s.s("id").map(str::to_string)).collect();
            new_services.insert(key.clone(), PluginService::new(p.clone(), sources, self.me.clone(), self.live.clone()));
        }
        let old_services = {
            let mut g = self.state.lock();
            g.plugins = plugins;
            g.errors = errors;
            g.last_run.clear();
            std::mem::replace(&mut g.services, new_services.clone())
        };
        log_info!("Plugins loaded: {} ({} with a service)", self.state.lock().plugins.len(), new_services.len());
        // A plugin's old process must be gone before its new one starts (they may hold the same resources);
        // the other plugins don't wait for it.
        let gate = self.services_gate.clone();
        let me = self.me.clone();
        self.spawn(async move {
            let _g = gate.lock().await;
            let mut stopping: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
            for (k, svc) in old_services {
                stopping.insert(k, tokio::spawn(async move { svc.stop().await }));
            }
            let mut starts = Vec::new();
            for (k, svc) in new_services {
                let stop = stopping.remove(&k);
                let me = me.clone();
                starts.push(tokio::spawn(async move {
                    if let Some(stop) = stop {
                        let _ = stop.await;
                    }
                    if me.upgrade().is_some_and(|h| !h.closing.load(Ordering::SeqCst)) {
                        svc.start();
                    }
                }));
            }
            for h in stopping.into_values().chain(starts) {
                let _ = h.await;
            }
        });
        self.reloaded.emit(&());
    }

    // ---- Install / uninstall / enable -----------------------------------------------------------

    fn find(&self, plugin_id: &str) -> Option<Arc<Plugin>> {
        self.state.lock().plugins.get(&plugin_id.to_lowercase()).cloned()
    }

    fn not_installed(plugin_id: &str) -> String {
        tr!("Plugin «{0}» non installato", plugin_id)
    }

    /// Stops a plugin's service and forgets it (before its files change).
    async fn stop_service(&self, plugin_id: &str) {
        let svc = self.state.lock().services.remove(&plugin_id.to_lowercase());
        if let Some(svc) = svc {
            svc.stop().await;
        }
    }

    /// What a .pdk contains, for the confirmation shown before installing.
    pub fn inspect_package(&self, path: &str) -> Result<Value, String> {
        let pkg = PluginPackage::open(path)?;
        let m = &pkg.manifest;
        let installed = self.find(&pkg.id);
        Ok(json!({
            "id": pkg.id,
            "name": m.s("name").unwrap_or(&pkg.id),
            "version": m.s("version"),
            "author": m.s("author"),
            "description": m.s("description"),
            "service": m.get("service").is_some_and(Value::is_object),
            "programs": pkg.programs(),
            "actions": m.arr("actions").map(Vec::len).unwrap_or(0),
            "sources": m.arr("sources").map(Vec::len).unwrap_or(0),
            "files": pkg.file_count(),
            "bytes": pkg.unpacked_bytes,
            "installedVersion": installed.map(|p| p.manifest.s("version").unwrap_or("?").to_string()),
        }))
    }

    /// Installs or updates a plugin from a .pdk. An update replaces the old folder (moved to the
    /// Recycle Bin) and keeps the user's settings. Returns the plugin id.
    pub async fn install_package(&self, path: &str) -> Result<String, String> {
        let path = path.to_string();
        let mut pkg = tokio::task::spawn_blocking(move || PluginPackage::open(&path)).await.map_err(|e| e.to_string())??;
        let id = pkg.id.clone();
        let tmp = self.dir.join(format!(".install-{}", &hex::encode(crate::util::random_bytes(4))));
        let result = {
            let _g = self.services_gate.lock().await;
            let r: Result<(), String> = async {
                std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
                let (tmp2, pkg_res) = {
                    let tmp2 = tmp.clone();
                    tokio::task::spawn_blocking(move || {
                        let r = pkg.extract_to(&tmp2);
                        (tmp2, r)
                    })
                    .await
                    .map_err(|e| e.to_string())?
                };
                pkg_res?;
                let old = self.find(&id);
                self.stop_service(&id).await;
                let mut target = old.as_ref().map(|p| p.dir.clone()).unwrap_or_else(|| self.dir.join(&id));
                if target.exists() {
                    if old.is_none() {
                        // A folder with that name that is not this plugin (e.g. broken manifest): don't touch it.
                        let mut n = 2;
                        while self.dir.join(format!("{id}-{n}")).exists() {
                            n += 1;
                        }
                        target = self.dir.join(format!("{id}-{n}"));
                    } else if trash::delete(&target).is_err() {
                        return Err(tr!("Impossibile sostituire il plugin: qualche suo file è in uso. Chiudi i programmi che lo usano e riprova."));
                    }
                }
                std::fs::rename(&tmp2, &target).map_err(|e| e.to_string())?;
                log_info!("Plugin {id} {} into {}", if old.is_none() { "installed" } else { "updated" }, target.display());
                Ok(())
            }
            .await;
            if tmp.exists() {
                let _ = std::fs::remove_dir_all(&tmp);
            }
            r
        };
        result?;
        self.reload();
        Ok(id)
    }

    /// Moves the plugin folder to the Recycle Bin and deletes its settings and secrets.
    pub async fn uninstall(&self, plugin_id: &str) -> Result<(), String> {
        let p = self.find(plugin_id).ok_or_else(|| Self::not_installed(plugin_id))?;
        {
            let _g = self.services_gate.lock().await;
            self.stop_service(&p.id).await;
            if trash::delete(&p.dir).is_err() {
                return Err(tr!("Impossibile disinstallare il plugin: qualche suo file è in uso. Chiudi i programmi che lo usano e riprova."));
            }
        }
        for f in setting_defs(&p).into_iter().filter(|f| f.bool_("secret") == Some(true)) {
            self.secrets.delete(&secret_name(&p.id, f.s("id").unwrap_or("")));
        }
        self.config.update_settings(|s| {
            if let Some(all) = s.get_mut("plugins").and_then(Value::as_object_mut) {
                all.remove(&p.id);
            }
        });
        self.config.flush();
        log_info!("Plugin {} uninstalled (folder moved to the Recycle Bin)", p.id);
        self.reload();
        Ok(())
    }

    fn update_mine(&self, plugin_id: &str, f: impl FnOnce(&mut JObj)) {
        self.config.update_settings(|s| {
            let mut all = s.get("plugins").and_then(Value::as_object).cloned().unwrap_or_default();
            let mut mine = all.get(plugin_id).and_then(Value::as_object).cloned().unwrap_or_default();
            f(&mut mine);
            all.insert(plugin_id.to_string(), Value::Object(mine));
            s.insert("plugins".into(), Value::Object(all));
        });
        self.config.flush();
    }

    /// A disabled plugin stays installed but its actions, sources and service don't run.
    pub fn set_enabled(&self, plugin_id: &str, enabled: bool) -> Result<(), String> {
        let p = self.find(plugin_id).ok_or_else(|| Self::not_installed(plugin_id))?;
        self.update_mine(&p.id, |mine| {
            if enabled {
                mine.remove("enabled");
            } else {
                mine.insert("enabled".into(), json!(false));
            }
        });
        log_info!("Plugin {} {}", p.id, if enabled { "enabled" } else { "disabled" });
        self.reload();
        Ok(())
    }

    /// Starts a stopped or failed plugin service again (editor button).
    pub fn restart_service(&self, plugin_id: &str) -> Result<(), String> {
        let svc = self.state.lock().services.get(&plugin_id.to_lowercase()).cloned();
        let svc = svc.ok_or_else(|| Self::not_installed(plugin_id))?;
        let _guard = self.rt.get().map(|rt| rt.enter());
        svc.restart();
        Ok(())
    }

    // ---- Settings -----------------------------------------------------------------------------

    /// Current settings of a plugin (saved values, otherwise the defaults; secrets decrypted).
    pub fn settings_values(&self, p: &Plugin) -> Value {
        let saved = self.plugin_settings(&p.id).get("settings").cloned().unwrap_or(Value::Null);
        let mut o = JObj::new();
        for f in setting_defs(p) {
            let id = f.s("id").unwrap_or_default();
            let val = if f.bool_("secret") == Some(true) {
                self.secrets.get(&secret_name(&p.id, id)).map(Value::String).or_else(|| f.get("default").cloned())
            } else {
                saved.get(id).filter(|v| !v.is_null()).or_else(|| f.get("default")).cloned()
            };
            o.insert(id.to_string(), val.unwrap_or(Value::Null));
        }
        Value::Object(o)
    }

    /// Saves settings typed in the editor. Only declared fields are kept. For secret fields an empty
    /// value or a missing key keeps the saved secret and null deletes it.
    pub fn save_settings(&self, plugin_id: &str, values: &JObj) -> Result<(), String> {
        let p = self.find(plugin_id).ok_or_else(|| Self::not_installed(plugin_id))?;
        let mut plain = JObj::new();
        for f in setting_defs(&p) {
            let id = f.s("id").unwrap_or_default();
            if f.bool_("secret") == Some(true) {
                match values.get(id) {
                    None => {}
                    Some(Value::Null) => {
                        self.secrets.delete(&secret_name(&p.id, id));
                    }
                    Some(Value::String(s)) if !s.is_empty() => self.secrets.set(&secret_name(&p.id, id), s)?,
                    Some(_) => {}
                }
            } else if let Some(v) = values.get(id).filter(|v| !v.is_null()) {
                plain.insert(id.to_string(), v.clone());
            }
        }
        self.update_mine(&p.id, |mine| {
            mine.insert("settings".into(), Value::Object(plain));
        });
        let svc = self.state.lock().services.get(&p.id.to_lowercase()).cloned();
        if let Some(svc) = svc {
            svc.send_settings(self.settings_values(&p));
        }
        self.reloaded.emit(&());
        Ok(())
    }

    /// What the webapp needs to build the editor UI.
    pub fn describe(&self) -> Value {
        let g = self.state.lock();
        let mut list: Vec<&Arc<Plugin>> = g.plugins.values().collect();
        list.sort_by_key(|p| p.manifest.s("name").unwrap_or(&p.id).to_lowercase());
        let plugins: Vec<Value> = list
            .into_iter()
            .map(|p| {
                let m = &p.manifest;
                let service = g.services.get(&p.id.to_lowercase()).map(|s| {
                    let (status, error) = s.status();
                    json!({ "status": status.as_str(), "error": error })
                });
                let actions: Vec<Value> = m
                    .arr("actions")
                    .into_iter()
                    .flatten()
                    .filter(|a| a.is_object())
                    .map(|a| {
                        json!({
                            "id": a.s("id"),
                            "name": a.s("name").or(a.s("id")),
                            "description": a.s("description"),
                            "fields": a.get("fields").cloned().unwrap_or_else(|| json!([])),
                        })
                    })
                    .collect();
                let sources: Vec<Value> = m
                    .arr("sources")
                    .into_iter()
                    .flatten()
                    .filter(|s| s.is_object())
                    .map(|s| json!({ "id": s.s("id"), "name": s.s("name").or(s.s("id")), "description": s.s("description") }))
                    .collect();
                json!({
                    "id": p.id,
                    "name": m.s("name").unwrap_or(&p.id),
                    "version": m.s("version"),
                    "author": m.s("author"),
                    "description": m.s("description"),
                    "enabled": self.is_enabled(&p.id),
                    "hasService": m.get("service").is_some_and(Value::is_object),
                    "service": service,
                    "settings": self.describe_settings(p),
                    "actions": actions,
                    "sources": sources,
                })
            })
            .collect();
        json!({ "plugins": plugins, "errors": g.errors })
    }

    /// Setting fields for the editor: plain values included, secrets only as "isSet".
    fn describe_settings(&self, p: &Plugin) -> Value {
        let saved = self.plugin_settings(&p.id).get("settings").cloned().unwrap_or(Value::Null);
        let list: Vec<Value> = setting_defs(p)
            .into_iter()
            .map(|f| {
                let mut d = f.clone();
                let id = f.s("id").unwrap_or_default();
                if f.bool_("secret") == Some(true) {
                    d.remove("default");
                    d.insert("isSet".into(), json!(self.secrets.has(&secret_name(&p.id, id))));
                } else {
                    let val = saved.get(id).filter(|v| !v.is_null()).or_else(|| f.get("default")).cloned().unwrap_or(Value::Null);
                    d.insert("value".into(), val);
                }
                Value::Object(d)
            })
            .collect();
        Value::Array(list)
    }

    fn lookup(&self, plugin_id: &str, kind: &str, item_id: &str) -> Result<(Arc<Plugin>, Value), String> {
        let p = self.find(plugin_id).ok_or_else(|| Self::not_installed(plugin_id))?;
        if !self.is_enabled(&p.id) {
            return Err(tr!("Il plugin «{0}» è disattivato", p.manifest.s("name").unwrap_or(&p.id)));
        }
        let item = p
            .manifest
            .arr(kind)
            .into_iter()
            .flatten()
            .find(|a| a.s("id") == Some(item_id))
            .cloned()
            .ok_or_else(|| tr!("Il plugin «{0}» non ha «{1}»", plugin_id, item_id))?;
        Ok((p, item))
    }

    // ---- Actions ------------------------------------------------------------------------------

    pub async fn run_action(&self, plugin_id: &str, action_id: &str, fields: Option<&JObj>) -> Result<(), String> {
        let (plugin, action) = self.lookup(plugin_id, "actions", action_id)?;
        let service = self.state.lock().services.get(&plugin.id.to_lowercase()).cloned();
        if !action.get("run").is_some_and(Value::is_object) {
            if let Some(service) = service {
                let wait = action.bool_("wait").unwrap_or(false);
                let limit = action.int("timeoutSec").unwrap_or(30).clamp(1, 600) as u64;
                return service.run_action(action_id, field_nodes(&action, fields), wait, limit).await;
            }
        }
        let values = field_values(&action, fields);
        let run = action.get("run").filter(|r| r.is_object()).ok_or_else(|| tr!("Azione del plugin senza «run»"))?;
        let wait = run.bool_("wait").unwrap_or(false);
        let timeout = run.int("timeoutSec").unwrap_or(30).clamp(1, 600) as u64;
        let mut cmd = self.build_command(&plugin, run, &values, wait, run.bool_("hidden").unwrap_or(true))?;
        let file = run.s("file").unwrap_or("").to_string();
        let child = cmd.spawn().map_err(|e| tr!("Plugin: impossibile avviare «{0}»: {1}", file, e))?;
        if !wait {
            // Not waited for: reap it in the background so it doesn't stay a zombie.
            tokio::spawn(async move {
                let mut child = child;
                let _ = child.wait().await;
            });
            return Ok(());
        }
        let pid = child.id();
        match tokio::time::timeout(Duration::from_secs(timeout), child.wait_with_output()).await {
            Err(_) => {
                kill_tree(pid);
                Err(tr!("Plugin: «{0}» non ha terminato entro {1} s", action_id, timeout))
            }
            Ok(Err(e)) => Err(e.to_string()),
            Ok(Ok(out)) if !out.status.success() => {
                let mut err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if err.is_empty() {
                    err = String::from_utf8_lossy(&out.stdout).trim().to_string();
                }
                let line = err.lines().next().unwrap_or("").trim().to_string();
                Err(if line.is_empty() {
                    tr!("Plugin: codice di uscita {0}", out.status.code().map(|c| c.to_string()).unwrap_or_else(|| "?".into()))
                } else {
                    format!("Plugin: {line}")
                })
            }
            Ok(Ok(_)) => Ok(()),
        }
    }

    /// The process for a "run" or "service" block: placeholders replaced, environment set.
    fn build_command(&self, plugin: &Plugin, run: &Value, values: &HashMap<String, String>, capture: bool, hidden: bool) -> Result<tokio::process::Command, String> {
        let sub = |s: &str| -> String {
            PLACEHOLDER
                .replace_all(s, |c: &regex::Captures| match &c[1] {
                    "pluginDir" => plugin.dir.to_string_lossy().to_string(),
                    k => values.iter().find(|(id, _)| id.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone()).unwrap_or_else(|| c[0].to_string()),
                })
                .to_string()
        };
        let file = run.s("file").ok_or_else(|| tr!("Plugin: «run.file» mancante"))?;
        let mut file = crate::util::expand_env(&sub(file));
        let local = plugin.dir.join(&file);
        if !Path::new(&file).is_absolute() && local.is_file() {
            file = local.to_string_lossy().to_string();
        }
        let mut cmd = tokio::process::Command::new(&file);
        cmd.current_dir(&plugin.dir).kill_on_drop(false).stdin(std::process::Stdio::null());
        if capture {
            cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        } else {
            cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        }
        #[cfg(windows)]
        if hidden {
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        #[cfg(not(windows))]
        let _ = hidden;
        for a in run.arr("args").into_iter().flatten() {
            if let Some(a) = a.as_str() {
                cmd.arg(sub(a));
            }
        }
        cmd.env("PADNOOK_PLUGIN_DIR", &plugin.dir).env("PADNOOK_VERSION", env!("CARGO_PKG_VERSION"));
        for (k, val) in values {
            cmd.env(format!("PADNOOK_{}", k.to_uppercase().replace(['-', '.'], "_")), val);
        }
        Ok(cmd)
    }

    // ---- Live sources -------------------------------------------------------------------------

    async fn source_loop(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if self.closing.load(Ordering::SeqCst) {
                return;
            }
            let refs = self.live.referenced();
            for src in refs.iter().filter(|s| s.starts_with("plugin:")) {
                let Some((pid, sid)) = src[7..].split_once('/') else { continue };
                let (plugin, source) = match self.lookup(pid, "sources", sid) {
                    Ok(x) => x,
                    Err(e) => {
                        self.live.publish(src.clone(), v("—").sub(e).j());
                        continue;
                    }
                };
                let has_service = self.state.lock().services.contains_key(&plugin.id.to_lowercase());
                if !source.get("run").is_some_and(Value::is_object) && has_service {
                    continue; // updated by the service
                }
                let interval = source.num("intervalSec").unwrap_or(10.0).clamp(1.0, 86400.0);
                {
                    let mut g = self.state.lock();
                    if g.running.contains(src) {
                        continue;
                    }
                    if g.last_run.get(src).is_some_and(|t| t.elapsed().as_secs_f64() < interval) {
                        continue;
                    }
                    g.last_run.insert(src.clone(), Instant::now());
                    g.running.insert(src.clone());
                }
                let (me, src) = (self.clone(), src.clone());
                tokio::spawn(async move {
                    let value = match me.run_source(&plugin, &source).await {
                        Ok(v) => v,
                        Err(e) => v(tr!("Errore")).sub(e).j(),
                    };
                    me.live.publish(src.clone(), value);
                    me.state.lock().running.remove(&src);
                });
            }
        }
    }

    async fn run_source(&self, plugin: &Plugin, source: &Value) -> Result<Value, String> {
        let run = source.get("run").filter(|r| r.is_object()).ok_or_else(|| tr!("sorgente senza «run»"))?;
        let mut cmd = self.build_command(plugin, run, &HashMap::new(), true, true)?;
        let child = cmd.spawn().map_err(|e| e.to_string())?;
        let pid = child.id();
        let timeout = run.int("timeoutSec").unwrap_or(15).clamp(1, 120) as u64;
        match tokio::time::timeout(Duration::from_secs(timeout), child.wait_with_output()).await {
            Err(_) => {
                kill_tree(pid);
                Err(tr!("tempo scaduto"))
            }
            Ok(Err(e)) => Err(e.to_string()),
            Ok(Ok(out)) => Ok(parse_output(String::from_utf8_lossy(&out.stdout).trim())),
        }
    }

    /// PadNook is closing: polite stop ("bye", up to 3 s), then whatever is left is killed.
    pub fn shutdown(&self) {
        self.closing.store(true, Ordering::SeqCst);
        let services: Vec<Arc<PluginService>> = self.state.lock().services.values().cloned().collect();
        if services.is_empty() {
            return;
        }
        if let (Some(rt), Err(_)) = (self.rt.get(), tokio::runtime::Handle::try_current()) {
            let stops = services.clone();
            rt.block_on(async move {
                let all = futures_util::future::join_all(stops.iter().map(|s| s.stop()));
                let _ = tokio::time::timeout(Duration::from_secs(4), all).await;
            });
        }
        for s in services {
            s.kill_now();
        }
    }
}

fn setting_defs(p: &Plugin) -> Vec<JObj> {
    p.manifest
        .arr("settings")
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter(|f| f.get("id").and_then(Value::as_str).is_some_and(|s| !s.is_empty()))
        .cloned()
        .collect()
}

fn secret_name(plugin_id: &str, field: &str) -> String {
    format!("__plugin.{plugin_id}.{field}")
}

fn fields_of(item: &Value) -> impl Iterator<Item = (&str, &Value)> {
    item.arr("fields").into_iter().flatten().filter_map(|f| f.s("id").filter(|id| !id.is_empty()).map(|id| (id, f)))
}

/// Field values as JSON (numbers and booleans keep their type), for plugin services.
fn field_nodes(item: &Value, given: Option<&JObj>) -> Value {
    let mut o = JObj::new();
    for (id, f) in fields_of(item) {
        let val = given.and_then(|g| g.get(id)).filter(|v| !v.is_null()).or_else(|| f.get("default")).cloned().unwrap_or(Value::Null);
        o.insert(id.to_string(), val);
    }
    Value::Object(o)
}

fn field_values(item: &Value, given: Option<&JObj>) -> HashMap<String, String> {
    let mut values = HashMap::new();
    for (id, f) in fields_of(item) {
        let node = given.and_then(|g| g.get(id)).filter(|v| !v.is_null()).or_else(|| f.get("default"));
        let text = match node {
            None | Some(Value::Null) => String::new(),
            Some(Value::Bool(b)) => b.to_string(),
            Some(Value::Number(n)) => n.as_f64().map(|d| if d.fract() == 0.0 && d.abs() < 1e15 { format!("{}", d as i64) } else { d.to_string() }).unwrap_or_else(|| n.to_string()),
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
        };
        values.insert(id.to_string(), text);
    }
    values
}

/// Output: a JSON object {text, value, state, sub, icon} or plain text (first line).
pub fn parse_output(output: &str) -> Value {
    if output.starts_with('{') {
        if let Ok(o @ Value::Object(_)) = serde_json::from_str::<Value>(output) {
            return normalize(&o);
        }
    }
    let line: String = output.lines().next().unwrap_or("").trim().chars().take(200).collect();
    let mut res = json!({ "text": line });
    if let Ok(num) = line.trim_end_matches('%').trim().parse::<f64>() {
        if num.is_finite() {
            res["value"] = json!(num);
        }
    }
    res
}

/// Keeps the value fields of a source update: text, value, state, sub, icon.
pub fn normalize(o: &Value) -> Value {
    let text = o.s("text").map(str::to_string).or_else(|| o.get("value").filter(|v| !v.is_null()).map(|v| v.to_string())).unwrap_or_default();
    let mut v = json!({ "text": text });
    if let Some(n) = o.num("value") {
        v["value"] = json!(n);
    }
    if let Some(b) = o.bool_("state") {
        v["state"] = json!(b);
    }
    if let Some(s) = o.s("sub") {
        v["sub"] = json!(s);
    }
    if let Some(i) = o.s("icon") {
        v["icon"] = json!(i);
    }
    v
}

// ---- Process helpers --------------------------------------------------------------------------

/// Kills a process and its children.
fn kill_tree(pid: Option<u32>) {
    let Some(pid) = pid else { return };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(0x0800_0000)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
}

/// Windows: the plugin's process belongs to a job object that kills it when PadNook ends, even after a crash.
#[cfg(windows)]
fn kill_with_app(child: &tokio::process::Child) {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::*;
    static JOB: LazyLock<Option<isize>> = LazyLock::new(|| unsafe {
        let job = CreateJobObjectW(None, None).ok()?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as *const _, size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32).ok()?;
        Some(job.0 as isize)
    });
    if let (Some(job), Some(h)) = (*JOB, child.raw_handle()) {
        unsafe {
            if let Err(e) = AssignProcessToJobObject(HANDLE(job as *mut _), HANDLE(h as *mut _)) {
                log_info!("Plugin process not added to the job: {e}");
            }
        }
    }
}

#[cfg(not(windows))]
fn kill_with_app(_child: &tokio::process::Child) {}

// ---- Guide and example ------------------------------------------------------------------------

const GUIDE: &str = include_str!("../../assets/plugins/PLUGIN.md");

#[cfg(windows)]
const EXAMPLE: &[(&str, &str, bool)] = &[
    ("plugin.json", include_str!("../../assets/plugins/windows/plugin.json"), false),
    ("notifica.ps1", include_str!("../../assets/plugins/windows/notifica.ps1"), true),
    ("disco.ps1", include_str!("../../assets/plugins/windows/disco.ps1"), true),
    ("acceso-da.ps1", include_str!("../../assets/plugins/windows/acceso-da.ps1"), true),
];
#[cfg(not(windows))]
const EXAMPLE: &[(&str, &str, bool)] = &[
    ("plugin.json", include_str!("../../assets/plugins/unix/plugin.json"), false),
    ("notifica.sh", include_str!("../../assets/plugins/unix/notifica.sh"), false),
    ("disco.sh", include_str!("../../assets/plugins/unix/disco.sh"), false),
    ("acceso-da.sh", include_str!("../../assets/plugins/unix/acceso-da.sh"), false),
];

/// The guide and an example plugin, the first time the plugins folder is created.
fn write_examples(root: &Path) {
    let r = (|| -> std::io::Result<()> {
        std::fs::write(root.join("PLUGIN.md"), GUIDE)?;
        let dir = root.join("esempio");
        std::fs::create_dir_all(&dir)?;
        for (name, body, bom) in EXAMPLE {
            // Windows PowerShell 5 needs the BOM to read accented characters correctly.
            let text = if *bom { format!("\u{feff}{body}") } else { body.to_string() };
            std::fs::write(dir.join(name), text.replace("\r\n", "\n").replace('\n', if cfg!(windows) { "\r\n" } else { "\n" }))?;
        }
        Ok(())
    })();
    if let Err(e) = r {
        log_error!("Unable to write the example plugin: {e}");
    }
}

/// Keeps PLUGIN.md current after an update (it is PadNook's file, not the user's).
fn update_guide(root: &Path) {
    let path = root.join("PLUGIN.md");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(GUIDE) {
        if let Err(e) = std::fs::write(&path, GUIDE) {
            log_error!("Unable to update PLUGIN.md: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_with_comments() {
        let m = parse_manifest("{ \"name\": \"a // b\", // note\n \"actions\": [1, 2, ], /* x */ }", Some("Prova")).unwrap();
        assert_eq!(m.s("id"), Some("Prova"));
        assert_eq!(m.s("name"), Some("a // b"));
        assert_eq!(m.arr("actions").unwrap().len(), 2);
        assert!(parse_manifest("{\"id\":\"bad id\"}", None).is_err());
        assert!(parse_manifest("{\"id\":\"x\",\"protocol\":9}", None).is_err());
        assert!(parse_manifest("{\"id\":\"x\",\"service\":{}}", None).is_err());
    }

    #[test]
    fn source_output() {
        assert_eq!(parse_output("42%\nmore"), json!({ "text": "42%", "value": 42.0 }));
        assert_eq!(parse_output("{\"text\":\"a\",\"state\":true,\"extra\":1}"), json!({ "text": "a", "state": true }));
        assert_eq!(parse_output("ciao"), json!({ "text": "ciao" }));
    }

    #[test]
    fn field_text() {
        let item = json!({ "fields": [{ "id": "n", "default": 3 }, { "id": "b", "default": false }, { "id": "s" }] });
        let given = json!({ "s": "x" });
        let v = field_values(&item, given.as_object());
        assert_eq!(v["n"], "3");
        assert_eq!(v["b"], "false");
        assert_eq!(v["s"], "x");
    }

    #[test]
    fn example_manifest_parses() {
        for (name, body, _) in EXAMPLE {
            if *name == "plugin.json" {
                parse_manifest(body, None).unwrap();
            }
        }
    }
}
