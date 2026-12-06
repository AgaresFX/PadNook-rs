//! Keyboard and mouse input through Quartz events (CGEventPost). Needs the Accessibility permission
//! (System Settings → Privacy & Security → Accessibility): without it macOS silently drops the events.
//! Keys are the positional macOS virtual keys, so shortcuts follow the physical key like on Windows.

use super::ffi::*;
use crate::tr;
use crate::util::AResult;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const HID_TAP: u32 = 0;
const SHIFT: u64 = 0x20000;
const CONTROL: u64 = 0x40000;
const OPTION: u64 = 0x80000;
const COMMAND: u64 = 0x100000;
const FN: u64 = 0x800000;

#[derive(Clone, Copy)]
struct Stroke {
    code: u16,
    flag: u64,
}

static KEYS: LazyLock<HashMap<String, Stroke>> = LazyLock::new(|| {
    let mut m = HashMap::new();
    let mut add = |names: &[&str], code: u16, flag: u64| {
        for n in names {
            m.insert(n.to_lowercase(), Stroke { code, flag });
        }
    };
    // Modifiers. Win/Meta = ⌘ Command, Alt = ⌥ Option.
    add(&["Ctrl", "Control", "ControlLeft"], 0x3B, CONTROL);
    add(&["ControlRight"], 0x3E, CONTROL);
    add(&["Alt", "Option", "AltLeft"], 0x3A, OPTION);
    add(&["AltRight"], 0x3D, OPTION);
    add(&["Shift", "ShiftLeft"], 0x38, SHIFT);
    add(&["ShiftRight"], 0x3C, SHIFT);
    add(&["Win", "Meta", "MetaLeft", "Cmd", "Command"], 0x37, COMMAND);
    add(&["MetaRight"], 0x36, COMMAND);
    add(&["Fn"], 0x3F, FN);
    for (n, c) in [
        ("Escape", 0x35),
        ("Minus", 0x1B),
        ("Equal", 0x18),
        ("Backspace", 0x33),
        ("Tab", 0x30),
        ("BracketLeft", 0x21),
        ("BracketRight", 0x1E),
        ("Enter", 0x24),
        ("Semicolon", 0x29),
        ("Quote", 0x27),
        ("Backquote", 0x32),
        ("Backslash", 0x2A),
        ("Comma", 0x2B),
        ("Period", 0x2F),
        ("Slash", 0x2C),
        ("Space", 0x31),
        ("CapsLock", 0x39),
        ("IntlBackslash", 0x0A),
        ("Insert", 0x72),
        ("Help", 0x72),
        ("Delete", 0x75),
        ("Home", 0x73),
        ("End", 0x77),
        ("PageUp", 0x74),
        ("PageDown", 0x79),
        ("ArrowUp", 0x7E),
        ("ArrowDown", 0x7D),
        ("ArrowLeft", 0x7B),
        ("ArrowRight", 0x7C),
        ("ContextMenu", 0x6E),
        ("NumpadMultiply", 0x43),
        ("NumpadSubtract", 0x4E),
        ("NumpadAdd", 0x45),
        ("NumpadDecimal", 0x41),
        ("NumpadDivide", 0x4B),
        ("NumpadEnter", 0x4C),
        ("NumpadEqual", 0x51),
        ("NumLock", 0x47),
        ("NumpadClear", 0x47),
        ("Numpad0", 0x52),
        ("Numpad1", 0x53),
        ("Numpad2", 0x54),
        ("Numpad3", 0x55),
        ("Numpad4", 0x56),
        ("Numpad5", 0x57),
        ("Numpad6", 0x58),
        ("Numpad7", 0x59),
        ("Numpad8", 0x5B),
        ("Numpad9", 0x5C),
        ("Digit1", 0x12),
        ("Digit2", 0x13),
        ("Digit3", 0x14),
        ("Digit4", 0x15),
        ("Digit5", 0x17),
        ("Digit6", 0x16),
        ("Digit7", 0x1A),
        ("Digit8", 0x1C),
        ("Digit9", 0x19),
        ("Digit0", 0x1D),
        ("KeyA", 0x00),
        ("KeyS", 0x01),
        ("KeyD", 0x02),
        ("KeyF", 0x03),
        ("KeyH", 0x04),
        ("KeyG", 0x05),
        ("KeyZ", 0x06),
        ("KeyX", 0x07),
        ("KeyC", 0x08),
        ("KeyV", 0x09),
        ("KeyB", 0x0B),
        ("KeyQ", 0x0C),
        ("KeyW", 0x0D),
        ("KeyE", 0x0E),
        ("KeyR", 0x0F),
        ("KeyY", 0x10),
        ("KeyT", 0x11),
        ("KeyO", 0x1F),
        ("KeyU", 0x20),
        ("KeyI", 0x22),
        ("KeyP", 0x23),
        ("KeyL", 0x25),
        ("KeyJ", 0x26),
        ("KeyK", 0x28),
        ("KeyN", 0x2D),
        ("KeyM", 0x2E),
        ("F1", 0x7A),
        ("F2", 0x78),
        ("F3", 0x63),
        ("F4", 0x76),
        ("F5", 0x60),
        ("F6", 0x61),
        ("F7", 0x62),
        ("F8", 0x64),
        ("F9", 0x65),
        ("F10", 0x6D),
        ("F11", 0x67),
        ("F12", 0x6F),
        ("F13", 0x69),
        ("F14", 0x6B),
        ("F15", 0x71),
        ("F16", 0x6A),
        ("F17", 0x40),
        ("F18", 0x4F),
        ("F19", 0x50),
        ("F20", 0x5A),
        ("AudioVolumeMute", 0x4A),
        ("AudioVolumeDown", 0x49),
        ("AudioVolumeUp", 0x48),
    ] {
        add(&[n], c, 0);
    }
    m
});

