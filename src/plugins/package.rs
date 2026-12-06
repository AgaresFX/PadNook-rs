//! A plugin package (.pdk): a ZIP with plugin.json at its root, or inside a single top folder.
//! Read and checked before anything is written: size limits, no path outside the plugin folder.

use crate::tr;
use crate::util::JsonExt;
use serde_json::Value;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_PACKAGE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 200 * 1024 * 1024;
const MAX_ENTRIES: usize = 2000;

pub struct PluginPackage {
    zip: zip::ZipArchive<File>,
    /// (index in the archive, path inside the plugin folder)
    files: Vec<(usize, String)>,
    pub manifest: Value,
    pub id: String,
    pub unpacked_bytes: u64,
}

impl PluginPackage {
    pub fn open(path: &str) -> Result<Self, String> {
        let path = PathBuf::from(path.trim().trim_matches('"'));
        let meta = std::fs::metadata(&path).ok().filter(|m| m.is_file()).ok_or_else(|| tr!("File del plugin non trovato"))?;
        if meta.len() > MAX_PACKAGE_BYTES {
            return Err(tr!("Il file del plugin è troppo grande (massimo 50 MB)"));
        }
        let file = File::open(&path).map_err(|e| tr!("Impossibile leggere il file: {0}", e))?;
        let zip = zip::ZipArchive::new(file).map_err(|_| tr!("Il file non è un plugin di PadNook (.pdk)"))?;
        Self::read(zip)
    }

    fn read(mut zip: zip::ZipArchive<File>) -> Result<Self, String> {
        if zip.len() > MAX_ENTRIES {
            return Err(tr!("Il plugin contiene troppi file (massimo {0})", MAX_ENTRIES));
        }
        // Entry names with forward slashes; directory entries end with '/'.
        let mut entries = Vec::with_capacity(zip.len());
        for i in 0..zip.len() {
            let e = zip.by_index_raw(i).map_err(|_| tr!("Il file non è un plugin di PadNook (.pdk)"))?;
            let name = e.name().map_err(|_| tr!("Il file non è un plugin di PadNook (.pdk)"))?.replace('\\', "/");
            let bad_part = name.split('/').any(|p| p == "." || p == "..");
            if name.starts_with('/') || name.contains(':') || bad_part {
                return Err(tr!("Percorso non valido nel plugin: {0}", name));
            }
            entries.push((i, name, e.size()));
        }

        // plugin.json at the root, or in one top folder (a zipped folder).
        let mut prefix = String::new();
        if !entries.iter().any(|(_, n, _)| n.eq_ignore_ascii_case("plugin.json")) {
            let mut tops: Vec<String> = Vec::new();
            for (_, n, _) in entries.iter().filter(|(_, n, _)| !n.starts_with("__MACOSX/")) {
                let top = n.split('/').next().unwrap_or("").to_string();
                if !tops.iter().any(|t| t.eq_ignore_ascii_case(&top)) {
                    tops.push(top);
                }
            }
            let has = |t: &str| entries.iter().any(|(_, n, _)| n.eq_ignore_ascii_case(&format!("{t}/plugin.json")));
            match tops.as_slice() {
                [top] if has(top) => prefix = format!("{top}/"),
                _ => return Err(tr!("Nel file manca plugin.json: non è un plugin di PadNook")),
            }
        }

        let mut files = Vec::new();
        let mut unpacked = 0u64;
        for (i, name, size) in &entries {
            if name.ends_with('/') || !starts_with_ci(name, &prefix) {
                continue;
            }
            unpacked += size;
            if unpacked > MAX_UNPACKED_BYTES {
                return Err(tr!("Il plugin è troppo grande una volta estratto (massimo 200 MB)"));
            }
            files.push((*i, name[prefix.len()..].to_string()));
        }

        let manifest_index = files.iter().find(|(_, p)| p.eq_ignore_ascii_case("plugin.json")).map(|(i, _)| *i).unwrap_or(0);
        let mut text = String::new();
        zip.by_index(manifest_index)
            .map_err(|e| tr!("Impossibile leggere il file: {0}", e))?
            .take(1024 * 1024)
            .read_to_string(&mut text)
            .map_err(|e| tr!("plugin.json non valido: {0}", e))?;
        let manifest = super::parse_manifest(&text, None)?;
        let id = manifest.s("id").unwrap_or_default().to_string();
        Ok(Self { zip, files, manifest, id, unpacked_bytes: unpacked })
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Programs the plugin can start, for the confirmation ("python main.py", "powershell.exe").
    pub fn programs(&self) -> Vec<String> {
        let mut list = Vec::new();
        if let Some(svc) = self.manifest.get("service").filter(|v| v.is_object()) {
            list.push(command_line(svc));
        }
        for kind in ["actions", "sources"] {
            for item in self.manifest.arr(kind).into_iter().flatten() {
                if let Some(run) = item.get("run").filter(|v| v.is_object()) {
                    list.push(command_line(run));
                }
            }
        }
        let mut out: Vec<String> = Vec::new();
        for s in list.into_iter().filter(|s| !s.is_empty()) {
            if !out.iter().any(|o| o.eq_ignore_ascii_case(&s)) {
                out.push(s);
            }
        }
        out
    }

    /// Extracts every file into `target` (an empty folder).
    pub fn extract_to(&mut self, target: &Path) -> Result<(), String> {
        let files = self.files.clone();
        for (i, rel) in files {
            let rel_path: PathBuf = rel.split('/').filter(|p| !p.is_empty()).collect();
            let dest = target.join(&rel_path);
            if !dest.starts_with(target) {
                return Err(tr!("Percorso non valido nel plugin: {0}", rel));
            }
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut entry = self.zip.by_index(i).map_err(|e| e.to_string())?;
            let mut out = File::create(&dest).map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn command_line(run: &Value) -> String {
    let mut parts = vec![run.s("file").unwrap_or("").to_string()];
    for a in run.arr("args").into_iter().flatten() {
        let a = a.as_str().unwrap_or("");
        parts.push(if a.contains(' ') { format!("\"{a}\"") } else { a.to_string() });
    }
    let s = parts.join(" ").trim().to_string();
    if s.chars().count() > 160 { format!("{}…", s.chars().take(160).collect::<String>()) } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make(tag: &str, entries: &[(&str, &str)]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("padnook-test-{tag}-{}.pdk", crate::util::now_ms()));
        let mut w = zip::ZipWriter::new(File::create(&path).unwrap());
        for (name, body) in entries {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap();
        path
    }

    #[test]
    fn reads_a_zipped_folder() {
        let path = make("folder", &[("prova/plugin.json", r#"{ "id": "prova", // comment
            "service": { "file": "python", "args": ["main.py"] }, }"#), ("prova/main.py", "print(1)")]);
        let mut pkg = PluginPackage::open(&path.to_string_lossy()).unwrap();
        assert_eq!(pkg.id, "prova");
        assert_eq!(pkg.file_count(), 2);
        assert_eq!(pkg.programs(), vec!["python main.py".to_string()]);
        let dir = std::env::temp_dir().join(format!("padnook-test-x-{}", crate::util::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        pkg.extract_to(&dir).unwrap();
        assert!(dir.join("main.py").is_file());
        drop(pkg);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rejects_bad_paths() {
        let path = make("bad", &[("plugin.json", r#"{"id":"x"}"#), ("../evil.txt", "x")]);
        assert!(PluginPackage::open(&path.to_string_lossy()).is_err());
        let _ = std::fs::remove_file(&path);
    }
}
