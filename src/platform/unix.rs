//! Code shared by the macOS and Linux layers: single instance, encrypted credentials, running
//! programs and shell commands, scheduled shutdown.

use crate::util::AResult;
use crate::{log_error, tr};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use parking_lot::Mutex;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

// ---- Programs -----------------------------------------------------------------------------------

/// Runs a program and returns (exit code, stdout). None if it could not start or timed out.
pub fn run_output(program: &str, args: &[&str], timeout: Duration) -> Option<(i32, String)> {
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = out.read_to_end(&mut s);
        s
    });
    let start = Instant::now();
    let code = loop {
        if let Ok(Some(st)) = child.try_wait() {
            break st.code().unwrap_or(-1);
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let bytes = reader.join().unwrap_or_default();
    Some((code, String::from_utf8_lossy(&bytes).to_string()))
}

/// stdout of a program that exited with 0.
pub fn run_ok(program: &str, args: &[&str]) -> Option<String> {
    run_output(program, args, Duration::from_secs(15)).and_then(|(c, o)| (c == 0).then_some(o))
}

/// Starts a program without waiting for it (output discarded). The child is reaped in the background.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn spawn(program: &str, args: &[&str]) -> AResult<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| tr!("Impossibile eseguire il comando: {0}", e))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// True if a program is on the PATH.
pub fn which(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        return Path::new(program).is_file().then(|| PathBuf::from(program));
    }
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).map(|d| d.join(program)).find(|f| is_executable(f)))
        .unwrap_or(None)
}

pub fn is_executable(p: &Path) -> bool {
    std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

/// Splits a command line on spaces, keeping "quoted parts" together.
pub fn split_args(s: &str) -> Vec<String> {
    let mut list = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    for ch in s.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                any = true;
            }
            None if ch.is_whitespace() => {
                if !cur.is_empty() || any {
                    list.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() || any {
        list.push(cur);
    }
    list
}

/// The shell command line of a "command" action: "powershell" runs pwsh when it is installed,
/// everything else runs in the user's shell. Returns (program, args).
pub fn shell_invocation(command: &str, shell: &str) -> AResult<(String, Vec<String>)> {
    if shell == "powershell" {
        let pwsh = which("pwsh").ok_or_else(|| tr!("PowerShell (pwsh) non è installato su questo computer"))?;
        return Ok((pwsh.to_string_lossy().to_string(), vec!["-NoProfile".into(), "-Command".into(), command.into()]));
    }
    let sh = std::env::var("SHELL").ok().filter(|s| Path::new(s).is_file()).unwrap_or_else(|| "/bin/sh".into());
    Ok((sh, vec!["-c".into(), command.into()]))
}

/// Runs a command without a window. Does not wait for it to finish.
pub fn run_hidden_command(command: &str, shell: &str, cwd: Option<&str>) -> AResult<()> {
    let (prog, args) = shell_invocation(command, shell)?;
    let dir = cwd.map(PathBuf::from).filter(|d| d.is_dir()).or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("/"));
    let mut child = Command::new(prog)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| tr!("Impossibile eseguire il comando: {0}", e))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Quotes a string for a POSIX shell.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

// ---- Scheduled shutdown -------------------------------------------------------------------------

static PENDING_SHUTDOWN: Mutex<Option<u64>> = Mutex::new(None);
static SHUTDOWN_SEQ: Mutex<u64> = Mutex::new(0);

/// args in shutdown.exe style (what the shared actions send): "/s /t N", "/r /t N", "/a" (cancel).
/// `go(restart)` runs when the delay is over.
pub fn schedule_shutdown(args: &str, go: fn(bool)) -> AResult<()> {
    let parts: Vec<&str> = args.split_whitespace().collect();
    let pending = PENDING_SHUTDOWN.lock().take();
    if parts.contains(&"/a") {
        return if pending.is_some() { Ok(()) } else { Err(tr!("Nessuno spegnimento programmato")) };
    }
    let restart = parts.contains(&"/r");
    let delay = parts.iter().position(|p| *p == "/t").and_then(|i| parts.get(i + 1)).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let id = {
        let mut s = SHUTDOWN_SEQ.lock();
        *s += 1;
        *s
    };
    *PENDING_SHUTDOWN.lock() = Some(id);
    std::thread::spawn(move || {
        // A moment for the WebSocket to deliver the result.
        std::thread::sleep(Duration::from_secs(delay) + Duration::from_millis(300));
        if *PENDING_SHUTDOWN.lock() == Some(id) {
            *PENDING_SHUTDOWN.lock() = None;
            go(restart);
        }
    });
    Ok(())
}

// ---- Single instance ----------------------------------------------------------------------------

fn socket_path() -> PathBuf {
    #[cfg(target_os = "linux")]
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| Path::new(d).is_dir()) {
        return PathBuf::from(d).join("padnook-rs.sock");
    }
    let uid = unsafe { libc::getuid() };
    std::env::temp_dir().join(format!("padnook-rs-{uid}.sock"))
}