/// NX_KEYTYPE_* of the media keys, sent as "system defined" events.
fn media_code(name: &str) -> Option<i64> {
    match name.to_lowercase().as_str() {
        "mediaplaypause" | "mediastop" => Some(16),
        "mediatracknext" => Some(17),
        "mediatrackprevious" => Some(18),
        _ => None,
    }
}

fn resolve(name: &str) -> AResult<Stroke> {
    let low = name.to_lowercase();
    if let Some(s) = KEYS.get(&low) {
        return Ok(*s);
    }
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        let alt = if c.is_ascii_alphabetic() {
            format!("key{}", c.to_ascii_lowercase())
        } else if c.is_ascii_digit() {
            format!("digit{c}")
        } else {
            String::new()
        };
        if let Some(s) = KEYS.get(&alt) {
            return Ok(*s);
        }
    }
    Err(tr!("Tasto sconosciuto: {0}", name))
}

// ---- Permission ---------------------------------------------------------------------------------

static LAST_ASK: Mutex<Option<Instant>> = Mutex::new(None);

pub fn is_trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// Shows macOS's own dialog that leads to Privacy & Security → Accessibility.
pub fn ask_trust() {
    *LAST_ASK.lock() = Some(Instant::now());
    unsafe {
        let key = Cf(cfstr("AXTrustedCheckOptionPrompt"));
        let keys = [key.0];
        let values = [kCFBooleanTrue];
        let dict = Cf(CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks as *const _ as *const _,
            &kCFTypeDictionaryValueCallBacks as *const _ as *const _,
        ));
        AXIsProcessTrustedWithOptions(dict.0);
        let _ = CGRequestPostEventAccess();
    }
}

/// A clear error when macOS would silently drop synthetic input.
pub fn ensure_trusted() -> AResult<()> {
    if is_trusted() {
        return Ok(());
    }
    let ask = LAST_ASK.lock().is_none_or(|t| t.elapsed() > Duration::from_secs(30));
    if ask {
        ask_trust();
    }
    Err(tr!("Consenti a PadNook di controllare il Mac: Impostazioni di Sistema → Privacy e sicurezza → Accessibilità"))
}

