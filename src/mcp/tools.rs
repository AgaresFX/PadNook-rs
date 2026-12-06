//! The MCP tools: read the profiles, change keys, pages and folders, apply themes. Every change is checked with
//! the editor's rules (core/rules.rs), saved after a backup of the profile and sent at once to the connected
//! devices and editors. With "preview": true a change is only checked and shown, not saved.

use crate::app::App;
use crate::core::rules::{self, Cell, ORIENTATIONS};
use crate::core::themes;
use crate::mcp::protocol::text_result;
use crate::util::{JsonExt, random_bytes};
use crate::{log_info, platform, tr};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::Arc;

type R<T> = Result<T, String>;

// ---- Tool list -------------------------------------------------------------------------------

fn s(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}
fn int(description: &str) -> Value {
    json!({ "type": "integer", "description": description })
}
fn o(description: &str) -> Value {
    json!({ "type": "object", "description": description })
}
fn en(description: &str, values: &[&str]) -> Value {
    json!({ "type": "string", "description": description, "enum": values })
}

fn schema(props: &[(&str, Value)], required: &[&str]) -> Value {
    let mut p = Map::new();
    for (name, v) in props {
        p.insert((*name).into(), v.clone());
    }
    let mut o = json!({ "type": "object", "properties": p });
    if !required.is_empty() {
        o["required"] = json!(required);
    }
    o
}

fn tool(name: &str, description: &str, mut input: Value, read_only: bool) -> Value {
    if !read_only && name != "undo_last_ai_change" {
        input["properties"]["preview"] =
            json!({ "type": "boolean", "description": "Only check the change and show the resulting grid, without saving it." });
    }
    json!({
        "name": name,
        "description": description,
        "inputSchema": input,
        "annotations": { "readOnlyHint": read_only, "destructiveHint": name.starts_with("delete") },
    })
}

pub fn list() -> Value {
    let profile = ("profileId", s("Profile id (see list_profiles)."));
    let page = ("pageId", s("Page id (see list_profiles or get_profile)."));
    let key_page = ("pageId", s("Optional: page that holds the key (found by key id otherwise)."));
    let key = ("keyId", s("Key id (see get_page)."));
    let orient = ("orientation", en("Grid the position refers to. Default: both grids.", &["portrait", "landscape", "both"]));
    let position = ("position", o("{ r, c }: row and column (0-based). Default: the first free cell."));
    json!([
        tool("list_profiles", "Lists the PadNook profiles with their pages (id, name, kind, number of keys).", schema(&[], &[]), true),
        tool("get_profile", "Returns a whole profile as JSON (layout, background, pages, keys).", schema(&[profile.clone()], &["profileId"]), true),
        tool(
            "get_page",
            "Returns a page: an ASCII picture of each grid (portrait and landscape) with a legend, its keys, where every key is shown and which cells are free.",
            schema(&[profile.clone(), page.clone()], &["profileId", "pageId"]),
            true
        ),
        tool(
            "list_actions",
            "Describes the action types, key kinds and live sources PadNook supports on this computer, with the JSON shape of each. Read it before creating keys.",
            schema(&[], &[]),
            true
        ),
        tool("list_plugins", "Lists the installed plugins with their actions, fields and live sources.", schema(&[], &[]), true),
        tool("list_themes", "Lists the ready-made themes that apply_theme can use.", schema(&[], &[]), true),
        tool(
            "create_key",
            "Adds a key to a page. Give the kind and, as needed, label, icon, color, onPress, onLongPress, onDoubleTap and the kind's own section (toggle, live, slider, mixer). For folders use create_folder.",
            schema(
                &[
                    profile.clone(),
                    page.clone(),
                    ("kind", en("Key type. Default action.", &["action", "toggle", "dynamic", "slider", "mixer"])),
                    ("label", s("Text on the key.")),
                    ("icon", o("{ kind:'emoji'|'lucide'|'none', value, color? } e.g. { kind:'lucide', value:'Play' }.")),
                    ("color", s("Background color #rrggbb.")),
                    ("onPress", o("Action run by a tap (see list_actions).")),
                    ("onLongPress", o("Action run by a long press.")),
                    ("onDoubleTap", o("Action run by a double tap.")),
                    ("toggle", o("Toggle keys: { onAction, offAction, sameAction, onStyle }.")),
                    ("live", o("Dynamic keys: { source, format?, rules: [] }.")),
                    ("slider", o("Slider keys: { target, … }.")),
                    ("mixer", o("Mixer keys: { channels: [] }.")),
                    ("style", o("Advanced: style fields merged over the defaults ({ label, icon, bg, cornerRadius, pressAnim }).")),
                    ("span", o("{ w, h } in cells. Default 1×1.")),
                    position.clone(),
                    orient.clone(),
                ],
                &["profileId", "pageId"]
            ),
            false
        ),
        tool(
            "update_key",
            "Changes a key with a JSON merge patch (null removes a field). Shortcuts: label, color. The id cannot change, and a key cannot become or stop being a folder.",
            schema(
                &[
                    profile.clone(),
                    key_page.clone(),
                    key.clone(),
                    ("patch", o("JSON merge patch applied to the key, e.g. { \"onPress\": {…}, \"style\": { \"label\": { \"text\": \"Play\" } } }.")),
                    ("label", s("New text on the key.")),
                    ("color", s("New background color #rrggbb.")),
                ],
                &["profileId", "keyId"]
            ),
            false
        ),
        tool(
            "move_key",
            "Moves a key to a cell of the grid. If exactly one other key is there and it fits in the old place, the two keys swap, like in the editor.",
            schema(
                &[profile.clone(), key_page.clone(), key.clone(), ("r", int("Row, 0-based.")), ("c", int("Column, 0-based.")), orient.clone()],
                &["profileId", "keyId", "r", "c"]
            ),
            false
        ),
        tool(
            "delete_key",
            "Deletes a key. Deleting a folder key also deletes its folder pages.",
            schema(&[profile.clone(), key_page, key], &["profileId", "keyId"]),
            false
        ),
        tool(
            "create_page",
            "Adds a page to a profile.",
            schema(&[profile.clone(), ("name", s("Page name.")), ("kind", en("page (default) or soundpad (only sound keys).", &["page", "soundpad"]))], &["profileId", "name"]),
            false
        ),
        tool(
            "create_folder",
            "Adds a folder key to a page and its folder page (which starts with a Back key). Returns both ids.",
            schema(&[profile.clone(), page, ("name", s("Folder name.")), position, orient], &["profileId", "pageId", "name"]),
            false
        ),
        tool(
            "apply_theme",
            "Applies a theme to a profile: background, key colors, corners and spacing. Texts, icons and actions stay.",
            schema(&[profile, ("themeId", s("Theme id (see list_themes)."))], &["profileId", "themeId"]),
            false
        ),
        tool(
            "undo_last_ai_change",
            "Puts back the profile as it was before the last change made through MCP (the same as the editor's «Annulla ultima modifica AI» button).",
            schema(&[], &[]),
            false
        ),
    ])
}

