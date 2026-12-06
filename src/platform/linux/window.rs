//! Apps and windows. On GNOME the PadNook extension lists and moves windows (Wayland included); on other
//! X11 desktops the EWMH hints do. Other Wayland desktops don't let apps see or move windows: there the
//! foreground app is unknown and window keys report that they are not available.
//! The "handle" of the Windows version is the window id here.

use super::{gnome, process, x11};
use crate::platform::{ForegroundApp, Placement, next_monitor_rect, normalize_app, snap_rect};
use crate::tr;
use crate::util::AResult;
use parking_lot::{Condvar, Mutex};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wb {
    Gnome,
    X11,
}

fn wb() -> AResult<Wb> {
    if gnome::available() {
        return Ok(Wb::Gnome);
    }
    if x11::is_x11() {
        return Ok(Wb::X11);
    }
    if gnome::is_gnome() {
        return Err(tr!("Per gestire le finestre su GNOME serve l'estensione di PadNook: esci e rientra nella sessione"));
    }
    Err(tr!("Su questo desktop PadNook non può gestire le finestre (serve GNOME o una sessione X11)"))
}

#[derive(Clone, Debug, Default)]
struct W {
    id: u64,
    pid: u32,
    class: String,
    title: String,
    frame: Option<(i32, i32, i32, i32)>,
    minimized: bool,
    maximized: bool,
}

impl W {
    fn app(&self) -> String {
        let n = process::cached_name(self.pid);
        if n.is_empty() { self.class.to_lowercase() } else { n }
    }
    fn matches(&self, target: &str) -> bool {
        self.app() == target || self.class.to_lowercase() == target
    }
}

fn from_json(v: &Value) -> W {
    let n = |k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0) as i32;
    let b = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    W {
        id: v.get("id").and_then(Value::as_u64).unwrap_or(0),
        pid: v.get("pid").and_then(Value::as_i64).unwrap_or(0).max(0) as u32,
        class: v.get("wmClass").and_then(Value::as_str).unwrap_or("").to_string(),
        title: v.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
        frame: Some((n("x"), n("y"), n("w"), n("h"))),
        minimized: b("minimized"),
        maximized: b("maximized"),
    }
}

/// Normal windows, the most recent / topmost first.
fn list(b: Wb) -> Vec<W> {
    let me = std::process::id();
    let mut v: Vec<W> = match b {
        Wb::Gnome => gnome::call("windows", json!({})).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default().iter().map(from_json).collect(),
        Wb::X11 => x11::windows()
            .into_iter()
            .map(|w| W {
                id: w.id as u64,
                pid: w.pid,
                class: String::new(),
                title: w.title,
                frame: None,
                minimized: x11::is_minimized(w.id),
                maximized: x11::is_maximized(w.id),
            })
            .collect(),
    };
    v.retain(|w| w.pid != me);
    v
}

fn focused(b: Wb) -> Option<W> {
    match b {
        Wb::Gnome => gnome::call("focus", json!({})).ok().filter(|v| !v.is_null()).map(|v| from_json(&v)),
        Wb::X11 => {
            let id = x11::active_window();
            (id != 0).then(|| W { id: id as u64, pid: x11::pid(id), class: String::new(), title: x11::title(id), frame: None, minimized: false, maximized: x11::is_maximized(id) })
        }
    }
}

fn frame_of(b: Wb, w: &W) -> AResult<(i32, i32, i32, i32)> {
    match (b, w.frame) {
        (Wb::Gnome, Some(f)) => Ok(f),
        _ => x11::frame(w.id as u32),
    }
}

// ---- Foreground app -----------------------------------------------------------------------------

static LAST: Mutex<Option<W>> = Mutex::new(None);

fn cached(h: isize) -> Option<W> {
    let g = LAST.lock();
    g.as_ref().filter(|w| w.id as isize == h).cloned()
}

pub fn foreground_handle() -> isize {
    let Ok(b) = wb() else { return 0 };
    let w = focused(b);
    let id = w.as_ref().map(|w| w.id as isize).unwrap_or(0);
    *LAST.lock() = w;
    id
}

