//! The rules the editor applies to profiles, on the PC side: grid size of a page, where keys end up (same
//! algorithm as the webapp's placeKeys), and the checks a change must pass. The structural checks run on every
//! save; the MCP tools also check placement and content, like the editor's drag and drop.

use crate::tr;
use crate::util::JsonExt;
use serde_json::Value;
use std::collections::HashSet;

pub const KEY_KINDS: &[&str] = &["action", "toggle", "folder", "dynamic", "slider", "mixer"];
pub const PAGE_KINDS: &[&str] = &["page", "folder", "soundpad"];
pub const ORIENTATIONS: &[&str] = &["portrait", "landscape"];

/// Every action type a profile may contain (also the ones of the classic PadNook, so its profiles stay valid).
pub const ACTION_TYPES: &[&str] = &[
    "hotkey", "launch", "media", "navigate", "text", "command", "macro", "mouse", "discord", "sound", "system", "window", "counter", "timer", "obs",
    "http", "twitch", "streamlabs", "lightroom", "plugin", "variable", "if",
];

/// Action types this edition cannot run yet: the editor keeps them, MCP does not create them.
pub const UNAVAILABLE_ACTIONS: &[&str] = &["sound", "discord", "twitch", "streamlabs", "lightroom", "plugin"];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    pub r: i64,
    pub c: i64,
    pub w: i64,
    pub h: i64,
}

impl Cell {
    pub fn overlaps(&self, o: &Cell) -> bool {
        self.r < o.r + o.h && o.r < self.r + self.h && self.c < o.c + o.w && o.c < self.c + self.w
    }
}

/// A key placed on the grid: its index in the page's key list and its cell.
#[derive(Clone, Copy, Debug)]
pub struct Placement {
    pub index: usize,
    pub cell: Cell,
}

fn default_grid(o: &str) -> (i64, i64) {
    if o == "portrait" { (4, 3) } else { (3, 5) }
}

/// Rows and columns of a page in an orientation: page override, then profile, then the defaults.
pub fn grid(profile: &Value, page: &Value, o: &str) -> (i64, i64) {
    let (mut rows, mut cols) = default_grid(o);
    for layout in [profile.get("layout"), page.get("layout")].into_iter().flatten() {
        let Some(g) = layout.get(o) else { continue };
        if let Some(r) = g.int("rows").filter(|r| *r > 0) {
            rows = r;
        }
        if let Some(c) = g.int("cols").filter(|c| *c > 0) {
            cols = c;
        }
    }
    (rows, cols)
}

fn span(key: &Value, rows: i64, cols: i64) -> (i64, i64) {
    let s = key.get("span");
    let w = s.and_then(|s| s.int("w")).unwrap_or(1).max(1).min(cols);
    let h = s.and_then(|s| s.int("h")).unwrap_or(1).max(1).min(rows);
    (w, h)
}

pub fn keys_of(page: &Value) -> &[Value] {
    page.arr("keys").map(Vec::as_slice).unwrap_or(&[])
}

/// Places the keys like the devices do: explicit positions first, then the others in the first free cells.
/// Returns the placed keys and the indexes of those that do not fit.
pub fn place(keys: &[Value], rows: i64, cols: i64, o: &str) -> (Vec<Placement>, Vec<usize>) {
    let mut occ = vec![false; (rows.max(0) * cols.max(0)) as usize];
    let fits = |occ: &[bool], r: i64, c: i64, w: i64, h: i64| {
        if r < 0 || c < 0 || r + h > rows || c + w > cols {
            return false;
        }
        (r..r + h).all(|y| (c..c + w).all(|x| !occ[(y * cols + x) as usize]))
    };
    let mark = |occ: &mut [bool], r: i64, c: i64, w: i64, h: i64| {
        for y in r..r + h {
            for x in c..c + w {
                occ[(y * cols + x) as usize] = true;
            }
        }
    };
    let mut placed = Vec::new();
    let mut hidden = Vec::new();
    let mut auto = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        if !key.is_object() {
            continue;
        }
        let (w, h) = span(key, rows, cols);
        let pos = key.get("pos").and_then(|p| p.get(o));
        match pos.and_then(|p| Some((p.int("r")?, p.int("c")?))) {
            Some((r, c)) if fits(&occ, r, c, w, h) => {
                mark(&mut occ, r, c, w, h);
                placed.push(Placement { index: i, cell: Cell { r, c, w, h } });
            }
            _ => auto.push(i),
        }
    }
    for i in auto {
        let (w, h) = span(&keys[i], rows, cols);
        let spot = (0..rows).flat_map(|r| (0..cols).map(move |c| (r, c))).find(|&(r, c)| fits(&occ, r, c, w, h));
        match spot {
            Some((r, c)) => {
                mark(&mut occ, r, c, w, h);
                placed.push(Placement { index: i, cell: Cell { r, c, w, h } });
            }
            None => hidden.push(i),
        }
    }
    (placed, hidden)
}

/// The page's keys without the one with the given id.
fn others(page: &Value, except: Option<&str>) -> Vec<Value> {
    keys_of(page).iter().filter(|k| except.is_none() || k.s("id") != except).cloned().collect()
}

