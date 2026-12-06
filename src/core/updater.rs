//! Checks the latest GitHub release (20 s after the start, then every 6 hours). When its version
//! differs from this one, the tray offers the update. On Windows installing downloads PadNook.exe and
//! WebView2Loader.dll, verifies them against SHA256SUMS (same release), swaps them in place and
//! restarts; same path = the firewall rule stays valid. On macOS and Linux the tray opens the release page.

use crate::util::{Event, JsonExt};
use crate::{log_info, tr};
use parking_lot::Mutex;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

pub const REPO: &str = "AgaresFX/PadNook-rs";
const INTERVAL: Duration = Duration::from_secs(6 * 3600);

#[derive(Clone, Debug)]
pub struct ReleaseInfo {
    pub version: String,
    pub notes: String,
    pub page_url: String,
    /// (file name, download URL): the files to install, plus SHA256SUMS. Empty off Windows.
    pub assets: Vec<(String, String)>,
    pub sums_url: Option<String>,
}

#[derive(Default)]
pub struct Updater {
    available: Mutex<Option<ReleaseInfo>>,
    notified: Mutex<Option<String>>,
    /// A new version was found (once per version).
    pub update_available: Event<ReleaseInfo>,
}

/// PADNOOK_UPDATE_URL (testing only) replaces the GitHub API address.
fn latest_url() -> String {
    std::env::var("PADNOOK_UPDATE_URL").ok().filter(|u| !u.is_empty()).unwrap_or_else(|| format!("https://api.github.com/repos/{REPO}/releases/latest"))
}

fn client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .user_agent(format!("PadNook-rs/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("http client")
}

fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let s = s.split(['-', '+']).next()?;
    let mut it = s.split('.').map(|p| p.parse::<u64>());
    let major = it.next()?.ok()?;
    let minor = it.next().unwrap_or(Ok(0)).ok()?;
    let patch = it.next().unwrap_or(Ok(0)).ok()?;
    Some((major, minor, patch))
}

pub fn parse_release(release: &Value) -> Option<ReleaseInfo> {
    if release.bool_("draft") == Some(true) || release.bool_("prerelease") == Some(true) {
        return None;
    }
    let remote = parse_version(release.s("tag_name")?)?;
    let current = parse_version(env!("CARGO_PKG_VERSION"))?;
    // Any different version is offered (a newer one, or an older one if a bad release was withdrawn).
    if remote == current {
        return None;
    }
    let mut assets = Vec::new();
    let mut sums_url = None;
    for a in release.arr("assets").into_iter().flatten() {
        let (Some(name), Some(url)) = (a.s("name"), a.s("browser_download_url")) else { continue };
        if name.eq_ignore_ascii_case("SHA256SUMS") {
            sums_url = Some(url.to_string());
        } else if cfg!(windows) && (name.eq_ignore_ascii_case("PadNook.exe") || name.eq_ignore_ascii_case("WebView2Loader.dll")) {
            assets.push((name.to_string(), url.to_string()));
        }
    }
    // Windows: releases without the exe or a checksum are never installed automatically.
    if cfg!(windows) && (sums_url.is_none() || !assets.iter().any(|(n, _)| n.eq_ignore_ascii_case("PadNook.exe"))) {
        return None;
    }
    Some(ReleaseInfo {
        version: format!("{}.{}.{}", remote.0, remote.1, remote.2),
        notes: release.s("body").unwrap_or("").to_string(),
        page_url: release.s("html_url").unwrap_or("").to_string(),
        assets,
        sums_url,
    })
}

static RT: std::sync::OnceLock<tokio::runtime::Handle> = std::sync::OnceLock::new();

/// Runs a task on the app's runtime (from the UI thread too).
pub fn spawn<F: std::future::Future<Output = ()> + Send + 'static>(f: F) {
    if let Some(rt) = RT.get() {
        rt.spawn(f);
    } else if let Ok(rt) = tokio::runtime::Handle::try_current() {
        rt.spawn(f);
    }
}

/// Called inside the runtime at start, so the tray can run update tasks.
pub fn init_runtime() {
    if let Ok(rt) = tokio::runtime::Handle::try_current() {
        let _ = RT.set(rt);
    }
}

