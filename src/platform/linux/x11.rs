//! X11 sessions without the GNOME extension (Linux Mint, Xfce, KDE on X11…): input through XTest,
//! windows through the EWMH hints every common window manager supports, screenshots with GetImage.

use crate::tr;
use crate::util::AResult;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::time::Duration;
use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, ImageFormat, Window};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// True in an X11 session (or when only DISPLAY is set).
pub fn is_x11() -> bool {
    match std::env::var("XDG_SESSION_TYPE").ok().as_deref() {
        Some("x11") => true,
        Some("wayland") => false,
        _ => std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_some(),
    }
}

struct X {
    conn: RustConnection,
    root: Window,
    atoms: HashMap<&'static str, u32>,
}

static X: Mutex<Option<X>> = Mutex::new(None);

fn err<E: std::fmt::Display>(e: E) -> String {
    crate::log_error!("X11: {e}");
    tr!("Errore del server grafico X11")
}

/// Runs f with the (shared) X connection; reconnects once after an error.
fn with<T>(f: impl Fn(&mut X) -> Result<T, String>) -> AResult<T> {
    let mut g = X.lock();
    for attempt in 0..2 {
        if g.is_none() {
            let (conn, screen) = x11rb::connect(None).map_err(err)?;
            let root = conn.setup().roots[screen].root;
            *g = Some(X { conn, root, atoms: HashMap::new() });
        }
        let x = g.as_mut().unwrap();
        match f(x) {
            Ok(v) => return Ok(v),
            Err(e) if attempt == 0 && e.starts_with("conn:") => *g = None,
            Err(e) => return Err(e.trim_start_matches("conn:").to_string()),
        }
    }
    Err(tr!("Errore del server grafico X11"))
}

fn cerr<E: std::fmt::Display>(e: E) -> String {
    crate::log_error!("X11 connection: {e}");
    "conn:".to_string() + &tr!("Errore del server grafico X11")
}

impl X {
    fn atom(&mut self, name: &'static str) -> Result<u32, String> {
        if let Some(a) = self.atoms.get(name) {
            return Ok(*a);
        }
        let a = self.conn.intern_atom(false, name.as_bytes()).map_err(cerr)?.reply().map_err(cerr)?.atom;
        self.atoms.insert(name, a);
        Ok(a)
    }

    fn prop32(&mut self, win: Window, name: &'static str) -> Result<Vec<u32>, String> {
        let a = self.atom(name)?;
        let r = self.conn.get_property(false, win, a, AtomEnum::ANY, 0, 4096).map_err(cerr)?.reply().map_err(cerr)?;
        Ok(r.value32().map(|v| v.collect()).unwrap_or_default())
    }

    fn prop_string(&mut self, win: Window, name: &'static str) -> Result<String, String> {
        let a = self.atom(name)?;
        let r = self.conn.get_property(false, win, a, AtomEnum::ANY, 0, 4096).map_err(cerr)?.reply().map_err(cerr)?;
        Ok(String::from_utf8_lossy(&r.value).trim_end_matches('\0').to_string())
    }

    fn message(&mut self, win: Window, kind: &'static str, data: [u32; 5]) -> Result<(), String> {
        let a = self.atom(kind)?;
        let ev = ClientMessageEvent::new(32, win, a, data);
        self.conn
            .send_event(false, self.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev)
            .map_err(cerr)?;
        self.conn.flush().map_err(cerr)
    }

    fn fake(&mut self, kind: u8, detail: u8, x: i16, y: i16) -> Result<(), String> {
        self.conn.xtest_fake_input(kind, detail, 0, self.root, x, y, 0).map_err(cerr)?;
        Ok(())
    }

    fn title(&mut self, win: Window) -> String {
        let t = self.prop_string(win, "_NET_WM_NAME").unwrap_or_default();
        if t.is_empty() { self.prop_string(win, "WM_NAME").unwrap_or_default() } else { t }
    }

    fn pid(&mut self, win: Window) -> u32 {
        self.prop32(win, "_NET_WM_PID").ok().and_then(|v| v.first().copied()).unwrap_or(0)
    }

    fn states(&mut self, win: Window) -> Vec<u32> {
        self.prop32(win, "_NET_WM_STATE").unwrap_or_default()
    }

    fn has_state(&mut self, win: Window, name: &'static str) -> bool {
        let a = self.atom(name).unwrap_or(0);
        self.states(win).contains(&a)
    }

