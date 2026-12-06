//! Opening apps/files/URLs, shell commands, power, screenshots, brightness, CPU/RAM on Linux.

use super::{dbus, desktop, gnome, input, window, x11};
use crate::platform::unix::{self, is_executable, run_ok, run_output, split_args, which};
use crate::platform::normalize_app;
use crate::util::{AResult, expand_env};
use crate::{log_error, tr};
use parking_lot::Mutex;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

fn spawn_detached(program: &str, args: &[String], cwd: Option<&Path>) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(d) = cwd.filter(|d| d.is_dir()) {
        cmd.current_dir(d);
    } else if let Some(h) = dirs::home_dir() {
        cmd.current_dir(h);
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn open_with_default(target: &str) -> AResult<()> {
    // gio open reports errors; xdg-open is the fallback on desktops without gio.
    for (prog, args) in [("gio", vec!["open", target]), ("xdg-open", vec![target])] {
        if which(prog).is_none() {
            continue;
        }
        return match run_output(prog, &args, Duration::from_secs(15)) {
            Some((0, _)) => Ok(()),
            Some((_, out)) => Err(tr!("Impossibile aprire \"{0}\": {1}", target, out.trim())),
            None => Err(tr!("Impossibile aprire \"{0}\": {1}", target, prog)),
        };
    }
    Err(tr!("Impossibile aprire \"{0}\": {1}", target, "xdg-open"))
}

fn launch_entry(e: &desktop::Entry, argv: &[String]) -> AResult<()> {
    if !argv.is_empty() {
        if let Some(p) = which(&e.program) {
            return spawn_detached(&p.to_string_lossy(), argv, None).map_err(|err| tr!("Impossibile aprire \"{0}\": {1}", e.name, err));
        }
    }
    let path = e.path.to_string_lossy().to_string();
    if which("gio").is_some() {
        if let Some((0, _)) = run_output("gio", &["launch", &path], Duration::from_secs(15)) {
            return Ok(());
        }
    }
    let id = e.path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
    if which("gtk-launch").is_some() {
        if let Some((0, _)) = run_output("gtk-launch", &[&id], Duration::from_secs(15)) {
            return Ok(());
        }
    }
    let p = which(&e.program).ok_or_else(|| tr!("Impossibile aprire \"{0}\": {1}", e.name, tr!("file non trovato")))?;
    spawn_detached(&p.to_string_lossy(), &[], None).map_err(|err| tr!("Impossibile aprire \"{0}\": {1}", e.name, err))
}

/// Opens an app (by name, .desktop file or program), a file, a folder or a URL.
pub fn launch(target: &str, args: Option<&str>, cwd: Option<&str>) -> AResult<()> {
    let target = expand_env(target.trim().trim_matches('"'));
    if target.is_empty() {
        return Err(tr!("Nessun programma o indirizzo configurato"));
    }
    let argv = args.filter(|a| !a.trim().is_empty()).map(|a| split_args(&expand_env(a))).unwrap_or_default();
    let cwd = cwd.filter(|c| !c.trim().is_empty()).map(|c| PathBuf::from(expand_env(c)));
    let fail = |e: String| tr!("Impossibile aprire \"{0}\": {1}", target, e);
    if target.contains("://") || target.to_lowercase().starts_with("mailto:") {
        return open_with_default(&target);
    }
    let p = Path::new(&target);
    if target.contains('/') {
        if !p.exists() {
            return Err(fail(tr!("file non trovato")));
        }
        if target.ends_with(".desktop") {
            let e = desktop::entries().into_iter().find(|e| e.path == p).or_else(|| desktop::by_name(&normalize_app(&target)));
            if let Some(e) = e {
                return launch_entry(&e, &argv);
            }
        }
        if p.is_file() && is_executable(p) {
            let dir = cwd.clone().or_else(|| p.parent().map(Path::to_path_buf));
            return spawn_detached(&target, &argv, dir.as_deref()).map_err(fail);
        }
        return open_with_default(&target);
    }
    // A name: an app ("Firefox", "org.gnome.Nautilus.desktop") or a program on PATH ("firefox").
    if let Some(prog) = which(&target) {
        return spawn_detached(&prog.to_string_lossy(), &argv, cwd.as_deref()).map_err(fail);
    }
    if let Some(e) = desktop::by_name(&target) {
        return launch_entry(&e, &argv);
    }
    Err(fail(tr!("file non trovato")))
}

/// A program name, a .desktop file, a path or a folder -> the file whose icon to use.
pub fn resolve_program(raw: &str) -> Option<String> {
    let t = expand_env(raw).trim().trim_matches('"').to_string();
    if t.is_empty() || t.len() > 1024 || t.contains("://") {
        return None;
    }
    if t.starts_with('/') {
        return Path::new(&t).exists().then_some(t);
    }
    if t.contains('/') {
        return None;
    }
    desktop::by_name(&t).map(|e| e.path.to_string_lossy().to_string()).or_else(|| which(&t).map(|p| p.to_string_lossy().to_string()))
}

/// The app a launch key opens, to check whether it is already running ("ifOpen").
pub fn launched_app_name(target: &str) -> Option<String> {
    let t = target.trim().trim_matches('"');
    if t.is_empty() || t.contains("://") {
        return None;
    }
    let p = Path::new(t);
    if t.contains('/') {
        if t.ends_with(".desktop") {
            return desktop::entries().into_iter().find(|e| e.path == p).map(|e| e.program).filter(|s| !s.is_empty());
        }
        return (p.is_file() && is_executable(p)).then(|| normalize_app(t));
    }
    if which(t).is_some() {
        return Some(normalize_app(t));
    }
    desktop::by_name(t).map(|e| e.program).filter(|s| !s.is_empty())
}

// ---- Commands -----------------------------------------------------------------------------------

/// The terminal to run visible commands in, and how to pass it a working folder and a command.
fn terminal(dir: &str, argv: &[String]) -> Option<(String, Vec<String>)> {
    let wd = format!("--working-directory={dir}");
    let after = |prefix: Vec<String>| -> Vec<String> { prefix.into_iter().chain(argv.iter().cloned()).collect() };
    let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.to_uppercase().contains("KDE"));
    let mut order = vec!["ptyxis", "gnome-terminal", "kgx", "konsole", "xfce4-terminal", "mate-terminal", "x-terminal-emulator", "xterm"];
    if kde {
        order.retain(|t| *t != "konsole");
        order.insert(0, "konsole");
    }
    for t in order {
        let Some(path) = which(t) else { continue };
        let path = path.to_string_lossy().to_string();
        let args = match t {
            "ptyxis" => after(vec!["--new-window".into(), wd.clone(), "--".into()]),
            "gnome-terminal" | "kgx" => after(vec![wd.clone(), "--".into()]),
            "konsole" => after(vec!["--workdir".into(), dir.into(), "-e".into()]),
            "xfce4-terminal" | "mate-terminal" => after(vec![wd.clone(), "-x".into()]),
            _ => after(vec!["-e".into()]),
        };
        return Some((path, args));
    }
    None
}

