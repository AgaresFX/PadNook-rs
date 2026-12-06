//! "PadNook --mcp": the stdio MCP server that Claude Desktop / Claude Code start. One JSON-RPC message per line
//! on stdin and stdout. The handshake and the tool list are answered here; tool calls are forwarded to the
//! running PadNook (POST http://127.0.0.1:PORT/mcp with the local token), which checks, saves and broadcasts them.
//! Nothing is written to stdout except protocol messages.

use super::protocol::{self, BRIDGE_HEADER, text_result};
use crate::core::config::DEFAULT_PORT;
use crate::core::paths::AppPaths;
use crate::tr;
use crate::util::JsonExt;
use serde_json::Value;
use std::io::Write;
use std::path::Path;
use tokio::io::AsyncBufReadExt;

pub fn run() -> i32 {
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("padnook-mcp: {e}");
            return 1;
        }
    };
    rt.block_on(serve())
}

fn settings(root: &Path) -> Value {
    std::fs::read_to_string(root.join("config.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(t.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| v.get("settings").cloned())
        .unwrap_or(Value::Null)
}

async fn serve() -> i32 {
    let root = AppPaths::data_root();
    crate::core::i18n::init(settings(&root).s("language"));
    let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(60)).build().unwrap_or_default();
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    loop {
        let line = match lines.next_line().await {
            Ok(Some(l)) => l,
            Ok(None) => return 0,
            Err(e) => {
                eprintln!("padnook-mcp: {e}");
                return 1;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            write(&protocol::error(None, -32700, "Parse error"));
            continue;
        };
        let answer = protocol::answer(&msg, |_, _| forward(&http, &root, &msg)).await;
        if let Some(a) = answer {
            write(&a);
        }
    }
}

fn write(v: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

/// Sends the tools/call message to the running app and returns its result.
async fn forward(http: &reqwest::Client, root: &Path, msg: &Value) -> Value {
    let port = settings(root).int("port").filter(|p| (1024..=65535).contains(p)).unwrap_or(DEFAULT_PORT as i64);
    // The on/off switch is checked by the app itself (config.json may not be saved yet).
    let Some(token) = super::token::read(root) else {
        return text_result(tr!("Il server MCP di PadNook è disattivato: attivalo nell'editor, Servizi → Claude (MCP)"), true);
    };
    let res = http
        .post(format!("http://127.0.0.1:{port}/mcp"))
        .bearer_auth(token)
        .header(BRIDGE_HEADER, "1")
        .json(msg)
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) if e.is_timeout() => return text_result(tr!("PadNook non ha risposto in tempo"), true),
        Err(_) => return text_result(tr!("PadNook non è in esecuzione: avvialo e riprova"), true),
    };
    let status = res.status().as_u16();
    let body: Option<Value> = res.json().await.ok();
    if let Some(r) = body.as_ref().and_then(|b| b.get("result")).filter(|r| r.is_object()) {
        return r.clone();
    }
    if let Some(e) = body.as_ref().and_then(|b| b.get("error")).and_then(|e| e.s("message")) {
        return text_result(e, true);
    }
    text_result(tr!("PadNook ha risposto con un errore ({0})", status), true)
}
