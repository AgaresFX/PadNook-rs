//! Credentials (DPAPI), start with Windows, firewall rule, single instance, program icons and the
//! running-program list for the editor.

use super::process;
use super::system::{run_elevated, run_hidden};
use crate::util::JObj;
use base64::Engine;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, GetCurrentProcessId, OpenEventW, SetEvent, EVENT_MODIFY_STATE};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY};
use windows::core::PCWSTR;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// COM for the calling thread (multithreaded apartment), once per thread.
pub fn com_init() {
    thread_local! {
        static INIT: () = unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); };
    }
    INIT.with(|_| {});
}

// ---- Credentials --------------------------------------------------------------------------------

pub const SECRET_PREFIX: &str = "dpapi:";
const ENTROPY: &[u8] = b"PadNook.Secrets.v1";

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
}

fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    unsafe {
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        v
    }
}

/// Encrypts for the current Windows user (same format as .NET ProtectedData, CurrentUser scope).
pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    let ent = blob(ENTROPY);
    unsafe { CryptProtectData(&blob(data), PCWSTR::null(), Some(&ent), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out) }.ok()?;
    Some(take(out))
}

pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    let ent = blob(ENTROPY);
    unsafe { CryptUnprotectData(&blob(data), None, Some(&ent), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out) }.ok()?;
    Some(take(out))
}

// ---- Start with Windows -------------------------------------------------------------------------

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "PadNook-rs";

fn exe_path() -> String {
    std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_default()
}

fn read_run_value() -> Option<String> {
    let key = wide(RUN_KEY);
    let name = wide(RUN_VALUE);
    let mut buf = vec![0u16; 2048];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size))
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    let n = buf.iter().position(|c| *c == 0).unwrap_or(0);
    Some(String::from_utf16_lossy(&buf[..n]))
}

pub fn autostart_enabled() -> bool {
    read_run_value().is_some_and(|s| s.to_lowercase().contains(&exe_path().to_lowercase()))
}

pub fn set_autostart(enabled: bool) {
    let key = wide(RUN_KEY);
    let name = wide(RUN_VALUE);
    unsafe {
        if enabled {
            let cmd = wide(&format!("\"{}\" --autostart", exe_path()));
            let r = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(name.as_ptr()),
                REG_SZ.0,
                Some(cmd.as_ptr() as *const _),
                (cmd.len() * 2) as u32,
            );
            if r != ERROR_SUCCESS {
                crate::log_error!("Unable to enable autostart: {}", r.0);
            }
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()));
        }
    }
}

// ---- Firewall -----------------------------------------------------------------------------------

/// Different from the C# app's rule ("PadNook"), so the two never remove each other's rule.
const RULE_NAME: &str = "PadNook (Rust)";

/// Runs in the elevated helper process (padnook.exe --setup-firewall PORT).
pub fn apply_firewall_rule(port: u16) -> i32 {
    let program = exe_path();
    let _ = run_hidden("netsh", &format!("advfirewall firewall delete rule name=\"{RULE_NAME}\""), Duration::from_secs(15));
    run_hidden(
        "netsh",
        &format!(
            "advfirewall firewall add rule name=\"{RULE_NAME}\" dir=in action=allow program=\"{program}\" protocol=TCP localport={port} remoteip=localsubnet profile=any enable=yes"
        ),
        Duration::from_secs(15),
    )
    .map(|r| r.0)
    .unwrap_or(-1)
}

/// Runs in the elevated helper process (padnook.exe --remove-firewall).
pub fn remove_firewall_rule() -> i32 {
    run_hidden("netsh", &format!("advfirewall firewall delete rule name=\"{RULE_NAME}\""), Duration::from_secs(15)).map(|r| r.0).unwrap_or(-1)
}

/// Uninstall: an elevated copy of the exe removes the rule (the user may cancel).
pub fn request_firewall_removal() {
    let _ = run_elevated(&exe_path(), "--remove-firewall", Duration::from_secs(30));
}

/// The full path of a running process.
pub fn process_path(pid: u32) -> Option<String> {
    process::path_of(pid)
}

