//! Keyboard and mouse injection through SendInput. Regular keys are sent as hardware scan codes
//! (layout independent, like pressing the physical key); media keys as virtual keys.

use crate::util::AResult;
use crate::{log_error, tr};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;
use windows::Win32::Foundation::{GetLastError, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};

#[derive(Clone, Copy)]
struct Stroke {
    vk: u16,
    scan: u16,
    extended: bool,
    modifier: bool,
}

const fn sc(scan: u16, extended: bool, modifier: bool) -> Stroke {
    Stroke { vk: 0, scan, extended, modifier }
}
const fn vk(vk: u16) -> Stroke {
    Stroke { vk, scan: 0, extended: false, modifier: false }
}

// Names follow KeyboardEvent.code (what the webapp records), plus modifier aliases. Keys are lowercase.
static KEYS: LazyLock<HashMap<String, Stroke>> = LazyLock::new(|| {
    let mut m: HashMap<String, Stroke> = HashMap::new();
    let mut add = |k: &str, s: Stroke| {
        m.insert(k.to_lowercase(), s);
    };
    for k in ["Ctrl", "Control", "ControlLeft"] {
        add(k, sc(0x1D, false, true));
    }
    add("ControlRight", sc(0x1D, true, true));
    add("Alt", sc(0x38, false, true));
    add("AltLeft", sc(0x38, false, true));
    add("AltRight", sc(0x38, true, true));
    add("Shift", sc(0x2A, false, true));
    add("ShiftLeft", sc(0x2A, false, true));
    add("ShiftRight", sc(0x36, false, true));
    for k in ["Win", "Meta", "MetaLeft"] {
        add(k, sc(0x5B, true, true));
    }
    add("MetaRight", sc(0x5C, true, true));
    for (k, s) in [
        ("Escape", 0x01),
        ("Minus", 0x0C),
        ("Equal", 0x0D),
        ("Backspace", 0x0E),
        ("Tab", 0x0F),
        ("BracketLeft", 0x1A),
        ("BracketRight", 0x1B),
        ("Enter", 0x1C),
        ("Semicolon", 0x27),
        ("Quote", 0x28),
        ("Backquote", 0x29),
        ("Backslash", 0x2B),
        ("Comma", 0x33),
        ("Period", 0x34),
        ("Slash", 0x35),
        ("Space", 0x39),
        ("CapsLock", 0x3A),
        ("IntlBackslash", 0x56),
        ("ScrollLock", 0x46),
        ("NumpadMultiply", 0x37),
        ("NumpadSubtract", 0x4A),
        ("NumpadAdd", 0x4E),
        ("NumpadDecimal", 0x53),
        ("Numpad7", 0x47),
        ("Numpad8", 0x48),
        ("Numpad9", 0x49),
        ("Numpad4", 0x4B),
        ("Numpad5", 0x4C),
        ("Numpad6", 0x4D),
        ("Numpad1", 0x4F),
        ("Numpad2", 0x50),
        ("Numpad3", 0x51),
        ("Numpad0", 0x52),
    ] {
        add(k, sc(s, false, false));
    }
    for (k, s) in [
        ("Insert", 0x52),
        ("Delete", 0x53),
        ("Home", 0x47),
        ("End", 0x4F),
        ("PageUp", 0x49),
        ("PageDown", 0x51),
        ("ArrowUp", 0x48),
        ("ArrowDown", 0x50),
        ("ArrowLeft", 0x4B),
        ("ArrowRight", 0x4D),
        ("PrintScreen", 0x37),
        ("ContextMenu", 0x5D),
        ("NumpadDivide", 0x35),
        ("NumpadEnter", 0x1C),
    ] {
        add(k, sc(s, true, false));
    }
    for (k, v) in [
        ("NumLock", 0x90),
        ("Pause", 0x13),
        ("MediaPlayPause", 0xB3),
        ("MediaTrackNext", 0xB0),
        ("MediaTrackPrevious", 0xB1),
        ("MediaStop", 0xB2),
        ("AudioVolumeMute", 0xAD),
        ("AudioVolumeDown", 0xAE),
        ("AudioVolumeUp", 0xAF),
        ("BrowserBack", 0xA6),
        ("BrowserForward", 0xA7),
        ("BrowserRefresh", 0xA8),
        ("BrowserHome", 0xAC),
    ] {
        add(k, vk(v));
    }
    for i in 1..=9u16 {
        add(&format!("Digit{i}"), sc(0x01 + i, false, false));
    }
    add("Digit0", sc(0x0B, false, false));
    for (letters, start) in [("QWERTYUIOP", 0x10u16), ("ASDFGHJKL", 0x1E), ("ZXCVBNM", 0x2C)] {
        for (i, c) in letters.chars().enumerate() {
            add(&format!("Key{c}"), sc(start + i as u16, false, false));
        }
    }
    for i in 1..=10u16 {
        add(&format!("F{i}"), sc(0x3A + i, false, false));
    }
    add("F11", sc(0x57, false, false));
    add("F12", sc(0x58, false, false));
    for i in 13..=23u16 {
        add(&format!("F{i}"), sc(0x64 + i - 13, false, false));
    }
    add("F24", sc(0x76, false, false));
    m
});

