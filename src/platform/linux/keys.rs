//! Key names (KeyboardEvent.code, what the webapp records) to Linux evdev key codes. The codes are
//! positional, so shortcuts follow the physical key whatever the layout (like scan codes on Windows).

use crate::tr;
use crate::util::AResult;
use std::collections::HashMap;
use std::sync::LazyLock;

pub const KEY_PLAYPAUSE: u16 = 164;
pub const KEY_NEXTSONG: u16 = 163;
pub const KEY_PREVIOUSSONG: u16 = 165;
pub const KEY_STOPCD: u16 = 166;

#[derive(Clone, Copy, Debug)]
pub struct Key {
    pub code: u16,
    pub modifier: bool,
}

static KEYS: LazyLock<HashMap<String, Key>> = LazyLock::new(|| {
    let mut m = HashMap::new();
    let mut add = |names: &[&str], code: u16, modifier: bool| {
        for n in names {
            m.insert(n.to_lowercase(), Key { code, modifier });
        }
    };
    add(&["Ctrl", "Control", "ControlLeft"], 29, true);
    add(&["ControlRight"], 97, true);
    add(&["Alt", "AltLeft"], 56, true);
    add(&["AltRight", "AltGr"], 100, true);
    add(&["Shift", "ShiftLeft"], 42, true);
    add(&["ShiftRight"], 54, true);
    add(&["Win", "Meta", "MetaLeft", "Super"], 125, true);
    add(&["MetaRight"], 126, true);
    for (n, c) in [
        ("Escape", 1),
        ("Minus", 12),
        ("Equal", 13),
        ("Backspace", 14),
        ("Tab", 15),
        ("BracketLeft", 26),
        ("BracketRight", 27),
        ("Enter", 28),
        ("Semicolon", 39),
        ("Quote", 40),
        ("Backquote", 41),
        ("Backslash", 43),
        ("Comma", 51),
        ("Period", 52),
        ("Slash", 53),
        ("Space", 57),
        ("CapsLock", 58),
        ("NumLock", 69),
        ("ScrollLock", 70),
        ("IntlBackslash", 86),
        ("NumpadMultiply", 55),
        ("NumpadSubtract", 74),
        ("NumpadAdd", 78),
        ("NumpadDecimal", 83),
        ("NumpadDivide", 98),
        ("NumpadEnter", 96),
        ("NumpadEqual", 117),
        ("Numpad7", 71),
        ("Numpad8", 72),
        ("Numpad9", 73),
        ("Numpad4", 75),
        ("Numpad5", 76),
        ("Numpad6", 77),
        ("Numpad1", 79),
        ("Numpad2", 80),
        ("Numpad3", 81),
        ("Numpad0", 82),
        ("Home", 102),
        ("ArrowUp", 103),
        ("PageUp", 104),
        ("ArrowLeft", 105),
        ("ArrowRight", 106),
        ("End", 107),
        ("ArrowDown", 108),
        ("PageDown", 109),
        ("Insert", 110),
        ("Delete", 111),
        ("PrintScreen", 99),
        ("Pause", 119),
        ("ContextMenu", 127),
        ("AudioVolumeMute", 113),
        ("AudioVolumeDown", 114),
        ("AudioVolumeUp", 115),
        ("MediaTrackNext", KEY_NEXTSONG),
        ("MediaPlayPause", KEY_PLAYPAUSE),
        ("MediaTrackPrevious", KEY_PREVIOUSSONG),
        ("MediaStop", KEY_STOPCD),
        ("BrowserBack", 158),
        ("BrowserForward", 159),
        ("BrowserRefresh", 173),
        ("BrowserHome", 172),
    ] {
        add(&[n], c, false);
    }
    for (i, c) in [2u16, 3, 4, 5, 6, 7, 8, 9, 10].iter().enumerate() {
        add(&[&format!("Digit{}", i + 1)], *c, false);
    }
    add(&["Digit0"], 11, false);
    for (letters, start) in [("QWERTYUIOP", 16u16), ("ASDFGHJKL", 30), ("ZXCVBNM", 44)] {
        for (i, ch) in letters.chars().enumerate() {
            add(&[&format!("Key{ch}")], start + i as u16, false);
        }
    }
    for i in 1..=10u16 {
        add(&[&format!("F{i}")], 58 + i, false);
    }
    add(&["F11"], 87, false);
    add(&["F12"], 88, false);
    for i in 13..=24u16 {
        add(&[&format!("F{i}")], 183 + (i - 13), false);
    }
    m
});

pub fn resolve(name: &str) -> AResult<Key> {
    let low = name.to_lowercase();
    if let Some(k) = KEYS.get(&low) {
        return Ok(*k);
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
        if let Some(k) = KEYS.get(&alt) {
            return Ok(*k);
        }
    }
    Err(tr!("Tasto sconosciuto: {0}", name))
}

/// The keys of a chord in press order: modifiers first, then the others.
pub fn chord(names: &[String]) -> AResult<Vec<u16>> {
    let keys = names.iter().map(|n| resolve(n)).collect::<AResult<Vec<_>>>()?;
    Ok(keys.iter().filter(|k| k.modifier).chain(keys.iter().filter(|k| !k.modifier)).map(|k| k.code).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        assert_eq!(resolve("KeyA").unwrap().code, 30);
        assert_eq!(resolve("a").unwrap().code, 30);
        assert_eq!(resolve("Digit1").unwrap().code, 2);
        assert_eq!(resolve("F13").unwrap().code, 183);
        assert_eq!(chord(&["KeyC".into(), "Ctrl".into()]).unwrap(), vec![29, 46]);
    }
}