/// One copy per user: a local socket; a second copy connects to it and asks for the pairing window.
pub struct SingleInstance {
    listener: UnixListener,
}

impl SingleInstance {
    /// None if another copy is running: that copy is asked to show its window.
    pub fn acquire() -> Option<Self> {
        Self::acquire_with(true)
    }

    /// Like acquire; with show = false the running copy is left alone (start at login).
    pub fn acquire_with(show: bool) -> Option<Self> {
        let path = socket_path();
        for _ in 0..2 {
            match UnixListener::bind(&path) {
                Ok(listener) => {
                    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                    return Some(Self { listener });
                }
                Err(_) => {
                    if let Ok(mut s) = UnixStream::connect(&path) {
                        let _ = s.write_all(if show { b"show\n" } else { b"none\n" });
                        return None;
                    }
                    // A socket left by a copy that crashed.
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        // Could not create the socket at all: run anyway rather than refuse to start.
        log_error!("Single-instance socket unavailable at {}", path.display());
        let dir = std::env::temp_dir().join(format!("padnook-rs-{}.sock", std::process::id()));
        UnixListener::bind(dir).ok().map(|listener| Self { listener })
    }

    /// After an update the new copy may start while the old one is closing: wait for it.
    pub fn acquire_wait(timeout: Duration) -> Option<Self> {
        let end = std::time::Instant::now() + timeout;
        loop {
            if UnixStream::connect(socket_path()).is_err() || std::time::Instant::now() > end {
                return Self::acquire();
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Exit requests only exist on Windows (installer, updater).
    pub fn on_exit_request(&self, _f: impl Fn() + Send + 'static) {}

    /// Calls f each time a second copy is started.
    pub fn on_show_request(&self, f: impl Fn() + Send + 'static) {
        let Ok(listener) = self.listener.try_clone() else { return };
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                if let Ok(mut c) = conn {
                    let mut buf = [0u8; 16];
                    let _ = c.set_read_timeout(Some(Duration::from_secs(1)));
                    if c.read(&mut buf).map(|n| buf[..n].starts_with(b"show")).unwrap_or(false) {
                        f();
                    }
                }
            }
        });
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(socket_path());
    }
}

// ---- Credentials --------------------------------------------------------------------------------

/// Same format as the classic PadNook for Mac: "aesgcm:" + base64(nonce 12 | tag 16 | ciphertext).
pub const SECRET_PREFIX: &str = "aesgcm:";

static KEY: OnceLock<[u8; 32]> = OnceLock::new();

/// Key store of the OS (Keychain, Secret Service). Returns the saved key, or saves `new` and returns it.
pub type KeyStore = fn(new: &[u8; 32]) -> Option<[u8; 32]>;

pub fn decode_key(b64: &str) -> Option<[u8; 32]> {
    base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok().and_then(|v| v.try_into().ok())
}

/// The credentials key: from the OS key store; without one, from a file readable only by this user.
/// A dev instance with its own data folder (PADNOOK_DATA) never touches the real key store.
pub fn secrets_key(store: KeyStore) -> [u8; 32] {
    *KEY.get_or_init(|| {
        let mut new = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::rng(), &mut new);
        let isolated = std::env::var("PADNOOK_DATA").is_ok_and(|s| !s.trim().is_empty());
        let file = match std::env::var("PADNOOK_DATA") {
            Ok(d) if isolated => PathBuf::from(d),
            _ => dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("PadNook-rs"),
        }
        .join(".secrets-key");
        // A key file from a session without a key store wins: the credentials were saved with it.
        if let Some(k) = std::fs::read_to_string(&file).ok().and_then(|s| decode_key(&s)) {
            return k;
        }
        if !isolated {
            if let Some(k) = store(&new) {
                return k;
            }
        }
        crate::log_info!("No key store available: credentials key saved to a private file");
        let _ = std::fs::create_dir_all(file.parent().unwrap_or(Path::new(".")));
        let _ = std::fs::write(&file, base64::engine::general_purpose::STANDARD.encode(new));
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
        new
    })
}

pub fn protect_with(key: &[u8; 32], plain: &[u8]) -> Option<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(key).ok()?;
    let mut nonce = [0u8; 12];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut nonce);
    let out = cipher.encrypt(Nonce::from_slice(&nonce), plain).ok()?; // ciphertext | tag
    let (ct, tag) = out.split_at(out.len() - 16);
    Some([&nonce[..], tag, ct].concat())
}

pub fn unprotect_with(key: &[u8; 32], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 28 {
        return None;
    }
    let cipher = Aes256Gcm::new_from_slice(key).ok()?;
    let (nonce, rest) = data.split_at(12);
    let (tag, ct) = rest.split_at(16);
    cipher.decrypt(Nonce::from_slice(nonce), [ct, tag].concat().as_slice()).ok()
}

// ---- Misc ---------------------------------------------------------------------------------------

pub fn default_screenshot_folder() -> PathBuf {
    dirs::picture_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Pictures")).join("PadNook")
}

/// Name of this process as foreground_app reports it.
pub fn self_process_name() -> String {
    std::env::current_exe().map(|p| crate::platform::normalize_app(&p.to_string_lossy())).unwrap_or_default()
}

pub fn screenshot_file(folder: Option<&str>) -> AResult<PathBuf> {
    let dir = folder
        .filter(|f| !f.trim().is_empty())
        .map(|f| PathBuf::from(crate::util::expand_env(f)))
        .unwrap_or_else(default_screenshot_folder);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.join(format!("Screenshot {}.png", chrono::Local::now().format("%Y-%m-%d %H.%M.%S"))))
}

/// Copies a PNG file to the clipboard as an image.
pub fn png_to_clipboard(path: &Path) -> AResult<()> {
    let img = image::open(path).map_err(|e| e.to_string())?.to_rgba8();
    let (w, h) = img.dimensions();
    let data = arboard::ImageData { width: w as usize, height: h as usize, bytes: img.into_raw().into() };
    arboard::Clipboard::new().and_then(|mut c| c.set_image(data)).map_err(|e| tr!("Impossibile copiare negli appunti: {0}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args() {
        assert_eq!(split_args(r#"-a "b c" 'd' e"#), vec!["-a", "b c", "d", "e"]);
        assert_eq!(split_args(r#""""#), vec![""]);
    }

    #[test]
    fn roundtrip() {
        let key = [7u8; 32];
        let enc = protect_with(&key, b"secret").unwrap();
        assert_eq!(unprotect_with(&key, &enc).unwrap(), b"secret");
        assert!(unprotect_with(&[8u8; 32], &enc).is_none());
    }
}