fn resolve(name: &str) -> AResult<Stroke> {
    let low = name.to_lowercase();
    if let Some(s) = KEYS.get(&low) {
        return Ok(*s);
    }
    // Convenience: "A" -> KeyA, "5" -> Digit5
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

fn key(k: Stroke, up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if k.scan != 0 {
        flags |= KEYEVENTF_SCANCODE;
    }
    if k.extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(if k.scan != 0 { 0 } else { k.vk }), wScan: k.scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn unicode(ch: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: ch,
                dwFlags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn send(inputs: &[INPUT]) -> AResult<()> {
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        let err = unsafe { GetLastError() }.0;
        log_error!("SendInput sent {sent}/{}, error {err}", inputs.len());
        return Err(if err == 5 {
            tr!("Windows ha bloccato l'invio dei tasti: il PC è bloccato o è in primo piano una schermata protetta")
        } else {
            tr!("Windows ha bloccato l'invio dei tasti (finestra con privilegi di amministratore o schermata protetta?)")
        });
    }
    Ok(())
}

/// Presses the keys together: modifiers first, then the others in order; released in reverse.
pub fn send_chord(names: &[String]) -> AResult<()> {
    let strokes = names.iter().map(|n| resolve(n)).collect::<AResult<Vec<_>>>()?;
    let ordered: Vec<Stroke> = strokes.iter().filter(|s| s.modifier).chain(strokes.iter().filter(|s| !s.modifier)).copied().collect();
    send(&ordered.iter().map(|k| key(*k, false)).collect::<Vec<_>>())?;
    std::thread::sleep(Duration::from_millis(15)); // some apps ignore zero-length presses
    send(&ordered.iter().rev().map(|k| key(*k, true)).collect::<Vec<_>>())
}

/// Types text as Unicode characters (independent of the keyboard layout). Newlines press Enter.
pub fn type_text(text: &str) -> AResult<()> {
    let mut batch: Vec<INPUT> = Vec::new();
    let enter = resolve("Enter")?;
    let tab = resolve("Tab")?;
    for ch in text.chars() {
        match ch {
            '\r' => continue,
            '\n' | '\t' => {
                let k = if ch == '\n' { enter } else { tab };
                batch.push(key(k, false));
                batch.push(key(k, true));
            }
            _ => {
                let mut buf = [0u16; 2];
                for u in ch.encode_utf16(&mut buf) {
                    batch.push(unicode(*u, false));
                    batch.push(unicode(*u, true));
                }
            }
        }
        if batch.len() >= 64 {
            send(&batch)?;
            batch.clear();
            std::thread::sleep(Duration::from_millis(5)); // let the target app keep up
        }
    }
    if !batch.is_empty() {
        send(&batch)?;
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
    let code = match k {
        MediaKey::PlayPause => 0xB3,
        MediaKey::Next => 0xB0,
        MediaKey::Prev => 0xB1,
        MediaKey::Stop => 0xB2,
    };
    send(&[key(vk(code), false), key(vk(code), true)])
}

/// Cursor position in physical screen pixels (virtual desktop: may be negative on other monitors).
pub fn cursor_position() -> AResult<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.map_err(|_| tr!("Impossibile leggere la posizione del mouse"))?;
    Ok((p.x, p.y))
}

pub fn move_cursor(x: i32, y: i32) -> AResult<()> {
    unsafe { SetCursorPos(x, y) }.map_err(|_| tr!("Impossibile spostare il mouse (PC bloccato?)"))
}

fn button_flags(button: &str) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    match button {
        "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
    }
}

pub fn mouse_button(button: &str, down: bool) -> AResult<()> {
    let (d, u) = button_flags(button);
    send(&[mouse(if down { d } else { u }, 0)])
}

pub fn mouse_click(button: &str, count: u32) -> AResult<()> {
    let (d, u) = button_flags(button);
    for i in 0..count {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(40)); // inside the double-click time
        }
        send(&[mouse(d, 0)])?;
        std::thread::sleep(Duration::from_millis(15));
        send(&[mouse(u, 0)])?;
    }
    Ok(())
}

/// Scrolls by notches: positive = up (or right when horizontal).
pub fn mouse_wheel(notches: i32, horizontal: bool) -> AResult<()> {
    send(&[mouse(if horizontal { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL }, notches * 120)])
}

/// Lets the next launched process take the foreground. Windows only allows this for the process
/// that received the last input, so a harmless key event (unassigned VK 0xFF) is injected first.
pub fn allow_foreground_for_launched_apps() {
    let none = vk(0xFF);
    unsafe {
        let _ = SendInput(&[key(none, false), key(none, true)], size_of::<INPUT>() as i32);
        let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(u32::MAX);
    }
}
