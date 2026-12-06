//! Online image search for key images: icons/logos from Iconify (api.iconify.design) and
//! Creative Commons photos from Wikimedia Commons and Openverse (api.openverse.org). None needs an API key.
//! Downloads go through `fetch`, which only connects to public internet addresses.

use crate::util::JsonExt;
use crate::{log_info, tr};
use base64::Engine;
use futures_util::future::join_all;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

pub const MAX_DOWNLOAD_BYTES: usize = 15 * 1024 * 1024;

pub struct Hit {
    thumb: String,
    url: String,
    title: String,
    credit: Option<String>,
}

pub fn to_json(hits: &[Hit]) -> Value {
    Value::Array(hits.iter().map(|h| json!({ "thumb": h.thumb, "url": h.url, "title": h.title, "credit": h.credit })).collect())
}

fn is_public(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        other => other,
    };
    if super::server::is_local(ip) || ip.is_unspecified() {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => {
            let b = v4.octets();
            b[0] != 0 && b[0] < 224 && !(b[0] == 100 && (64..=127).contains(&b[1])) // no multicast/CGNAT
        }
        IpAddr::V6(v6) => !v6.is_multicast(),
    }
}

/// Every host name (redirects included) is resolved here, so a result URL can never reach the LAN or
/// the PC itself, whatever its name resolves to.
struct PublicOnly;

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.filter(|a| is_public(a.ip())).collect();
            if addrs.is_empty() {
                return Err(tr!("Indirizzo non consentito: {0}", host).into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// IP literals skip the resolver: they are checked on the URL itself.
fn url_allowed(url: &reqwest::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => is_public(IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => is_public(IpAddr::V6(ip)),
        Some(url::Host::Domain(d)) => !d.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .dns_resolver(Arc::new(PublicOnly))
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() >= 5 || !url_allowed(a.url()) { a.stop() } else { a.follow() }
        }))
        .timeout(Duration::from_secs(20))
        // Wikimedia asks API clients for a descriptive user agent with a contact URL.
        .user_agent(format!("PadNook/{} (+https://github.com/AgaresFX/PadNook)", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("http client")
});

async fn get_json(url: &str) -> Result<Value, String> {
    let res = HTTP.get(url).send().await.map_err(|e| e.to_string())?;
    let res = res.error_for_status().map_err(|e| e.to_string())?;
    res.json::<Value>().await.map_err(|e| e.to_string())
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

// Colourful logo/emoji sets go first: they look best on a key.
const COLOR_PREFIXES: &str = "logos,skill-icons,devicon,vscode-icons,flat-color-icons,fluent-emoji-flat,noto,twemoji";

pub async fn search_icons(query: &str) -> Result<Vec<Hit>, String> {
    let q = enc(query);
    let (color, all) = tokio::join!(
        icon_names(format!("https://api.iconify.design/search?query={q}&limit=64&prefixes={COLOR_PREFIXES}")),
        icon_names(format!("https://api.iconify.design/search?query={q}&limit=128")),
    );
    let mut names: Vec<String> = Vec::new();
    for n in color.into_iter().chain(all) {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    names.truncate(120);

    // The per-icon .svg endpoint is rate-limited (429 after a page of thumbnails), so the icon
    // data is fetched in one request per set and returned as data: URLs (thumb = final image).
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for n in &names {
        let (prefix, icon) = n.split_once(':').unwrap_or_default();
        match groups.iter_mut().find(|(p, _)| p == prefix) {
            Some((_, list)) => list.push(icon.to_string()),
            None => groups.push((prefix.to_string(), vec![icon.to_string()])),
        }
    }
    let sets = join_all(groups.into_iter().map(|(prefix, icons)| async move {
        let url = format!("https://api.iconify.design/{prefix}.json?icons={}", enc(&icons.join(",")));
        match get_json(&url).await {
            Ok(j) => Some((prefix, j)),
            Err(e) => {
                log_info!("Icon set {prefix} failed: {e}");
                None
            }
        }
    }))
    .await;
    let by_prefix: HashMap<String, Value> = sets.into_iter().flatten().collect();

    let mut hits = Vec::new();
    for n in names {
        let (prefix, icon) = n.split_once(':').unwrap_or_default();
        let Some(svg) = by_prefix.get(prefix).and_then(|set| build_svg(set, icon)) else { continue };
        let url = format!("data:image/svg+xml;base64,{}", base64::engine::general_purpose::STANDARD.encode(svg));
        hits.push(Hit { thumb: url.clone(), url, title: n, credit: None });
    }
    Ok(hits)
}

/// Builds a standalone SVG from Iconify set JSON (aliases resolved to their parent icon).
fn build_svg(set: &Value, name: &str) -> Option<String> {
    let mut name = name.to_string();
    let mut icon = set.get("icons").and_then(|i| i.get(&name));
    for _ in 0..3 {
        if icon.is_some() {
            break;
        }
        let parent = set.get("aliases").and_then(|a| a.get(&name)).and_then(|a| a.s("parent"))?.to_string();
        name = parent;
        icon = set.get("icons").and_then(|i| i.get(&name));
    }
    let icon = icon?;
    let body = icon.s("body")?;
    let num = |key: &str, fallback: f64| icon.num(key).or_else(|| set.num(key)).unwrap_or(fallback);
    let (left, top, w, h) = (num("left", 0.0), num("top", 0.0), num("width", 16.0), num("height", 16.0));
    let scale = 512.0 / w.max(h);
    // Monochrome icons use currentColor: white reads well on dark keys.
    let body = body.replace("currentColor", "#ffffff");
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"{left} {top} {w} {h}\">{body}</svg>",
        w * scale,
        h * scale
    ))
}

async fn icon_names(url: String) -> Vec<String> {
    match get_json(&url).await {
        Ok(j) => j.arr("icons").into_iter().flatten().filter_map(Value::as_str).filter(|s| s.contains(':')).map(str::to_string).collect(),
        Err(e) => {
            log_info!("Icon search failed: {e}");
            Vec::new()
        }
    }
}

/// Both sources are queried together. Openverse is often very slow (15-35 s) for queries nobody searched
/// recently, so it only gets 5 s: Wikimedia answers in about a second.
pub async fn search_photos(query: &str) -> Result<Vec<Hit>, String> {
    let openverse = async { tokio::time::timeout(Duration::from_secs(5), search_openverse(query)).await.unwrap_or_else(|_| Err("timeout".into())) };
    let (a, b) = tokio::join!(search_commons(query, false), openverse);
    let a = a.map_err(|e| log_info!("Photo search (Wikimedia) failed: {e}")).ok();
    let b = b.map_err(|e| log_info!("Photo search (Openverse) failed: {e}")).ok();
    if a.is_none() && b.is_none() {
        return Err(tr!("Nessuna fonte di foto ha risposto"));
    }
    // Alternate the two sources so the first results show some variety.
    let (mut la, mut lb) = (a.unwrap_or_default().into_iter(), b.unwrap_or_default().into_iter());
    let mut hits = Vec::new();
    loop {
        let (x, y) = (la.next(), lb.next());
        if x.is_none() && y.is_none() {
            break;
        }
        hits.extend(x);
        hits.extend(y);
    }
    Ok(hits)
}

async fn search_openverse(query: &str) -> Result<Vec<Hit>, String> {
    let url = format!("https://api.openverse.org/v1/images/?q={}&page_size=20", enc(query)); // anonymous limit: more returns 401
    let j = get_json(&url).await?;
    let mut hits = Vec::new();
    for r in j.arr("results").into_iter().flatten() {
        let (Some(full), Some(thumb)) = (r.s("url"), r.s("thumbnail")) else { continue };
        let credit = r.s("creator").map(|c| format!("{c} · CC {}", r.s("license").unwrap_or("").to_uppercase()));
        hits.push(Hit { thumb: thumb.into(), url: full.into(), title: r.s("title").unwrap_or("").into(), credit });
    }
    Ok(hits)
}

/// Animated GIFs from Wikimedia Commons (free licenses, no API key). Thumbnails stay animated.
pub async fn search_gifs(query: &str) -> Result<Vec<Hit>, String> {
    search_commons(query, true).await
}

async fn search_commons(query: &str, gif: bool) -> Result<Vec<Hit>, String> {
    // 960 px is plenty for a key and is one of the thumbnail sizes Wikimedia keeps ready (330 for the grid).
    // GIFs: 320 px keeps the file small (every frame is stored) and the thumbnail animated.
    let search = format!("{query}{}", if gif { " filemime:image/gif" } else { " filetype:bitmap" });
    let url = format!(
        "https://commons.wikimedia.org/w/api.php?action=query&format=json&generator=search&gsrnamespace=6&gsrlimit=24&gsrsearch={}&prop=imageinfo&iiprop=url|extmetadata&iiextmetadatafilter=Artist|LicenseShortName&iiurlwidth={}",
        enc(&search),
        if gif { 320 } else { 960 }
    );
    let j = get_json(&url).await?;
    let mut pages: Vec<&Value> = j.get("query").and_then(|q| q.get("pages")).and_then(Value::as_object).map(|o| o.values().collect()).unwrap_or_default();
    pages.sort_by_key(|p| p.int("index").unwrap_or(i64::MAX));
    let mut hits = Vec::new();
    for p in pages {
        let Some(info) = p.arr("imageinfo").and_then(|a| a.first()) else { continue };
        let Some(full) = info.s("thumburl") else { continue };
        let thumb = if full.contains("/960px-") { full.replace("/960px-", "/330px-") } else { full.to_string() };
        let mut title = p.s("title").unwrap_or("");
        title = title.strip_prefix("File:").unwrap_or(title);
        let title = std::path::Path::new(title).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let meta = info.get("extmetadata");
        let artist = meta.and_then(|m| m.get("Artist")).and_then(|a| a.s("value")).map(strip_html).filter(|a| !a.trim().is_empty());
        let license = meta.and_then(|m| m.get("LicenseShortName")).and_then(|a| a.s("value")).map(str::to_string);
        let credit = match (artist, license) {
            (Some(a), Some(l)) => Some(format!("{a} · {l}")),
            (Some(a), None) => Some(a),
            (None, l) => l,
        };
        hits.push(Hit { thumb, url: full.to_string(), title, credit });
    }
    Ok(hits)
}

static TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new("<[^>]+>").unwrap());