// ---- Dispatch --------------------------------------------------------------------------------

/// Runs a tool and returns its MCP result (text content, isError on failure).
pub async fn call(app: &Arc<App>, name: &str, args: &Value) -> Value {
    let out: R<Value> = match name {
        "list_profiles" => Ok(list_profiles(app)),
        "get_profile" => req(args, "profileId").and_then(|id| find_profile(app, id)),
        "get_page" => get_page(app, args),
        "list_actions" => Ok(super::catalog::describe(platform::OS)),
        "list_plugins" => Ok(json!({ "plugins": [], "note": "This edition of PadNook does not support plugins yet." })),
        "list_themes" => Ok(json!({ "themes": themes::describe() })),
        "create_key" => create_key(app, args).await,
        "update_key" => update_key(app, args).await,
        "move_key" => move_key(app, args).await,
        "delete_key" => delete_key(app, args).await,
        "create_page" => create_page(app, args).await,
        "create_folder" => create_folder(app, args).await,
        "apply_theme" => apply_theme(app, args).await,
        "undo_last_ai_change" => undo(app).await,
        _ => Err(tr!("Strumento sconosciuto: {0}", name)),
    };
    match out {
        Ok(v) => text_result(serde_json::to_string_pretty(&v).unwrap_or_default(), false),
        Err(e) => text_result(e, true),
    }
}

fn req<'a>(args: &'a Value, name: &str) -> R<&'a str> {
    args.s(name).filter(|v| !v.is_empty()).ok_or_else(|| tr!("Manca il parametro {0}", name))
}

fn find_profile(app: &App, id: &str) -> R<Value> {
    app.config.profiles().into_iter().find(|p| p.s("id") == Some(id)).ok_or_else(|| tr!("Profilo non trovato: {0}", id))
}

fn pages(profile: &Value) -> &[Value] {
    profile.arr("pages").map(Vec::as_slice).unwrap_or(&[])
}