/// Runs a shell command, hidden or in a terminal window (which stays open). Does not wait for it.
pub fn run_command(command: &str, shell: &str, hidden: bool, cwd: Option<&str>) -> AResult<()> {
    if hidden {
        return unix::run_hidden_command(command, shell, cwd);
    }
    let (prog, mut args) = unix::shell_invocation(command, shell)?;
    if shell == "powershell" {
        args.insert(0, "-NoExit".into());
    } else if let Some(last) = args.last_mut() {
        // Keep the window open with an interactive shell, like cmd /k.
        *last = format!("{last}\nexec {}", unix::sh_quote(&prog));
    }
    let dir = cwd.map(|c| expand_env(c)).filter(|d| Path::new(d).is_dir()).or_else(|| dirs::home_dir().map(|h| h.to_string_lossy().to_string())).unwrap_or_else(|| "/".into());
    let argv: Vec<String> = std::iter::once(prog).chain(args).collect();
    let (term, targs) = terminal(&dir, &argv).ok_or_else(|| tr!("Nessun terminale trovato"))?;
    spawn_detached(&term, &targs, Some(Path::new(&dir))).map_err(|e| tr!("Impossibile eseguire il comando: {0}", e))
}

// ---- Power --------------------------------------------------------------------------------------

const LOGIN1: &str = "org.freedesktop.login1";
const LOGIN1_PATH: &str = "/org/freedesktop/login1";

fn manager(method: &str) -> AResult<()> {
    dbus::call_void(true, LOGIN1, LOGIN1_PATH, "org.freedesktop.login1.Manager", method, &(false,)).map_err(|e| {
        log_error!("logind {method}: {e}");
        tr!("Il sistema ha rifiutato il comando")
    })
}

