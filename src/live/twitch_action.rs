//! Twitch actions on the logged-in user's own channel (Helix).

use super::twitch::Twitch;
use crate::app::App;
use crate::core::templating::Escape;
use crate::util::{AResult, JsonExt, truncate_chars};
use crate::{log_info, tr};
use reqwest::Method;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const COLORS: &[&str] = &["primary", "blue", "green", "orange", "purple"];

fn first(r: &Option<Value>) -> Option<Value> {
    r.as_ref().and_then(|r| r.get("data")).and_then(|d| d.get(0)).cloned()
}

pub async fn run(app: &Arc<App>, a: &Value) -> AResult<()> {
    let tw = &app.twitch;
    let id = tw.require_user()?;
    let text = |field: &str, max: usize| -> AResult<String> { Ok(truncate_chars(app.templating.fill(a.s(field), Escape::None)?.trim(), max)) };
    let list = |field: &str| -> AResult<Vec<String>> {
        let mut out = Vec::new();
        for c in a.arr(field).into_iter().flatten() {
            let t = app.templating.fill(c.as_str(), Escape::None)?.trim().to_string();
            if !t.is_empty() {
                out.push(truncate_chars(&t, 25));
            }
        }
        Ok(out)
    };
    let cmd = a.s("command").unwrap_or("");
    match cmd {
        "marker" => {
            tw.helix(Method::POST, "streams/markers", None, Some(json!({ "user_id": id, "description": text("description", 140)? })), None).await?;
        }
        "clip" => {
            let r = tw.helix(Method::POST, "clips", Some(&format!("broadcaster_id={id}")), None, None).await?;
            let clip_id = first(&r).and_then(|c| c.s("id").map(str::to_string)).ok_or_else(|| tr!("Twitch non ha creato la clip"))?;
            let url = format!("https://clips.twitch.tv/{clip_id}");
            set_clipboard(&url).await;
            tw.publish_last("clip", &url, Some(&tr!("link copiato negli appunti")), false);
            let tw = tw.clone();
            tokio::spawn(async move { confirm_clip(tw, clip_id).await });
        }
        "channel" => {
            let mut body = serde_json::Map::new();
            let title = text("title", 140)?;
            if !title.is_empty() {
                body.insert("title".into(), json!(title));
            }
            if let Some(game) = a.s("gameId").filter(|g| !g.is_empty()) {
                body.insert("game_id".into(), json!(game));
            }
            let tags: Vec<String> = a.arr("tags").into_iter().flatten().filter_map(Value::as_str).map(|t| t.replace(' ', "")).filter(|t| !t.is_empty()).take(10).collect();
            if !tags.is_empty() {
                body.insert("tags".into(), json!(tags));
            }
            if body.is_empty() {
                return Err(tr!("Nessun titolo, categoria o tag da impostare"));
            }
            tw.helix(Method::PATCH, "channels", Some(&format!("broadcaster_id={id}")), Some(Value::Object(body)), None).await?;
        }
        "commercial" => {
            let length = a.int("length").unwrap_or(30).clamp(30, 180);
            let r = tw.helix(Method::POST, "channels/commercial", None, Some(json!({ "broadcaster_id": id, "length": length })), None).await?;
            if let Some(d) = first(&r) {
                if let Some(retry) = d.int("retry_after").filter(|r| *r > 0) {
                    tw.publish_last("ad", &format!("{} s", d.int("length").unwrap_or(length)), Some(&tr!("prossima tra {0} min", retry / 60)), false);
                }
            }
        }
        "chat" => {
            let msg = text("message", 500)?;
            if msg.is_empty() {
                return Err(tr!("Messaggio vuoto"));
            }
            let r = tw.helix(Method::POST, "chat/messages", None, Some(json!({ "broadcaster_id": id, "sender_id": id, "message": msg })), None).await?;
            if let Some(sent) = first(&r) {
                if sent.bool_("is_sent") == Some(false) {
                    let why = sent.get("drop_reason").and_then(|d| d.s("message")).map(str::to_string).unwrap_or_else(|| tr!("bloccato da Twitch"));
                    return Err(tr!("Messaggio non inviato: {0}", why));
                }
            }
        }
        "announce" => {
            let msg = text("message", 500)?;
            if msg.is_empty() {
                return Err(tr!("Annuncio vuoto"));
            }
            let color = a.s("color").filter(|c| COLORS.contains(c)).unwrap_or("primary");
            tw.helix(Method::POST, "chat/announcements", Some(&format!("broadcaster_id={id}&moderator_id={id}")), Some(json!({ "message": msg, "color": color })), None).await?;
        }
        "shoutout" => {
            let (to, _) = tw.user_by_login(&text("channel", 100)?).await?;
            tw.helix(Method::POST, "chat/shoutouts", Some(&format!("from_broadcaster_id={id}&to_broadcaster_id={to}&moderator_id={id}")), None, None).await?;
        }
        "raid" => {
            let (to, _) = tw.user_by_login(&text("channel", 100)?).await?;
            tw.helix(Method::POST, "raids", Some(&format!("from_broadcaster_id={id}&to_broadcaster_id={to}")), None, None).await?;
        }
        "raidCancel" => {
            tw.helix(Method::DELETE, "raids", Some(&format!("broadcaster_id={id}")), None, None).await?;
        }
        "chatMode" => chat_mode(tw, a, &id).await?,
        "poll" => {
            let choices = list("choices")?;
            if !(2..=5).contains(&choices.len()) {
                return Err(tr!("Il sondaggio richiede da 2 a 5 scelte"));
            }
            let title = text("title", 60)?;
            if title.is_empty() {
                return Err(tr!("Domanda del sondaggio mancante"));
            }
            let choices: Vec<Value> = choices.into_iter().map(|c| json!({ "title": c })).collect();
            let body = json!({ "broadcaster_id": id, "title": title, "choices": choices, "duration": a.int("durationSec").unwrap_or(120).clamp(15, 1800) });
            tw.helix(Method::POST, "polls", None, Some(body), None).await?;
        }
        "pollEnd" => {
            let poll = find_active(tw, "polls", &id, &["ACTIVE"]).await?.ok_or_else(|| tr!("Nessun sondaggio in corso"))?;
            let status = if a.bool_("archive") == Some(true) { "ARCHIVED" } else { "TERMINATED" };
            tw.helix(Method::PATCH, "polls", None, Some(json!({ "broadcaster_id": id, "id": poll.s("id"), "status": status })), None).await?;
        }
        "prediction" => {
            let outcomes = list("outcomes")?;
            if !(2..=10).contains(&outcomes.len()) {
                return Err(tr!("Il pronostico richiede da 2 a 10 esiti"));
            }
            let title = text("title", 45)?;
            if title.is_empty() {
                return Err(tr!("Domanda del pronostico mancante"));
            }
            let outcomes: Vec<Value> = outcomes.into_iter().map(|c| json!({ "title": c })).collect();
            let body = json!({ "broadcaster_id": id, "title": title, "outcomes": outcomes, "prediction_window": a.int("windowSec").unwrap_or(120).clamp(1, 1800) });
            tw.helix(Method::POST, "predictions", None, Some(body), None).await?;
        }
        "predictionLock" | "predictionCancel" | "predictionResolve" => {
            let pred = find_active(tw, "predictions", &id, &["ACTIVE", "LOCKED"]).await?.ok_or_else(|| tr!("Nessun pronostico in corso"))?;
            let status = match cmd {
                "predictionLock" => "LOCKED",
                "predictionCancel" => "CANCELED",
                _ => "RESOLVED",
            };
            let mut body = json!({ "broadcaster_id": id, "id": pred.s("id"), "status": status });
            if cmd == "predictionResolve" {
                let outcomes = pred.arr("outcomes").cloned().unwrap_or_default();
                let n = a.int("outcome").unwrap_or(1);
                if n < 1 || n as usize > outcomes.len() {
                    return Err(tr!("Esito {0} inesistente: il pronostico ne ha {1}", n, outcomes.len()));
                }
                body["winning_outcome_id"] = json!(outcomes[n as usize - 1].s("id"));
            }
            tw.helix(Method::PATCH, "predictions", None, Some(body), None).await?;
        }
        _ => return Err(tr!("Comando Twitch non valido")),
    }
    tw.kick();
    Ok(())
}