fn strip_html(html: &str) -> String {
    let s = TAGS.replace_all(html, "");
    s.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&nbsp;", " ").trim().to_string()
}

/// Downloads an image from the internet (https only, public hosts only, size-capped).
pub async fn fetch(url: &str) -> Result<(Vec<u8>, String), String> {
    let parsed = reqwest::Url::parse(url).ok().filter(|u| u.scheme() == "https" && url_allowed(u)).ok_or_else(|| tr!("URL non valido"))?;
    let mut res = HTTP.get(parsed).send().await.map_err(|e| e.to_string())?.error_for_status().map_err(|e| e.to_string())?;
    let ctype = res.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("application/octet-stream");
    let ctype = ctype.split(';').next().unwrap_or("").trim().to_string();
    if !ctype.to_ascii_lowercase().starts_with("image/") {
        return Err(tr!("Il link non è un'immagine"));
    }
    if res.content_length().is_some_and(|l| l as usize > MAX_DOWNLOAD_BYTES) {
        return Err(tr!("Immagine troppo grande"));
    }
    let mut data = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
        data.extend_from_slice(&chunk);
        if data.len() > MAX_DOWNLOAD_BYTES {
            return Err(tr!("Immagine troppo grande"));
        }
    }
    Ok((data, ctype))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_addresses() {
        assert!(is_public("8.8.8.8".parse().unwrap()));
        assert!(!is_public("192.168.1.2".parse().unwrap()));
        assert!(!is_public("127.0.0.1".parse().unwrap()));
        assert!(!is_public("100.64.0.1".parse().unwrap()));
        assert!(!is_public("::ffff:10.0.0.1".parse().unwrap()));
        assert!(!url_allowed(&reqwest::Url::parse("https://127.0.0.1/a.png").unwrap()));
    }

    #[test]
    fn svg_from_alias() {
        let set = json!({ "width": 24, "height": 24, "icons": { "a": { "body": "<path fill=\"currentColor\"/>" } }, "aliases": { "b": { "parent": "a" } } });
        let svg = build_svg(&set, "b").unwrap();
        assert!(svg.contains("#ffffff") && svg.contains("width=\"512\""));
    }
}

#[cfg(test)]
mod live_tests {
    #[tokio::test]
    #[ignore]
    async fn live_search() {
        let i = super::search_icons("discord").await.unwrap();
        let p = super::search_photos("cat").await.unwrap();
        let g = super::search_gifs("cat").await.unwrap();
        println!("icons {} photos {} gifs {}", i.len(), p.len(), g.len());
        let (d, t) = super::fetch(&p[0].url).await.unwrap();
        println!("fetched {} bytes {t}", d.len());
        assert!(super::fetch("https://127.0.0.1/x.png").await.is_err());
    }
}
