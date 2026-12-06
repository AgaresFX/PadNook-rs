//! HTTP server: the webapp (embedded), the WebSocket endpoint and a few editor APIs. Only devices on
//! the local network are accepted.

use super::hub::{DESKTOP_KEY, MAX_MESSAGE_BYTES};
use crate::app::App;
use crate::core::images::{MAX_BYTES, content_type};
use crate::util::fixed_eq;
use crate::{log_info, tr};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use rust_embed::RustEmbed;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

#[derive(RustEmbed)]
#[folder = "web/"]
struct WebAssets;

/// Loopback and private (LAN) addresses.
pub fn is_local(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        other => other,
    };
    if ip.is_loopback() {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => {
            let b = v4.octets();
            b[0] == 10 || (b[0] == 172 && (16..=31).contains(&b[1])) || (b[0] == 192 && b[1] == 168) || (b[0] == 169 && b[1] == 254)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments()[0];
            (s & 0xffc0) == 0xfe80 || (s & 0xfe00) == 0xfc00 || (s & 0xffc0) == 0xfec0
        }
    }
}

async fn lan_only(ConnectInfo(addr): ConnectInfo<SocketAddr>, req: Request<Body>, next: Next) -> Response {
    if !is_local(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

/// Binds the port. Errors when it is taken.
pub async fn bind(port: u16) -> std::io::Result<tokio::net::TcpListener> {
    let host = if std::env::var("PADNOOK_DEV_LOCALONLY").as_deref() == Ok("1") { "127.0.0.1" } else { "0.0.0.0" };
    tokio::net::TcpListener::bind((host, port)).await
}

pub async fn serve(app: Arc<App>, listener: tokio::net::TcpListener) {
    let router = Router::new()
        .route("/ws", get(ws))
        .route("/mcp", post(crate::mcp::http::handle).layer(DefaultBodyLimit::max(MAX_MESSAGE_BYTES)))
        .route("/api/ping", get(|| async { format!("PadNook {}", env!("CARGO_PKG_VERSION")) }))
        .route("/api/images", post(upload_image).layer(DefaultBodyLimit::max(MAX_BYTES + 1024)))
        .route("/api/imagesearch", get(image_search))
        .route("/api/imagefetch", get(image_fetch))
        .route("/api/programicon", get(program_icon))
        .route("/images/{id}", get(image))
        .fallback(get(static_file))
        .layer(middleware::from_fn(lan_only))
        .with_state(app);
    log_info!("Server listening on port {}", listener.local_addr().map(|a| a.port()).unwrap_or(0));
    if let Err(e) = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await {
        crate::log_error!("Server stopped: {e}");
    }
}

/// Blocks cross-site WebSocket hijacking: the page must come from this server.
fn origin_allowed(headers: &HeaderMap, dev: bool) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()).filter(|o| !o.is_empty()) else {
        return true; // non-browser client
    };
    let authority = origin.split_once("://").map(|(_, a)| a.trim_end_matches('/')).unwrap_or("");
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    if !authority.is_empty() && authority.eq_ignore_ascii_case(host) {
        return true;
    }
    // Vite dev server proxy
    dev && (authority.starts_with("localhost:") || authority.starts_with("127.0.0.1:") || authority.ends_with(":5173"))
}

async fn ws(State(app): State<Arc<App>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, up: WebSocketUpgrade) -> Response {
    if !origin_allowed(&headers, app.dev) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let hub = app.hub.clone();
    up.max_message_size(MAX_MESSAGE_BYTES).on_upgrade(move |socket| hub.handle(socket, addr.ip()))
}

fn text(status: StatusCode, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}

fn json_id(id: &str) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], format!("{{\"id\":\"{id}\"}}")).into_response()
}

/// Desktop editor (key + loopback) or a paired device in edit mode.
fn check_edit_auth(app: &App, headers: &HeaderMap, remote: IpAddr) -> Result<(), Response> {
    let h = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let dk = h("x-desktop-key");
    if !dk.is_empty() && fixed_eq(dk.as_bytes(), DESKTOP_KEY.as_bytes()) && remote.is_loopback() {
        return Ok(());
    }
    let auth = h("authorization");
    let device = auth.strip_prefix("Bearer ").and_then(|t| app.security.authenticate(t));
    let Some(device) = device else {
        return Err(text(StatusCode::UNAUTHORIZED, tr!("Dispositivo non associato")));
    };
    if !app.hub.is_edit_token_valid(Some(&h("x-edit-token")), &device.id) {
        return Err(text(StatusCode::FORBIDDEN, tr!("Modalità modifica bloccata")));
    }
    Ok(())
}

