//! Launching programs and commands, power, screenshots, brightness, CPU/RAM.

use crate::util::{AResult, expand_env};
use crate::{log_error, tr};
use parking_lot::Mutex;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Shutdown::{EWX_LOGOFF, ExitWindowsEx, LockWorkStation, SHUTDOWN_REASON};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Opens a program, document, folder or URL like Explorer would (ShellExecute).
pub fn launch(target: &str, args: Option<&str>, cwd: Option<&str>) -> AResult<()> {
    let dir = cwd.map(str::to_string).or_else(|| {
        let p = Path::new(target);
        (p.is_absolute() && p.is_file()).then(|| p.parent().map(|d| d.to_string_lossy().to_string())).flatten()
    });
    super::input::allow_foreground_for_launched_apps();
    let file = wide(target);
    let params = args.map(wide);
    let dirw = dir.as_deref().map(wide);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: params.as_ref().map(|p| PCWSTR(p.as_ptr())).unwrap_or(PCWSTR::null()),
        lpDirectory: dirw.as_ref().map(|p| PCWSTR(p.as_ptr())).unwrap_or(PCWSTR::null()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| tr!("Impossibile aprire \"{0}\": {1}", target, e.message()))
}

/// Starts a program as administrator (UAC prompt) in a normal window, without waiting for it.
pub fn launch_elevated(exe: &Path) -> AResult<()> {
    let file = wide(&exe.to_string_lossy());
    let dir = wide(&exe.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
    let verb = wide("runas");
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpDirectory: PCWSTR(dir.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| e.message())
}

/// Starts an elevated copy of a program (UAC prompt) and waits up to `wait` for it. Returns its exit code.
pub fn run_elevated(exe: &str, args: &str, wait: Duration) -> Option<u32> {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::SEE_MASK_NOCLOSEPROCESS;
    let file = wide(exe);
    let params = wide(args);
    let verb = wide("runas");
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).ok()?; // cancelled UAC prompt
        if info.hProcess.is_invalid() {
            return None;
        }
        let done = WaitForSingleObject(info.hProcess, wait.as_millis() as u32) == WAIT_OBJECT_0;
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        done.then_some(code)
    }
}

/// Runs a cmd or PowerShell command, optionally without a window. Does not wait for it to finish.
pub fn run_command(command: &str, shell: &str, hidden: bool, cwd: Option<&str>) -> AResult<()> {
    let mut cmd;
    if shell == "powershell" {
        // -EncodedCommand avoids any quoting problem with the user's script.
        let utf16: Vec<u8> = command.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, utf16);
        cmd = Command::new("powershell.exe");
        cmd.raw_arg(format!(
            "-NoProfile -ExecutionPolicy Bypass {} -EncodedCommand {encoded}",
            if hidden { "-WindowStyle Hidden" } else { "-NoExit" }
        ));
    } else {
        // /k keeps a visible window open so the output can be read.
        cmd = Command::new("cmd.exe");
        cmd.raw_arg(format!("{} {command}", if hidden { "/c" } else { "/k" }));
    }
    let dir = cwd.map(PathBuf::from).or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("C:\\"));
    cmd.current_dir(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    cmd.creation_flags(if hidden { CREATE_NO_WINDOW } else { 0x10 /* CREATE_NEW_CONSOLE */ });
    if !hidden {
        super::input::allow_foreground_for_launched_apps();
    }
    cmd.spawn().map(|_| ()).map_err(|e| tr!("Impossibile eseguire il comando: {0}", e))
}

