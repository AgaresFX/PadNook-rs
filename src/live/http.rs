//! HTTP requests of the "http" action and of HTTP dynamic keys. Request spec (JSON):
//! { method, url, headers: [{name, value}], bodyType: none|json|text|form, body, timeoutSec }.
//! Dynamic keys: live source "http:KEYID" with the request in key.live.http
//! ({ ...request spec, intervalSec, path }), polled only while a device is connected.

use super::{LiveService, v};
use crate::core::config::ConfigStore;
use crate::core::templating::{Escape, Templating};
use crate::util::{AResult, JsonExt};
use crate::{log_error, tr};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

pub struct HttpResult {
    pub status: u16,
    pub body: String,
    pub content_type: Option<String>,
    pub ms: u128,
}

pub struct HttpEngine {
    templating: Arc<Templating>,
    client: reqwest::Client,
}

impl HttpEngine {
    pub fn new(templating: Arc<Templating>) -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::limited(5))
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("PadNook/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap();
        Self { templating, client }
    }

    pub async fn send(&self, spec: &Value) -> AResult<HttpResult> {
        let method = spec.s("method").unwrap_or("GET").trim().to_uppercase();
        if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD") {
            return Err(tr!("Metodo HTTP non valido: {0}", method));
        }
        let raw_url = spec.s("url").unwrap_or("").trim();
        if raw_url.is_empty() {
            return Err(tr!("URL mancante"));
        }
        let url = self.templating.fill(Some(raw_url), Escape::Url)?.trim().to_string();
        let parsed = reqwest::Url::parse(&url).ok().filter(|u| u.scheme() == "http" || u.scheme() == "https");
        let Some(parsed) = parsed else { return Err(tr!("URL non valido: deve iniziare con http:// o https://")) };
        let timeout = spec.num("timeoutSec").unwrap_or(10.0).clamp(1.0, 60.0);

        let mut req = self.client.request(reqwest::Method::from_bytes(method.as_bytes()).unwrap(), parsed);
        let body_type = spec.s("bodyType").unwrap_or("none");
        let mut has_body = false;
        let mut content_type: Option<String> = None;
        if !matches!(method.as_str(), "GET" | "HEAD") && body_type != "none" {
            let body = spec.s("body").unwrap_or("");
            has_body = true;
            match body_type {
                "json" => {
                    let json = self.templating.fill(Some(body), Escape::Json)?;
                    if let Err(e) = serde_json::from_str::<Value>(&json) {
                        return Err(tr!("Il corpo non è un JSON valido ({0})", e));
                    }
                    content_type = Some("application/json; charset=utf-8".into());
                    req = req.body(json);
                }
                "form" => {
                    let mut pairs = Vec::new();
                    for p in body.split(['\n', '&']).map(str::trim).filter(|p| !p.is_empty()) {
                        let (k, val) = p.split_once('=').unwrap_or((p, ""));
                        pairs.push((self.templating.fill(Some(k), Escape::None)?, self.templating.fill(Some(val), Escape::None)?));
                    }
                    let encoded: Vec<String> = pairs.iter().map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v))).collect();
                    content_type = Some("application/x-www-form-urlencoded".into());
                    req = req.body(encoded.join("&"));
                }
                _ => {
                    content_type = Some("text/plain; charset=utf-8".into());
                    req = req.body(self.templating.fill(Some(body), Escape::None)?);
                }
            }
        }
        for h in spec.arr("headers").into_iter().flatten() {
            let name = h.s("name").unwrap_or("").trim();
            if name.is_empty() {
                continue;
            }
            if name.contains([':', '\r', '\n', ' ']) {
                return Err(tr!("Nome di header non valido: {0}", name));
            }
            let value = self.templating.fill(h.s("value"), Escape::Header)?;
            if name.eq_ignore_ascii_case("content-type") {
                if has_body {
                    content_type = Some(value);
                }
                continue;
            }
            req = req.header(name, value);
        }
        if let Some(ct) = content_type {
            req = req.header("Content-Type", ct);
        }
        let started = Instant::now();
        let fut = async {
            let res = req.send().await?;
            let status = res.status().as_u16();
            let ct = res.headers().get("content-type").and_then(|v| v.to_str().ok()).map(|s| s.split(';').next().unwrap_or("").trim().to_string());
            let mut body = Vec::new();
            let mut res = res;
            while let Some(chunk) = res.chunk().await? {
                body.extend_from_slice(&chunk);
                if body.len() >= MAX_RESPONSE_BYTES {
                    body.truncate(MAX_RESPONSE_BYTES);
                    break;
                }
            }
            Ok::<_, reqwest::Error>((status, ct, body))
        };
        match tokio::time::timeout(Duration::from_secs_f64(timeout), fut).await {
            Err(_) => Err(tr!("Nessuna risposta entro {0} s", timeout.round())),
            Ok(Err(e)) => Err(tr!("Connessione non riuscita: {0}", error_text(&e))),
            Ok(Ok((status, ct, body))) => {
                Ok(HttpResult { status, body: String::from_utf8_lossy(&body).into_owned(), content_type: ct, ms: started.elapsed().as_millis() })
            }
        }
    }
}

