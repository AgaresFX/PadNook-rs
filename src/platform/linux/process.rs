//! Processes from /proc: the name PadNook uses for an app is its executable's name ("firefox",
//! "obs", "code"), or the process name for programs run by an interpreter (Python, Node…).

use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const INTERPRETERS: &[&str] = &["python", "python3", "perl", "ruby", "node", "java", "bash", "sh", "dash", "gjs", "mono", "dotnet", "wine64-preloader", "wine-preloader"];

/// Full path of a process's executable.
pub fn path_of(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    std::fs::read_link(format!("/proc/{pid}/exe")).ok().map(|p| p.to_string_lossy().trim_end_matches(" (deleted)").to_string())
}

fn comm_of(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Lowercase app name of a process ("firefox"), "" if unknown.
pub fn name_of(pid: u32) -> String {
    let exe = path_of(pid).map(|p| crate::platform::normalize_app(&p));
    let interp = exe.as_deref().is_some_and(|e| INTERPRETERS.iter().any(|i| e == *i || (e.starts_with(i) && e[i.len()..].chars().all(|c| c.is_ascii_digit() || c == '.'))));
    match exe {
        Some(e) if !e.is_empty() && !interp => e,
        _ => comm_of(pid).map(|c| c.to_lowercase()).unwrap_or_default(),
    }
}

static CACHE: LazyLock<Mutex<HashMap<u32, (String, Instant)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// name_of with a one-minute cache (audio streams are listed every second).
pub fn cached_name(pid: u32) -> String {
    let mut c = CACHE.lock();
    if let Some((n, t)) = c.get(&pid) {
        if t.elapsed() < Duration::from_secs(60) {
            return n.clone();
        }
    }
    let n = name_of(pid);
    if c.len() > 500 {
        c.retain(|_, (_, t)| t.elapsed() < Duration::from_secs(60));
    }
    c.insert(pid, (n.clone(), Instant::now()));
    n
}

fn uid_of(pid: u32) -> Option<u32> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    s.lines().find_map(|l| l.strip_prefix("Uid:")).and_then(|r| r.split_whitespace().next()).and_then(|u| u.parse().ok())
}

/// Processes of the current user that have an executable: (pid, name, exe path).
pub fn user_processes() -> Vec<(u32, String, String)> {
    let me = unsafe { libc::getuid() };
    let mut list = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else { return list };
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if uid_of(pid) != Some(me) {
            continue;
        }
        let Some(path) = path_of(pid) else { continue };
        let name = name_of(pid);
        if !name.is_empty() {
            list.push((pid, name, path));
        }
    }
    list
}
