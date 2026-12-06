//! Small helpers shared by every module: loose JSON access, events, debounced saving, atomic writes.

use parking_lot::Mutex;
use serde_json::{Map, Value};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

pub type JObj = Map<String, Value>;

/// Result with a user-facing (translated) error message.
pub type AResult<T> = Result<T, String>;

pub trait JsonExt {
    fn s(&self, key: &str) -> Option<&str>;
    fn num(&self, key: &str) -> Option<f64>;
    fn int(&self, key: &str) -> Option<i64>;
    fn bool_(&self, key: &str) -> Option<bool>;
    fn obj(&self, key: &str) -> Option<&JObj>;
    fn arr(&self, key: &str) -> Option<&Vec<Value>>;
}

impl JsonExt for Value {
    fn s(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }
    fn num(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Value::as_f64)
    }
    fn int(&self, key: &str) -> Option<i64> {
        self.num(key).map(|d| d.round() as i64)
    }
    fn bool_(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(Value::as_bool)
    }
    fn obj(&self, key: &str) -> Option<&JObj> {
        self.get(key).and_then(Value::as_object)
    }
    fn arr(&self, key: &str) -> Option<&Vec<Value>> {
        self.get(key).and_then(Value::as_array)
    }
}

impl JsonExt for JObj {
    fn s(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }
    fn num(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Value::as_f64)
    }
    fn int(&self, key: &str) -> Option<i64> {
        self.num(key).map(|d| d.round() as i64)
    }
    fn bool_(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(Value::as_bool)
    }
    fn obj(&self, key: &str) -> Option<&JObj> {
        self.get(key).and_then(Value::as_object)
    }
    fn arr(&self, key: &str) -> Option<&Vec<Value>> {
        self.get(key).and_then(Value::as_array)
    }
}

/// A list of callbacks (C#-style event).
pub struct Event<T: ?Sized> {
    handlers: Mutex<Vec<Arc<dyn Fn(&T) + Send + Sync>>>,
}

impl<T: ?Sized> Default for Event<T> {
    fn default() -> Self {
        Self { handlers: Mutex::new(Vec::new()) }
    }
}

impl<T: ?Sized> Event<T> {
    pub fn subscribe(&self, f: impl Fn(&T) + Send + Sync + 'static) {
        self.handlers.lock().push(Arc::new(f));
    }
    pub fn emit(&self, arg: &T) {
        let list: Vec<_> = self.handlers.lock().clone();
        for h in list {
            h(arg);
        }
    }
}

/// Calls `flush` once, `delay` after the last `kick` (on its own thread).
pub struct SaveTimer {
    tx: mpsc::Sender<()>,
}

impl SaveTimer {
    pub fn new(delay: Duration, flush: impl Fn() + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("save-timer".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    // Wait for a quiet period: every new kick restarts the delay.
                    loop {
                        match rx.recv_timeout(delay) {
                            Ok(()) => continue,
                            Err(mpsc::RecvTimeoutError::Timeout) => break,
                            Err(mpsc::RecvTimeoutError::Disconnected) => {
                                flush();
                                return;
                            }
                        }
                    }
                    flush();
                }
            })
            .expect("save thread");
        Self { tx }
    }

    pub fn kick(&self) {
        let _ = self.tx.send(());
    }
}

/// Writes a file atomically (temp file + rename, previous version kept as .bak).
pub fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("")
    ));
    std::fs::write(&tmp, content.as_bytes())?;
    if path.exists() {
        let bak = path.with_extension(format!(
            "{}.bak",
            path.extension().and_then(|e| e.to_str()).unwrap_or("")
        ));
        let _ = std::fs::copy(path, bak);
    }
    std::fs::rename(&tmp, path)
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Random bytes from the OS generator.
pub fn random_bytes(n: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut b = vec![0u8; n];
    rand::rng().fill_bytes(&mut b);
    b
}

/// Constant-time comparison.
pub fn fixed_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Truncates to at most `max` characters (not bytes).
pub fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Expands %VAR% environment variables (Windows style) and a leading ~ (home folder).
pub fn expand_env(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let name = &after[..end];
                match std::env::var(name) {
                    Ok(v) => out.push_str(&v),
                    Err(_) => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    #[cfg(unix)]
    let out = expand_dollar(&out);
    if let Some(stripped) = out.strip_prefix("~/").or_else(|| out.strip_prefix("~\\")) {
        if let Some(home) = dirs::home_dir() {
            return home.join(stripped).to_string_lossy().into_owned();
        }
    }
    out
}

/// $VAR and ${VAR} (Unix paths and commands). Unknown variables stay as written.
#[cfg(unix)]
fn expand_dollar(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        let rest = &s[i + 1..];
        let (name, used) = if let Some(r) = rest.strip_prefix('{') {
            match r.find('}') {
                Some(end) => (&r[..end], end + 2),
                None => ("", 0),
            }
        } else {
            let end = rest.find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')).unwrap_or(rest.len());
            (&rest[..end], end)
        };
        match (!name.is_empty()).then(|| std::env::var(name).ok()).flatten() {
            Some(v) => {
                out.push_str(&v);
                for _ in 0..rest[..used].chars().count() {
                    chars.next();
                }
            }
            None => out.push('$'),
        }
    }
    out
}