fn page_index(profile: &Value, id: &str) -> R<usize> {
    pages(profile).iter().position(|p| p.s("id") == Some(id)).ok_or_else(|| tr!("Pagina non trovata: {0}", id))
}

/// The page given, or the page that holds the key when no page is given.
fn page_of_key(profile: &Value, page_id: Option<&str>, key_id: &str) -> R<usize> {
    match page_id.filter(|p| !p.is_empty()) {
        Some(p) => page_index(profile, p),
        None => pages(profile)
            .iter()
            .position(|p| rules::keys_of(p).iter().any(|k| k.s("id") == Some(key_id)))
            .ok_or_else(|| tr!("Tasto non trovato: {0}", key_id)),
    }
}

fn key_index(page: &Value, id: &str) -> R<usize> {
    rules::keys_of(page).iter().position(|k| k.s("id") == Some(id)).ok_or_else(|| tr!("Tasto non trovato: {0}", id))
}

fn keys_mut(page: &mut Value) -> &mut Vec<Value> {
    if !page.get("keys").is_some_and(Value::is_array) {
        page["keys"] = json!([]);
    }
    page["keys"].as_array_mut().unwrap()
}

fn pages_mut(profile: &mut Value) -> &mut Vec<Value> {
    if !profile.get("pages").is_some_and(Value::is_array) {
        profile["pages"] = json!([]);
    }
    profile["pages"].as_array_mut().unwrap()
}

fn new_id(prefix: &str) -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let id: String = random_bytes(8).iter().map(|b| CHARS[*b as usize % CHARS.len()] as char).collect();
    format!("{prefix}_{id}")
}

fn orientations_of(args: &Value) -> Vec<&'static str> {
    match args.s("orientation") {
        Some("portrait") => vec!["portrait"],
        Some("landscape") => vec!["landscape"],
        _ => ORIENTATIONS.to_vec(),
    }
}

fn label_of(key: &Value) -> Option<&str> {
    key.get("style").and_then(|s| s.get("label")).and_then(|l| l.s("text")).filter(|t| !t.is_empty())
}

fn display_name(key: &Value, fallback: &str) -> String {
    label_of(key).map(|t| format!("«{t}»")).unwrap_or_else(|| fallback.to_string())
}

// ---- Reading ---------------------------------------------------------------------------------

fn list_profiles(app: &App) -> Value {
    let list: Vec<Value> = app
        .config
        .profiles()
        .iter()
        .map(|p| {
            let pgs: Vec<Value> = pages(p)
                .iter()
                .map(|pg| json!({ "id": pg.s("id"), "name": pg.s("name"), "kind": pg.s("kind").unwrap_or("page"), "keys": rules::keys_of(pg).len() }))
                .collect();
            json!({ "id": p.s("id"), "name": p.s("name"), "autoApps": p.get("auto").and_then(|a| a.get("apps")), "pages": pgs })
        })
        .collect();
    json!({ "profiles": list })
}

/// Letter used for a key in the ASCII grid.
fn glyph(i: usize) -> char {
    const G: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    G.get(i).map(|b| *b as char).unwrap_or('#')
}

/// The page as text, one picture per orientation, so a model can "see" the layout.
fn ascii(profile: &Value, page: &Value) -> String {
    let keys = rules::keys_of(page);
    let mut out = String::new();
    for &o in ORIENTATIONS {
        let (rows, cols) = rules::grid(profile, page, o);
        let (placed, hidden) = rules::place(keys, rows, cols, o);
        let mut cells = vec!['.'; (rows * cols) as usize];
        for p in &placed {
            for y in p.cell.r..p.cell.r + p.cell.h {
                for x in p.cell.c..p.cell.c + p.cell.w {
                    cells[(y * cols + x) as usize] = glyph(p.index);
                }
            }
        }
        out.push_str(&format!("{o} {cols}×{rows}\n   "));
        for c in 0..cols {
            out.push_str(&format!("{c:>2} "));
        }
        out.push('\n');
        for r in 0..rows {
            out.push_str(&format!("{r:>2} "));
            for c in 0..cols {
                out.push_str(&format!(" {} ", cells[(r * cols + c) as usize]));
            }
            out.push('\n');
        }
        if !hidden.is_empty() {
            let names: Vec<String> = hidden.iter().map(|&i| glyph(i).to_string()).collect();
            out.push_str(&format!("not shown (no room): {}\n", names.join(" ")));
        }
        out.push('\n');
    }
    out.push_str("legend:\n");
    for (i, k) in keys.iter().enumerate() {
        out.push_str(&format!("{} = {} {} {}\n", glyph(i), k.s("id").unwrap_or("?"), k.s("kind").unwrap_or("action"), label_of(k).map(|t| format!("«{t}»")).unwrap_or_default()));
    }
    out
}

