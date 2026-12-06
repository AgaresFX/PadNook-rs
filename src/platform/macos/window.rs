//! Apps and windows on macOS. Apps are named after their bundle ("google chrome", "finder"); windows are
//! moved and resized with the Accessibility API (needs the Accessibility permission). The "handle" of
//! the Windows version is the pid of the frontmost app here.

use super::ffi::*;
use super::input::{ensure_trusted, is_trusted};
use crate::platform::{ForegroundApp, Placement, next_monitor_rect, normalize_app, snap_rect};
use crate::tr;
use crate::util::AResult;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::LazyLock;
use std::time::Duration;

const HIDDEN: &[&str] = &[
    "dock",
    "windowserver",
    "systemuiserver",
    "controlcenter",
    "notificationcenter",
    "loginwindow",
    "spotlight",
    "textinputmenuagent",
    "padnook",
    "window manager",
    "universalaccessauthwarn",
    "wallpaper",
];

// ---- Window list (CoreGraphics, no permission needed) -------------------------------------------

struct WinInfo {
    pid: i32,
    layer: i64,
    bounds: CGRect,
    number: i64,
}

fn windows(on_screen_only: bool) -> Vec<WinInfo> {
    // kCGWindowListOptionOnScreenOnly = 1, kCGWindowListExcludeDesktopElements = 16
    let arr = Cf(unsafe { CGWindowListCopyWindowInfo(if on_screen_only { 1 | 16 } else { 16 }, 0) });
    let mut list = Vec::new();
    if arr.is_null() {
        return list;
    }
    let n = unsafe { CFArrayGetCount(arr.0) };
    for i in 0..n {
        let d = unsafe { CFArrayGetValueAtIndex(arr.0, i) };
        let b = dict_get(d, "kCGWindowBounds");
        list.push(WinInfo {
            pid: cf_i64(dict_get(d, "kCGWindowOwnerPID")).unwrap_or(0) as i32,
            layer: cf_i64(dict_get(d, "kCGWindowLayer")).unwrap_or(0),
            bounds: CGRect::new(cf_f64(dict_get(b, "X")), cf_f64(dict_get(b, "Y")), cf_f64(dict_get(b, "Width")), cf_f64(dict_get(b, "Height"))),
            number: cf_i64(dict_get(d, "kCGWindowNumber")).unwrap_or(0),
        });
    }
    list
}

fn normal(w: &WinInfo) -> bool {
    w.layer == 0 && w.bounds.size.width >= 50.0 && w.bounds.size.height >= 50.0
}

/// Running apps that have normal windows: (name, pid), frontmost first.
pub fn apps_with_windows() -> Vec<(String, i32)> {
    let me = std::process::id() as i32;
    let mut seen = HashSet::new();
    let mut list = Vec::new();
    for w in windows(false) {
        if !normal(&w) || w.pid == me {
            continue;
        }
        let name = name_of_pid(w.pid);
        if name.is_empty() || HIDDEN.contains(&name.as_str()) || !seen.insert(name.clone()) {
            continue;
        }
        list.push((name, w.pid));
    }
    list
}

/// Running app processes (top-level .app bundles): (name, pid, bundle path).
pub fn running_apps() -> Vec<(String, i32, String)> {
    let mut seen = HashSet::new();
    let mut list = Vec::new();
    for pid in all_pids() {
        let Some(path) = path_of_pid(pid) else { continue };
        let Some(bundle) = bundle_of(&path) else { continue };
        // Helpers live inside another app's bundle (…/Foo.app/Contents/Frameworks/Bar.app).
        if bundle[..bundle.len() - 4].contains(".app/") {
            continue;
        }
        let name = app_name_of(&path);
        if HIDDEN.contains(&name.as_str()) || !seen.insert(name.clone()) {
            continue;
        }
        list.push((name, pid, bundle));
    }
    list
}

fn pid_of(app: &str) -> Option<i32> {
    let target = normalize_app(app);
    if target.is_empty() {
        return None;
    }
    apps_with_windows()
        .into_iter()
        .find(|(n, _)| *n == target)
        .map(|(_, p)| p)
        .or_else(|| running_apps().into_iter().find(|(n, _, _)| *n == target).map(|(_, p, _)| p))
}

fn front_pid() -> i32 {
    let pid = pool(|| {
        let ws = send(class("NSWorkspace"), "sharedWorkspace");
        let app = send(ws, "frontmostApplication");
        if app.is_null() { 0 } else { msg!(app, "processIdentifier"; i32) }
    });
    if pid > 0 {
        return pid;
    }
    // Fallback: the owner of the topmost normal window.
    windows(true).into_iter().find(normal).map(|w| w.pid).unwrap_or(0)
}

// ---- Foreground app -----------------------------------------------------------------------------

