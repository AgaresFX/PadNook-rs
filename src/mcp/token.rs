//! The key that lets a local MCP client talk to PadNook. Kept encrypted like the saved secrets (DPAPI on
//! Windows, a key in the Keychain / desktop keyring on macOS and Linux) in mcp.token in the data folder: the
//! stdio bridge started by Claude reads it from there, the HTTP endpoint wants it as "Authorization: Bearer …".
//! It never leaves this computer.

use crate::platform;
use crate::util::{fixed_eq, random_bytes, write_atomic};
use base64::Engine;
use std::path::{Path, PathBuf};

fn file(root: &Path) -> PathBuf {
    root.join("mcp.token")
}

/// The current token, if one was created and this user can read it.
pub fn read(root: &Path) -> Option<String> {
    let stored = std::fs::read_to_string(file(root)).ok()?;
    let rest = stored.trim().strip_prefix(platform::SECRET_PREFIX)?;
    let raw = base64::engine::general_purpose::STANDARD.decode(rest).ok()?;
    String::from_utf8(platform::unprotect(&raw)?).ok()
}

/// The current token, created on first use.
pub fn get(root: &Path) -> Option<String> {
    read(root).or_else(|| regenerate(root))
}

pub fn regenerate(root: &Path) -> Option<String> {
    let token = hex::encode(random_bytes(32));
    let enc = platform::protect(token.as_bytes())?;
    let stored = format!("{}{}", platform::SECRET_PREFIX, base64::engine::general_purpose::STANDARD.encode(enc));
    let path = file(root);
    write_atomic(&path, &stored).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Some(token)
}

pub fn matches(root: &Path, candidate: &str) -> bool {
    match read(root) {
        Some(t) if !candidate.is_empty() => fixed_eq(candidate.as_bytes(), t.as_bytes()),
        _ => false,
    }
}