/// Starts an elevated copy of the exe that creates the rule. False if cancelled or failed.
pub fn request_firewall_setup(port: u16) -> bool {
    run_elevated(&exe_path(), &format!("--setup-firewall {port}"), Duration::from_secs(30)) == Some(0)
}

// ---- Single instance ----------------------------------------------------------------------------

const INSTANCE_MUTEX: &str = "Local\\PadNook-rs.SingleInstance";
const SHOW_EVENT: &str = "Local\\PadNook-rs.ShowInfo";
const EXIT_EVENT: &str = "Local\\PadNook-rs.Exit";

/// Asks the running copy to save and exit (install, update, uninstall).
pub fn request_exit_of_other_instance() {
    let ev = wide(EXIT_EVENT);
    unsafe {
        if let Ok(e) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(ev.as_ptr())) {
            let _ = SetEvent(e);
            let _ = CloseHandle(e);
        }
    }
}

pub struct SingleInstance {
    _mutex: HANDLE,
    event: HANDLE,
    exit: HANDLE,
}
unsafe impl Send for SingleInstance {}
unsafe impl Sync for SingleInstance {}

impl SingleInstance {
    /// None if another copy is running: that copy is asked to show its window.
    pub fn acquire() -> Option<Self> {
        Self::acquire_with(true)
    }

    /// Like acquire; with show = false the running copy is left alone (start with Windows).
    pub fn acquire_with(show: bool) -> Option<Self> {
        let name = wide(INSTANCE_MUTEX);
        let ev = wide(SHOW_EVENT);
        unsafe {
            let m = CreateMutexW(None, true, PCWSTR(name.as_ptr())).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                if !show {
                    let _ = CloseHandle(m);
                    return None;
                }
                if let Ok(e) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(ev.as_ptr())) {
                    let _ = SetEvent(e);
                    let _ = CloseHandle(e);
                }
                let _ = CloseHandle(m);
                return None;
            }
            let event = CreateEventW(None, false, false, PCWSTR(ev.as_ptr())).ok()?;
            let ex = wide(EXIT_EVENT);
            let exit = CreateEventW(None, false, false, PCWSTR(ex.as_ptr())).ok()?;
            Some(Self { _mutex: m, event, exit })
        }
    }

    /// After an update the new copy starts while the old one is closing: wait for it.
    pub fn acquire_wait(timeout: Duration) -> Option<Self> {
        let end = std::time::Instant::now() + timeout;
        let name = wide(INSTANCE_MUTEX);
        loop {
            unsafe {
                let m = CreateMutexW(None, true, PCWSTR(name.as_ptr())).ok()?;
                if GetLastError() != ERROR_ALREADY_EXISTS {
                    let ev = wide(SHOW_EVENT);
                    let event = CreateEventW(None, false, false, PCWSTR(ev.as_ptr())).ok()?;
                    let ex = wide(EXIT_EVENT);
                    let exit = CreateEventW(None, false, false, PCWSTR(ex.as_ptr())).ok()?;
                    return Some(Self { _mutex: m, event, exit });
                }
                let _ = CloseHandle(m);
            }
            if std::time::Instant::now() > end {
                return Self::acquire();
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Calls f when another PadNook (installer, updater) asks this one to exit.
    pub fn on_exit_request(&self, f: impl Fn() + Send + 'static) {
        let ev = self.exit.0 as isize;
        std::thread::spawn(move || {
            let r = unsafe { windows::Win32::System::Threading::WaitForSingleObject(HANDLE(ev as *mut _), u32::MAX) };
            if r == WAIT_OBJECT_0 {
                f();
            }
        });
    }

    /// Calls f each time a second copy is started.
    pub fn on_show_request(&self, f: impl Fn() + Send + 'static) {
        let ev = self.event.0 as isize;
        std::thread::spawn(move || {
            loop {
                let r = unsafe { windows::Win32::System::Threading::WaitForSingleObject(HANDLE(ev as *mut _), u32::MAX) };
                if r != WAIT_OBJECT_0 {
                    return;
                }
                f();
            }
        });
    }
}

// ---- Program icons ------------------------------------------------------------------------------

/// The shell's icon of a file (exe, shortcut, document) as PNG bytes.
pub fn program_icon_png(path: &str, size: u32) -> Option<Vec<u8>> {
    com_init();
    let p = wide(path);
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(p.as_ptr()), None).ok()?;
        let hbmp = factory.GetImage(SIZE { cx: size as i32, cy: size as i32 }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let png = hbitmap_to_png(hbmp);
        let _ = DeleteObject(hbmp.into());
        png
    }
}

unsafe fn hbitmap_to_png(hbmp: HBITMAP) -> Option<Vec<u8>> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(hbmp.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = CreateCompatibleDC(None);
        let lines = GetDIBits(dc, hbmp, 0, h as u32, Some(px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        if lines == 0 {
            return None;
        }
        let has_alpha = px.chunks_exact(4).any(|p| p[3] != 0);
        for p in px.chunks_exact_mut(4) {
            p.swap(0, 2);
            if !has_alpha {
                p[3] = 255;
            } else if p[3] > 0 && p[3] < 255 {
                // premultiplied -> straight alpha
                let a = p[3] as u32;
                for c in &mut p[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(&px, w as u32, h as u32, image::ExtendedColorType::Rgba8)
            .ok()?;
        Some(out)
    }
}

use image::ImageEncoder;

fn data_url(png: &[u8]) -> String {
    format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png))
}

static ICON_BY_PATH: LazyLock<Mutex<HashMap<String, Option<String>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn icon_for_path(path: &str) -> Option<String> {
    let key = path.to_lowercase();
    if let Some(v) = ICON_BY_PATH.lock().get(&key) {
        return v.clone();
    }
    let v = program_icon_png(path, 32).map(|p| data_url(&p));
    ICON_BY_PATH.lock().insert(key, v.clone());
    v
}

/// Icon of a running app by process name (without .exe), as a data URL.
pub fn app_icon_data_url(name: &str) -> Option<String> {
    let target = crate::platform::normalize_app(name);
    let path = processes().into_iter().find(|(_, n, _)| crate::platform::normalize_app(n) == target).and_then(|(pid, _, _)| process::path_of(pid))?;
    icon_for_path(&path)
}

// ---- Running programs ---------------------------------------------------------------------------

/// (pid, exe file name, parent pid) of every process.
fn processes() -> Vec<(u32, String, u32)> {
    let mut list = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return list };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
                list.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..n]), e.th32ParentProcessID));
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    list
}