pub fn lock() -> AResult<()> {
    if dbus::call_void(true, LOGIN1, "/org/freedesktop/login1/session/auto", "org.freedesktop.login1.Session", "Lock", &()).is_ok() {
        return Ok(());
    }
    if run_ok("loginctl", &["lock-session"]).is_some() || run_ok("xdg-screensaver", &["lock"]).is_some() {
        return Ok(());
    }
    Err(tr!("Impossibile bloccare lo schermo"))
}

pub fn sleep(hibernate: bool) -> AResult<()> {
    if hibernate {
        let can: String = dbus::call(true, LOGIN1, LOGIN1_PATH, "org.freedesktop.login1.Manager", "CanHibernate", &()).unwrap_or_default();
        if can != "yes" {
            return Err(tr!("L'ibernazione non è attiva su questo computer"));
        }
    }
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        if let Err(e) = manager(if hibernate { "Hibernate" } else { "Suspend" }) {
            log_error!("Sleep failed: {e}");
        }
    });
    Ok(())
}

pub fn log_off() -> AResult<()> {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(300));
        // The desktop's own log out first (it closes the apps properly), logind as a fallback.
        let gnome = dbus::call_void(false, "org.gnome.SessionManager", "/org/gnome/SessionManager", "org.gnome.SessionManager", "Logout", &(1u32,));
        if gnome.is_ok() {
            return;
        }
        if dbus::call_void(false, "org.kde.Shutdown", "/Shutdown", "org.kde.Shutdown", "logout", &()).is_ok() {
            return;
        }
        if run_ok("xfce4-session-logout", &["--logout", "--fast"]).is_some() {
            return;
        }
        if let Ok(id) = std::env::var("XDG_SESSION_ID") {
            let _ = run_ok("loginctl", &["terminate-session", &id]);
        }
    });
    Ok(())
}

/// args in shutdown.exe style: "/s /t N", "/r /t N", "/a".
pub fn shutdown(args: &str) -> AResult<()> {
    unix::schedule_shutdown(args, |restart| {
        if let Err(e) = manager(if restart { "Reboot" } else { "PowerOff" }) {
            log_error!("Shutdown failed: {e}");
        }
    })
}

/// Workspaces, overview, show desktop, screenshot tool.
pub fn desktop_command(cmd: &str) -> AResult<()> {
    let unavailable = || tr!("Non disponibile su questo desktop");
    if gnome::available() {
        return match cmd {
            "snip" => gnome::call_ok("screenshotUI", json!({})),
            "desktopNext" => gnome::call_ok("workspace", json!({ "op": "next" })),
            "desktopPrev" => gnome::call_ok("workspace", json!({ "op": "prev" })),
            "taskView" => gnome::call_ok("overview", json!({})),
            "showDesktop" => gnome::call_ok("showDesktop", json!({})),
            // GNOME adds and removes workspaces by itself.
            "desktopNew" | "desktopClose" => Err(tr!("GNOME crea e chiude i desktop da solo")),
            _ => Err(tr!("Comando di sistema non valido")),
        };
    }
    match cmd {
        "snip" => {
            for (prog, args) in [
                ("flameshot", vec!["gui"]),
                ("spectacle", vec!["-r"]),
                ("xfce4-screenshooter", vec!["-r"]),
                ("gnome-screenshot", vec!["-a"]),
                ("mate-screenshot", vec!["-a"]),
            ] {
                if let Some(p) = which(prog) {
                    let args: Vec<String> = args.into_iter().map(String::from).collect();
                    return spawn_detached(&p.to_string_lossy(), &args, None).map_err(|e| tr!("Impossibile eseguire il comando: {0}", e));
                }
            }
            Err(tr!("Nessuno strumento per gli screenshot trovato"))
        }
        "desktopNext" | "desktopPrev" if x11::is_x11() => x11::switch_desktop(if cmd == "desktopNext" { 1 } else { -1 }),
        "showDesktop" if x11::is_x11() => x11::toggle_show_desktop(),
        "taskView" => input::send_chord(&["Meta".into()]),
        "desktopNext" | "desktopPrev" | "showDesktop" | "desktopNew" | "desktopClose" => Err(unavailable()),
        _ => Err(tr!("Comando di sistema non valido")),
    }
}

