//! Copies of a profile taken right before each change made through MCP (backups/mcp in the data folder, the
//! last 20). "Annulla ultima modifica AI" puts the newest one back.

use crate::util::{JsonExt, random_bytes, write_atomic};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const KEEP: usize = 20;

pub struct Backups {
    dir: PathBuf,
    gate: Mutex<()>,
}

pub struct Entry {
    pub profile_id: String,
    pub profile_name: String,
    pub tool: String,
    pub summary: String,
    /// Unix milliseconds.
    pub at: i64,
}

impl Entry {
    pub fn to_json(&self) -> Value {
        json!({ "profileId": self.profile_id, "profileName": self.profile_name, "tool": self.tool, "summary": self.summary, "at": self.at })
    }
}

impl Backups {
    pub fn new(root: &Path) -> Self {
        Self { dir: root.join("backups").join("mcp"), gate: Mutex::new(()) }
    }

    /// Saves the profile as it is now (None = it does not exist yet: undo deletes it).
    pub fn save(&self, profile_id: &str, profile: Option<&Value>, tool: &str, summary: &str) -> std::io::Result<()> {
        let _g = self.gate.lock();
        std::fs::create_dir_all(&self.dir)?;
        let now = chrono::Local::now();
        let doc = json!({
            "profileId": profile_id,
            "profileName": profile.and_then(|p| p.s("name")).unwrap_or(""),
            "tool": tool,
            "summary": summary,
            "at": now.to_rfc3339(),
            "profile": profile.cloned().unwrap_or(Value::Null),
        });
        let name = format!("{}-{}.json", now.format("%Y%m%d-%H%M%S-%3f"), &hex::encode(random_bytes(3)));
        write_atomic(&self.dir.join(name), &serde_json::to_string_pretty(&doc).unwrap_or_default())?;
        for old in self.files().into_iter().skip(KEEP) {
            let _ = std::fs::remove_file(old);
        }
        Ok(())
    }

    /// Newest first (the names start with the time).
    fn files(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(&self.dir)
            .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect())
            .unwrap_or_default();
        v.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
        v
    }

    fn read(file: &Path) -> Option<(Entry, Option<Value>)> {
        let o: Value = serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()?;
        let at = o.s("at").and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.timestamp_millis()).unwrap_or(0);
        let profile = o.get("profile").filter(|p| p.is_object()).cloned();
        let entry = Entry {
            profile_id: o.s("profileId").unwrap_or("").into(),
            profile_name: o.s("profileName").unwrap_or("").into(),
            tool: o.s("tool").unwrap_or("").into(),
            summary: o.s("summary").unwrap_or("").into(),
            at,
        };
        Some((entry, profile))
    }

    pub fn list(&self) -> Vec<Entry> {
        let _g = self.gate.lock();
        self.files().iter().filter_map(|f| Self::read(f)).map(|(e, _)| e).collect()
    }

    pub fn list_json(&self) -> Value {
        Value::Array(self.list().iter().map(Entry::to_json).collect())
    }

    /// Takes the newest backup out of the list and returns it (None when there is none).
    pub fn pop_latest(&self) -> Option<(Entry, Option<Value>)> {
        let _g = self.gate.lock();
        for f in self.files() {
            let e = Self::read(&f);
            let _ = std::fs::remove_file(&f);
            if e.is_some() {
                return e;
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_comes_back_first() {
        let dir = std::env::temp_dir().join(format!("padnook-bk-{}", hex::encode(random_bytes(4))));
        let b = Backups::new(&dir);
        b.save("p", Some(&json!({ "id": "p", "name": "Uno" })), "create_key", "first").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        b.save("p", Some(&json!({ "id": "p", "name": "Due" })), "move_key", "second").unwrap();
        assert_eq!(b.list().len(), 2);
        let (e, p) = b.pop_latest().unwrap();
        assert_eq!(e.summary, "second");
        assert_eq!(p.unwrap()["name"], "Due");
        assert_eq!(b.list().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
