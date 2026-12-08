//! Keys, text and mouse. Three backends, picked per call: the PadNook GNOME Shell extension (GNOME,
//! Wayland or X11), XTest (any other X11 desktop), /dev/uinput (other Wayland desktops). Media keys go
//! to the playing app over MPRIS first, like a real media key would.

use super::keys::{self, KEY_NEXTSONG, KEY_PLAYPAUSE, KEY_PREVIOUSSONG, KEY_STOPCD};
use super::{dbus, gnome, uinput, x11};
use crate::tr;
use crate::util::AResult;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backend {
    Gnome,
    X11,
    Uinput,
}

pub fn backend() -> AResult<Backend> {
    if gnome::available() {
        return Ok(Backend::Gnome);
    }
    if x11::is_x11() {
        return Ok(Backend::X11);
    }
    if gnome::is_gnome() {
        return Err(tr!("Per tasti e mouse su GNOME serve l'estensione di PadNook: esci e rientra nella sessione"));
    }
    if uinput::available() {
        return Ok(Backend::Uinput);
    }
    Err(tr!("Tasti e mouse non disponibili: installa PadNook dal pacchetto .deb o .rpm o consenti l'accesso a /dev/uinput"))
}

fn key(b: Backend, code: u16, down: bool) -> AResult<()> {
    match b {
        Backend::Gnome => gnome::call_ok("key", json!({ "code": code, "down": down })),
        Backend::X11 => x11::key(code, down),
        Backend::Uinput => uinput::key(code, down),
    }
}

fn press_codes(b: Backend, codes: &[u16]) -> AResult<()> {
    for c in codes {
        key(b, *c, true)?;
    }
    std::thread::sleep(Duration::from_millis(15)); // some apps ignore zero-length presses
    let mut result = Ok(());
    for c in codes.iter().rev() {
        if let Err(e) = key(b, *c, false) {
            result = Err(e);
        }
    }
    result
}

// ---- Keyboard -----------------------------------------------------------------------------------

/// Presses the keys together: modifiers first, then the others; released in reverse.
pub fn send_chord(names: &[String]) -> AResult<()> {
    if names.len() == 1 {
        let media = match names[0].to_lowercase().as_str() {
            "mediaplaypause" => Some(MediaKey::PlayPause),
            "mediatracknext" => Some(MediaKey::Next),
            "mediatrackprevious" => Some(MediaKey::Prev),
            "mediastop" => Some(MediaKey::Stop),
            _ => None,
        };
        if let Some(m) = media {
            return media_key(m);
        }
    }
    let codes = keys::chord(names)?;
    press_codes(backend()?, &codes)
}

/// Types text as Unicode characters, independent of the keyboard layout. Newlines press Enter.
pub fn type_text(text: &str) -> AResult<()> {
    match backend()? {
        Backend::Gnome => {
            // In pieces, so a long text doesn't block GNOME Shell.
            let chars: Vec<char> = text.chars().collect();
            for part in chars.chunks(64) {
                gnome::call_ok("text", json!({ "text": part.iter().collect::<String>() }))?;
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        }
        Backend::X11 => x11::type_text(text),
        Backend::Uinput => {
            // A virtual keyboard can't type characters, only keys: paste the text instead.
            let mut cb = arboard::Clipboard::new().map_err(|e| tr!("Impossibile copiare negli appunti: {0}", e))?;
            cb.set_text(text.to_string()).map_err(|e| tr!("Impossibile copiare negli appunti: {0}", e))?;
            std::thread::sleep(Duration::from_millis(50));
            press_codes(Backend::Uinput, &keys::chord(&["Ctrl".into(), "KeyV".into()])?)
        }
    }
}

pub enum MediaKey {
    PlayPause,
    Next,
    Prev,
    Stop,
}

const MPRIS: &str = "org.mpris.MediaPlayer2.";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

/// The media player to control: the one playing, else the first one paused, else any.
fn mpris_player() -> Option<String> {
    let players: Vec<String> = dbus::session_names().into_iter().filter(|n| n.starts_with(MPRIS)).collect();
    let status = |p: &String| dbus::property::<String>(false, p, MPRIS_PATH, PLAYER, "PlaybackStatus").unwrap_or_default();
    let st: Vec<(String, String)> = players.into_iter().map(|p| (status(&p), p)).collect();
    for want in ["Playing", "Paused"] {
        if let Some((_, p)) = st.iter().find(|(s, _)| s == want) {
            return Some(p.clone());
        }
    }
    st.into_iter().next().map(|(_, p)| p)
}

pub fn media_key(k: MediaKey) -> AResult<()> {
    let (method, code) = match k {
        MediaKey::PlayPause => ("PlayPause", KEY_PLAYPAUSE),
        MediaKey::Next => ("Next", KEY_NEXTSONG),
        MediaKey::Prev => ("Previous", KEY_PREVIOUSSONG),
        MediaKey::Stop => ("Stop", KEY_STOPCD),
    };
    if let Some(p) = mpris_player() {
        match dbus::call_void(false, &p, MPRIS_PATH, PLAYER, method, &()) {
            Ok(()) => return Ok(()),
            Err(e) => crate::log_error!("MPRIS {method} on {p}: {e}"),
        }
    }
    let b = backend().map_err(|_| tr!("Nessun lettore multimediale aperto"))?;
    press_codes(b, &[code])
}

// ---- Mouse --------------------------------------------------------------------------------------

static HELD: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn no_absolute() -> String {
    tr!("Su questo desktop PadNook non può spostare il mouse in un punto preciso")
}

/// Cursor position in screen pixels (all monitors, top-left origin).
pub fn cursor_position() -> AResult<(i32, i32)> {
    match backend()? {
        Backend::Gnome => {
            let v = gnome::call("cursor", json!({}))?;
            let n = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0).round() as i32;
            Ok((n("x"), n("y")))
        }
        Backend::X11 => x11::cursor(),
        Backend::Uinput => Err(no_absolute()),
    }
}