fn error_text(e: &reqwest::Error) -> String {
    use std::error::Error;
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(inner) = src {
        s = inner.to_string();
        src = inner.source();
    }
    s
}

/// A short error detail from a response body (Telegram "description", HA "message", plain text).
pub fn error_detail(r: &HttpResult) -> String {
    let detail = match serde_json::from_str::<Value>(&r.body) {
        Ok(o) if o.is_object() => o
            .s("description")
            .or_else(|| o.s("message"))
            .or_else(|| o.s("error"))
            .or_else(|| o.get("error").and_then(|e| e.s("message")))
            .map(str::to_string),
        Ok(_) => None,
        Err(_) => Some(r.body.trim().to_string()),
    };
    match detail.filter(|d| !d.trim().is_empty()) {
        None => format!("HTTP {}", r.status),
        Some(d) => {
            let d = d.replace(['\r', '\n'], " ");
            let short: String = d.chars().take(120).collect();
            format!("HTTP {}: {}{}", r.status, short, if d.chars().count() > 120 { "…" } else { "" })
        }
    }
}

/// Picks a value out of a response. Path like current.temperature, items[0].name or 0.state;
/// empty path = the whole body (a JSON scalar or the text).
pub fn extract(body: &str, path: Option<&str>) -> (Option<Value>, bool) {
    let empty = path.is_none_or(|p| p.trim().is_empty());
    let Ok(mut node) = serde_json::from_str::<Value>(body) else {
        return if empty { (Some(json!(body.trim())), true) } else { (None, false) };
    };
    if empty {
        return (Some(node), true);
    }
    let p = path.unwrap().replace('[', ".").replace(']', "");
    for seg in p.split('.').map(str::trim).filter(|s| !s.is_empty()) {
        let next = match &node {
            Value::Object(o) => o.get(seg).cloned().or_else(|| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(seg)).map(|(_, v)| v.clone())),
            Value::Array(a) => seg.parse::<i64>().ok().and_then(|i| {
                let n = a.len() as i64;
                if i >= 0 && i < n {
                    a.get(i as usize).cloned()
                } else if i < 0 && -i <= n {
                    a.get((n + i) as usize).cloned()
                } else {
                    None
                }
            }),
            _ => None,
        };
        match next {
            Some(n) => node = n,
            None => return (None, false),
        }
    }
    (Some(node), true)
}

/// Live value of an HTTP dynamic key: text/value from the extracted field, state, status code.
pub fn to_live(r: &HttpResult, path: Option<&str>) -> Value {
    let ok = (200..300).contains(&r.status);
    let (node, found) = extract(&r.body, path);
    let mut value = None;
    let mut state = None;
    let mut text = match &node {
        None => {
            if found {
                "null".into()
            } else if ok {
                "—".into()
            } else {
                format!("HTTP {}", r.status)
            }
        }
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => {
            value = Some(if *b { 1.0 } else { 0.0 });
            state = Some(*b);
            if *b { "ON".into() } else { "OFF".into() }
        }
        Some(Value::Number(n)) => {
            let d = n.as_f64().unwrap_or(0.0);
            value = Some(d);
            crate::core::i18n::num(d)
        }
        Some(Value::String(s)) => {
            let t = s.trim().to_string();
            if let Ok(p) = t.parse::<f64>() {
                value = Some(p);
            } else if t.eq_ignore_ascii_case("on") || t.eq_ignore_ascii_case("true") {
                state = Some(true);
            } else if t.eq_ignore_ascii_case("off") || t.eq_ignore_ascii_case("false") {
                state = Some(false);
            }
            t
        }
        Some(other) => other.to_string(),
    };
    if text.chars().count() > 80 {
        text = text.chars().take(80).collect::<String>() + "…";
    }
    v(text).value_opt(value).state(state.unwrap_or(ok)).sub(format!("HTTP {}", r.status)).set("status", json!(r.status)).set("ok", json!(ok)).j()
}

pub fn error_live(message: &str) -> Value {
    v(tr!("Errore")).state(false).sub(message).set("status", json!(0)).set("ok", json!(false)).j()
}

// ---- Poller ----------------------------------------------------------------------------------

const MIN_INTERVAL: i64 = 5;

struct Entry {
    spec: Value,
    json: String,
    interval: Duration,
    path: Option<String>,
    due: Instant,
    last_run: Option<Instant>,
    running: bool,
    generation: u64,
}

