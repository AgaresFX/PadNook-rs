//! Opening apps/files/URLs, shell commands, power, screenshots, brightness, CPU/RAM on macOS.

use super::ffi::*;
use super::input;
use crate::platform::unix::{self, is_executable, run_ok, sh_quote, split_args, spawn};
use crate::util::{AResult, expand_env};
use crate::{log_error, tr};
use parking_lot::Mutex;
use std::ffi::{CString, c_void};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const APP_DIRS: &[&str] = &["/Applications", "/System/Applications", "/System/Applications/Utilities", "/Applications/Utilities"];

/// "Safari" or "Safari.app" -> "/Applications/Safari.app" when it exists.
pub fn find_app_bundle(name: &str) -> Option<String> {
    let n = if name.to_lowercase().ends_with(".app") { name.to_string() } else { format!("{name}.app") };
    let home_apps = dirs::home_dir().map(|h| h.join("Applications"));
    APP_DIRS.iter().map(PathBuf::from).chain(home_apps).map(|d| d.join(&n)).find(|p| p.is_dir()).map(|p| p.to_string_lossy().to_string())
}

/// Opens an app, file, folder or URL the macOS way (open / open -a).
pub fn launch(target: &str, args: Option<&str>, cwd: Option<&str>) -> AResult<()> {
    let target = expand_env(target.trim().trim_matches('"'));
    if target.is_empty() {
        return Err(tr!("Nessun programma o indirizzo configurato"));
    }
    let argv = args.filter(|a| !a.trim().is_empty()).map(|a| split_args(&expand_env(a))).unwrap_or_default();
    let p = Path::new(&target);
    let mut list: Vec<String> = Vec::new();
    if target.contains("://") || target.to_lowercase().starts_with("mailto:") {
        list.push(target.clone());
    } else if target.to_lowercase().ends_with(".app") || (!target.contains('/') && !p.exists()) {
        // An app bundle, or just an app name ("Safari").
        list.extend(["-a".to_string(), target.clone()]);
        if !argv.is_empty() {
            list.push("--args".into());
            list.extend(argv);
        }
    } else if p.is_file() && is_executable(p) && !target.ends_with(".command") {
        // A plain program or script: started directly with its arguments.
        let dir = cwd.map(PathBuf::from).or_else(|| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("/"));
        let mut child = Command::new(&target)
            .args(&argv)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| tr!("Impossibile aprire \"{0}\": {1}", target, e))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        return Ok(());
    } else {
        if !p.exists() {
            return Err(tr!("Impossibile aprire \"{0}\": {1}", target, tr!("file non trovato")));
        }
        list.push(target.clone());
    }
    let out = Command::new("/usr/bin/open").args(&list).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).output();
    match out {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
            Err(tr!("Impossibile aprire \"{0}\": {1}", target, if err.is_empty() { "open".into() } else { err }))
        }
        Err(e) => Err(tr!("Impossibile aprire \"{0}\": {1}", target, e)),
    }
}

/// A program name ("Safari"), an app/file path or a folder -> the file whose icon to use.
pub fn resolve_program(raw: &str) -> Option<String> {
    let t = expand_env(raw).trim().trim_matches('"').trim_end_matches('/').to_string();
    if t.is_empty() || t.len() > 1024 || t.contains("://") {
        return None;
    }
    if t.starts_with('/') {
        return Path::new(&t).exists().then(|| bundle_of(&t).unwrap_or(t));
    }
    find_app_bundle(&t).or_else(|| unix::which(&t).map(|p| p.to_string_lossy().to_string()))
}

/// The app a launch key opens, to check whether it is already running ("ifOpen").
pub fn launched_app_name(target: &str) -> Option<String> {
    let t = target.trim();
    (!t.is_empty() && !t.contains("://") && (t.to_lowercase().ends_with(".app") || !t.contains('/'))).then(|| t.to_string())
}

/// Runs a shell command, hidden or in a Terminal window. Does not wait for it to finish.
pub fn run_command(command: &str, shell: &str, hidden: bool, cwd: Option<&str>) -> AResult<()> {
    if hidden {
        return unix::run_hidden_command(command, shell, cwd);
    }
    let (prog, args) = unix::shell_invocation(command, shell)?;
    let dir = cwd.map(str::to_string).or_else(|| dirs::home_dir().map(|h| h.to_string_lossy().to_string())).unwrap_or_else(|| "/".into());
    let line = format!("cd {} && {} {}", sh_quote(&dir), sh_quote(&prog), args.iter().map(|a| sh_quote(a)).collect::<Vec<_>>().join(" "));
    let script = format!("tell application \"Terminal\"\nactivate\ndo script {}\nend tell", as_quote(&line));
    applescript(&script).map(|_| ())
}

