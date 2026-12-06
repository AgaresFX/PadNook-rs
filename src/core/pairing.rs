//! Short-lived, single-use 6-digit pairing codes, exchanged for a long-lived device token.

use crate::util::Event;
use parking_lot::Mutex;
use rand::Rng;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

pub const TRAY_CODE_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_FAILURES_PER_MINUTE: usize = 10;

pub enum PairResult {
    Ok,
    Invalid,
    RateLimited,
}

#[derive(Default)]
struct Inner {
    codes: HashMap<String, Instant>,
    failures: VecDeque<Instant>,
    tray_code: Option<String>,
}

#[derive(Default)]
pub struct PairingService {
    inner: Mutex<Inner>,
    /// The code shown in the pairing window was used.
    pub tray_code_consumed: Event<()>,
}

fn dev_code() -> Option<String> {
    if std::env::var("PADNOOK_DEV").as_deref() == Ok("1") { std::env::var("PADNOOK_DEV_PAIRCODE").ok() } else { None }
}

impl PairingService {
    /// The code shown in the pairing window; regenerated when expired or forced.
    pub fn tray_code(&self, force_new: bool) -> (String, Instant) {
        let mut g = self.inner.lock();
        cleanup(&mut g);
        if !force_new {
            if let Some(c) = &g.tray_code {
                if let Some(exp) = g.codes.get(c) {
                    return (c.clone(), *exp);
                }
            }
        }
        if let Some(old) = g.tray_code.take() {
            g.codes.remove(&old);
        }
        let code = new_code(&g);
        let exp = Instant::now() + TRAY_CODE_TTL;
        g.codes.insert(code.clone(), exp);
        g.tray_code = Some(code.clone());
        (code, exp)
    }

    pub fn create_code(&self, ttl: Duration) -> (String, Instant) {
        let mut g = self.inner.lock();
        cleanup(&mut g);
        let code = new_code(&g);
        let exp = Instant::now() + ttl;
        g.codes.insert(code.clone(), exp);
        (code, exp)
    }

    pub fn try_consume(&self, code: Option<&str>) -> PairResult {
        let tray_consumed;
        {
            let mut g = self.inner.lock();
            cleanup(&mut g);
            if g.failures.len() >= MAX_FAILURES_PER_MINUTE {
                return PairResult::RateLimited;
            }
            let code: String = code.unwrap_or("").trim().replace(' ', "");
            if !code.is_empty() && Some(&code) == dev_code().as_ref() {
                return PairResult::Ok;
            }
            if code.is_empty() || g.codes.remove(&code).is_none() {
                g.failures.push_back(Instant::now());
                return PairResult::Invalid;
            }
            tray_consumed = g.tray_code.as_deref() == Some(&code);
            if tray_consumed {
                g.tray_code = None;
            }
        }
        if tray_consumed {
            self.tray_code_consumed.emit(&());
        }
        PairResult::Ok
    }
}

fn new_code(g: &Inner) -> String {
    loop {
        let c = format!("{:06}", rand::rng().random_range(0..1_000_000));
        if !g.codes.contains_key(&c) {
            return c;
        }
    }
}

fn cleanup(g: &mut Inner) {
    let now = Instant::now();
    g.codes.retain(|_, exp| *exp > now);
    if let Some(c) = &g.tray_code {
        if !g.codes.contains_key(c) {
            g.tray_code = None;
        }
    }
    while g.failures.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60)) {
        g.failures.pop_front();
    }
}