pub struct HttpPoller {
    live: Arc<LiveService>,
    engine: Arc<HttpEngine>,
    entries: Mutex<HashMap<String, Entry>>,
    generation: std::sync::atomic::AtomicU64,
}

impl HttpPoller {
    pub fn new(live: Arc<LiveService>, engine: Arc<HttpEngine>) -> Arc<Self> {
        Arc::new(Self { live, engine, entries: Mutex::new(HashMap::new()), generation: Default::default() })
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                if !me.live.has_clients() {
                    continue;
                }
                let now = Instant::now();
                let mut jobs = Vec::new();
                {
                    let mut g = me.entries.lock();
                    for (src, e) in g.iter_mut() {
                        if e.running || e.due > now {
                            continue;
                        }
                        e.running = true;
                        e.last_run = Some(now);
                        e.due = now + e.interval;
                        jobs.push((src.clone(), e.spec.clone(), e.path.clone(), e.generation));
                    }
                }
                for (src, spec, path, generation) in jobs {
                    let me = me.clone();
                    tokio::spawn(async move {
                        let value = match me.engine.send(&spec).await {
                            Ok(r) => to_live(&r, path.as_deref()),
                            Err(e) => error_live(&e),
                        };
                        let mut g = me.entries.lock();
                        if let Some(e) = g.get_mut(&src) {
                            e.running = false;
                            // Skip if the key was changed meanwhile.
                            if e.generation == generation {
                                drop(g);
                                me.live.publish(src, value);
                            }
                        }
                    });
                }
            }
        });
    }

    /// Re-polls soon every source not polled in the last 2 seconds (after an HTTP action).
    pub fn kick(&self) {
        let now = Instant::now();
        for e in self.entries.lock().values_mut() {
            if e.last_run.is_none_or(|t| now.duration_since(t) > Duration::from_secs(2)) {
                e.due = now + Duration::from_millis(400);
            }
        }
    }

    pub fn rescan(&self, config: &ConfigStore) {
        let mut found: HashMap<String, Value> = HashMap::new();
        for p in config.profiles() {
            walk(&p, &mut found);
        }
        let mut removed = Vec::new();
        let mut added = Vec::new();
        {
            let mut g = self.entries.lock();
            g.retain(|k, _| {
                let keep = found.contains_key(k);
                if !keep {
                    removed.push(k.clone());
                }
                keep
            });
            for (source, http) in found {
                let json = http.to_string();
                let old = g.get(&source);
                if old.is_some_and(|o| o.json == json) {
                    continue;
                }
                let is_new = old.is_none();
                let generation = self.generation.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                g.insert(
                    source.clone(),
                    Entry {
                        interval: Duration::from_secs(http.int("intervalSec").unwrap_or(30).clamp(MIN_INTERVAL, 86400) as u64),
                        path: http.s("path").map(str::to_string),
                        // Startup: poll now. Edited in the editor: wait until the typing stops.
                        due: if is_new { Instant::now() } else { Instant::now() + Duration::from_millis(1500) },
                        spec: http,
                        json,
                        last_run: None,
                        running: false,
                        generation,
                    },
                );
                if is_new {
                    added.push(source);
                }
            }
        }
        for k in removed {
            self.live.remove(&k);
        }
        for k in added {
            self.live.publish(k, v("…").j());
        }
    }

    /// Editor "Prova": runs a request once and describes the result.
    pub async fn test(&self, spec: &Value) -> Value {
        match self.engine.send(spec).await {
            Ok(r) => {
                let path = spec.s("path");
                let (extracted, found) = extract(&r.body, path);
                let body = if r.body.chars().count() > 2000 { r.body.chars().take(2000).collect::<String>() + "…" } else { r.body.clone() };
                json!({
                    "ok": (200..300).contains(&r.status),
                    "status": r.status,
                    "ms": r.ms as u64,
                    "contentType": r.content_type,
                    "body": body,
                    "live": to_live(&r, path),
                    "pathFound": path.is_none_or(|p| p.trim().is_empty()) || found,
                    "extracted": extracted.map(|e| e.to_string()),
                })
            }
            Err(e) => json!({ "ok": false, "status": 0, "error": e }),
        }
    }
}

fn walk(node: &Value, found: &mut HashMap<String, Value>) {
    match node {
        Value::Object(o) => {
            if let Some(live) = o.get("live") {
                if let (Some(src), Some(http)) = (live.s("source"), live.get("http")) {
                    if src.starts_with("http:") && http.is_object() && !found.contains_key(src) {
                        found.insert(src.to_string(), http.clone());
                    }
                }
            }
            for c in o.values() {
                walk(c, found);
            }
        }
        Value::Array(a) => {
            for c in a {
                walk(c, found);
            }
        }
        _ => {}
    }
}

#[allow(dead_code)]
fn _l(e: &str) {
    log_error!("{e}");
}