// ---- Screenshot ---------------------------------------------------------------------------------

pub use unix::default_screenshot_folder;

fn clip(r: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    let l = r.0.max(b.0);
    let t = r.1.max(b.1);
    let rr = (r.0 + r.2).min(b.0 + b.2);
    let bb = (r.1 + r.3).min(b.1 + b.3);
    (l, t, (rr - l).max(1), (bb - t).max(1))
}

fn shoot_to(area: &str, file: &Path) -> AResult<()> {
    let path = file.to_string_lossy().to_string();
    if gnome::available() {
        gnome::call("screenshot", json!({ "area": area, "path": path }))?;
        return Ok(());
    }
    if x11::is_x11() {
        let all = x11::screen_bounds();
        let r = match area {
            "window" => clip(window::focused_frame().ok_or_else(|| tr!("Nessuna finestra attiva"))?, all),
            "primary" => window::screen_rects().map(|(_, p)| p).unwrap_or(all),
            _ => all,
        };
        let px = x11::capture(r)?;
        let img = image::RgbaImage::from_raw(r.2 as u32, r.3 as u32, px).ok_or_else(|| tr!("Formato dello schermo non supportato"))?;
        return img.save(file).map_err(|e| e.to_string());
    }
    // Other Wayland desktops: their own command line tools.
    if which("spectacle").is_some() {
        let mode = match area {
            "window" => "-a",
            "primary" => "-m",
            _ => "-f",
        };
        if let Some((0, _)) = run_output("spectacle", &["-b", "-n", mode, "-o", &path], Duration::from_secs(15)) {
            if file.exists() {
                return Ok(());
            }
        }
    }
    if which("grim").is_some() && area != "window" {
        if let Some((0, _)) = run_output("grim", &[&path], Duration::from_secs(15)) {
            return Ok(());
        }
    }
    Err(tr!("Screenshot non disponibile su questo desktop"))
}

/// area: all = every display, primary, window = active window. target: file, clipboard or both.
pub fn screenshot(area: &str, target: &str, folder: Option<&str>) -> AResult<String> {
    if target == "clipboard" {
        let tmp = std::env::temp_dir().join(format!("padnook-shot-{}.png", std::process::id()));
        shoot_to(area, &tmp)?;
        let r = unix::png_to_clipboard(&tmp);
        let _ = std::fs::remove_file(&tmp);
        return r.map(|_| String::new());
    }
    let file = unix::screenshot_file(folder)?;
    shoot_to(area, &file)?;
    if !file.exists() {
        return Err(tr!("Impossibile catturare lo schermo"));
    }
    if target == "both" {
        if let Err(e) = unix::png_to_clipboard(&file) {
            log_error!("Screenshot clipboard copy failed: {e}");
        }
    }
    Ok(file.to_string_lossy().to_string())
}

// ---- Brightness ---------------------------------------------------------------------------------

static BRIGHTNESS_GATE: Mutex<()> = Mutex::new(());

/// Laptop panels: /sys/class/backlight (raw firmware interfaces last).
fn backlights() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir("/sys/class/backlight").map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    let rank = |p: &PathBuf| -> u8 {
        match std::fs::read_to_string(p.join("type")).unwrap_or_default().trim() {
            "firmware" => 0,
            "platform" => 1,
            _ => 2,
        }
    };
    v.sort_by_key(rank);
    v
}

fn read_num(p: &Path) -> Option<i64> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

fn backlight_percent(dev: &Path) -> Option<i32> {
    let cur = read_num(&dev.join("brightness"))?;
    let max = read_num(&dev.join("max_brightness"))?.max(1);
    Some(((cur * 100) as f64 / max as f64).round() as i32)
}

fn set_backlight(dev: &Path, percent: i32) -> bool {
    let Some(max) = read_num(&dev.join("max_brightness")) else { return false };
    // Never fully dark: the panel would look switched off.
    let value = ((percent.clamp(0, 100) as i64 * max) / 100).max(if percent > 0 { 1 } else { max / 100 }) as u32;
    let name = dev.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    // logind lets the user of the active session change it without root.
    let ok = dbus::call_void(true, LOGIN1, "/org/freedesktop/login1/session/auto", "org.freedesktop.login1.Session", "SetBrightness", &("backlight", name.as_str(), value)).is_ok();
    ok || std::fs::write(dev.join("brightness"), value.to_string()).is_ok()
}