pub fn foreground_handle() -> isize {
    front_pid() as isize
}

pub fn window_title(h: isize) -> String {
    focused_window_title(h as i32).unwrap_or_default()
}

pub fn foreground_app(h: isize) -> Option<ForegroundApp> {
    let pid = h as i32;
    if pid <= 0 {
        return None;
    }
    let name = name_of_pid(pid);
    (!name.is_empty()).then(|| ForegroundApp { exe: name, title: window_title(h) })
}

pub fn windowed_apps() -> Vec<String> {
    let mut v: Vec<String> = apps_with_windows().into_iter().map(|(n, _)| n).collect();
    v.sort();
    v
}

/// Apps that are part of the system shell (not added to the "recent apps" list).
pub fn is_shell_app(name: &str) -> bool {
    matches!(name, "finder" | "dock" | "loginwindow" | "spotlight" | "systemuiserver" | "controlcenter" | "notificationcenter")
}

/// The frontmost app is polled (cheap): there is no event to wait for outside the AppKit main thread.
pub struct ForegroundWatcher;

impl ForegroundWatcher {
    pub fn new() -> Self {
        Self
    }
    pub fn active(&self) -> bool {
        false
    }
    pub fn wait(&self, timeout: Duration) -> bool {
        std::thread::sleep(timeout.min(Duration::from_millis(250)));
        false
    }
}

// ---- Accessibility helpers ----------------------------------------------------------------------

fn attr(el: CFRef, name: &str) -> Cf {
    let a = Cf(cfstr(name));
    let mut v: CFRef = std::ptr::null();
    if unsafe { AXUIElementCopyAttributeValue(el, a.0, &mut v) } != 0 {
        return Cf(std::ptr::null());
    }
    Cf(v)
}

fn set_attr(el: CFRef, name: &str, value: CFRef) -> bool {
    let a = Cf(cfstr(name));
    unsafe { AXUIElementSetAttributeValue(el, a.0, value) == 0 }
}

fn perform(el: CFRef, action: &str) -> bool {
    let a = Cf(cfstr(action));
    unsafe { AXUIElementPerformAction(el, a.0) == 0 }
}

fn bool_attr(el: CFRef, name: &str) -> bool {
    let v = attr(el, name);
    cf_bool(v.0)
}

fn focused_window_title(pid: i32) -> Option<String> {
    if pid <= 0 || !is_trusted() {
        return None;
    }
    let app = Cf(unsafe { AXUIElementCreateApplication(pid) });
    if app.is_null() {
        return None;
    }
    let win = attr(app.0, "AXFocusedWindow");
    if win.is_null() {
        return None;
    }
    let t = attr(win.0, "AXTitle");
    from_cfstr(t.0)
}

/// The window to act on: the focused or first window of the app, or of the frontmost app.
fn find_window(app: Option<&str>) -> (Cf, i32) {
    let pid = match app.filter(|a| !a.trim().is_empty()) {
        None => front_pid(),
        Some(a) => pid_of(a).unwrap_or(0),
    };
    if pid <= 0 {
        return (Cf(std::ptr::null()), 0);
    }
    let el = Cf(unsafe { AXUIElementCreateApplication(pid) });
    if el.is_null() {
        return (Cf(std::ptr::null()), pid);
    }
    for a in ["AXFocusedWindow", "AXMainWindow"] {
        let w = attr(el.0, a);
        if !w.is_null() {
            return (w, pid);
        }
    }
    let wins = attr(el.0, "AXWindows");
    if !wins.is_null() && unsafe { CFArrayGetCount(wins.0) } > 0 {
        let w = unsafe { CFRetain(CFArrayGetValueAtIndex(wins.0, 0)) };
        return (Cf(w), pid);
    }
    (Cf(std::ptr::null()), pid)
}

fn frame(win: CFRef) -> CGRect {
    let mut p = CGPoint::default();
    let mut s = CGSize::default();
    let pv = attr(win, "AXPosition");
    if !pv.is_null() {
        unsafe { AXValueGetValue(pv.0, AX_POINT, &mut p as *mut _ as *mut c_void) };
    }
    let sv = attr(win, "AXSize");
    if !sv.is_null() {
        unsafe { AXValueGetValue(sv.0, AX_SIZE, &mut s as *mut _ as *mut c_void) };
    }
    CGRect { origin: p, size: s }
}

fn set_frame(win: CFRef, r: CGRect) {
    let pv = Cf(unsafe { AXValueCreate(AX_POINT, &r.origin as *const _ as *const c_void) });
    let sv = Cf(unsafe { AXValueCreate(AX_SIZE, &r.size as *const _ as *const c_void) });
    // Size, position, size again: macOS may clamp the size to the screen the window is still on.
    set_attr(win, "AXSize", sv.0);
    set_attr(win, "AXPosition", pv.0);
    set_attr(win, "AXSize", sv.0);
}

