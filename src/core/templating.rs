//! Variables in user text (HTTP requests, Twitch texts): {ora} {data} {appunti} {contatore:NAME} {timer:NAME}
//! {segreto:NAME}, and {utente} {importo} {premio} {messaggio} inside actions started by an event rule. Secrets are inserted as they are (they are often whole URLs or tokens).

use crate::core::config::ConfigStore;
use crate::core::secrets::SecretStore;
use crate::live::state::{LiveStateStore, timer_title};
use crate::tr;
use regex::Regex;
use std::sync::{Arc, LazyLock};

#[derive(Clone, Copy, PartialEq)]
pub enum Escape {
    None,
    Url,
    Json,
    Header,
}

static VAR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\{(ora|data|appunti|utente|importo|premio|messaggio|contatore:[^{}]{1,60}|timer:[^{}]{1,60}|segreto:[^{}]{1,40})\}").unwrap()
});

pub struct Templating {
    pub state: Arc<LiveStateStore>,
    pub secrets: Arc<SecretStore>,
    pub config: Arc<ConfigStore>,
}

fn json_encode(s: &str) -> String {
    let q = serde_json::to_string(s).unwrap_or_default();
    q[1..q.len() - 1].to_string()
}

fn strip_newlines(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

impl Templating {
    pub fn fill(&self, text: Option<&str>, esc: Escape) -> Result<String, String> {
        let Some(text) = text.filter(|t| !t.is_empty()) else { return Ok(String::new()) };
        let mut error = None;
        let mut clipboard: Option<String> = None;
        let out = VAR_RE.replace_all(text, |caps: &regex::Captures| {
            let token = &caps[1];
            let (name, arg) = match token.find(':') {
                Some(i) => (token[..i].to_lowercase(), token[i + 1..].trim().to_string()),
                None => (token.to_lowercase(), String::new()),
            };
            if name == "segreto" {
                return match self.secrets.get(&arg) {
                    Some(secret) => match esc {
                        Escape::Header => strip_newlines(&secret),
                        Escape::Json => json_encode(&secret),
                        _ => secret,
                    },
                    None => {
                        error = Some(tr!("Credenziale «{0}» non trovata (pannello del profilo → Credenziali)", arg));
                        String::new()
                    }
                };
            }
            let value = match name.as_str() {
                "ora" => chrono::Local::now().format("%H:%M").to_string(),
                "data" => chrono::Local::now().format("%d/%m/%Y").to_string(),
                "appunti" => clipboard.get_or_insert_with(read_clipboard).clone(),
                "contatore" => self.state.counter_text(&arg),
                "timer" => self.state.timer_text(&self.timer_by_name(&arg)),
                "utente" | "importo" | "premio" | "messaggio" => crate::live::events::event_var(&name).unwrap_or_else(|| caps[0].to_string()),
                _ => caps[0].to_string(),
            };
            match esc {
                Escape::Url => urlencoding::encode(&value).into_owned(),
                Escape::Json => json_encode(&value),
                Escape::Header => strip_newlines(&value),
                Escape::None => value,
            }
        });
        match error {
            Some(e) => Err(e),
            None => Ok(out.into_owned()),
        }
    }

    /// Timer keys are named after their key id: also accept the title shown on the key.
    fn timer_by_name(&self, arg: &str) -> String {
        let names = self.state.timer_names();
        if names.iter().any(|n| n == arg) {
            return arg.to_string();
        }
        let profiles = self.config.profiles();
        names.into_iter().find(|n| timer_title(&profiles, n).to_lowercase() == arg.to_lowercase()).unwrap_or_else(|| arg.to_string())
    }
}

fn read_clipboard() -> String {
    let text = arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default();
    crate::util::truncate_chars(&text, 4000)
}