/// External monitors over DDC/CI (ddcutil, slow: about a second per call).
fn ddc_get() -> Option<i32> {
    which("ddcutil")?;
    let (code, out) = run_output("ddcutil", &["getvcp", "10", "--brief"], Duration::from_secs(8))?;
    if code != 0 {
        return None;
    }
    // "VCP 10 C 50 100"
    let parts: Vec<&str> = out.split_whitespace().collect();
    let i = parts.iter().position(|p| *p == "C")?;
    let cur: f64 = parts.get(i + 1)?.parse().ok()?;
    let max: f64 = parts.get(i + 2)?.parse().ok()?;
    Some((cur * 100.0 / max.max(1.0)).round() as i32)
}

pub fn change_brightness(delta: Option<i32>, set: Option<i32>) -> AResult<i32> {
    let _g = BRIGHTNESS_GATE.lock();
    for dev in backlights() {
        let Some(cur) = backlight_percent(&dev) else { continue };
        let next = set.unwrap_or(cur + delta.unwrap_or(0)).clamp(0, 100);
        if set_backlight(&dev, next) {
            return Ok(next);
        }
    }
    if which("ddcutil").is_some() {
        let cur = if set.is_some() { 0 } else { ddc_get().ok_or_else(|| tr!("Luminosità non regolabile su questo schermo"))? };
        let next = set.unwrap_or(cur + delta.unwrap_or(0)).clamp(0, 100);
        if let Some((0, _)) = run_output("ddcutil", &["setvcp", "10", &next.to_string()], Duration::from_secs(8)) {
            return Ok(next);
        }
    }
    Err(tr!("Luminosità non regolabile su questo schermo"))
}

pub fn get_brightness() -> Option<i32> {
    let _g = BRIGHTNESS_GATE.lock();
    backlights().iter().find_map(|d| backlight_percent(d))
}

/// External monitors (DDC/CI): too slow for every refresh.
pub fn get_brightness_slow() -> Option<i32> {
    let _g = BRIGHTNESS_GATE.lock();
    ddc_get()
}

// ---- CPU / RAM ----------------------------------------------------------------------------------

static CPU_LAST: Mutex<(u64, u64)> = Mutex::new((0, 0));

/// CPU usage (%) since the previous call.
pub fn cpu_usage() -> f64 {
    let Ok(s) = std::fs::read_to_string("/proc/stat") else { return 0.0 };
    let Some(line) = s.lines().next() else { return 0.0 };
    let v: Vec<u64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    if v.len() < 4 {
        return 0.0;
    }
    // user nice system idle iowait irq softirq steal (guest time is already in user/nice)
    let idle = v[3] + v.get(4).copied().unwrap_or(0);
    let total: u64 = v.iter().take(8).sum();
    let mut last = CPU_LAST.lock();
    let d_idle = idle.saturating_sub(last.0);
    let d_total = total.saturating_sub(last.1);
    *last = (idle, total);
    if d_total == 0 { 0.0 } else { (100.0 * d_total.saturating_sub(d_idle) as f64 / d_total as f64).clamp(0.0, 100.0) }
}

/// (percent, used GB, total GB): used = total - available, like the system monitors.
pub fn ram_usage() -> (f64, f64, f64) {
    let Ok(s) = std::fs::read_to_string("/proc/meminfo") else { return (0.0, 0.0, 0.0) };
    let get = |k: &str| -> f64 { s.lines().find_map(|l| l.strip_prefix(k)).and_then(|r| r.split_whitespace().next()).and_then(|n| n.parse::<f64>().ok()).unwrap_or(0.0) };
    let total = get("MemTotal:");
    let avail = get("MemAvailable:");
    if total <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    let used = (total - avail).max(0.0);
    const GB: f64 = 1048576.0; // kB
    (100.0 * used / total, used / GB, total / GB)
}

pub fn os_version() -> String {
    let s = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let get = |k: &str| s.lines().find_map(|l| l.strip_prefix(k)).map(|v| v.trim_matches('"').to_string()).filter(|v| !v.is_empty());
    get("PRETTY_NAME=").or_else(|| get("NAME=")).unwrap_or_else(|| "Linux".into())
}

pub use unix::self_process_name;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipping() {
        assert_eq!(clip((-10, -10, 100, 100), (0, 0, 50, 50)), (0, 0, 50, 50));
    }
}