// ---- Screens ------------------------------------------------------------------------------------

struct Screen {
    name: String,
    frame: CGRect,
    work: CGRect,
    primary: bool,
}

/// Screens left to right, in top-left coordinates (the same as the Accessibility API).
fn screens() -> Vec<Screen> {
    pool(|| {
        let arr = send(class("NSScreen"), "screens");
        if arr.is_null() {
            return Vec::new();
        }
        let n = msg!(arr, "count"; usize);
        let mut raw = Vec::new();
        for i in 0..n {
            let s = msg!(arr, "objectAtIndex:", i => usize; Id);
            let name = from_nsstring(send(s, "localizedName")).unwrap_or_else(|| format!("Display {}", i + 1));
            raw.push((name, send_rect(s, "frame"), send_rect(s, "visibleFrame")));
        }
        let Some(main_h) = raw.first().map(|r| r.1.size.height) else { return Vec::new() };
        // screens[0] holds the menu bar: its bottom-left corner is the origin of the AppKit coordinates.
        let flip = |r: CGRect| CGRect::new(r.origin.x, main_h - (r.origin.y + r.size.height), r.size.width, r.size.height);
        let mut list: Vec<Screen> =
            raw.into_iter().enumerate().map(|(i, (name, f, w))| Screen { name, frame: flip(f), work: flip(w), primary: i == 0 }).collect();
        list.sort_by(|a, b| (a.frame.origin.x, a.frame.origin.y).partial_cmp(&(b.frame.origin.x, b.frame.origin.y)).unwrap_or(std::cmp::Ordering::Equal));
        list
    })
}

fn screen_index_of(r: CGRect, list: &[Screen]) -> usize {
    let (cx, cy) = (r.origin.x + r.size.width / 2.0, r.origin.y + r.size.height / 2.0);
    list.iter()
        .position(|s| cx >= s.frame.origin.x && cx < s.frame.origin.x + s.frame.size.width && cy >= s.frame.origin.y && cy < s.frame.origin.y + s.frame.size.height)
        .or_else(|| list.iter().position(|s| s.primary))
        .unwrap_or(0)
}

pub fn monitors() -> Vec<(usize, String, i32, i32, bool)> {
    screens().into_iter().enumerate().map(|(i, s)| (i + 1, s.name, s.work.size.width as i32, s.work.size.height as i32, s.primary)).collect()
}

pub fn current_placement(app: &str) -> Option<Placement> {
    if app.trim().is_empty() || !is_trusted() {
        return None;
    }
    let (win, _) = find_window(Some(app));
    if win.is_null() {
        return None;
    }
    let b = frame(win.0);
    let list = screens();
    let i = screen_index_of(b, &list);
    let wa = list.get(i)?.work;
    Some(Placement {
        monitor: i as i32 + 1,
        x: (b.origin.x - wa.origin.x) as i32,
        y: (b.origin.y - wa.origin.y) as i32,
        w: Some(b.size.width as i32),
        h: Some(b.size.height as i32),
    })
}

// ---- Commands -----------------------------------------------------------------------------------

// Frames before "maximize", to restore them (key: pid + title).
static SAVED: LazyLock<Mutex<HashMap<String, CGRect>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn key_of(pid: i32, win: CFRef) -> String {
    let t = attr(win, "AXTitle");
    format!("{pid}|{}", from_cfstr(t.0).unwrap_or_default())
}

fn activate(pid: i32) {
    if let Some(bundle) = path_of_pid(pid).and_then(|p| bundle_of(&p)) {
        let _ = crate::platform::unix::spawn("/usr/bin/open", &["-a", &bundle]);
        return;
    }
    pool(|| {
        let ra = msg!(class("NSRunningApplication"), "runningApplicationWithProcessIdentifier:", pid => i32; Id);
        if !ra.is_null() {
            msg!(ra, "activateWithOptions:", 2usize => usize; bool); // ignoring other apps
        }
    });
}

/// What a launch key does when its app is already open. Returns true if it handled it.
pub fn handle_already_open(app: &str, mode: &str) -> bool {
    let Some(pid) = pid_of(app) else { return false };
    match mode {
        "focus" => {
            activate(pid);
            true
        }
        "close" => {
            // Like ⌘Q: the app can still ask to save.
            pool(|| {
                let ra = msg!(class("NSRunningApplication"), "runningApplicationWithProcessIdentifier:", pid => i32; Id);
                if !ra.is_null() {
                    msg!(ra, "terminate"; bool);
                }
            });
            true
        }
        _ => false,
    }
}