pub fn window_title(h: isize) -> String {
    if h == 0 {
        return String::new();
    }
    if let Some(w) = cached(h) {
        return w.title;
    }
    match wb() {
        Ok(Wb::X11) => x11::title(h as u32),
        Ok(Wb::Gnome) => list(Wb::Gnome).into_iter().find(|w| w.id as isize == h).map(|w| w.title).unwrap_or_default(),
        Err(_) => String::new(),
    }
}

pub fn foreground_app(h: isize) -> Option<ForegroundApp> {
    if h == 0 {
        return None;
    }
    let w = cached(h).or_else(|| {
        let b = wb().ok()?;
        match b {
            Wb::X11 => Some(W { id: h as u64, pid: x11::pid(h as u32), title: x11::title(h as u32), ..Default::default() }),
            Wb::Gnome => list(b).into_iter().find(|w| w.id as isize == h),
        }
    })?;
    let exe = w.app();
    (!exe.is_empty()).then(|| ForegroundApp { exe, title: w.title })
}

pub fn windowed_apps() -> Vec<String> {
    let Ok(b) = wb() else { return Vec::new() };
    let mut seen = HashSet::new();
    let mut v: Vec<String> = list(b).iter().map(W::app).filter(|a| !a.is_empty() && seen.insert(a.clone())).collect();
    v.sort();
    v
}

/// Apps that are part of the desktop shell (not added to the "recent apps" list).
pub fn is_shell_app(name: &str) -> bool {
    matches!(
        name,
        "gnome-shell" | "plasmashell" | "kwin_x11" | "kwin_wayland" | "xfdesktop" | "xfce4-panel" | "cinnamon" | "nemo-desktop" | "mate-panel" | "caja" | "budgie-panel" | "lxpanel" | "pcmanfm"
    )
}

/// Waits for focus changes: the GNOME extension's signal, or _NET_ACTIVE_WINDOW on X11.
pub struct ForegroundWatcher {
    active: bool,
}

static CHANGED: Mutex<bool> = Mutex::new(false);
static SIGNAL: Condvar = Condvar::new();

fn notify_change() {
    *CHANGED.lock() = true;
    SIGNAL.notify_all();
}

fn watch_x11() -> bool {
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt, EventMask};
    let Ok((conn, screen)) = x11rb::connect(None) else { return false };
    let root = conn.setup().roots[screen].root;
    let Ok(atom) = conn.intern_atom(false, b"_NET_ACTIVE_WINDOW").map(|c| c.reply()) else { return false };
    let Ok(atom) = atom.map(|r| r.atom) else { return false };
    if conn.change_window_attributes(root, &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE)).is_err() || conn.flush().is_err() {
        return false;
    }
    std::thread::Builder::new()
        .name("x11-focus".into())
        .spawn(move || {
            while let Ok(ev) = conn.wait_for_event() {
                if let Event::PropertyNotify(p) = ev {
                    if p.atom == atom {
                        notify_change();
                    }
                }
            }
        })
        .is_ok()
}

impl ForegroundWatcher {
    pub fn new() -> Self {
        let active = match wb() {
            Ok(Wb::Gnome) => gnome::watch_focus(notify_change),
            Ok(Wb::X11) => watch_x11(),
            Err(_) => false,
        };
        Self { active }
    }
    pub fn active(&self) -> bool {
        self.active
    }
    /// True if the focus changed within the timeout.
    pub fn wait(&self, timeout: Duration) -> bool {
        if !self.active {
            std::thread::sleep(timeout.min(Duration::from_millis(250)));
            return false;
        }
        let mut c = CHANGED.lock();
        if !*c {
            SIGNAL.wait_for(&mut c, timeout);
        }
        std::mem::replace(&mut *c, false)
    }
}

// ---- Monitors -----------------------------------------------------------------------------------

struct Screen {
    name: String,
    bounds: (i32, i32, i32, i32),
    work: (i32, i32, i32, i32),
    primary: bool,
}