    fn is_normal(&mut self, win: Window) -> bool {
        let types = self.prop32(win, "_NET_WM_WINDOW_TYPE").unwrap_or_default();
        let normal = self.atom("_NET_WM_WINDOW_TYPE_NORMAL").unwrap_or(0);
        let dialog = self.atom("_NET_WM_WINDOW_TYPE_DIALOG").unwrap_or(0);
        (types.is_empty() || types.contains(&normal) || types.contains(&dialog)) && !self.has_state(win, "_NET_WM_STATE_SKIP_TASKBAR")
    }

    /// Visible frame of a window (client area plus decorations) in root coordinates.
    fn frame(&mut self, win: Window) -> Result<(i32, i32, i32, i32), String> {
        let g = self.conn.get_geometry(win).map_err(cerr)?.reply().map_err(|_| tr!("Finestra non trovata"))?;
        let t = self.conn.translate_coordinates(win, self.root, 0, 0).map_err(cerr)?.reply().map_err(|_| tr!("Finestra non trovata"))?;
        let e = self.prop32(win, "_NET_FRAME_EXTENTS").unwrap_or_default();
        let (l, r, top, b) = if e.len() == 4 { (e[0] as i32, e[1] as i32, e[2] as i32, e[3] as i32) } else { (0, 0, 0, 0) };
        Ok((t.dst_x as i32 - l, t.dst_y as i32 - top, g.width as i32 + l + r, g.height as i32 + top + b))
    }
}

// ---- Windows ------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Win {
    pub id: u32,
    pub pid: u32,
    pub title: String,
}

pub fn active_window() -> u32 {
    with(|x| {
        let root = x.root;
        Ok(x.prop32(root, "_NET_ACTIVE_WINDOW")?.first().copied().unwrap_or(0))
    })
    .unwrap_or(0)
}

pub fn title(win: u32) -> String {
    with(|x| Ok(x.title(win))).unwrap_or_default()
}

pub fn pid(win: u32) -> u32 {
    with(|x| Ok(x.pid(win))).unwrap_or(0)
}

/// Normal windows, topmost first.
pub fn windows() -> Vec<Win> {
    with(|x| {
        let root = x.root;
        let mut ids = x.prop32(root, "_NET_CLIENT_LIST_STACKING")?;
        if ids.is_empty() {
            ids = x.prop32(root, "_NET_CLIENT_LIST")?;
        }
        ids.reverse();
        let mut list = Vec::new();
        for id in ids {
            if x.is_normal(id) {
                let (pid, title) = (x.pid(id), x.title(id));
                list.push(Win { id, pid, title });
            }
        }
        Ok(list)
    })
    .unwrap_or_default()
}

pub fn frame(win: u32) -> AResult<(i32, i32, i32, i32)> {
    with(|x| x.frame(win))
}

pub fn is_maximized(win: u32) -> bool {
    with(|x| Ok(x.has_state(win, "_NET_WM_STATE_MAXIMIZED_VERT") && x.has_state(win, "_NET_WM_STATE_MAXIMIZED_HORZ"))).unwrap_or(false)
}

fn set_maximized(x: &mut X, win: u32, on: bool) -> Result<(), String> {
    let v = x.atom("_NET_WM_STATE_MAXIMIZED_VERT")?;
    let h = x.atom("_NET_WM_STATE_MAXIMIZED_HORZ")?;
    x.message(win, "_NET_WM_STATE", [on as u32, v, h, 2, 0])
}

pub fn command(win: u32, op: &str) -> AResult<()> {
    with(|x| {
        match op {
            "maximize" => set_maximized(x, win, true),
            "unmaximize" => set_maximized(x, win, false),
            "minimize" => x.message(win, "WM_CHANGE_STATE", [3, 0, 0, 0, 0]),
            "activate" => x.message(win, "_NET_ACTIVE_WINDOW", [2, 0, 0, 0, 0]),
            "close" => x.message(win, "_NET_CLOSE_WINDOW", [0, 2, 0, 0, 0]),
            "toggleAbove" => {
                let above = x.atom("_NET_WM_STATE_ABOVE")?;
                x.message(win, "_NET_WM_STATE", [2, above, 0, 2, 0])
            }
            _ => Err(tr!("Comando finestra non valido")),
        }
    })
}

pub fn is_minimized(win: u32) -> bool {
    with(|x| Ok(x.has_state(win, "_NET_WM_STATE_HIDDEN"))).unwrap_or(false)
}