fn session_of(pid: u32) -> Option<u32> {
    let mut s = 0u32;
    unsafe { ProcessIdToSessionId(pid, &mut s) }.ok().map(|_| s)
}

static DESC_CACHE: LazyLock<Mutex<HashMap<String, Option<String>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Program name from the exe's version info ("Google Chrome").
pub fn file_description(path: &str) -> Option<String> {
    let key = path.to_lowercase();
    if let Some(v) = DESC_CACHE.lock().get(&key) {
        return v.clone();
    }
    let v = read_description(path);
    DESC_CACHE.lock().insert(key, v.clone());
    v
}

fn read_description(path: &str) -> Option<String> {
    let p = wide(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(p.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(p.as_ptr()), None, size, buf.as_mut_ptr() as *mut _).ok()?;
        let query = |sub: &str| -> Option<(*const u8, u32)> {
            let q = wide(sub);
            let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            let mut len = 0u32;
            VerQueryValueW(buf.as_ptr() as *const _, PCWSTR(q.as_ptr()), &mut ptr, &mut len).as_bool().then_some((ptr as *const u8, len))
        };
        let (tp, tl) = query("\\VarFileInfo\\Translation")?;
        let mut langs: Vec<String> = Vec::new();
        for i in 0..(tl as usize / 4) {
            let lang = *(tp.add(i * 4) as *const u16);
            let cp = *(tp.add(i * 4 + 2) as *const u16);
            langs.push(format!("{lang:04x}{cp:04x}"));
        }
        langs.push("040904b0".into());
        for field in ["FileDescription", "ProductName"] {
            for l in &langs {
                if let Some((sp, sl)) = query(&format!("\\StringFileInfo\\{l}\\{field}")) {
                    if sl > 1 {
                        let s = String::from_utf16_lossy(std::slice::from_raw_parts(sp as *const u16, sl as usize - 1)).trim().to_string();
                        if !s.is_empty() {
                            return Some(s);
                        }
                    }
                }
            }
        }
        None
    }
}

