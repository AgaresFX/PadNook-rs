//! Locations of the persisted data. Default: %APPDATA%\PadNook-rs (Windows),
//! ~/Library/Application Support/PadNook-rs (macOS), ~/.config/PadNook-rs (Linux).
//! PADNOOK_DATA overrides it (development/testing). On the very first start the data of the
//! classic PadNook (.NET) is copied over, so keys and paired devices carry across.

use std::path::{Path, PathBuf};

pub struct AppPaths {
    pub root: PathBuf,
    /// True when the data folder was just created (first run).
    pub created: bool,
    /// Data imported from the classic PadNook on this start.
    pub imported: bool,
}

impl AppPaths {
    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.json")
    }
    pub fn security_file(&self) -> PathBuf {
        self.root.join("security.json")
    }
    pub fn images_dir(&self) -> PathBuf {
        self.root.join("images")
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// The data folder, without creating or importing anything (the MCP bridge only reads from it).
    pub fn data_root() -> PathBuf {
        match std::env::var("PADNOOK_DATA").ok().filter(|s| !s.trim().is_empty()) {
            Some(d) => PathBuf::from(d),
            None => base_dir().join("PadNook-rs"),
        }
    }

    pub fn new() -> Self {
        let override_dir = std::env::var("PADNOOK_DATA").ok().filter(|s| !s.trim().is_empty());
        let root = Self::data_root();
        let created = !root.join("config.json").exists();
        let _ = std::fs::create_dir_all(&root);
        let mut imported = false;
        if created && override_dir.is_none() {
            let legacy = base_dir().join("PadNook");
            if legacy.join("config.json").exists() {
                imported = import_legacy(&legacy, &root);
            }
        }
        let p = Self { root, created, imported };
        let _ = std::fs::create_dir_all(p.images_dir());
        let _ = std::fs::create_dir_all(p.logs_dir());
        p
    }
}

fn base_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| std::env::temp_dir())
}

/// Copies the classic PadNook data (config, devices, toggles, counters, images).
fn import_legacy(from: &Path, to: &Path) -> bool {
    let mut ok = false;
    for f in ["config.json", "security.json", "state.json", "live-state.json", "appvolumes.json"] {
        if std::fs::copy(from.join(f), to.join(f)).is_ok() {
            ok = true;
        }
    }
    // The classic app keeps its port: this edition moves to the next one so both can run.
    let cfg = to.join("config.json");
    if let Ok(mut v) = std::fs::read_to_string(&cfg).map_err(|_| ()).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).map_err(|_| ())) {
        let port = v.pointer("/settings/port").and_then(serde_json::Value::as_i64);
        if port.is_none() || port == Some(8765) {
            if let Some(s) = v.get_mut("settings").and_then(serde_json::Value::as_object_mut) {
                s.insert("port".into(), serde_json::json!(crate::core::config::DEFAULT_PORT));
                let _ = std::fs::write(&cfg, serde_json::to_string_pretty(&v).unwrap_or_default());
            }
        }
    }
    let src = from.join("images");
    let dst = to.join("images");
    if let Ok(rd) = std::fs::read_dir(&src) {
        let _ = std::fs::create_dir_all(&dst);
        for e in rd.flatten() {
            let _ = std::fs::copy(e.path(), dst.join(e.file_name()));
        }
    }
    ok
}