/// First free cell for a key of the given size, or None when the page is full.
pub fn free_cell(profile: &Value, page: &Value, o: &str, w: i64, h: i64, except: Option<&str>) -> Option<(i64, i64)> {
    let (rows, cols) = grid(profile, page, o);
    let keys = others(page, except);
    let (placed, _) = place(&keys, rows, cols, o);
    for r in 0..=(rows - h) {
        for c in 0..=(cols - w) {
            let me = Cell { r, c, w, h };
            if !placed.iter().any(|p| p.cell.overlaps(&me)) {
                return Some((r, c));
            }
        }
    }
    None
}

pub fn orientation_name(o: &str) -> String {
    if o == "portrait" { tr!("verticale") } else { tr!("orizzontale") }
}

/// Structural checks on a whole profile, applied to every save: what would break the devices or the editor.
/// Returns the list of problems (empty = valid).
pub fn check_structure(profile: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    if profile.s("id").is_none_or(|s| s.trim().is_empty()) {
        errors.push(tr!("Profilo senza id"));
    }
    let Some(pages) = profile.arr("pages").filter(|p| !p.is_empty()) else {
        errors.push(tr!("Il profilo deve avere almeno una pagina"));
        return errors;
    };
    if !pages.iter().any(|p| p.s("kind") != Some("folder")) {
        errors.push(tr!("Il profilo deve avere almeno una pagina che non sia una cartella"));
    }
    let mut page_ids = HashSet::new();
    let mut key_ids = HashSet::new();
    for page in pages {
        let Some(pid) = page.s("id").filter(|s| !s.is_empty()) else {
            errors.push(tr!("Pagina senza id"));
            continue;
        };
        if !page_ids.insert(pid) {
            errors.push(tr!("Id di pagina ripetuto: {0}", pid));
        }
        let kind = page.s("kind").unwrap_or("page");
        if !PAGE_KINDS.contains(&kind) {
            errors.push(tr!("Tipo di pagina sconosciuto: {0}", kind));
        }
        let Some(keys) = page.arr("keys") else {
            if page.get("keys").is_some_and(|k| !k.is_null()) {
                errors.push(tr!("I tasti della pagina {0} non sono un elenco", pid));
            }
            continue;
        };
        for key in keys {
            let Some(kid) = key.s("id").filter(|s| !s.is_empty()) else {
                errors.push(tr!("Tasto senza id nella pagina {0}", pid));
                continue;
            };
            if !key_ids.insert(kid) {
                errors.push(tr!("Id di tasto ripetuto: {0}", kid));
            }
            let kk = key.s("kind").unwrap_or("action");
            if !KEY_KINDS.contains(&kk) {
                errors.push(tr!("Tipo di tasto sconosciuto: {0}", kk));
            }
        }
    }
    // Folder keys must open a folder page of this profile.
    for page in pages {
        for key in keys_of(page).iter().filter(|k| k.s("kind") == Some("folder")) {
            let target = key.s("folderPageId");
            let ok = pages.iter().any(|p| p.s("id").is_some() && p.s("id") == target && p.s("kind") == Some("folder"));
            if !ok {
                errors.push(tr!("La cartella {0} non apre una pagina cartella esistente", key.s("id").unwrap_or("?")));
            }
        }
    }
    errors
}

/// The actions of a key, with where they are.
fn actions(key: &Value) -> Vec<(&'static str, Option<&Value>)> {
    let toggle = key.get("toggle");
    vec![
        ("onPress", key.get("onPress")),
        ("onLongPress", key.get("onLongPress")),
        ("onDoubleTap", key.get("onDoubleTap")),
        ("toggle.onAction", toggle.and_then(|t| t.get("onAction"))),
        ("toggle.offAction", toggle.and_then(|t| t.get("offAction"))),
    ]
}

/// Action types used by an action, nested ones included (macro steps, if branches).
fn action_types<'a>(a: &'a Value, out: &mut Vec<&'a str>) {
    let Some(t) = a.s("type") else {
        out.push("?");
        return;
    };
    out.push(t);
    match t {
        "macro" => {
            for step in a.arr("steps").into_iter().flatten() {
                if let Some(x) = step.get("action").filter(|x| x.is_object()) {
                    action_types(x, out);
                }
            }
        }
        "if" => {
            for branch in ["then", "else"] {
                if let Some(x) = a.get(branch).filter(|x| x.is_object()) {
                    action_types(x, out);
                }
            }
        }
        _ => {}
    }
}