impl Updater {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn available(&self) -> Option<ReleaseInfo> {
        self.available.lock().clone()
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(20)).await;
            loop {
                let _ = me.check(false).await;
                tokio::time::sleep(INTERVAL).await;
            }
        });
    }

    /// The available update, or None when up to date. Errors only when manual.
    pub async fn check(&self, manual: bool) -> Result<Option<ReleaseInfo>, String> {
        let r: Result<Value, String> = async {
            let res = client(Duration::from_secs(20))
                .get(latest_url())
                .header("Accept", "application/vnd.github+json")
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if res.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(Value::Null); // no release yet
            }
            res.error_for_status().map_err(|e| e.to_string())?.json::<Value>().await.map_err(|e| e.to_string())
        }
        .await;
        let json = match r {
            Ok(j) => j,
            Err(e) => {
                log_info!("Update check failed: {e}");
                return if manual { Err(tr!("Impossibile controllare gli aggiornamenti: {0}", e)) } else { Ok(None) };
            }
        };
        let info = parse_release(&json);
        *self.available.lock() = info.clone();
        if let Some(i) = &info {
            let fire = {
                let mut n = self.notified.lock();
                let first = n.as_deref() != Some(i.version.as_str());
                *n = Some(i.version.clone());
                first
            };
            if fire && !manual {
                self.update_available.emit(i);
            }
        }
        Ok(info)
    }
}

/// Downloads the new files, checks them against SHA256SUMS and swaps them in place (Windows).
/// Returns the path of the exe to start.
#[cfg(windows)]
pub async fn download_and_swap(info: &ReleaseInfo) -> Result<std::path::PathBuf, String> {
    use sha2::{Digest, Sha256};
    let http = client(Duration::from_secs(600));
    let get = |url: String| {
        let http = http.clone();
        async move {
            let res = http.get(url).send().await.map_err(|e| e.to_string())?.error_for_status().map_err(|e| e.to_string())?;
            res.bytes().await.map_err(|e| e.to_string())
        }
    };
    let sums = String::from_utf8_lossy(&get(info.sums_url.clone().ok_or_else(|| tr!("Checksum della release non valido"))?).await?).to_string();
    let expected = |name: &str| -> Option<String> {
        sums.lines().find_map(|l| {
            let mut parts = l.split_whitespace();
            let hash = parts.next()?;
            let file = parts.next()?.trim_start_matches('*');
            (file.eq_ignore_ascii_case(name) && hash.len() == 64).then(|| hash.to_lowercase())
        })
    };
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    let mut downloaded = Vec::new();
    for (name, url) in &info.assets {
        let want = expected(name).ok_or_else(|| tr!("Checksum della release non valido"))?;
        let target = if name.eq_ignore_ascii_case("PadNook.exe") { exe.clone() } else { dir.join(name) };
        // The DLL rarely changes: skip it when the installed one is already right.
        if !name.eq_ignore_ascii_case("PadNook.exe") {
            if let Ok(cur) = std::fs::read(&target) {
                if hex::encode(Sha256::digest(&cur)) == want {
                    continue;
                }
            }
        }
        let data = get(url.clone()).await?;
        if hex::encode(Sha256::digest(&data)) != want {
            return Err(tr!("Il file scaricato non corrisponde al checksum: aggiornamento annullato"));
        }
        let new = target.with_file_name(format!("{name}.new"));
        std::fs::write(&new, &data).map_err(|e| e.to_string())?;
        downloaded.push((target, new));
    }
    // A running exe (or loaded DLL) can be renamed, not overwritten: old -> .old, new -> in place.
    let mut swapped: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
    for (target, new) in &downloaded {
        let old = target.with_file_name(format!("{}.old", target.file_name().unwrap_or_default().to_string_lossy()));
        let _ = std::fs::remove_file(&old);
        let r = std::fs::rename(target, &old).and_then(|_| std::fs::rename(new, target).inspect_err(|_| {
            let _ = std::fs::rename(&old, target);
        }));
        if let Err(e) = r {
            // Roll back what was already swapped.
            for (t, o) in swapped {
                let _ = std::fs::rename(&o, &t);
            }
            return Err(e.to_string());
        }
        swapped.push((target.clone(), old));
    }
    log_info!("Updated to {}", info.version);
    Ok(exe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v2.1.0"), Some((2, 1, 0)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("x"), None);
    }

    #[test]
    fn release_needs_checksum_on_windows() {
        let r = json!({ "tag_name": "v99.0.0", "html_url": "u", "assets": [
            { "name": "PadNook.exe", "browser_download_url": "e" },
        ]});
        assert_eq!(parse_release(&r).is_none(), cfg!(windows));
        let mut r2 = r.clone();
        r2["assets"].as_array_mut().unwrap().push(json!({ "name": "SHA256SUMS", "browser_download_url": "s" }));
        assert_eq!(parse_release(&r2).unwrap().version, "99.0.0");
        let same = json!({ "tag_name": format!("v{}", env!("CARGO_PKG_VERSION")), "assets": [] });
        assert!(parse_release(&same).is_none());
    }
}
