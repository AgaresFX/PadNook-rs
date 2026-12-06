//! Window management (maximize, snap, move to monitor, bring to front…) and foreground app detection.

use super::process::name_of;
use crate::platform::{ForegroundApp, Placement, normalize_app};
use crate::tr;
use crate::util::AResult;
use parking_lot::{Condvar, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy)]
struct Rect {
    l: i32,
    t: i32,
    r: i32,
    b: i32,
}
impl Rect {
    fn w(&self) -> i32 {
        self.r - self.l
    }
    fn h(&self) -> i32 {
        self.b - self.t
    }
    fn xywh(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { l: x, t: y, r: x + w, b: y + h }
    }
}
impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Self { l: r.left, t: r.top, r: r.right, b: r.bottom }
    }
}

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut _)
}

// ---- Foreground app -----------------------------------------------------------------------------

pub fn foreground_handle() -> isize {
    unsafe { GetForegroundWindow() }.0 as isize
}

pub fn window_title(h: isize) -> String {
    title_of(hwnd(h))
}

fn title_of(h: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(h);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(h, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

pub fn foreground_app(h: isize) -> Option<ForegroundApp> {
    if h == 0 {
        return None;
    }
    let name = name_of(real_pid(hwnd(h)));
    (!name.is_empty()).then(|| ForegroundApp { exe: name, title: title_of(hwnd(h)) })
}

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

/// Process that really owns a window. UWP apps live inside ApplicationFrameHost: their real
/// process owns a child window.
fn real_pid(h: HWND) -> u32 {
    let pid = pid_of(h);
    if name_of(pid) != "applicationframehost" {
        return pid;
    }
    let mut data = (pid, pid);
    unsafe extern "system" fn cb(child: HWND, l: LPARAM) -> BOOL {
        let d = unsafe { &mut *(l.0 as *mut (u32, u32)) };
        let cp = pid_of(child);
        if cp != d.0 {
            d.1 = cp;
            return false.into();
        }
        true.into()
    }
    unsafe {
        let _ = EnumChildWindows(Some(h), Some(cb), LPARAM(&mut data as *mut _ as isize));
    }
    data.1
}

fn is_app_window(h: HWND) -> bool {
    unsafe {
        IsWindowVisible(h).as_bool()
            && GetWindow(h, GW_OWNER).map(|o| o.0.is_null()).unwrap_or(true)
            && (GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0) == 0
            && GetWindowTextLengthW(h) > 0
    }
}

/// Visible app windows (taskbar-like), topmost first in z-order.
fn app_windows() -> Vec<HWND> {
    let mut list: Vec<HWND> = Vec::new();
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        let list = unsafe { &mut *(l.0 as *mut Vec<HWND>) };
        if is_app_window(h) {
            list.push(h);
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

/// Visible app windows: handle, owner process name, title (for the editor's window list).
pub fn app_window_list() -> Vec<(String, String)> {
    app_windows().into_iter().map(|h| (name_of(real_pid(h)), title_of(h))).filter(|(n, _)| !n.is_empty()).collect()
}

/// Visible app windows: real owner pid and title, topmost first.
pub fn app_window_pids() -> Vec<(u32, String)> {
    app_windows().into_iter().map(|h| (real_pid(h), title_of(h))).collect()
}

/// Processes (lowercase name without .exe) that have a visible top-level window.
pub fn windowed_apps() -> Vec<String> {
    let mut set: std::collections::BTreeSet<String> = app_windows().into_iter().map(|h| name_of(real_pid(h))).filter(|n| !n.is_empty()).collect();
    set.remove("applicationframehost");
    set.remove("textinputhost");
    set.into_iter().collect()
}

fn find_all(app: &str) -> Vec<HWND> {
    let target = normalize_app(app);
    app_windows().into_iter().filter(|h| name_of(real_pid(*h)) == target).collect()
}

/// The window of an app (topmost in z-order) or, with no app, the foreground window.
fn find(app: Option<&str>) -> Option<HWND> {
    match app.filter(|a| !a.trim().is_empty()) {
        None => {
            let fg = unsafe { GetForegroundWindow() };
            (!fg.0.is_null()).then_some(fg)
        }
        Some(a) => find_all(a).into_iter().next(),
    }
}

/// What a launch key does when its app already has a window open. Returns true if it handled it.
pub fn handle_already_open(app: &str, mode: &str) -> bool {
    let wins = find_all(app);
    if wins.is_empty() {
        return false;
    }
    match mode {
        "focus" => {
            focus(wins[0]);
            true
        }
        "close" => {
            // Same as clicking the X: apps can still ask to save.
            for w in wins {
                unsafe {
                    let _ = PostMessageW(Some(w), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            true
        }
        _ => false,
    }
}

/// Window bounds without the invisible resize borders of Windows 10/11.
fn visible_bounds(h: HWND) -> Rect {
    let mut r = RECT::default();
    unsafe {
        if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size_of::<RECT>() as u32).is_err() {
            let _ = GetWindowRect(h, &mut r);
        }
    }
    r.into()
}

/// Bounds (x, y, w, h) of the foreground window.
pub fn active_window_bounds() -> Option<(i32, i32, i32, i32)> {
    let h = unsafe { GetForegroundWindow() };
    if h.0.is_null() {
        return None;
    }
    let b = visible_bounds(h);
    Some((b.l, b.t, b.w(), b.h()))
}

// ---- Monitors -----------------------------------------------------------------------------------

struct Screen {
    handle: HMONITOR,
    name: String,
    bounds: Rect,
    work: Rect,
    primary: bool,
}

fn screens() -> Vec<Screen> {
    let mut list: Vec<Screen> = Vec::new();
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> BOOL {
        let list = unsafe { &mut *(l.0 as *mut Vec<Screen>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(m, &mut info as *mut _ as *mut MONITORINFO) }.as_bool() {
            let n = info.szDevice.iter().position(|c| *c == 0).unwrap_or(info.szDevice.len());
            list.push(Screen {
                handle: m,
                name: String::from_utf16_lossy(&info.szDevice[..n]).trim_start_matches(['\\', '.']).to_string(),
                bounds: info.monitorInfo.rcMonitor.into(),
                work: info.monitorInfo.rcWork.into(),
                primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        true.into()
    }
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut list as *mut _ as isize));
    }
    list.sort_by_key(|s| (s.bounds.l, s.bounds.t));
    list
}

/// Monitors as the editor shows them: index (1-based, left to right), name, work-area size, primary.
pub fn monitors() -> Vec<(usize, String, i32, i32, bool)> {
    screens().into_iter().enumerate().map(|(i, s)| (i + 1, s.name, s.work.w(), s.work.h(), s.primary)).collect()
}

fn screen_index_of(h: HWND, list: &[Screen]) -> usize {
    let m = unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) };
    list.iter().position(|s| s.handle == m).unwrap_or(0)
}

/// Where an app's window is now, in Placement terms (for the editor's "use current position").
pub fn current_placement(app: &str) -> Option<Placement> {
    if app.trim().is_empty() {
        return None;
    }
    let h = find(Some(app))?;
    let b = visible_bounds(h);
    let list = screens();
    let i = screen_index_of(h, &list);
    let wa = list.get(i)?.work;
    Some(Placement { monitor: i as i32 + 1, x: b.l - wa.l, y: b.t - wa.t, w: Some(b.w()), h: Some(b.h()) })
}

// ---- Commands -----------------------------------------------------------------------------------

pub fn window_execute(command: &str, app: Option<&str>, launch: Option<&str>, region: Option<&str>, place: Option<Placement>) -> AResult<()> {
    let Some(h) = find(app) else {
        if command == "focus" {
            if let Some(l) = launch.filter(|l| !l.trim().is_empty()) {
                return super::system::launch(&crate::util::expand_env(l.trim().trim_matches('"')), None, None);
            }
        }
        return Err(match app.filter(|a| !a.trim().is_empty()) {
            None => tr!("Nessuna finestra attiva"),
            Some(a) => tr!("Nessuna finestra aperta di «{0}»", a),
        });
    };
    unsafe {
        match command {
            "maximize" => {
                let _ = ShowWindow(h, SW_MAXIMIZE);
            }
            "minimize" => {
                let _ = ShowWindow(h, SW_MINIMIZE);
            }
            "restore" => {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            "toggleMax" => {
                let _ = ShowWindow(h, if IsZoomed(h).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
            }
            "close" => {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            "focus" => focus(h),
            "topmost" => {
                let on = GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
                let _ = SetWindowPos(h, Some(if on { HWND_NOTOPMOST } else { HWND_TOPMOST }), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            "nextMonitor" => move_to_next_monitor(h)?,
            "snap" => snap(h, region.unwrap_or("left"))?,
            "move" => move_to(h, place.unwrap_or(Placement { monitor: 0, x: 0, y: 0, w: None, h: None }))?,
            _ => return Err(tr!("Comando finestra non valido")),
        }
    }
    Ok(())
}

/// Brings a window to the front, working around the foreground lock.
pub fn focus(h: HWND) {
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        super::input::allow_foreground_for_launched_apps(); // makes this process the last input source
        if SetForegroundWindow(h).as_bool() {
            return;
        }
        let fg_thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let me = GetCurrentThreadId();
        let _ = AttachThreadInput(me, fg_thread, true);
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        let _ = SetFocus(Some(h));
        let _ = AttachThreadInput(me, fg_thread, false);
    }
}

fn restore_if_needed(h: HWND) {
    unsafe {
        if IsZoomed(h).as_bool() || IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
    }
}

fn move_to(h: HWND, p: Placement) -> AResult<()> {
    let list = screens();
    if p.monitor as usize > list.len() {
        return Err(tr!("Lo schermo {0} non è collegato", p.monitor));
    }
    restore_if_needed(h);
    let cur = visible_bounds(h);
    let wa = if p.monitor >= 1 { list[p.monitor as usize - 1].work } else { list[screen_index_of(h, &list)].work };
    let w = p.w.filter(|v| *v > 0).unwrap_or(cur.w());
    let hh = p.h.filter(|v| *v > 0).unwrap_or(cur.h());
    place(h, Rect::xywh(wa.l + p.x, wa.t + p.y, w, hh));
    Ok(())
}

fn move_to_next_monitor(h: HWND) -> AResult<()> {
    let list = screens();
    if list.len() < 2 {
        return Err(tr!("C'è un solo schermo"));
    }
    let idx = screen_index_of(h, &list);
    let from = list[idx].work;
    let to = list[(idx + 1) % list.len()].work;
    let was_max = unsafe { IsZoomed(h) }.as_bool();
    if was_max {
        unsafe {
            let _ = ShowWindow(h, SW_RESTORE);
        }
    }
    let b = visible_bounds(h);
    let sx = to.w() as f64 / from.w() as f64;
    let sy = to.h() as f64 / from.h() as f64;
    let w = to.w().min((b.w() as f64 * sx).round() as i32);
    let hh = to.h().min((b.h() as f64 * sy).round() as i32);
    let x = (to.l + ((b.l - from.l) as f64 * sx).round() as i32).clamp(to.l, to.r - w);
    let y = (to.t + ((b.t - from.t) as f64 * sy).round() as i32).clamp(to.t, to.b - hh);
    place(h, Rect::xywh(x, y, w, hh));
    if was_max {
        unsafe {
            let _ = ShowWindow(h, SW_MAXIMIZE);
        }
    }
    Ok(())
}

fn snap(h: HWND, region: &str) -> AResult<()> {
    restore_if_needed(h);
    let list = screens();
    let wa = list.get(screen_index_of(h, &list)).map(|s| s.work).ok_or_else(|| tr!("Nessuna finestra attiva"))?;
    let (hw, hh) = (wa.w() / 2, wa.h() / 2);
    let r = match region {
        "left" => Rect::xywh(wa.l, wa.t, hw, wa.h()),
        "right" => Rect::xywh(wa.l + hw, wa.t, wa.w() - hw, wa.h()),
        "top" => Rect::xywh(wa.l, wa.t, wa.w(), hh),
        "bottom" => Rect::xywh(wa.l, wa.t + hh, wa.w(), wa.h() - hh),
        "topLeft" => Rect::xywh(wa.l, wa.t, hw, hh),
        "topRight" => Rect::xywh(wa.l + hw, wa.t, wa.w() - hw, hh),
        "bottomLeft" => Rect::xywh(wa.l, wa.t + hh, hw, wa.h() - hh),
        "bottomRight" => Rect::xywh(wa.l + hw, wa.t + hh, wa.w() - hw, wa.h() - hh),
        "leftThird" => Rect::xywh(wa.l, wa.t, wa.w() / 3, wa.h()),
        "centerThird" => Rect::xywh(wa.l + wa.w() / 3, wa.t, wa.w() / 3, wa.h()),
        "rightThird" => Rect::xywh(wa.l + 2 * wa.w() / 3, wa.t, wa.w() - 2 * wa.w() / 3, wa.h()),
        "center" => {
            let b = visible_bounds(h);
            let (w, hg) = (b.w().min(wa.w()), b.h().min(wa.h()));
            Rect::xywh(wa.l + (wa.w() - w) / 2, wa.t + (wa.h() - hg) / 2, w, hg)
        }
        _ => return Err(tr!("Posizione non valida")),
    };
    place(h, r);
    Ok(())
}

/// Moves the visible frame of the window exactly onto r (compensating the invisible borders).
fn place(h: HWND, r: Rect) {
    let mut outer = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut outer);
        let vis = visible_bounds(h);
        let (dl, dt, dr, db) = (vis.l - outer.left, vis.t - outer.top, outer.right - vis.r, outer.bottom - vis.b);
        let _ = SetWindowPos(h, None, r.l - dl, r.t - dt, r.w() + dl + dr, r.h() + dt + db, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

// ---- Foreground watcher -------------------------------------------------------------------------

static SIGNAL: Mutex<bool> = Mutex::new(false);
static SIGNAL_CV: Condvar = Condvar::new();

unsafe extern "system" fn on_win_event(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    *SIGNAL.lock() = true;
    SIGNAL_CV.notify_all();
}

/// Signals when Windows changes the foreground window (WinEvent hook on its own message-loop thread),
/// so the foreground app is detected immediately instead of at the next poll.
pub struct ForegroundWatcher {
    active: bool,
}

impl ForegroundWatcher {
    pub fn new() -> Self {
        let ok = std::sync::Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let ok2 = ok.clone();
        std::thread::Builder::new()
            .name("fg-hook".into())
            .spawn(move || unsafe {
                const FLAGS: u32 = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
                let h1 = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_win_event), 0, 0, FLAGS);
                let _h2 = SetWinEventHook(EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZEEND, None, Some(on_win_event), 0, 0, FLAGS);
                ok2.store(!h1.is_invalid(), Ordering::SeqCst);
                let _ = tx.send(());
                if h1.is_invalid() {
                    return;
                }
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            })
            .ok();
        let _ = rx.recv_timeout(Duration::from_secs(2));
        Self { active: ok.load(Ordering::SeqCst) }
    }

    pub fn active(&self) -> bool {
        self.active
    }

    /// Waits for a foreground change or the timeout. True if Windows signaled a change.
    pub fn wait(&self, timeout: Duration) -> bool {
        let mut g = SIGNAL.lock();
        if !*g {
            SIGNAL_CV.wait_for(&mut g, timeout);
        }
        std::mem::replace(&mut *g, false)
    }
}

/// Parts of the Windows shell (not added to the "recent apps" list).
pub fn is_shell_app(name: &str) -> bool {
    matches!(name, "explorer" | "searchhost" | "startmenuexperiencehost" | "shellexperiencehost" | "lockapp")
}