/// Runs a hidden console program and returns (exit code, stdout).
pub fn run_hidden(exe: &str, args: &str, timeout: Duration) -> Option<(i32, String)> {
    let mut child = Command::new(exe)
        .raw_arg(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = std::io::Read::read_to_end(&mut out, &mut s);
        s
    });
    let start = std::time::Instant::now();
    let code = loop {
        if let Ok(Some(st)) = child.try_wait() {
            break st.code().unwrap_or(-1);
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let bytes = reader.join().unwrap_or_default();
    Some((code, String::from_utf8_lossy(&bytes).to_string()))
}

fn powershell(script: &str) -> Option<String> {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, utf16);
    let (code, out) = run_hidden("powershell.exe", &format!("-NoProfile -NonInteractive -EncodedCommand {encoded}"), Duration::from_secs(10))?;
    (code == 0).then(|| out.trim().to_string())
}

// ---- Power --------------------------------------------------------------------------------------

pub fn lock() -> AResult<()> {
    unsafe { LockWorkStation() }.map_err(|_| tr!("Impossibile bloccare il PC"))
}

/// Gives the WebSocket a moment to deliver the result before the PC goes down.
pub fn sleep(hibernate: bool) -> AResult<()> {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        if !unsafe { SetSuspendState(hibernate, false, false) } {
            log_error!("SetSuspendState failed");
        }
    });
    Ok(())
}

pub fn log_off() -> AResult<()> {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(300));
        let _ = unsafe { ExitWindowsEx(EWX_LOGOFF, SHUTDOWN_REASON(0)) };
    });
    Ok(())
}

/// args: shutdown.exe arguments, e.g. "/s /t 0".
pub fn shutdown(args: &str) -> AResult<()> {
    Command::new("shutdown.exe")
        .raw_arg(args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| tr!("Impossibile eseguire shutdown: {0}", e))
}

// ---- Screenshot ---------------------------------------------------------------------------------

pub fn default_screenshot_folder() -> PathBuf {
    dirs::picture_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Pictures")).join("PadNook")
}

/// Captures a screen area as RGBA pixels.
fn capture(x: i32, y: i32, w: i32, h: i32) -> AResult<Vec<u8>> {
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err(tr!("Impossibile catturare lo schermo (PC bloccato?)"));
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        let ok = BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY | CAPTUREBLT).is_ok();
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let lines = if ok { GetDIBits(mem, bmp, 0, h as u32, Some(pixels.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS) } else { 0 };
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if lines == 0 {
            return Err(tr!("Impossibile catturare lo schermo (PC bloccato?)"));
        }
        for px in pixels.chunks_exact_mut(4) {
            px.swap(0, 2); // BGRA -> RGBA
            px[3] = 255;
        }
        Ok(pixels)
    }
}

/// area: all = every monitor, primary, window = active window. target: file, clipboard or both.
pub fn screenshot(area: &str, target: &str, folder: Option<&str>) -> AResult<String> {
    let (x, y, w, h) = unsafe {
        match area {
            "primary" => (0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)),
            "window" => super::window::active_window_bounds().ok_or_else(|| tr!("Nessuna finestra attiva"))?,
            _ => (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            ),
        }
    };
    if w <= 0 || h <= 0 {
        return Err(tr!("Area dello screenshot non valida"));
    }
    let rgba = capture(x, y, w, h)?;
    let mut saved = String::new();
    if matches!(target, "file" | "both") {
        let dir = folder.filter(|f| !f.trim().is_empty()).map(|f| PathBuf::from(expand_env(f))).unwrap_or_else(default_screenshot_folder);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = dir.join(format!("Screenshot {}.png", chrono::Local::now().format("%Y-%m-%d %H.%M.%S")));
        image::save_buffer(&path, &rgba, w as u32, h as u32, image::ExtendedColorType::Rgba8).map_err(|e| e.to_string())?;
        saved = path.to_string_lossy().to_string();
    }
    if matches!(target, "clipboard" | "both") {
        let img = arboard::ImageData { width: w as usize, height: h as usize, bytes: rgba.into() };
        arboard::Clipboard::new()
            .and_then(|mut c| c.set_image(img))
            .map_err(|e| tr!("Impossibile copiare negli appunti: {0}", e))?;
    }
    Ok(saved)
}

// ---- Brightness ---------------------------------------------------------------------------------