fn get_page(app: &App, args: &Value) -> R<Value> {
    let profile = find_profile(app, req(args, "profileId")?)?;
    let page = &pages(&profile)[page_index(&profile, req(args, "pageId")?)?];
    let keys = rules::keys_of(page);
    let mut grids = Map::new();
    for &o in ORIENTATIONS {
        let (rows, cols) = rules::grid(&profile, page, o);
        let (placed, hidden) = rules::place(keys, rows, cols, o);
        let mut free = Vec::new();
        for r in 0..rows {
            for c in 0..cols {
                let me = Cell { r, c, w: 1, h: 1 };
                if !placed.iter().any(|p| p.cell.overlaps(&me)) {
                    free.push(json!({ "r": r, "c": c }));
                }
            }
        }
        let placed_json: Vec<Value> = placed
            .iter()
            .map(|p| json!({ "keyId": keys[p.index].s("id"), "r": p.cell.r, "c": p.cell.c, "w": p.cell.w, "h": p.cell.h }))
            .collect();
        let hidden_json: Vec<Value> = hidden.iter().map(|&i| json!(keys[i].s("id"))).collect();
        grids.insert(o.into(), json!({ "rows": rows, "cols": cols, "keys": placed_json, "hidden": hidden_json, "free": free }));
    }
    Ok(json!({ "picture": ascii(&profile, page), "page": page, "grid": grids }))
}

// ---- Changes ---------------------------------------------------------------------------------

/// Runs a change on a copy of the profile, checks it, saves a backup of the old one, saves and broadcasts.
/// With preview it stops after the checks and shows the pages that would change.
async fn mutate(app: &Arc<App>, tool: &str, args: &Value, profile_id: &str, change: impl FnOnce(&mut Value) -> R<(String, Value)>) -> R<Value> {
    let _g = app.mcp.gate.lock().await;
    let before = find_profile(app, profile_id)?;
    let mut after = before.clone();
    let (summary, mut result) = change(&mut after)?;
    let problems = rules::check_structure(&after);
    if !problems.is_empty() {
        return Err(problems.join("\n"));
    }
    result["summary"] = json!(summary);
    if args.bool_("preview") == Some(true) {
        let changed: Vec<String> = pages(&after)
            .iter()
            .filter(|p| !pages(&before).iter().any(|b| b == *p))
            .map(|p| format!("page «{}» ({})\n{}", p.s("name").unwrap_or(""), p.s("id").unwrap_or(""), ascii(&after, p)))
            .collect();
        result["preview"] = json!(true);
        result["saved"] = json!(false);
        result["pictures"] = json!(changed);
        return Ok(result);
    }
    let rev = app.config.put_profile(&after, true)?;
    if let Err(e) = app.mcp.backups.save(profile_id, Some(&before), tool, &summary) {
        crate::log_error!("MCP backup not saved: {e}");
    }
    app.hub.profile_changed(&after, rev);
    app.hub.mcp_changed();
    log_info!("MCP {tool}: {summary}");
    result["ok"] = json!(true);
    Ok(result)
}

/// What this computer cannot do (macOS: per-app volume), so Claude does not build keys that would fail.
fn os_problems(key: &Value) -> Vec<String> {
    if platform::OS != "mac" {
        return vec![];
    }
    let mut found = false;
    let mut visit = |a: &Value| {
        if a.s("type") == Some("media") && a.s("command").is_some_and(|c| c.starts_with("app")) {
            found = true;
        }
    };
    fn walk(a: &Value, f: &mut dyn FnMut(&Value)) {
        if !a.is_object() {
            return;
        }
        f(a);
        for step in a.arr("steps").into_iter().flatten() {
            if let Some(x) = step.get("action") {
                walk(x, f);
            }
        }
        for b in ["then", "else"] {
            if let Some(x) = a.get(b) {
                walk(x, f);
            }
        }
    }
    for k in ["onPress", "onLongPress", "onDoubleTap"] {
        if let Some(a) = key.get(k) {
            walk(a, &mut visit);
        }
    }
    if let Some(t) = key.get("toggle") {
        for k in ["onAction", "offAction"] {
            if let Some(a) = t.get(k) {
                walk(a, &mut visit);
            }
        }
    }
    let slider_app = key.get("slider").and_then(|s| s.s("target")) == Some("app");
    let mixer_app = key.get("mixer").and_then(|m| m.arr("channels")).is_some_and(|c| c.iter().any(|ch| ch.s("target") == Some("app")));
    if found || slider_app || mixer_app {
        vec![tr!("Sul Mac il volume delle singole app non è disponibile")]
    } else {
        vec![]
    }
}

