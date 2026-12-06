//! POST /mcp: the MCP endpoint of the running app. Only this computer: loopback address, a Host header that
//! names it and no foreign Origin (no DNS rebinding from a web page), plus the Bearer token.

use super::protocol::{self, BRIDGE_HEADER};
use crate::app::App;
use crate::tr;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use std::net::SocketAddr;
use std::sync::Arc;

fn local_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host)
    };
    matches!(name.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "::1")
}

fn origin_ok(origin: Option<&str>) -> bool {
    match origin.filter(|o| !o.is_empty()) {
        None => true, // not a browser
        Some(o) => o.split_once("://").is_some_and(|(_, rest)| local_host(rest.trim_end_matches('/'))),
    }
}

fn json(status: StatusCode, v: &Value) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json")], v.to_string()).into_response()
}

pub async fn handle(State(app): State<Arc<App>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, body: Bytes) -> Response {
    let h = |name: header::HeaderName| headers.get(name).and_then(|v| v.to_str().ok());
    if !addr.ip().is_loopback() || !h(header::HOST).is_some_and(local_host) || !origin_ok(h(header::ORIGIN)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let from_bridge = headers.get(BRIDGE_HEADER).and_then(|v| v.to_str().ok()) == Some("1");
    let off = if !super::enabled(&app.config) {
        Some(tr!("Il server MCP di PadNook è disattivato: attivalo nell'editor, Servizi → Claude (MCP)"))
    } else if !from_bridge && !super::http_enabled(&app.config) {
        Some(tr!("L'accesso HTTP al server MCP è disattivato: attivalo nell'editor, Servizi → Claude (MCP)"))
    } else {
        None
    };
    if let Some(msg) = off {
        return json(StatusCode::SERVICE_UNAVAILABLE, &protocol::error(None, -32000, &msg));
    }
    let token = h(header::AUTHORIZATION).and_then(|a| a.strip_prefix("Bearer ")).map(str::trim).unwrap_or("");
    if !super::token::matches(&app.paths.root, token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
        return json(StatusCode::BAD_REQUEST, &protocol::error(None, -32700, "Parse error"));
    };
    let one = |m: Value| {
        let app = app.clone();
        async move { protocol::answer(&m, |name, args| async move { super::tools::call(&app, &name, &args).await }).await }
    };
    match msg {
        Value::Array(batch) => {
            let mut answers = Vec::new();
            for m in batch.into_iter().filter(Value::is_object) {
                if let Some(a) = one(m).await {
                    answers.push(a);
                }
            }
            if answers.is_empty() { StatusCode::ACCEPTED.into_response() } else { json(StatusCode::OK, &Value::Array(answers)) }
        }
        Value::Object(_) => match one(msg).await {
            Some(a) => json(StatusCode::OK, &a),
            None => StatusCode::ACCEPTED.into_response(), // notification
        },
        _ => json(StatusCode::BAD_REQUEST, &protocol::error(None, -32600, "Invalid Request")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_computer() {
        assert!(local_host("127.0.0.1:8766"));
        assert!(local_host("localhost"));
        assert!(local_host("[::1]:8766"));
        assert!(!local_host("evil.example:8766"));
        assert!(!local_host("192.168.1.5:8766"));
        assert!(origin_ok(None));
        assert!(origin_ok(Some("http://localhost:3000")));
        assert!(!origin_ok(Some("https://evil.example")));
    }
}