static BRIGHTNESS_GATE: Mutex<()> = Mutex::new(());

fn physical_monitors() -> Vec<PHYSICAL_MONITOR> {
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> BOOL {
        unsafe { &mut *(l.0 as *mut Vec<HMONITOR>) }.push(m);
        true.into()
    }
    let mut list = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut handles as *mut _ as isize));
        for m in handles {
            let mut n = 0u32;
            if GetNumberOfPhysicalMonitorsFromHMONITOR(m, &mut n).is_ok() && n > 0 {
                let mut arr = vec![PHYSICAL_MONITOR::default(); n as usize];
                if GetPhysicalMonitorsFromHMONITOR(m, &mut arr).is_ok() {
                    list.extend(arr);
                }
            }
        }
    }
    list
}

fn read_ddc(h: windows::Win32::Foundation::HANDLE) -> Option<(u32, u32, u32)> {
    let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
    (unsafe { GetMonitorBrightness(h, &mut min, &mut cur, &mut max) } != 0 && max > min).then_some((min, cur, max))
}

/// delta or absolute value in percent. DDC/CI for external monitors, WMI for laptop panels.
pub fn change_brightness(delta: Option<i32>, set: Option<i32>) -> AResult<i32> {
    let _g = BRIGHTNESS_GATE.lock();
    let mut result = -1;
    for m in physical_monitors() {
        let h = m.hPhysicalMonitor;
        if let Some((min, cur, max)) = read_ddc(h) {
            let pct = (cur - min) as f64 * 100.0 / (max - min) as f64;
            let next = set.unwrap_or_else(|| (pct + delta.unwrap_or(0) as f64).round() as i32).clamp(0, 100);
            let raw = (min as f64 + next as f64 * (max - min) as f64 / 100.0).round() as u32;
            if unsafe { SetMonitorBrightness(h, raw) } != 0 {
                result = next;
            }
        }
        unsafe {
            let _ = DestroyPhysicalMonitor(h);
        }
    }
    if result >= 0 {
        return Ok(result);
    }
    let expr = match set {
        Some(s) => s.to_string(),
        None => format!("$c + ({})", delta.unwrap_or(0)),
    };
    let script = format!(
        "$ErrorActionPreference='Stop';$b = Get-CimInstance -Namespace root/WMI -ClassName WmiMonitorBrightness | Select-Object -First 1;$c = [int]$b.CurrentBrightness;$n = [Math]::Max(0, [Math]::Min(100, {expr}));$m = Get-CimInstance -Namespace root/WMI -ClassName WmiMonitorBrightnessMethods | Select-Object -First 1;Invoke-CimMethod -InputObject $m -MethodName WmiSetBrightness -Arguments @{{Timeout=0; Brightness=[byte]$n}} | Out-Null;Write-Output $n"
    );
    powershell(&script).and_then(|o| o.parse().ok()).ok_or_else(|| {
        tr!("Nessuno schermo permette di regolare la luminosità. Sui monitor esterni attiva «DDC/CI» nel menu del monitor.")
    })
}

/// Brightness in percent of the first monitor that reports it via DDC/CI, or None.
pub fn get_brightness() -> Option<i32> {
    let _g = BRIGHTNESS_GATE.lock();
    let mut result = None;
    for m in physical_monitors() {
        if result.is_none() {
            if let Some((min, cur, max)) = read_ddc(m.hPhysicalMonitor) {
                result = Some(((cur - min) as f64 * 100.0 / (max - min) as f64).round() as i32);
            }
        }
        unsafe {
            let _ = DestroyPhysicalMonitor(m.hPhysicalMonitor);
        }
    }
    result
}

/// Brightness of a laptop panel via WMI (slow: starts PowerShell), or None.
pub fn get_brightness_slow() -> Option<i32> {
    powershell("(Get-CimInstance -Namespace root/WMI -ClassName WmiMonitorBrightness -ErrorAction Stop | Select-Object -First 1).CurrentBrightness")
        .and_then(|o| o.parse().ok())
}