// Windows helpers and shell parts that are never what the user means.
const HIDDEN: &[&str] = &[
    "applicationframehost",
    "textinputhost",
    "shellexperiencehost",
    "startmenuexperiencehost",
    "searchhost",
    "lockapp",
    "systemsettingsbroker",
    "dwm",
    "csrss",
    "winlogon",
    "fontdrvhost",
    "sihost",
    "ctfmon",
    "runtimebroker",
    "dllhost",
    "conhost",
    "svchost",
    "taskhostw",
    "smartscreen",
    "securityhealthsystray",
    "widgets",
    "widgetservice",
    "crossdeviceresume",
    "idle",
    "system",
    "registry",
    "memory compression",
];

/// Running programs for the editor's picker: first the ones with a window (z-order), then the ones
/// playing audio and, with all = true, every other process of the user's session.
pub fn process_list(all: bool) -> Value {
    let me = unsafe { GetCurrentProcessId() };
    let session = session_of(me);
    let audio: HashSet<String> = super::audio::list_session_apps().into_iter().collect();
    let mut by_name: HashMap<String, JObj> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    let mut entry = |pid: u32, by_name: &mut HashMap<String, JObj>, order: &mut Vec<String>| -> Option<String> {
        if pid == 0 || pid == me || session_of(pid) != session {
            return None;
        }
        let path = process::path_of(pid);
        let key = path.as_deref().map(crate::platform::normalize_app)?;
        if key.is_empty() || HIDDEN.contains(&key.as_str()) {
            return None;
        }
        if by_name.contains_key(&key) {
            return Some(key);
        }
        let (desc, icon) = match &path {
            Some(p) => (file_description(p), icon_for_path(p)),
            None => (None, None),
        };
        let mut o = JObj::new();
        o.insert("name".into(), json!(key));
        o.insert("desc".into(), json!(desc));
        o.insert("path".into(), json!(path));
        o.insert("icon".into(), json!(icon));
        o.insert("titles".into(), json!([]));
        o.insert("window".into(), json!(false));
        o.insert("audio".into(), json!(audio.contains(&key)));
        by_name.insert(key.clone(), o);
        order.push(key.clone());
        Some(key)
    };

    for (pid, title) in super::window::app_window_pids() {
        let Some(key) = entry(pid, &mut by_name, &mut order) else { continue };
        let e = by_name.get_mut(&key).unwrap();
        e.insert("window".into(), json!(true));
        if let Some(Value::Array(t)) = e.get_mut("titles") {
            if !title.is_empty() && t.len() < 5 && !t.iter().any(|x| x.as_str() == Some(&title)) {
                t.push(json!(title));
            }
        }
    }
    if all || !audio.is_empty() {
        for (pid, exe, _) in processes() {
            let key = crate::platform::normalize_app(&exe);
            if by_name.contains_key(&key) || (!all && !audio.contains(&key)) {
                continue;
            }
            entry(pid, &mut by_name, &mut order);
        }
    }
    Value::Array(order.into_iter().filter_map(|k| by_name.remove(&k)).map(Value::Object).collect())
}

/// Windows version as "10.0.26100" (from the registry: GetVersionEx lies to unmanifested apps).
pub fn os_version() -> String {
    let key = wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let dword = |name: &str| -> Option<u32> {
        let n = wide(name);
        let mut v = 0u32;
        let mut size = 4u32;
        let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), PCWSTR(n.as_ptr()), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as *mut _), Some(&mut size)) };
        (r == ERROR_SUCCESS).then_some(v)
    };
    let n = wide("CurrentBuildNumber");
    let mut buf = [0u16; 32];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), PCWSTR(n.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)) };
    let build = if r == ERROR_SUCCESS { String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap_or(0)]) } else { "0".into() };
    format!("{}.{}.{}", dword("CurrentMajorVersionNumber").unwrap_or(10), dword("CurrentMinorVersionNumber").unwrap_or(0), build)
}

/// Windows Defender Firewall blocks the port until a rule is added.
pub fn firewall_needed() -> bool {
    true
}