fn check(profile: &Value, page_idx: usize, key: &Value) -> R<()> {
    let mut errors = rules::check_key(profile, &pages(profile)[page_idx], key, true);
    errors.extend(os_problems(key));
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
}

fn default_style() -> Value {
    json!({
        "label": { "text": "", "size": 13, "color": "#ffffff", "position": "bottom" },
        "icon": { "kind": "emoji", "value": "" },
        "bg": { "color": "#2b2f3a" },
    })
}

fn back_key() -> Value {
    json!({
        "id": new_id("k"),
        "span": { "w": 1, "h": 1 },
        "pos": { "portrait": { "r": 0, "c": 0 }, "landscape": { "r": 0, "c": 0 } },
        "style": {
            "label": { "text": tr!("Indietro"), "size": 13, "color": "#ffffff", "position": "bottom" },
            "icon": { "kind": "lucide", "value": "ArrowLeft", "color": "#ffffff" },
            "bg": { "color": "#1b1d24" },
        },
        "kind": "action",
        "onPress": { "type": "navigate", "target": "back" },
        "onLongPress": null,
    })
}

/// RFC 7396 merge patch.
fn merge(target: &mut Value, patch: &Value) {
    let Some(p) = patch.as_object() else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = json!({});
    }
    let t = target.as_object_mut().unwrap();
    for (k, v) in p {
        if v.is_null() {
            t.remove(k);
        } else if v.is_object() && t.get(k).is_some_and(Value::is_object) {
            merge(t.get_mut(k).unwrap(), v);
        } else {
            t.insert(k.clone(), v.clone());
        }
    }
}

/// Puts the key at the given cell, or in the first free cell, in the requested orientations.
fn place_new(profile: &Value, page_idx: usize, key: &mut Value, args: &Value) -> R<()> {
    let w = key.get("span").and_then(|s| s.int("w")).unwrap_or(1);
    let h = key.get("span").and_then(|s| s.int("h")).unwrap_or(1);
    if !key.get("pos").is_some_and(Value::is_object) {
        key["pos"] = json!({});
    }
    let page = &pages(profile)[page_idx];
    for o in orientations_of(args) {
        if let Some(at) = args.get("position").filter(|p| p.is_object()) {
            key["pos"][o] = json!({ "r": at.int("r").unwrap_or(0), "c": at.int("c").unwrap_or(0) });
            continue;
        }
        let (r, c) = rules::free_cell(profile, page, o, w, h, key.s("id"))
            .ok_or_else(|| tr!("Nella griglia {0} non c'è spazio per un tasto {1}×{2}", rules::orientation_name(o), w, h))?;
        key["pos"][o] = json!({ "r": r, "c": c });
    }
    Ok(())
}