/// Quotes a string for AppleScript.
pub fn as_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Runs an AppleScript. Returns its output or the script error.
pub fn applescript(script: &str) -> AResult<String> {
    let out = Command::new("/usr/bin/osascript").args(["-e", script]).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

// ---- Power --------------------------------------------------------------------------------------

pub fn lock() -> AResult<()> {
    // The same call as  → Lock Screen (private login framework); ⌃⌘Q as a fallback.
    if let Some(f) = dlsym("/System/Library/PrivateFrameworks/login.framework/Versions/Current/login", "SACLockScreenImmediate") {
        let f: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(f) };
        unsafe { f() };
        return Ok(());
    }
    input::send_chord(&["Ctrl".into(), "Meta".into(), "KeyQ".into()])
}

pub fn sleep(_hibernate: bool) -> AResult<()> {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(300));
        let _ = spawn("/usr/bin/pmset", &["sleepnow"]);
    });
    Ok(())
}

pub fn log_off() -> AResult<()> {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(300));
        if let Err(e) = applescript("tell application \"System Events\" to log out") {
            log_error!("Log out failed: {e}");
        }
    });
    Ok(())
}

/// args in shutdown.exe style: "/s /t N", "/r /t N", "/a".
pub fn shutdown(args: &str) -> AResult<()> {
    unix::schedule_shutdown(args, |restart| {
        if let Err(e) = applescript(&format!("tell application \"System Events\" to {}", if restart { "restart" } else { "shut down" })) {
            log_error!("Shutdown failed: {e}");
        }
    })
}