async fn upload_image(State(app): State<Arc<App>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(r) = check_edit_auth(&app, &headers, addr.ip()) {
        return r;
    }
    if body.len() > MAX_BYTES {
        return text(StatusCode::PAYLOAD_TOO_LARGE, tr!("Immagine troppo grande (max 8 MB)"));
    }
    match app.images.save(&body) {
        Some(id) => json_id(&id),
        None => text(StatusCode::UNSUPPORTED_MEDIA_TYPE, tr!("Formato non supportato: usa PNG, JPEG, GIF o WebP")),
    }
}

async fn image_search(State(app): State<Arc<App>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if let Err(r) = check_edit_auth(&app, &headers, addr.ip()) {
        return r;
    }
    let query = q.get("q").map(|s| s.trim().to_string()).unwrap_or_default();
    if query.is_empty() || query.chars().count() > 100 {
        return text(StatusCode::BAD_REQUEST, tr!("Scrivi cosa cercare"));
    }
    let hits = match q.get("kind").map(String::as_str) {
        Some("photos") => super::imagesearch::search_photos(&query).await,
        Some("gifs") => super::imagesearch::search_gifs(&query).await,
        _ => super::imagesearch::search_icons(&query).await,
    };
    match hits {
        Ok(h) => ([(header::CONTENT_TYPE, "application/json")], super::imagesearch::to_json(&h).to_string()).into_response(),
        Err(e) => {
            log_info!("Image search failed: {e}");
            text(StatusCode::BAD_GATEWAY, tr!("Ricerca non riuscita: controlla la connessione a internet"))
        }
    }
}

/// Downloads a search result for the editor, which then resizes and uploads it.
async fn image_fetch(State(app): State<Arc<App>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if let Err(r) = check_edit_auth(&app, &headers, addr.ip()) {
        return r;
    }
    match super::imagesearch::fetch(q.get("url").map(String::as_str).unwrap_or("")).await {
        Ok((data, ctype)) => ([(header::CONTENT_TYPE, ctype)], data).into_response(),
        Err(e) => {
            log_info!("Image download failed: {e}");
            text(StatusCode::BAD_GATEWAY, tr!("Download non riuscito: {0}", e))
        }
    }
}

async fn program_icon(State(app): State<Arc<App>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if let Err(r) = check_edit_auth(&app, &headers, addr.ip()) {
        return r;
    }
    let raw = q.get("path").cloned().unwrap_or_default();
    let png = tokio::task::spawn_blocking(move || crate::platform::resolve_program(&raw).and_then(|p| crate::platform::program_icon_png(&p, 256))).await.ok().flatten();
    match png.and_then(|p| app.images.save(&p)) {
        Some(id) => json_id(&id),
        None => text(StatusCode::NOT_FOUND, tr!("Icona non trovata")),
    }
}

async fn image(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let Some(path) = app.images.path_for(&id) else { return StatusCode::NOT_FOUND.into_response() };
    match tokio::fs::read(&path).await {
        Ok(data) => (
            [
                (header::CONTENT_TYPE, HeaderValue::from_static(content_type(&id).unwrap_or("application/octet-stream"))),
                (header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=31536000, immutable")), // content-addressed
            ],
            data,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn static_file(req: Request<Body>) -> Response {
    let path = req.uri().path().trim_start_matches('/');
    let path = if path.is_empty() || path.ends_with('/') { format!("{path}index.html") } else { path.to_string() };
    let Some(file) = WebAssets::get(&path) else { return StatusCode::NOT_FOUND.into_response() };
    let mime = if path.ends_with(".webmanifest") {
        "application/manifest+json".to_string()
    } else {
        mime_guess::from_path(&path).first_or_octet_stream().essence_str().to_string()
    };
    let cache = if path.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" }; // hashed file names
    let mut resp = Response::new(Body::from(file.data.into_owned()));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_str(&mime).unwrap_or(HeaderValue::from_static("application/octet-stream")));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    resp
}