async fn create_key(app: &Arc<App>, args: &Value) -> R<Value> {
    let profile_id = req(args, "profileId")?;
    let page_id = req(args, "pageId")?;
    mutate(app, "create_key", args, profile_id, |profile| {
        let pi = page_index(profile, page_id)?;
        let kind = args.s("kind").unwrap_or("action");
        if kind == "folder" {
            return Err(tr!("Per le cartelle usa create_folder"));
        }
        let mut style = default_style();
        if let Some(st) = args.get("style").filter(|x| x.is_object()) {
            merge(&mut style, st);
        }
        let span = args.get("span").filter(|x| x.is_object());
        let mut key = json!({
            "id": new_id("k"),
            "span": {
                "w": span.and_then(|x| x.int("w")).unwrap_or(1).max(1),
                "h": span.and_then(|x| x.int("h")).unwrap_or(1).max(1),
            },
            "pos": {},
            "kind": kind,
            "onPress": args.get("onPress").cloned().unwrap_or(Value::Null),
            "onLongPress": args.get("onLongPress").cloned().unwrap_or(Value::Null),
        });
        if let Some(d) = args.get("onDoubleTap").filter(|x| x.is_object()) {
            key["onDoubleTap"] = d.clone();
        }
        match kind {
            "toggle" => {
                key["toggle"] = args.get("toggle").filter(|x| x.is_object()).cloned().unwrap_or_else(|| {
                    json!({ "onAction": args.get("onPress").cloned().unwrap_or(Value::Null), "offAction": null, "sameAction": true, "onStyle": { "bgColor": "#1f7a4a" } })
                });
                key["onPress"] = Value::Null;
            }
            "dynamic" => {
                let mut live = args.get("live").filter(|x| x.is_object()).cloned().unwrap_or_else(|| json!({ "source": "clock", "format": "time" }));
                if !live.get("rules").is_some_and(Value::is_array) {
                    live["rules"] = json!([]);
                }
                key["live"] = live;
                let has_text = args.get("style").and_then(|x| x.get("label")).and_then(|l| l.get("text")).is_some();
                if args.get("label").is_none() && !has_text {
                    style["label"]["text"] = json!("{text}");
                    style["label"]["position"] = json!("center");
                }
            }
            "slider" => key["slider"] = args.get("slider").filter(|x| x.is_object()).cloned().unwrap_or_else(|| json!({ "target": "vol" })),
            "mixer" => key["mixer"] = args.get("mixer").filter(|x| x.is_object()).cloned().unwrap_or_else(|| json!({ "channels": [{ "target": "vol" }] })),
            _ => {}
        }
        if let Some(l) = args.s("label") {
            style["label"]["text"] = json!(l);
        }
        if let Some(c) = args.s("color") {
            style["bg"]["color"] = json!(c);
        }
        if let Some(i) = args.get("icon").filter(|x| x.is_object()) {
            style["icon"] = i.clone();
        }
        key["style"] = style;

        place_new(profile, pi, &mut key, args)?;
        check(profile, pi, &key)?;
        let id = key.s("id").unwrap_or("").to_string();
        let name = display_name(&key, kind);
        let page_name = pages(profile)[pi].s("name").unwrap_or(page_id).to_string();
        keys_mut(&mut pages_mut(profile)[pi]).push(key);
        Ok((tr!("Creato il tasto {0} nella pagina «{1}»", name, page_name), json!({ "keyId": id })))
    })
    .await
}

async fn update_key(app: &Arc<App>, args: &Value) -> R<Value> {
    let profile_id = req(args, "profileId")?;
    let key_id = req(args, "keyId")?;
    mutate(app, "update_key", args, profile_id, |profile| {
        let pi = page_of_key(profile, args.s("pageId"), key_id)?;
        let ki = key_index(&pages(profile)[pi], key_id)?;
        let mut key = rules::keys_of(&pages(profile)[pi])[ki].clone();
        let was_folder = key.s("kind") == Some("folder");
        let folder_page = key.s("folderPageId").map(str::to_string);
        if let Some(p) = args.get("patch").filter(|x| x.is_object()) {
            merge(&mut key, p);
        }
        if let Some(l) = args.s("label") {
            if key.get("style").and_then(|x| x.get("label")).is_some_and(Value::is_object) {
                key["style"]["label"]["text"] = json!(l);
            }
        }
        if let Some(c) = args.s("color") {
            if key.get("style").and_then(|x| x.get("bg")).is_some_and(Value::is_object) {
                key["style"]["bg"]["color"] = json!(c);
            }
        }
        if key.s("id") != Some(key_id) {
            return Err(tr!("L'id di un tasto non si può cambiare"));
        }
        let is_folder = key.s("kind") == Some("folder");
        if was_folder != is_folder || (is_folder && key.s("folderPageId").map(str::to_string) != folder_page) {
            return Err(tr!("Un tasto non può diventare o smettere di essere una cartella: eliminalo e creane un altro"));
        }
        keys_mut(&mut pages_mut(profile)[pi])[ki] = key.clone();
        check(profile, pi, &key)?;
        Ok((tr!("Modificato il tasto {0}", display_name(&key, key_id)), json!({ "key": key })))
    })
    .await
}

async fn move_key(app: &Arc<App>, args: &Value) -> R<Value> {
    let profile_id = req(args, "profileId")?;
    let key_id = req(args, "keyId")?;
    let r = args.int("r").ok_or_else(|| tr!("Manca il parametro {0}", "r"))?;
    let c = args.int("c").ok_or_else(|| tr!("Manca il parametro {0}", "c"))?;
    mutate(app, "move_key", args, profile_id, |profile| {
        let pi = page_of_key(profile, args.s("pageId"), key_id)?;
        for o in orientations_of(args) {
            move_in(profile, pi, key_id, o, r, c)?;
        }
        Ok((tr!("Spostato il tasto {0} in riga {1}, colonna {2}", key_id, r, c), json!({})))
    })
    .await
}

