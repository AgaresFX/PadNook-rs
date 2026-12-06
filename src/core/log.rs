//! Minimal thread-safe file logger (padnook.log, rotated at 1 MB).

use parking_lot::Mutex;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

static FILE: OnceLock<PathBuf> = OnceLock::new();
static GATE: Mutex<()> = Mutex::new(());

pub fn init(dir: &std::path::Path) {
    let file = dir.join("padnook.log");
    if let Ok(meta) = std::fs::metadata(&file) {
        if meta.len() > 1_000_000 {
            let _ = std::fs::rename(&file, dir.join("padnook.log.old"));
        }
    }
    let _ = FILE.set(file);
}

pub fn write(level: &str, message: &str) {
    let Some(file) = FILE.get() else { return };
    let _g = GATE.lock();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = writeln!(f, "{} [{}] {}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"), level, message);
    }
    if cfg!(debug_assertions) {
        eprintln!("[{level}] {message}");
    }
}

#[macro_export]
macro_rules! log_info {
    ($($t:tt)*) => { $crate::core::log::write("INFO", &format!($($t)*)) };
}

#[macro_export]
macro_rules! log_error {
    ($($t:tt)*) => { $crate::core::log::write("ERROR", &format!($($t)*)) };
}