/// Spaces, Mission Control, show desktop, screenshot tool.
pub fn desktop_command(cmd: &str) -> AResult<()> {
    let keys: &[&str] = match cmd {
        "snip" => &["Shift", "Meta", "Digit5"],
        "desktopNext" => &["Ctrl", "ArrowRight"],
        "desktopPrev" => &["Ctrl", "ArrowLeft"],
        "taskView" => &["Ctrl", "ArrowUp"],
        "showDesktop" => &["F11"],
        "desktopNew" | "desktopClose" => return Err(tr!("Non disponibile su Mac")),
        _ => return Err(tr!("Comando di sistema non valido")),
    };
    input::send_chord(&keys.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

// ---- Screenshot ---------------------------------------------------------------------------------

pub use unix::default_screenshot_folder;

/// area: all = every display, primary, window = active window. target: file, clipboard or both.
pub fn screenshot(area: &str, target: &str, folder: Option<&str>) -> AResult<String> {
    let mut args: Vec<String> = vec!["-x".into()]; // no sound
    match area {
        "window" => {
            let id = super::window::front_window_number().ok_or_else(|| tr!("Nessuna finestra attiva"))?;
            args.extend(["-o".into(), "-l".into(), id.to_string()]);
        }
        "primary" => args.push("-m".into()),
        _ => {}
    }
    let failed = || tr!("Screenshot non riuscito: consenti «Registrazione schermo» a PadNook in Impostazioni di Sistema → Privacy e sicurezza");
    if target == "clipboard" {
        args.push("-c".into());
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        return run_ok("/usr/sbin/screencapture", &refs).map(|_| String::new()).ok_or_else(failed);
    }
    let file = unix::screenshot_file(folder)?;
    let mut files = vec![file.clone()];
    // screencapture wants one file per display for the whole desktop.
    if area == "all" {
        let n = super::window::monitors().len().max(1);
        let stem = file.with_extension("");
        files = (1..=n).map(|i| if n > 1 { PathBuf::from(format!("{} ({i}).png", stem.display())) } else { file.clone() }).collect();
    }
    let mut refs: Vec<String> = args.clone();
    refs.extend(files.iter().map(|f| f.to_string_lossy().to_string()));
    let refs: Vec<&str> = refs.iter().map(String::as_str).collect();
    if run_ok("/usr/sbin/screencapture", &refs).is_none() || !files[0].exists() {
        return Err(failed());
    }
    if target == "both" {
        if let Err(e) = unix::png_to_clipboard(&files[0]) {
            log_error!("Screenshot clipboard copy failed: {e}");
        }
    }
    Ok(files[0].to_string_lossy().to_string())
}

// ---- Brightness (built-in display) --------------------------------------------------------------

const DISPLAY_SERVICES: &str = "/System/Library/PrivateFrameworks/DisplayServices.framework/DisplayServices";
static BRIGHTNESS_GATE: Mutex<()> = Mutex::new(());

type GetB = unsafe extern "C" fn(u32, *mut f32) -> i32;
type SetB = unsafe extern "C" fn(u32, f32) -> i32;

fn display_services() -> Option<(GetB, SetB)> {
    let g = dlsym(DISPLAY_SERVICES, "DisplayServicesGetBrightness")?;
    let s = dlsym(DISPLAY_SERVICES, "DisplayServicesSetBrightness")?;
    Some(unsafe { (std::mem::transmute::<*mut c_void, GetB>(g), std::mem::transmute::<*mut c_void, SetB>(s)) })
}

fn displays() -> Vec<u32> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    if unsafe { CGGetOnlineDisplayList(16, ids.as_mut_ptr(), &mut n) } != 0 {
        return vec![unsafe { CGMainDisplayID() }];
    }
    // The built-in display first: external monitors usually don't take brightness this way.
    let mut v: Vec<u32> = ids[..n as usize].to_vec();
    v.sort_by_key(|d| !unsafe { CGDisplayIsBuiltin(*d) });
    v
}

/// delta or absolute value in percent. Works on displays macOS controls (built-in, Apple displays).
pub fn change_brightness(delta: Option<i32>, set: Option<i32>) -> AResult<i32> {
    let _g = BRIGHTNESS_GATE.lock();
    let not_adjustable = || tr!("Luminosità non regolabile su questo schermo");
    let (get, put) = display_services().ok_or_else(not_adjustable)?;
    let mut result = -1;
    for d in displays() {
        let mut cur = 0f32;
        if unsafe { get(d, &mut cur) } != 0 {
            continue;
        }
        let next = set.unwrap_or_else(|| (cur * 100.0).round() as i32 + delta.unwrap_or(0)).clamp(0, 100);
        if unsafe { put(d, next as f32 / 100.0) } == 0 && result < 0 {
            result = next;
        }
    }
    if result < 0 { Err(not_adjustable()) } else { Ok(result) }
}

pub fn get_brightness() -> Option<i32> {
    let _g = BRIGHTNESS_GATE.lock();
    let (get, _) = display_services()?;
    displays().into_iter().find_map(|d| {
        let mut cur = 0f32;
        (unsafe { get(d, &mut cur) } == 0).then(|| (cur * 100.0).round() as i32)
    })
}

/// Windows-only fallback (laptop panels via WMI).
pub fn get_brightness_slow() -> Option<i32> {
    None
}

// ---- CPU / RAM ----------------------------------------------------------------------------------

unsafe extern "C" {
    fn mach_host_self() -> u32;
    fn host_statistics(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
    fn host_statistics64(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
}

static CPU_LAST: Mutex<(u64, u64)> = Mutex::new((0, 0));

/// CPU usage (%) since the previous call.
pub fn cpu_usage() -> f64 {
    let mut info = [0i32; 4]; // user, system, idle, nice ticks
    let mut count = 4u32;
    if unsafe { host_statistics(mach_host_self(), 3 /* HOST_CPU_LOAD_INFO */, info.as_mut_ptr(), &mut count) } != 0 {
        return 0.0;
    }
    let t: Vec<u64> = info.iter().map(|v| *v as u32 as u64).collect();
    let idle = t[2];
    let total = t.iter().sum::<u64>();
    let mut last = CPU_LAST.lock();
    let d_idle = idle.saturating_sub(last.0);
    let d_total = total.saturating_sub(last.1);
    *last = (idle, total);
    if d_total == 0 { 0.0 } else { (100.0 * d_total.saturating_sub(d_idle) as f64 / d_total as f64).clamp(0.0, 100.0) }
}

fn sysctl_i64(name: &str) -> i64 {
    let c = CString::new(name).unwrap_or_default();
    let mut v: i64 = 0;
    let mut size = size_of::<i64>();
    let r = unsafe { libc::sysctlbyname(c.as_ptr(), &mut v as *mut _ as *mut c_void, &mut size, std::ptr::null_mut(), 0) };
    if r == 0 { v } else { 0 }
}

fn sysctl_string(name: &str) -> Option<String> {
    let c = CString::new(name).ok()?;
    let mut buf = [0u8; 256];
    let mut size = buf.len();
    let r = unsafe { libc::sysctlbyname(c.as_ptr(), buf.as_mut_ptr() as *mut c_void, &mut size, std::ptr::null_mut(), 0) };
    (r == 0).then(|| String::from_utf8_lossy(&buf[..size.saturating_sub(1)]).to_string())
}

/// (percent, used GB, total GB), counted like Activity Monitor (app memory + wired + compressed).
pub fn ram_usage() -> (f64, f64, f64) {
    let total = sysctl_i64("hw.memsize");
    let page = sysctl_i64("hw.pagesize");
    let mut buf = [0i32; 38];
    let mut count = 38u32;
    if total <= 0 || page <= 0 || unsafe { host_statistics64(mach_host_self(), 4 /* HOST_VM_INFO64 */, buf.as_mut_ptr(), &mut count) } != 0 {
        return (0.0, 0.0, 0.0);
    }
    let u = |off: usize| buf[off / 4] as u32 as i64;
    // internal_page_count(140) - purgeable_count(88) + wire_count(12) + compressor_page_count(128)
    let pages = u(140) - u(88) + u(12) + u(128);
    let used = (pages * page).clamp(0, total);
    const GB: f64 = 1073741824.0;
    (100.0 * used as f64 / total as f64, used as f64 / GB, total as f64 / GB)
}

pub fn os_version() -> String {
    sysctl_string("kern.osproductversion").unwrap_or_else(|| "macOS".into())
}

pub use unix::self_process_name;