/// Same rules as the editor's drag and drop (webapp keyOps.ts moveKey).
fn move_in(profile: &mut Value, pi: usize, key_id: &str, o: &str, r: i64, c: i64) -> R<()> {
    let (rows, cols) = rules::grid(profile, &pages(profile)[pi], o);
    let keys = rules::keys_of(&pages(profile)[pi]).to_vec();
    let (placed, _) = rules::place(&keys, rows, cols, o);
    let me = placed
        .iter()
        .find(|p| keys[p.index].s("id") == Some(key_id))
        .copied()
        .ok_or_else(|| tr!("Il tasto {0} non entra nella griglia {1}: allarga la griglia o riducilo", key_id, rules::orientation_name(o)))?;
    if me.cell.r == r && me.cell.c == c {
        return Ok(());
    }
    if r < 0 || c < 0 || r + me.cell.h > rows || c + me.cell.w > cols {
        return Err(tr!("La posizione riga {0}, colonna {1} esce dalla griglia ({2}×{3})", r, c, cols, rows));
    }
    let target = Cell { r, c, w: me.cell.w, h: me.cell.h };
    let others: Vec<_> = placed.iter().filter(|p| p.index != me.index).copied().collect();
    let hit: Vec<_> = others.iter().filter(|p| p.cell.overlaps(&target)).copied().collect();
    if hit.len() > 1 {
        return Err(tr!("Non c'è spazio per il tasto in quel punto"));
    }
    let swap = hit.first().copied();
    if let Some(sw) = swap {
        let back = Cell { r: me.cell.r, c: me.cell.c, w: sw.cell.w, h: sw.cell.h };
        let fits = back.r + back.h <= rows
            && back.c + back.w <= cols
            && !back.overlaps(&target)
            && !others.iter().any(|x| x.index != sw.index && x.cell.overlaps(&back));
        if !fits {
            return Err(tr!("Non c'è spazio per il tasto in quel punto"));
        }
    }
    // Like the editor: every visible key gets an explicit position first, so auto-placed keys don't jump.
    let list = keys_mut(&mut pages_mut(profile)[pi]);
    let set = |k: &mut Value, r: i64, c: i64| {
        if !k.get("pos").is_some_and(Value::is_object) {
            k["pos"] = json!({});
        }
        k["pos"][o] = json!({ "r": r, "c": c });
    };
    for p in &placed {
        set(&mut list[p.index], p.cell.r, p.cell.c);
    }
    set(&mut list[me.index], r, c);
    if let Some(sw) = swap {
        set(&mut list[sw.index], me.cell.r, me.cell.c);
    }
    Ok(())
}

fn folder_tree(profile: &Value, page_id: &str, acc: &mut HashSet<String>) {
    let Some(page) = pages(profile).iter().find(|p| p.s("id") == Some(page_id)) else { return };
    for k in rules::keys_of(page) {
        if k.s("kind") == Some("folder") {
            if let Some(f) = k.s("folderPageId") {
                if acc.insert(f.to_string()) {
                    folder_tree(profile, f, acc);
                }
            }
        }
    }
}

async fn delete_key(app: &Arc<App>, args: &Value) -> R<Value> {
    let profile_id = req(args, "profileId")?;
    let key_id = req(args, "keyId")?;
    mutate(app, "delete_key", args, profile_id, |profile| {
        let pi = page_of_key(profile, args.s("pageId"), key_id)?;
        let ki = key_index(&pages(profile)[pi], key_id)?;
        let key = keys_mut(&mut pages_mut(profile)[pi]).remove(ki);
        let mut removed = 0;
        if key.s("kind") == Some("folder") {
            if let Some(fid) = key.s("folderPageId") {
                let mut ids = HashSet::from([fid.to_string()]);
                folder_tree(profile, fid, &mut ids);
                let list = pages_mut(profile);
                let n = list.len();
                list.retain(|p| !p.s("id").is_some_and(|id| ids.contains(id)));
                removed = n - list.len();
            }
        }
        let name = display_name(&key, key_id);
        let summary = if removed > 0 { tr!("Eliminata la cartella {0} con {1} pagine", name, removed) } else { tr!("Eliminato il tasto {0}", name) };
        Ok((summary, json!({})))
    })
    .await
}

async fn create_page(app: &Arc<App>, args: &Value) -> R<Value> {
    let profile_id = req(args, "profileId")?;
    let name = req(args, "name")?;
    let kind = if args.s("kind") == Some("soundpad") { "soundpad" } else { "page" };
    mutate(app, "create_page", args, profile_id, |profile| {
        let id = new_id("pg");
        let keys = if kind == "soundpad" { json!([back_key()]) } else { json!([]) };
        pages_mut(profile).push(json!({ "id": id, "name": name, "kind": kind, "keys": keys }));
        Ok((tr!("Creata la pagina «{0}»", name), json!({ "pageId": id })))
    })
    .await
}