fn post(ev: CFRef) -> AResult<()> {
    if ev.is_null() {
        return Err(tr!("macOS ha rifiutato l'evento"));
    }
    unsafe {
        CGEventPost(HID_TAP, ev);
        CFRelease(ev);
    }
    Ok(())
}

fn key(code: u16, down: bool, flags: u64) -> AResult<()> {
    let ev = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), code, down) };
    if !ev.is_null() {
        unsafe { CGEventSetFlags(ev, flags) };
    }
    post(ev)
}

// ---- Keyboard -----------------------------------------------------------------------------------

/// Presses the keys together: modifiers first, then the others; released in reverse.
pub fn send_chord(names: &[String]) -> AResult<()> {
    ensure_trusted()?;
    if names.len() == 1 {
        if let Some(m) = media_code(&names[0]) {
            return tap_media(m);
        }
    }
    let strokes = names.iter().map(|n| resolve(n)).collect::<AResult<Vec<_>>>()?;
    let mods: Vec<Stroke> = strokes.iter().filter(|s| s.flag != 0).copied().collect();
    let keys: Vec<Stroke> = strokes.iter().filter(|s| s.flag == 0).copied().collect();
    let mut flags = 0u64;
    for m in &mods {
        flags |= m.flag;
        key(m.code, true, flags)?;
    }
    for k in &keys {
        key(k.code, true, flags)?;
    }
    std::thread::sleep(Duration::from_millis(15)); // some apps ignore zero-length presses
    for k in keys.iter().rev() {
        key(k.code, false, flags)?;
    }
    for m in mods.iter().rev() {
        flags &= !m.flag;
        key(m.code, false, flags)?;
    }
    Ok(())
}

/// Types text as Unicode characters (independent of the keyboard layout). Newlines press Enter.
pub fn type_text(text: &str) -> AResult<()> {
    ensure_trusted()?;
    for (i, ch) in text.chars().enumerate() {
        match ch {
            '\r' => continue,
            '\n' | '\t' => {
                let code = if ch == '\n' { 0x24 } else { 0x30 };
                key(code, true, 0)?;
                key(code, false, 0)?;
            }
            _ => {
                let mut buf = [0u16; 2];
                let units = ch.encode_utf16(&mut buf);
                for down in [true, false] {
                    let ev = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), 0, down) };
                    if !ev.is_null() {
                        unsafe {
                            CGEventSetFlags(ev, 0);
                            CGEventKeyboardSetUnicodeString(ev, units.len(), units.as_ptr());
                        }
                    }
                    post(ev)?;
                }
            }
        }
        if i % 32 == 31 {
            std::thread::sleep(Duration::from_millis(5)); // let the target app keep up
        }
    }
    Ok(())
}

pub enum MediaKey {
    PlayPause,
    Next,
    Prev,
    Stop,
}

pub fn media_key(k: MediaKey) -> AResult<()> {
    ensure_trusted()?;
    tap_media(match k {
        MediaKey::PlayPause | MediaKey::Stop => 16, // macOS has no stop key: play/pause pauses
        MediaKey::Next => 17,
        MediaKey::Prev => 18,
    })
}

/// A media key as the keyboard sends it: an NSEvent of type "system defined".
fn tap_media(key: i64) -> AResult<()> {
    pool(|| {
        for down in [true, false] {
            let flags: u64 = if down { 0xA00 } else { 0xB00 };
            let data1: i64 = (key << 16) | ((if down { 0xA } else { 0xB }) << 8);
            let ns = msg!(class("NSEvent"),
                "otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:",
                14u64 => u64, CGPoint::default() => CGPoint, flags => u64, 0f64 => f64, 0i64 => i64,
                std::ptr::null_mut() => Id, 8i16 => i16, data1 => i64, -1i64 => i64; Id);
            if ns.is_null() {
                return Err(tr!("macOS ha rifiutato l'evento"));
            }
            let cg = send(ns, "CGEvent");
            if !cg.is_null() {
                unsafe { CGEventPost(HID_TAP, cg as CFRef) }; // owned by the NSEvent
            }
        }
        Ok(())
    })
}

