//! Content-addressed image files in <data>/images (name = hash + extension).
//! SVG is not accepted: it could run scripts when served from this origin.

use crate::log_info;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

pub const MAX_BYTES: usize = 8 * 1024 * 1024;

pub struct ImageStore {
    dir: PathBuf,
}

pub fn content_type(id: &str) -> Option<&'static str> {
    match id.rsplit('.').next()? {
        "png" => Some("image/png"),
        "jpg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn detect_extension(b: &[u8]) -> Option<&'static str> {
    if b.len() >= 8 && b[..4] == [0x89, 0x50, 0x4E, 0x47] {
        return Some("png");
    }
    if b.len() >= 3 && b[..3] == [0xFF, 0xD8, 0xFF] {
        return Some("jpg");
    }
    if b.len() >= 6 && &b[..4] == b"GIF8" {
        return Some("gif");
    }
    if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

fn valid_id(id: &str) -> bool {
    let Some((hash, ext)) = id.split_once('.') else { return false };
    hash.len() == 32 && hash.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) && matches!(ext, "png" | "jpg" | "gif" | "webp")
}

impl ImageStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Saves the image (deduplicated) and returns its id, or None if the format is not supported.
    pub fn save(&self, data: &[u8]) -> Option<String> {
        let ext = detect_extension(data)?;
        let id = format!("{}.{}", &hex::encode(Sha256::digest(data))[..32], ext);
        let path = self.dir.join(&id);
        if !path.exists() {
            let tmp = self.dir.join(format!("{id}.tmp"));
            std::fs::write(&tmp, data).ok()?;
            std::fs::rename(&tmp, &path).ok()?;
            log_info!("Image saved: {id} ({} KB)", data.len() / 1024);
        }
        Some(id)
    }

    pub fn path_for(&self, id: &str) -> Option<PathBuf> {
        if !valid_id(id) {
            return None;
        }
        let p = self.dir.join(id);
        p.exists().then_some(p)
    }
}