fn screens(b: Wb) -> Vec<Screen> {
    let mut v: Vec<Screen> = match b {
        Wb::Gnome => gnome::call("monitors", json!({}))
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|m| {
                let n = |k: &str| m.get(k).and_then(Value::as_i64).unwrap_or(0) as i32;
                Screen {
                    name: format!("Monitor {}", n("index") + 1),
                    bounds: (n("x"), n("y"), n("w"), n("h")),
                    work: (n("wx"), n("wy"), n("ww"), n("wh")),
                    primary: m.get("primary").and_then(Value::as_bool).unwrap_or(false),
                }
            })
            .collect(),
        Wb::X11 => x11::monitors().into_iter().map(|m| Screen { name: m.name, bounds: m.bounds, work: m.work, primary: m.primary }).collect(),
    };
    v.sort_by_key(|s| (s.bounds.0, s.bounds.1));
    v
}

fn screen_index_of(r: (i32, i32, i32, i32), list: &[Screen]) -> usize {
    let (cx, cy) = (r.0 + r.2 / 2, r.1 + r.3 / 2);
    list.iter()
        .position(|s| cx >= s.bounds.0 && cx < s.bounds.0 + s.bounds.2 && cy >= s.bounds.1 && cy < s.bounds.1 + s.bounds.3)
        .or_else(|| list.iter().position(|s| s.primary))
        .unwrap_or(0)
}

pub fn monitors() -> Vec<(usize, String, i32, i32, bool)> {
    let Ok(b) = wb() else { return Vec::new() };
    screens(b).into_iter().enumerate().map(|(i, s)| (i + 1, s.name, s.work.2, s.work.3, s.primary)).collect()
}

/// Bounds of the screens for screenshots: (all monitors, primary).
pub fn screen_rects() -> Option<((i32, i32, i32, i32), (i32, i32, i32, i32))> {
    let b = wb().ok()?;
    let list = screens(b);
    let first = list.first()?;
    let (mut l, mut t, mut r, mut bt) = (first.bounds.0, first.bounds.1, first.bounds.0 + first.bounds.2, first.bounds.1 + first.bounds.3);
    for s in &list {
        l = l.min(s.bounds.0);
        t = t.min(s.bounds.1);
        r = r.max(s.bounds.0 + s.bounds.2);
        bt = bt.max(s.bounds.1 + s.bounds.3);
    }
    let primary = list.iter().find(|s| s.primary).unwrap_or(first).bounds;
    Some(((l, t, r - l, bt - t), primary))
}

/// Frame of the focused window (for screenshots of the active window).
pub fn focused_frame() -> Option<(i32, i32, i32, i32)> {
    let b = wb().ok()?;
    let w = focused(b)?;
    frame_of(b, &w).ok()
}

// ---- Commands -----------------------------------------------------------------------------------

fn find(b: Wb, app: Option<&str>) -> Option<W> {
    match app.map(str::trim).filter(|a| !a.is_empty()) {
        None => focused(b),
        Some(a) => {
            let target = normalize_app(a);
            let mut all = list(b);
            // A visible window first.
            all.sort_by_key(|w| w.minimized);
            all.into_iter().find(|w| w.matches(&target))
        }
    }
}

fn op(b: Wb, w: &W, name: &str) -> AResult<()> {
    match b {
        Wb::Gnome => gnome::call_ok("window", json!({ "id": w.id, "op": name })),
        Wb::X11 => {
            let id = w.id as u32;
            match name {
                "maximize" => x11::command(id, "maximize"),
                "minimize" => x11::command(id, "minimize"),
                "close" => x11::command(id, "close"),
                "focus" => x11::command(id, "activate"),
                "topmost" => x11::command(id, "toggleAbove"),
                "restore" => {
                    if x11::is_minimized(id) {
                        x11::command(id, "activate")
                    } else {
                        x11::command(id, "unmaximize")
                    }
                }
                "toggleMax" => x11::command(id, if x11::is_maximized(id) { "unmaximize" } else { "maximize" }),
                _ => Err(tr!("Comando finestra non valido")),
            }
        }
    }
}

