//! The MCP protocol itself (JSON-RPC 2.0). Shared by the HTTP endpoint of the app and by the stdio bridge:
//! the bridge answers the handshake and the tool list on its own (so Claude sees the tools even while PadNook
//! is closed) and forwards only the tool calls.

use crate::util::JsonExt;
use serde_json::{Value, json};
use std::future::Future;

pub const PROTOCOL_VERSION: &str = "2025-06-18";
const KNOWN_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// Header the stdio bridge sends, so the HTTP switch does not turn it off.
pub const BRIDGE_HEADER: &str = "x-padnook-bridge";

pub fn error(id: Option<&Value>, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.cloned().unwrap_or(Value::Null), "error": { "code": code, "message": message } })
}

fn result(id: Option<&Value>, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.cloned().unwrap_or(Value::Null), "result": result })
}

/// A tool result with one text block.
pub fn text_result(text: impl Into<String>, is_error: bool) -> Value {
    let mut r = json!({ "content": [{ "type": "text", "text": text.into() }] });
    if is_error {
        r["isError"] = json!(true);
    }
    r
}

/// Answers one message; None for notifications (no answer). Tool calls go to `call_tool(name, arguments)`.
pub async fn answer<F, Fut>(msg: &Value, call_tool: F) -> Option<Value>
where
    F: FnOnce(String, Value) -> Fut,
    Fut: Future<Output = Value>,
{
    let id = msg.get("id");
    let is_request = id.is_some();
    let Some(method) = msg.s("method") else {
        return is_request.then(|| error(id, -32600, "Invalid Request"));
    };
    if !is_request {
        return None; // notifications/initialized, notifications/cancelled…
    }
    let params = msg.get("params");
    Some(match method {
        "initialize" => {
            let asked = params.and_then(|p| p.s("protocolVersion"));
            let version = asked.filter(|v| KNOWN_VERSIONS.contains(v)).unwrap_or(PROTOCOL_VERSION);
            result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "padnook", "title": "PadNook", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": "PadNook is a macro pad: phones and tablets show grids of keys that run actions on this computer. \
                        Start with list_profiles and get_page, read list_actions before building keys, and keep the user's layout tidy. \
                        Use preview:true to try a change without saving it. Every change is backed up; undo_last_ai_change restores the previous state.",
                }),
            )
        }
        "ping" => result(id, json!({})),
        "tools/list" => result(id, json!({ "tools": super::tools::list() })),
        "tools/call" => {
            let Some(name) = params.and_then(|p| p.s("name")) else {
                return Some(error(id, -32602, "Missing tool name"));
            };
            let args = params.and_then(|p| p.get("arguments")).filter(|a| a.is_object()).cloned().unwrap_or_else(|| json!({}));
            result(id, call_tool(name.to_string(), args).await)
        }
        "resources/list" => result(id, json!({ "resources": [] })),
        "prompts/list" => result(id, json!({ "prompts": [] })),
        _ => error(id, -32601, &format!("Method not found: {method}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(msg: Value) -> Option<Value> {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(answer(&msg, |name, _| async move { text_result(name, false) }))
    }

    #[test]
    fn handshake_and_calls() {
        let init = run(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } })).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(run(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none());
        let list = run(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).unwrap();
        assert!(list["result"]["tools"].as_array().unwrap().len() >= 14);
        let call = run(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "get_page" } })).unwrap();
        assert_eq!(call["result"]["content"][0]["text"], "get_page");
        let bad = run(json!({ "jsonrpc": "2.0", "id": 4, "method": "nope" })).unwrap();
        assert_eq!(bad["error"]["code"], -32601);
    }
}