/// Moves and resizes the visible frame of a window to r (x, y, w, h).
pub fn set_frame(win: u32, r: (i32, i32, i32, i32)) -> AResult<()> {
    with(|x| {
        if x.has_state(win, "_NET_WM_STATE_MAXIMIZED_VERT") || x.has_state(win, "_NET_WM_STATE_MAXIMIZED_HORZ") {
            set_maximized(x, win, false)?;
        }
        let e = x.prop32(win, "_NET_FRAME_EXTENTS").unwrap_or_default();
        let (l, rr, t, b) = if e.len() == 4 { (e[0] as i32, e[1] as i32, e[2] as i32, e[3] as i32) } else { (0, 0, 0, 0) };
        // StaticGravity: x/y are the client area's position.
        let flags = 10 | (0b1111 << 8) | (2 << 12);
        x.message(win, "_NET_MOVERESIZE_WINDOW", [flags, (r.0 + l) as u32, (r.1 + t) as u32, (r.2 - l - rr).max(1) as u32, (r.3 - t - b).max(1) as u32])
    })
}

// ---- Monitors -----------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Monitor {
    pub name: String,
    pub bounds: (i32, i32, i32, i32),
    pub work: (i32, i32, i32, i32),
    pub primary: bool,
}

pub fn monitors() -> Vec<Monitor> {
    with(|x| {
        let root = x.root;
        let wa = x.prop32(root, "_NET_WORKAREA").unwrap_or_default();
        let desk = (wa.first().copied().unwrap_or(0) as i32, wa.get(1).copied().unwrap_or(0) as i32, wa.get(2).copied().unwrap_or(u32::MAX >> 1) as i32, wa.get(3).copied().unwrap_or(u32::MAX >> 1) as i32);
        let reply = x.conn.randr_get_monitors(root, true).map_err(cerr)?.reply();
        let mut list = Vec::new();
        if let Ok(r) = reply {
            for m in r.monitors {
                let name = x.conn.get_atom_name(m.name).ok().and_then(|c| c.reply().ok()).map(|n| String::from_utf8_lossy(&n.name).to_string()).unwrap_or_default();
                let b = (m.x as i32, m.y as i32, m.width as i32, m.height as i32);
                // The work area is one rectangle for the whole desktop: clip it to the monitor.
                let l = b.0.max(desk.0);
                let t = b.1.max(desk.1);
                let r2 = (b.0 + b.2).min(desk.0 + desk.2);
                let b2 = (b.1 + b.3).min(desk.1 + desk.3);
                let work = if r2 > l && b2 > t { (l, t, r2 - l, b2 - t) } else { b };
                list.push(Monitor { name, bounds: b, work, primary: m.primary });
            }
        }
        if list.is_empty() {
            let s = &x.conn.setup().roots[0];
            let b = (0, 0, s.width_in_pixels as i32, s.height_in_pixels as i32);
            list.push(Monitor { name: "Screen".into(), bounds: b, work: b, primary: true });
        }
        list.sort_by_key(|m| (m.bounds.0, m.bounds.1));
        Ok(list)
    })
    .unwrap_or_default()
}

// ---- Desktops -----------------------------------------------------------------------------------

pub fn switch_desktop(delta: i32) -> AResult<()> {
    with(|x| {
        let root = x.root;
        let n = x.prop32(root, "_NET_NUMBER_OF_DESKTOPS")?.first().copied().unwrap_or(1).max(1) as i32;
        let cur = x.prop32(root, "_NET_CURRENT_DESKTOP")?.first().copied().unwrap_or(0) as i32;
        let next = (cur + delta).rem_euclid(n);
        x.message(root, "_NET_CURRENT_DESKTOP", [next as u32, 0, 0, 0, 0])
    })
}

pub fn toggle_show_desktop() -> AResult<()> {
    with(|x| {
        let root = x.root;
        let on = x.prop32(root, "_NET_SHOWING_DESKTOP")?.first().copied().unwrap_or(0);
        x.message(root, "_NET_SHOWING_DESKTOP", [(on == 0) as u32, 0, 0, 0, 0])
    })
}

// ---- Input --------------------------------------------------------------------------------------

const KEY_PRESS: u8 = 2;
const KEY_RELEASE: u8 = 3;
const BUTTON_PRESS: u8 = 4;
const BUTTON_RELEASE: u8 = 5;
const MOTION: u8 = 6;

/// Presses (down = true) or releases an evdev key.
pub fn key(code: u16, down: bool) -> AResult<()> {
    with(|x| {
        x.fake(if down { KEY_PRESS } else { KEY_RELEASE }, (code + 8).min(255) as u8, 0, 0)?;
        x.conn.flush().map_err(cerr)
    })
}