async fn create_folder(app: &Arc<App>, args: &Value) -> R<Value> {
    let profile_id = req(args, "profileId")?;
    let page_id = req(args, "pageId")?;
    let name = req(args, "name")?;
    mutate(app, "create_folder", args, profile_id, |profile| {
        let pi = page_index(profile, page_id)?;
        if pages(profile)[pi].s("kind") == Some("soundpad") {
            return Err(tr!("In una pagina Soundpad puoi mettere solo tasti soundpad"));
        }
        let folder_id = new_id("pg");
        let mut style = default_style();
        style["label"]["text"] = json!(name);
        style["icon"] = json!({ "kind": "lucide", "value": "Folder", "color": "#ffffff" });
        let mut key = json!({
            "id": new_id("k"),
            "span": { "w": 1, "h": 1 },
            "pos": {},
            "style": style,
            "kind": "folder",
            "onPress": null,
            "onLongPress": null,
            "folderPageId": folder_id,
        });
        place_new(profile, pi, &mut key, args)?;
        check(profile, pi, &key)?;
        let key_id = key.s("id").unwrap_or("").to_string();
        keys_mut(&mut pages_mut(profile)[pi]).push(key);
        pages_mut(profile).push(json!({ "id": folder_id, "name": name, "kind": "folder", "keys": [back_key()] }));
        Ok((tr!("Creata la cartella «{0}»", name), json!({ "keyId": key_id, "folderPageId": folder_id })))
    })
    .await
}

async fn apply_theme(app: &Arc<App>, args: &Value) -> R<Value> {
    let profile_id = req(args, "profileId")?;
    let id = req(args, "themeId")?;
    let theme = themes::find(Some(id)).ok_or_else(|| tr!("Tema non trovato: {0}", id))?;
    mutate(app, "apply_theme", args, profile_id, |profile| {
        *profile = themes::apply(profile, theme);
        Ok((tr!("Applicato il tema «{0}»", theme.name()), json!({})))
    })
    .await
}

/// Restores the newest backup (also used by the editor button).
pub async fn undo(app: &Arc<App>) -> R<Value> {
    let _g = app.mcp.gate.lock().await;
    let (entry, profile) = app.mcp.backups.pop_latest().ok_or_else(|| tr!("Non ci sono modifiche AI da annullare"))?;
    match profile {
        None => {
            let rev = app.config.delete_profile(&entry.profile_id)?;
            app.hub.profile_deleted(&entry.profile_id, rev);
        }
        Some(p) => {
            let rev = app.config.put_profile(&p, false)?;
            app.hub.profile_changed(&p, rev);
        }
    }
    app.hub.mcp_changed();
    log_info!("MCP undo: {} ({})", entry.tool, entry.summary);
    Ok(json!({
        "ok": true,
        "summary": tr!("Annullata la modifica: {0}", entry.summary),
        "remaining": app.mcp.backups.list().len(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_patch() {
        let mut k = json!({ "a": 1, "style": { "label": { "text": "x", "size": 13 } } });
        merge(&mut k, &json!({ "a": null, "style": { "label": { "text": "y" } } }));
        assert_eq!(k, json!({ "style": { "label": { "text": "y", "size": 13 } } }));
    }

    #[test]
    fn swap_like_the_editor() {
        let mut p = json!({ "id": "p", "pages": [{ "id": "pg", "kind": "page", "keys": [
            { "id": "a", "span": { "w": 1, "h": 1 }, "pos": {} },
            { "id": "b", "span": { "w": 1, "h": 1 }, "pos": {} }
        ] }] });
        move_in(&mut p, 0, "a", "landscape", 0, 1).unwrap();
        assert_eq!(p["pages"][0]["keys"][0]["pos"]["landscape"], json!({ "r": 0, "c": 1 }));
        assert_eq!(p["pages"][0]["keys"][1]["pos"]["landscape"], json!({ "r": 0, "c": 0 }));
    }

    #[test]
    fn ascii_shows_keys() {
        let p = json!({ "id": "p", "pages": [] });
        let page = json!({ "id": "pg", "keys": [{ "id": "a", "span": { "w": 2, "h": 1 }, "pos": {} }] });
        let pic = ascii(&p, &page);
        assert!(pic.contains("landscape 5×3"));
        assert!(pic.contains(" A  A  . "));
        assert!(pic.contains("A = a action"));
    }
}