pub fn window_execute(command: &str, app: Option<&str>, launch: Option<&str>, region: Option<&str>, place: Option<Placement>) -> AResult<()> {
    ensure_trusted()?;
    let (win, pid) = find_window(app);
    if win.is_null() {
        if command == "focus" && pid > 0 {
            activate(pid);
            return Ok(());
        }
        if command == "focus" {
            if let Some(l) = launch.filter(|l| !l.trim().is_empty()) {
                return super::system::launch(&crate::util::expand_env(l.trim().trim_matches('"')), None, None);
            }
        }
        return Err(match app.filter(|a| !a.trim().is_empty()) {
            None => tr!("Nessuna finestra attiva"),
            Some(a) => tr!("Nessuna finestra aperta di «{0}»", a),
        });
    }
    let w = win.0;
    match command {
        "maximize" => maximize(w, pid),
        "minimize" => {
            set_attr(w, "AXMinimized", unsafe { kCFBooleanTrue });
        }
        "restore" => restore(w, pid),
        "toggleMax" => {
            let b = frame(w);
            let list = screens();
            let wa = list.get(screen_index_of(b, &list)).map(|s| s.work).unwrap_or(b);
            if (b.size.width - wa.size.width).abs() < 20.0 && (b.size.height - wa.size.height).abs() < 20.0 {
                restore(w, pid)
            } else {
                maximize(w, pid)
            }
        }
        "close" => {
            let btn = attr(w, "AXCloseButton");
            if btn.is_null() {
                return Err(tr!("Questa finestra non si può chiudere"));
            }
            perform(btn.0, "AXPress");
        }
        "focus" => {
            if bool_attr(w, "AXMinimized") {
                set_attr(w, "AXMinimized", unsafe { kCFBooleanFalse });
            }
            activate(pid);
            perform(w, "AXRaise");
        }
        "topmost" => return Err(tr!("«Sempre in primo piano» non è disponibile su Mac")),
        "nextMonitor" => {
            unminimize(w);
            let list = screens();
            if list.len() < 2 {
                return Err(tr!("C'è un solo schermo"));
            }
            let b = frame(w);
            let i = screen_index_of(b, &list);
            let r = next_monitor_rect(b.xywh(), list[i].work.xywh(), list[(i + 1) % list.len()].work.xywh());
            set_frame(w, CGRect::from_xywh(r));
        }
        "snap" => {
            unminimize(w);
            let b = frame(w);
            let list = screens();
            let wa = list.get(screen_index_of(b, &list)).map(|s| s.work).ok_or_else(|| tr!("Nessuna finestra attiva"))?;
            let r = snap_rect(region.unwrap_or("left"), wa.xywh(), b.xywh()).ok_or_else(|| tr!("Posizione non valida"))?;
            set_frame(w, CGRect::from_xywh(r));
        }
        "move" => {
            unminimize(w);
            let p = place.unwrap_or(Placement { monitor: 0, x: 0, y: 0, w: None, h: None });
            let list = screens();
            if p.monitor as usize > list.len() {
                return Err(tr!("Lo schermo {0} non è collegato", p.monitor));
            }
            let cur = frame(w);
            let wa = if p.monitor >= 1 { list[p.monitor as usize - 1].work } else { list[screen_index_of(cur, &list)].work };
            let width = p.w.filter(|v| *v > 0).map(|v| v as f64).unwrap_or(cur.size.width);
            let height = p.h.filter(|v| *v > 0).map(|v| v as f64).unwrap_or(cur.size.height);
            set_frame(w, CGRect::new(wa.origin.x + p.x as f64, wa.origin.y + p.y as f64, width, height));
        }
        _ => return Err(tr!("Comando finestra non valido")),
    }
    Ok(())
}

fn unminimize(w: CFRef) {
    if bool_attr(w, "AXMinimized") {
        set_attr(w, "AXMinimized", unsafe { kCFBooleanFalse });
    }
    // Full screen windows live in their own Space and can't be moved.
    if bool_attr(w, "AXFullScreen") {
        set_attr(w, "AXFullScreen", unsafe { kCFBooleanFalse });
    }
}

fn maximize(w: CFRef, pid: i32) {
    unminimize(w);
    let b = frame(w);
    SAVED.lock().insert(key_of(pid, w), b);
    let list = screens();
    if let Some(s) = list.get(screen_index_of(b, &list)) {
        set_frame(w, s.work);
    }
}

fn restore(w: CFRef, pid: i32) {
    if bool_attr(w, "AXMinimized") {
        set_attr(w, "AXMinimized", unsafe { kCFBooleanFalse });
        return;
    }
    if let Some(r) = SAVED.lock().remove(&key_of(pid, w)) {
        set_frame(w, r);
    }
}

/// Window number of the frontmost app's top window (for screencapture -l).
pub fn front_window_number() -> Option<i64> {
    let pid = front_pid();
    windows(true).into_iter().find(|w| w.pid == pid && w.layer == 0).map(|w| w.number)
}