/// Checks one key the way the editor does before accepting it: known type and action types, size within the
/// grid, explicit positions inside the grid and free, only sound keys on a Soundpad page.
/// `runnable`: also refuse the action types this edition cannot run (changes made through MCP).
pub fn check_key(profile: &Value, page: &Value, key: &Value, runnable: bool) -> Vec<String> {
    let mut errors = Vec::new();
    let id = key.s("id").unwrap_or("?");
    let kind = key.s("kind").unwrap_or("action");
    if !KEY_KINDS.contains(&kind) {
        errors.push(tr!("Tipo di tasto sconosciuto: {0}", kind));
    }
    for (place, action) in actions(key) {
        let Some(a) = action.filter(|a| a.is_object()) else { continue };
        let mut types = Vec::new();
        action_types(a, &mut types);
        for t in types {
            if !ACTION_TYPES.contains(&t) {
                errors.push(tr!("Azione sconosciuta in {0}: {1}", place, t));
            } else if runnable && UNAVAILABLE_ACTIONS.contains(&t) {
                errors.push(tr!("L'azione {0} non è ancora disponibile in questa versione di PadNook", t));
            }
        }
    }
    for (k, section, msg) in [
        ("toggle", "toggle", tr!("Un interruttore ha bisogno della sezione toggle")),
        ("dynamic", "live", tr!("Un tasto dinamico ha bisogno della sezione live")),
        ("slider", "slider", tr!("Uno slider ha bisogno della sezione slider")),
        ("mixer", "mixer", tr!("Un mixer ha bisogno della sezione mixer")),
    ] {
        if kind == k && !key.get(section).is_some_and(Value::is_object) {
            errors.push(msg);
        }
    }
    if page.s("kind") == Some("soundpad") && !is_sound_key(key) {
        errors.push(tr!("In una pagina Soundpad puoi mettere solo tasti soundpad"));
    }

    let w = key.get("span").and_then(|s| s.int("w")).unwrap_or(1);
    let h = key.get("span").and_then(|s| s.int("h")).unwrap_or(1);
    for &o in ORIENTATIONS {
        let (rows, cols) = grid(profile, page, o);
        if w < 1 || h < 1 || w > cols || h > rows {
            errors.push(tr!("Il tasto {0} è {1}×{2} ma la griglia {3} è {4}×{5}", id, w, h, orientation_name(o), cols, rows));
            continue;
        }
        let Some(p) = key.get("pos").and_then(|p| p.get(o)).filter(|p| p.is_object()) else { continue };
        let r = p.int("r").unwrap_or(-1);
        let c = p.int("c").unwrap_or(-1);
        if r < 0 || c < 0 || r + h > rows || c + w > cols {
            errors.push(tr!("Il tasto {0} esce dalla griglia {1} ({2}×{3})", id, orientation_name(o), cols, rows));
            continue;
        }
        // The other keys, placed as the devices place them.
        let rest = others(page, key.s("id"));
        let (placed, _) = place(&rest, rows, cols, o);
        let me = Cell { r, c, w, h };
        if let Some(hit) = placed.iter().find(|p| p.cell.overlaps(&me)) {
            errors.push(tr!(
                "Nella griglia {0} la cella riga {1}, colonna {2} è già occupata dal tasto {3}",
                orientation_name(o),
                r,
                c,
                rest[hit.index].s("id").unwrap_or("?")
            ));
        }
    }
    errors
}

/// Same rule as the editor: an action key that plays a sound or navigates, without other gestures.
pub fn is_sound_key(key: &Value) -> bool {
    if key.s("kind").unwrap_or("action") != "action" {
        return false;
    }
    let press = key.get("onPress").filter(|p| p.is_object());
    let ok_press = press.is_none_or(|p| matches!(p.s("type"), Some("sound" | "navigate")));
    ok_press && key.get("onLongPress").is_none_or(Value::is_null) && key.get("onDoubleTap").is_none_or(Value::is_null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(id: &str, pos: Value) -> Value {
        json!({ "id": id, "kind": "action", "span": { "w": 1, "h": 1 }, "pos": pos, "onPress": { "type": "media", "command": "mute" } })
    }

    #[test]
    fn auto_keys_fill_free_cells() {
        let keys = vec![key("a", json!({ "landscape": { "r": 0, "c": 0 } })), key("b", json!({}))];
        let (placed, hidden) = place(&keys, 3, 5, "landscape");
        assert!(hidden.is_empty());
        assert_eq!(placed[1].cell, Cell { r: 0, c: 1, w: 1, h: 1 });
    }

    #[test]
    fn overlapping_position_is_refused() {
        let profile = json!({ "id": "p", "pages": [] });
        let page = json!({ "id": "pg", "keys": [key("a", json!({ "landscape": { "r": 1, "c": 1 } }))] });
        let b = key("b", json!({ "landscape": { "r": 1, "c": 1 } }));
        assert_eq!(check_key(&profile, &page, &b, true).len(), 1);
    }

    #[test]
    fn folder_key_needs_its_page() {
        let p = json!({ "id": "p", "pages": [{ "id": "a", "kind": "page", "keys": [{ "id": "f", "kind": "folder", "folderPageId": "x" }] }] });
        assert_eq!(check_structure(&p).len(), 1);
    }

    #[test]
    fn unavailable_actions_only_for_mcp() {
        let profile = json!({ "id": "p", "pages": [] });
        let page = json!({ "id": "pg", "keys": [] });
        let k = json!({ "id": "k", "kind": "action", "onPress": { "type": "macro", "steps": [{ "action": { "type": "twitch" }, "delayMs": 0 }] } });
        assert!(check_key(&profile, &page, &k, false).is_empty());
        assert_eq!(check_key(&profile, &page, &k, true).len(), 1);
    }
}