async fn find_active(tw: &Arc<Twitch>, kind: &str, id: &str, statuses: &[&str]) -> AResult<Option<Value>> {
    let r = tw.helix(Method::GET, kind, Some(&format!("broadcaster_id={id}&first=5")), None, None).await?;
    Ok(r.as_ref().and_then(|r| r.arr("data")).into_iter().flatten().find(|p| p.s("status").is_some_and(|s| statuses.contains(&s))).cloned())
}

/// slow / follower / sub / emote: on, off or toggle (reads the real state first).
async fn chat_mode(tw: &Arc<Twitch>, a: &Value, id: &str) -> AResult<()> {
    let mode = a.s("mode").unwrap_or("slow");
    let field = match mode {
        "slow" => "slow_mode",
        "follower" => "follower_mode",
        "sub" => "subscriber_mode",
        "emote" => "emote_mode",
        _ => return Err(tr!("Modalità chat non valida")),
    };
    let on = match a.s("set").unwrap_or("toggle") {
        "toggle" => !tw.chat_settings().await?.bool_(field).unwrap_or(false),
        s => s == "on",
    };
    let mut body = json!({ field: on });
    if on && mode == "slow" {
        body["slow_mode_wait_time"] = json!(a.int("seconds").unwrap_or(30).clamp(3, 120));
    }
    if on && mode == "follower" {
        body["follower_mode_duration"] = json!(a.int("minutes").unwrap_or(0).clamp(0, 129_600));
    }
    let r = tw.helix(Method::PATCH, "chat/settings", Some(&format!("broadcaster_id={id}&moderator_id={id}")), Some(body), None).await?;
    if let Some(s) = first(&r) {
        tw.publish_chat_settings(&s);
    }
    Ok(())
}

/// Clips are processed asynchronously: Get Clips returns it once ready (up to ~60 s).
async fn confirm_clip(tw: Arc<Twitch>, clip_id: String) {
    for _ in 0..12 {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if let Ok(r) = tw.helix(Method::GET, "clips", Some(&format!("id={clip_id}")), None, None).await {
            if let Some(c) = first(&r) {
                let url = c.s("url").map(str::to_string).unwrap_or_else(|| format!("https://clips.twitch.tv/{clip_id}"));
                tw.publish_last("clip", &url, Some(&tr!("clip pronta")), false);
                return;
            }
        }
    }
    tw.publish_last("clip", &tr!("Clip non riuscita"), Some(&tr!("Twitch non l'ha completata")), false);
}

async fn set_clipboard(text: &str) {
    let text = text.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        if let Err(e) = arboard::Clipboard::new().and_then(|mut c| c.set_text(text)) {
            log_info!("Clipboard busy: {e}");
        }
    })
    .await;
}
