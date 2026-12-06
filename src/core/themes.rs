//! Ready-made looks for a whole profile: background, key colors by type, label and icon color, corners and
//! spacing. Applying one keeps texts, icons, images and actions; only colors and shapes change.

use crate::tr;
use crate::util::JsonExt;
use serde_json::{Value, json};

pub struct Theme {
    pub id: &'static str,
    name: &'static str,
    description: &'static str,
    background: &'static str,
    key: &'static str,
    folder: &'static str,
    dynamic: &'static str,
    on: &'static str,
    label: &'static str,
    radius: i64,
    gap: i64,
}

impl Theme {
    pub fn name(&self) -> String {
        tr!(self.name)
    }
}

const ALL: &[Theme] = &[
    Theme {
        id: "graphite",
        name: "Grafite",
        description: "Il look predefinito: tasti grigio scuro su fondo quasi nero",
        background: "#0e0f13",
        key: "#2b2f3a",
        folder: "#23262f",
        dynamic: "#1f2a3a",
        on: "#1f7a4a",
        label: "#ffffff",
        radius: 18,
        gap: 12,
    },
    Theme {
        id: "midnight",
        name: "Mezzanotte",
        description: "Blu notte, tasti accesi in blu",
        background: "#0b1020",
        key: "#1b2440",
        folder: "#16203a",
        dynamic: "#1d2d52",
        on: "#2d5bd7",
        label: "#e8ecff",
        radius: 16,
        gap: 12,
    },
    Theme {
        id: "studio",
        name: "Studio",
        description: "Nero e grigi, gli interruttori accesi diventano rossi come una spia «in onda»",
        background: "#101010",
        key: "#1d1d1d",
        folder: "#262626",
        dynamic: "#1a1a1a",
        on: "#b3261e",
        label: "#f2f2f2",
        radius: 10,
        gap: 10,
    },
    Theme {
        id: "forest",
        name: "Bosco",
        description: "Verdi profondi con accensione color ambra",
        background: "#0f1714",
        key: "#1f3a2e",
        folder: "#183026",
        dynamic: "#22402f",
        on: "#b7791f",
        label: "#eef5ef",
        radius: 20,
        gap: 12,
    },
    Theme {
        id: "paper",
        name: "Carta",
        description: "Chiaro: tasti avorio su fondo sabbia, testo scuro",
        background: "#e6e1d6",
        key: "#fbfaf6",
        folder: "#f1ede3",
        dynamic: "#f6f3ea",
        on: "#cfe3c8",
        label: "#2a2722",
        radius: 14,
        gap: 12,
    },
    Theme {
        id: "contrast",
        name: "Alto contrasto",
        description: "Nero puro e testo bianco, accensione gialla: si legge da lontano",
        background: "#000000",
        key: "#161616",
        folder: "#161616",
        dynamic: "#161616",
        on: "#ffd400",
        label: "#ffffff",
        radius: 8,
        gap: 8,
    },
];

pub fn find(id: Option<&str>) -> Option<&'static Theme> {
    ALL.iter().find(|t| Some(t.id) == id)
}

pub fn describe() -> Value {
    Value::Array(
        ALL.iter()
            .map(|t| {
                json!({
                    "id": t.id, "name": tr!(t.name), "description": tr!(t.description),
                    "background": t.background, "key": t.key, "on": t.on, "label": t.label,
                })
            })
            .collect(),
    )
}

fn obj<'a>(v: &'a mut Value, key: &str) -> &'a mut serde_json::Map<String, Value> {
    if !v.get(key).is_some_and(Value::is_object) {
        v[key] = json!({});
    }
    v[key].as_object_mut().unwrap()
}

/// Applies a theme to a copy of the profile and returns it.
pub fn apply(profile: &Value, t: &Theme) -> Value {
    let mut p = profile.clone();
    if !p.is_object() {
        return p;
    }
    obj(&mut p, "background").insert("color".into(), json!(t.background));
    let layout = obj(&mut p, "layout");
    layout.insert("cornerRadius".into(), json!(t.radius));
    layout.insert("gapX".into(), json!(t.gap));
    layout.insert("gapY".into(), json!(t.gap));

    let Some(pages) = p.get_mut("pages").and_then(Value::as_array_mut) else { return p };
    for page in pages.iter_mut().filter(|x| x.is_object()) {
        if page.get("background").is_some_and(|b| b.is_object() && b.get("imageId").is_none_or(Value::is_null)) {
            page["background"] = Value::Null;
        }
        let Some(keys) = page.get_mut("keys").and_then(Value::as_array_mut) else { continue };
        for key in keys.iter_mut() {
            if !key.get("style").is_some_and(Value::is_object) {
                continue;
            }
            let color = match key.s("kind").unwrap_or("action") {
                "folder" => t.folder,
                "dynamic" | "slider" | "mixer" => t.dynamic,
                _ => t.key,
            };
            let style = &mut key["style"];
            obj(style, "bg").insert("color".into(), json!(color));
            if let Some(s) = style.as_object_mut() {
                s.remove("cornerRadius");
            }
            if let Some(l) = style.get_mut("label").and_then(Value::as_object_mut) {
                l.insert("color".into(), json!(t.label));
            }
            if let Some(i) = style.get_mut("icon").and_then(Value::as_object_mut).filter(|i| i.get("kind").and_then(Value::as_str) == Some("lucide")) {
                i.insert("color".into(), json!(t.label));
            }
            if let Some(on) = key.get_mut("toggle").and_then(|x| x.get_mut("onStyle")).and_then(Value::as_object_mut) {
                on.insert("bgColor".into(), json!(t.on));
                let icon_color = if t.id == "contrast" { "#000000" } else { t.label };
                if let Some(i) = on.get_mut("icon").and_then(Value::as_object_mut).filter(|i| i.get("kind").and_then(Value::as_str) == Some("lucide")) {
                    i.insert("color".into(), json!(icon_color));
                }
            }
            if let Some(s) = key.get_mut("slider").and_then(Value::as_object_mut) {
                s.insert("color".into(), json!(t.on));
            }
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_texts_and_actions() {
        let p = json!({ "id": "p", "pages": [{ "id": "a", "keys": [{ "id": "k", "kind": "action",
            "style": { "label": { "text": "Ciao" }, "bg": { "color": "#123456" }, "cornerRadius": 4 },
            "onPress": { "type": "media", "command": "mute" } }] }] });
        let out = apply(&p, find(Some("paper")).unwrap());
        let k = &out["pages"][0]["keys"][0];
        assert_eq!(k["style"]["label"]["text"], "Ciao");
        assert_eq!(k["style"]["bg"]["color"], "#fbfaf6");
        assert!(k["style"].get("cornerRadius").is_none());
        assert_eq!(k["onPress"]["command"], "mute");
        assert_eq!(out["background"]["color"], "#e6e1d6");
    }
}
