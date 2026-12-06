//! Model Context Protocol server (JSON-RPC 2.0) that lets Claude read and edit the PadNook layout. Off by
//! default (settings.mcp.enabled). Reached in two ways, both only from this computer:
//! - stdio: Claude starts "PadNook --mcp" (bridge.rs), which forwards each tool call to POST /mcp of the running app;
//! - HTTP: POST http://127.0.0.1:PORT/mcp with "Authorization: Bearer TOKEN" (settings.mcp.http).

pub mod backups;
pub mod bridge;
pub mod catalog;
pub mod http;
pub mod protocol;
pub mod token;
pub mod tools;

use crate::core::config::ConfigStore;

/// State of the MCP server inside the running app.
pub struct Mcp {
    pub backups: backups::Backups,
    /// One change at a time: each one reads, checks and saves a whole profile.
    gate: tokio::sync::Mutex<()>,
}

impl Mcp {
    pub fn new(root: &std::path::Path) -> Self {
        Self { backups: backups::Backups::new(root), gate: tokio::sync::Mutex::new(()) }
    }
}

pub fn enabled(config: &ConfigStore) -> bool {
    config.setting("mcp").get("enabled").and_then(serde_json::Value::as_bool).unwrap_or(false)
}

pub fn http_enabled(config: &ConfigStore) -> bool {
    config.setting("mcp").get("http").and_then(serde_json::Value::as_bool).unwrap_or(false)
}