/// Types text whatever the layout: characters the layout has are typed with their key (and Shift),
/// the others through a spare key code temporarily mapped to the character.
pub fn type_text(text: &str) -> AResult<()> {
    with(|x| {
        let setup = x.conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = x.conn.get_keyboard_mapping(min, max - min + 1).map_err(cerr)?.reply().map_err(cerr)?;
        let per = map.keysyms_per_keycode as usize;
        let mut lookup: HashMap<u32, (u8, bool)> = HashMap::new();
        let mut spare: Option<u8> = None;
        for (i, syms) in map.keysyms.chunks(per).enumerate() {
            let code = min + i as u8;
            if syms.iter().all(|s| *s == 0) {
                spare.get_or_insert(code);
                continue;
            }
            for (level, s) in syms.iter().take(2).enumerate() {
                if *s != 0 {
                    lookup.entry(*s).or_insert((code, level == 1));
                }
            }
        }
        let shift = 42 + 8;
        let mut remapped = false;
        for ch in text.chars() {
            if ch == '\r' {
                continue;
            }
            let sym = keysym(ch);
            let (code, with_shift) = match lookup.get(&sym) {
                Some(c) => *c,
                None => {
                    let Some(sp) = spare else { return Err(tr!("Impossibile scrivere il carattere «{0}»", ch)) };
                    let syms = vec![sym; per];
                    x.conn.change_keyboard_mapping(1, sp, per as u8, &syms).map_err(cerr)?;
                    x.conn.sync().map_err(cerr)?;
                    std::thread::sleep(Duration::from_millis(8)); // let the apps see the new mapping
                    remapped = true;
                    (sp, false)
                }
            };
            if with_shift {
                x.fake(KEY_PRESS, shift, 0, 0)?;
            }
            x.fake(KEY_PRESS, code, 0, 0)?;
            x.fake(KEY_RELEASE, code, 0, 0)?;
            if with_shift {
                x.fake(KEY_RELEASE, shift, 0, 0)?;
            }
            x.conn.sync().map_err(cerr)?;
        }
        if let (true, Some(sp)) = (remapped, spare) {
            std::thread::sleep(Duration::from_millis(30));
            x.conn.change_keyboard_mapping(1, sp, per as u8, &vec![0; per]).map_err(cerr)?;
            x.conn.flush().map_err(cerr)?;
        }
        Ok(())
    })
}

/// X keysym of a character.
fn keysym(ch: char) -> u32 {
    let cp = ch as u32;
    match ch {
        '\n' => 0xff0d,
        '\t' => 0xff09,
        _ if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) => cp,
        _ => 0x0100_0000 + cp,
    }
}

pub fn cursor() -> AResult<(i32, i32)> {
    with(|x| {
        let p = x.conn.query_pointer(x.root).map_err(cerr)?.reply().map_err(cerr)?;
        Ok((p.root_x as i32, p.root_y as i32))
    })
}

pub fn move_cursor(px: i32, py: i32) -> AResult<()> {
    with(|x| {
        x.fake(MOTION, 0, px.clamp(i16::MIN as i32, i16::MAX as i32) as i16, py.clamp(i16::MIN as i32, i16::MAX as i32) as i16)?;
        x.conn.flush().map_err(cerr)
    })
}

/// X button numbers: 1 left, 2 middle, 3 right, 4/5 wheel up/down, 6/7 wheel left/right.
pub fn button(b: u8, down: bool) -> AResult<()> {
    with(|x| {
        x.fake(if down { BUTTON_PRESS } else { BUTTON_RELEASE }, b, 0, 0)?;
        x.conn.flush().map_err(cerr)
    })
}

// ---- Screenshot ---------------------------------------------------------------------------------

/// RGBA pixels of a screen area.
pub fn capture(r: (i32, i32, i32, i32)) -> AResult<Vec<u8>> {
    with(|x| {
        let img = x
            .conn
            .get_image(ImageFormat::Z_PIXMAP, x.root, r.0 as i16, r.1 as i16, r.2 as u16, r.3 as u16, !0)
            .map_err(cerr)?
            .reply()
            .map_err(|_| tr!("Impossibile catturare lo schermo"))?;
        if img.data.len() < (r.2 * r.3 * 4) as usize {
            return Err(tr!("Formato dello schermo non supportato"));
        }
        let mut px = img.data;
        for p in px.chunks_exact_mut(4) {
            p.swap(0, 2); // BGRX -> RGBA
            p[3] = 255;
        }
        Ok(px)
    })
}

/// Bounds of the whole screen (all monitors).
pub fn screen_bounds() -> (i32, i32, i32, i32) {
    with(|x| {
        let s = &x.conn.setup().roots[0];
        Ok((0, 0, s.width_in_pixels as i32, s.height_in_pixels as i32))
    })
    .unwrap_or((0, 0, 0, 0))
}