// ---- Mouse --------------------------------------------------------------------------------------

const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const MOVED: u32 = 5;
const LEFT_DRAGGED: u32 = 6;
const RIGHT_DRAGGED: u32 = 7;
const OTHER_DOWN: u32 = 25;
const OTHER_UP: u32 = 26;
const OTHER_DRAGGED: u32 = 27;

static HELD: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Cursor position in screen points (top-left origin, all displays).
pub fn cursor_position() -> AResult<(i32, i32)> {
    let ev = unsafe { CGEventCreate(std::ptr::null()) };
    if ev.is_null() {
        return Err(tr!("Impossibile leggere la posizione del mouse"));
    }
    let p = unsafe { CGEventGetLocation(ev) };
    unsafe { CFRelease(ev) };
    Ok((p.x.round() as i32, p.y.round() as i32))
}

pub fn move_cursor(x: i32, y: i32) -> AResult<()> {
    ensure_trusted()?;
    let pos = CGPoint { x: x as f64, y: y as f64 };
    // A drag event when a button is held, so apps see a drag.
    let held = HELD.lock().clone();
    let (kind, button) = if held.contains("left") {
        (LEFT_DRAGGED, 0)
    } else if held.contains("right") {
        (RIGHT_DRAGGED, 1)
    } else if held.contains("middle") {
        (OTHER_DRAGGED, 2)
    } else {
        (MOVED, 0)
    };
    post(unsafe { CGEventCreateMouseEvent(std::ptr::null(), kind, pos, button) })?;
    unsafe {
        CGWarpMouseCursorPosition(pos);
        CGAssociateMouseAndMouseCursorPosition(true);
    }
    Ok(())
}

fn button_info(button: &str) -> (u32, u32, u32) {
    match button {
        "right" => (RIGHT_DOWN, RIGHT_UP, 1),
        "middle" => (OTHER_DOWN, OTHER_UP, 2),
        _ => (LEFT_DOWN, LEFT_UP, 0),
    }
}

fn button(button: &str, down: bool, click_state: i64) -> AResult<()> {
    let (d, u, b) = button_info(button);
    let (x, y) = cursor_position()?;
    let ev = unsafe { CGEventCreateMouseEvent(std::ptr::null(), if down { d } else { u }, CGPoint { x: x as f64, y: y as f64 }, b) };
    if !ev.is_null() {
        unsafe { CGEventSetIntegerValueField(ev, 1 /* kCGMouseEventClickState */, click_state) };
    }
    post(ev)
}

pub fn mouse_button(name: &str, down: bool) -> AResult<()> {
    ensure_trusted()?;
    button(name, down, 1)?;
    let mut h = HELD.lock();
    if down {
        h.insert(name.to_string());
    } else {
        h.remove(name);
    }
    Ok(())
}

pub fn mouse_click(name: &str, count: u32) -> AResult<()> {
    ensure_trusted()?;
    for i in 1..=count as i64 {
        if i > 1 {
            std::thread::sleep(Duration::from_millis(40)); // inside the double-click time
        }
        button(name, true, i)?;
        std::thread::sleep(Duration::from_millis(15));
        button(name, false, i)?;
    }
    Ok(())
}

/// Scrolls by notches: positive = up (or right when horizontal). 3 lines per notch, like Windows.
pub fn mouse_wheel(notches: i32, horizontal: bool) -> AResult<()> {
    ensure_trusted()?;
    let lines = notches * 3;
    post(unsafe {
        if horizontal {
            CGEventCreateScrollWheelEvent2(std::ptr::null(), 1, 2, 0, -lines, 0)
        } else {
            CGEventCreateScrollWheelEvent2(std::ptr::null(), 1, 1, lines, 0, 0)
        }
    })
}