pub fn move_cursor(x: i32, y: i32) -> AResult<()> {
    match backend()? {
        Backend::Gnome => gnome::call_ok("move", json!({ "x": x, "y": y })),
        Backend::X11 => x11::move_cursor(x, y),
        Backend::Uinput => Err(no_absolute()),
    }
}

/// X / Clutter button number and evdev code of a button name.
fn button_ids(name: &str) -> (u8, u16) {
    match name {
        "right" => (3, uinput::BTN_RIGHT),
        "middle" => (2, uinput::BTN_MIDDLE),
        _ => (1, uinput::BTN_LEFT),
    }
}

fn button(b: Backend, name: &str, down: bool) -> AResult<()> {
    let (n, code) = button_ids(name);
    match b {
        Backend::Gnome => gnome::call_ok("button", json!({ "button": n, "down": down })),
        Backend::X11 => x11::button(n, down),
        Backend::Uinput => uinput::button(code, down),
    }
}

pub fn mouse_button(name: &str, down: bool) -> AResult<()> {
    button(backend()?, name, down)?;
    let mut h = HELD.lock();
    if down {
        h.insert(name.to_string());
    } else {
        h.remove(name);
    }
    Ok(())
}

pub fn mouse_click(name: &str, count: u32) -> AResult<()> {
    let b = backend()?;
    for i in 0..count {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(40)); // inside the double-click time
        }
        button(b, name, true)?;
        std::thread::sleep(Duration::from_millis(15));
        button(b, name, false)?;
    }
    Ok(())
}

/// Scrolls by notches: positive = up (or right when horizontal).
pub fn mouse_wheel(notches: i32, horizontal: bool) -> AResult<()> {
    match backend()? {
        Backend::Gnome => gnome::call_ok("scroll", json!({ "notches": notches, "horizontal": horizontal })),
        Backend::X11 => {
            let n = match (horizontal, notches > 0) {
                (false, true) => 4,
                (false, false) => 5,
                (true, true) => 7,
                (true, false) => 6,
            };
            for _ in 0..notches.unsigned_abs() {
                x11::button(n, true)?;
                x11::button(n, false)?;
            }
            Ok(())
        }
        Backend::Uinput => uinput::wheel(notches, horizontal),
    }
}

/// Moves the cursor by a relative amount (the only move uinput can do).
#[allow(dead_code)]
pub fn move_cursor_by(dx: i32, dy: i32) -> AResult<()> {
    match backend()? {
        Backend::Uinput => uinput::move_by(dx, dy),
        _ => {
            let (x, y) = cursor_position()?;
            move_cursor(x + dx, y + dy)
        }
    }
}
