//! Process names and paths by id.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::core::PWSTR;

/// Full path of a process's executable.
pub fn path_of(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Lowercase process name without extension ("chrome"), "" if unknown.
pub fn name_of(pid: u32) -> String {
    path_of(pid).map(|p| crate::platform::normalize_app(&p)).unwrap_or_default()
}

static CACHE: LazyLock<Mutex<HashMap<u32, (String, Instant)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// name_of with a one-minute cache (audio sessions are enumerated every second).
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