// ---- CPU / RAM ----------------------------------------------------------------------------------

static CPU_LAST: Mutex<(u64, u64)> = Mutex::new((0, 0));

fn ft(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

/// CPU usage (%) since the previous call.
pub fn cpu_usage() -> f64 {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
        return 0.0;
    }
    let total = ft(kernel) + ft(user); // kernel time includes idle time
    let mut last = CPU_LAST.lock();
    let d_idle = ft(idle).saturating_sub(last.0);
    let d_total = total.saturating_sub(last.1);
    *last = (ft(idle), total);
    if d_total == 0 { 0.0 } else { (100.0 * (d_total.saturating_sub(d_idle)) as f64 / d_total as f64).clamp(0.0, 100.0) }
}

/// (percent, used GB, total GB)
pub fn ram_usage() -> (f64, f64, f64) {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_err() {
        return (0.0, 0.0, 0.0);
    }
    const GB: f64 = 1073741824.0;
    (m.dwMemoryLoad as f64, (m.ullTotalPhys - m.ullAvailPhys) as f64 / GB, m.ullTotalPhys as f64 / GB)
}

/// Name of this process as foreground_app reports it.
pub fn self_process_name() -> String {
    std::env::current_exe().map(|p| crate::platform::normalize_app(&p.to_string_lossy())).unwrap_or_default()
}

/// A message box (used by the elevated helper and fatal startup errors).
pub fn message_box(title: &str, text: &str, error: bool) {
    let t = wide(title);
    let m = wide(text);
    unsafe {
        MessageBoxW(Some(HWND::default()), PCWSTR(m.as_ptr()), PCWSTR(t.as_ptr()), if error { MB_ICONERROR } else { MB_ICONINFORMATION });
    }
}

// ---- Cross-platform helpers ---------------------------------------------------------------------

/// Virtual desktops, Task View, show desktop, snipping tool: the Windows shortcuts.
pub fn desktop_command(cmd: &str) -> AResult<()> {
    let keys: &[&str] = match cmd {
        "snip" => &["Win", "Shift", "KeyS"],
        "desktopNext" => &["Ctrl", "Win", "ArrowRight"],
        "desktopPrev" => &["Ctrl", "Win", "ArrowLeft"],
        "desktopNew" => &["Ctrl", "Win", "KeyD"],
        "desktopClose" => &["Ctrl", "Win", "F4"],
        "taskView" => &["Win", "Tab"],
        "showDesktop" => &["Win", "KeyD"],
        _ => return Err(tr!("Comando di sistema non valido")),
    };
    super::input::send_chord(&keys.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

/// A program name ("notepad"), an exe/shortcut path or a folder -> the file whose icon to use.
pub fn resolve_program(raw: &str) -> Option<String> {
    let target = expand_env(raw).trim().trim_matches('"').to_string();
    if target.is_empty() || target.len() > 1024 || target.contains("://") {
        return None;
    }
    let p = Path::new(&target);
    if p.is_absolute() {
        return p.exists().then_some(target);
    }
    if target.contains(['\\', '/']) {
        return None;
    }
    let names: Vec<String> = if p.extension().is_some() { vec![target.clone()] } else { vec![format!("{target}.exe"), target.clone()] };
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let mut dirs = vec![format!("{windir}\\System32"), windir];
    dirs.extend(std::env::var("PATH").unwrap_or_default().split(';').filter(|d| !d.trim().is_empty()).map(|d| d.trim().to_string()));
    for d in dirs {
        for n in &names {
            let full = Path::new(&d).join(n);
            if full.is_file() {
                return Some(full.to_string_lossy().to_string());
            }
        }
    }
    None
}

/// The process a launch key starts, to check whether it is already running ("ifOpen").
pub fn launched_app_name(target: &str) -> Option<String> {
    target.to_lowercase().ends_with(".exe").then(|| target.to_string())
}