fn set_frame(b: Wb, w: &W, r: (i32, i32, i32, i32)) -> AResult<()> {
    match b {
        Wb::Gnome => gnome::call_ok("window", json!({ "id": w.id, "op": "frame", "x": r.0, "y": r.1, "w": r.2, "h": r.3 })),
        Wb::X11 => {
            if w.minimized {
                x11::command(w.id as u32, "activate")?;
            }
            x11::set_frame(w.id as u32, r)
        }
    }
}

pub fn current_placement(app: &str) -> Option<Placement> {
    if app.trim().is_empty() {
        return None;
    }
    let b = wb().ok()?;
    let w = find(b, Some(app))?;
    let f = frame_of(b, &w).ok()?;
    let list = screens(b);
    let i = screen_index_of(f, &list);
    let wa = list.get(i)?.work;
    Some(Placement { monitor: i as i32 + 1, x: f.0 - wa.0, y: f.1 - wa.1, w: Some(f.2), h: Some(f.3) })
}

/// What a launch key does when its app is already open. Returns true if it handled it.
pub fn handle_already_open(app: &str, mode: &str) -> bool {
    if mode != "focus" && mode != "close" {
        return false;
    }
    let Ok(b) = wb() else { return false };
    let target = normalize_app(app);
    let wins: Vec<W> = list(b).into_iter().filter(|w| w.matches(&target)).collect();
    if wins.is_empty() {
        return false;
    }
    if mode == "focus" {
        let w = wins.iter().find(|w| !w.minimized).unwrap_or(&wins[0]);
        return op(b, w, "focus").is_ok();
    }
    // Like closing each window: the app can still ask to save.
    for w in &wins {
        let _ = op(b, w, "close");
    }
    true
}

pub fn window_execute(command: &str, app: Option<&str>, launch: Option<&str>, region: Option<&str>, place: Option<Placement>) -> AResult<()> {
    let b = wb()?;
    let Some(w) = find(b, app) else {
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
    match command {
        "maximize" | "minimize" | "restore" | "toggleMax" | "close" | "focus" | "topmost" => op(b, &w, command),
        "nextMonitor" => {
            let list = screens(b);
            if list.len() < 2 {
                return Err(tr!("C'è un solo schermo"));
            }
            let f = frame_of(b, &w)?;
            let i = screen_index_of(f, &list);
            let next = &list[(i + 1) % list.len()];
            if w.maximized {
                // A maximized window stays maximized on the other screen.
                set_frame(b, &w, next.work)?;
                return op(b, &w, "maximize");
            }
            set_frame(b, &w, next_monitor_rect(f, list[i].work, next.work))
        }
        "snap" => {
            let f = frame_of(b, &w)?;
            let list = screens(b);
            let wa = list.get(screen_index_of(f, &list)).map(|s| s.work).ok_or_else(|| tr!("Nessuna finestra attiva"))?;
            let r = snap_rect(region.unwrap_or("left"), wa, f).ok_or_else(|| tr!("Posizione non valida"))?;
            set_frame(b, &w, r)
        }
        "move" => {
            let p = place.unwrap_or(Placement { monitor: 0, x: 0, y: 0, w: None, h: None });
            let list = screens(b);
            if p.monitor as usize > list.len() {
                return Err(tr!("Lo schermo {0} non è collegato", p.monitor));
            }
            let cur = frame_of(b, &w)?;
            let wa = if p.monitor >= 1 { list[p.monitor as usize - 1].work } else { list[screen_index_of(cur, &list)].work };
            let width = p.w.filter(|v| *v > 0).unwrap_or(cur.2);
            let height = p.h.filter(|v| *v > 0).unwrap_or(cur.3);
            set_frame(b, &w, (wa.0 + p.x, wa.1 + p.y, width, height))
        }
        _ => Err(tr!("Comando finestra non valido")),
    }
}

/// Pids of the apps that have a window, for the editor's process list.
pub fn apps_with_windows() -> Vec<(String, u32, String)> {
    let Ok(b) = wb() else { return Vec::new() };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for w in list(b) {
        let a = w.app();
        if !a.is_empty() && seen.insert(a.clone()) {
            out.push((a, w.pid, w.title));
        }
    }
    out
}
