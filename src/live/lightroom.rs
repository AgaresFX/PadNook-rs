//! Lightroom Classic through the PadNook plugin (assets/lightroom/*.lua, installed by the editor).
//! The plugin listens on 127.0.0.1: 58873 receives commands, 58874 sends the state; PadNook connects to both
//! and retries every 3 s, so it reconnects when Lightroom is reopened. Lines of TAB-separated fields.
//! Live sources: lr.conn, lr.module, lr.param:NAME, lr.pct:NAME (slider level), lr.rating, lr.flag, lr.label.

use super::{LiveService, v};
use crate::util::{AResult, JsonExt};
use crate::{log_info, tr};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};

pub const COMMAND_PORT: u16 = 58873;
pub const STATE_PORT: u16 = 58874;

/// Develop parameter: PadNook name, Italian label, default range, decimals, default step.
pub struct Param {
    pub name: &'static str,
    pub label: &'static str,
    pub min: f64,
    pub max: f64,
    pub decimals: usize,
    pub step: f64,
}

const fn p(name: &'static str, label: &'static str, min: f64, max: f64, decimals: usize, step: f64) -> Param {
    Param { name, label, min, max, decimals, step }
}

pub const PARAMS: &[Param] = &[
    p("Exposure", "Esposizione", -5.0, 5.0, 2, 0.05),
    p("Contrast", "Contrasto", -100.0, 100.0, 0, 5.0),
    p("Highlights", "Luci", -100.0, 100.0, 0, 5.0),
    p("Shadows", "Ombre", -100.0, 100.0, 0, 5.0),
    p("Whites", "Bianchi", -100.0, 100.0, 0, 5.0),
    p("Blacks", "Neri", -100.0, 100.0, 0, 5.0),
    p("Temperature", "Temperatura", 2000.0, 50000.0, 0, 100.0),
    p("Tint", "Tinta", -150.0, 150.0, 0, 2.0),
    p("Vibrance", "Vividezza", -100.0, 100.0, 0, 5.0),
    p("Saturation", "Saturazione", -100.0, 100.0, 0, 5.0),
    p("Texture", "Texture", -100.0, 100.0, 0, 5.0),
    p("Clarity", "Chiarezza", -100.0, 100.0, 0, 5.0),
    p("Dehaze", "Foschia", -100.0, 100.0, 0, 5.0),
];

const PLUGIN_FILES: &[(&str, &str)] = &[
    ("Commands.lua", include_str!("../../assets/lightroom/Commands.lua")),
    ("Dump.lua", include_str!("../../assets/lightroom/Dump.lua")),
    ("Info.lua", include_str!("../../assets/lightroom/Info.lua")),
    ("InfoProvider.lua", include_str!("../../assets/lightroom/InfoProvider.lua")),
    ("Init.lua", include_str!("../../assets/lightroom/Init.lua")),
    ("Server.lua", include_str!("../../assets/lightroom/Server.lua")),
    ("Shutdown.lua", include_str!("../../assets/lightroom/Shutdown.lua")),
    ("Status.lua", include_str!("../../assets/lightroom/Status.lua")),
];

const SIMPLE: &[&str] = &["resetAll", "autoTone", "copy", "paste", "sync", "beforeAfter", "undo", "redo", "next", "prev"];
const LABELS: &[&str] = &["red", "yellow", "green", "blue", "purple", "none"];
const MODULES: &[&str] = &["library", "develop", "map", "book", "slideshow", "print", "web"];

fn param(name: &str) -> Option<&'static Param> {
    PARAMS.iter().find(|x| x.name == name)
}

pub fn check_param(name: Option<&str>) -> AResult<&'static str> {
    name.and_then(param).map(|x| x.name).ok_or_else(|| tr!("Parametro di Lightroom non valido"))
}

/// Invariant number for the plugin (up to 4 decimals, no trailing zeros).
fn num(x: f64) -> String {
    let s = format!("{x:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.to_string() }
}

pub fn format(name: &str, x: f64) -> String {
    let dec = param(name).map(|p| p.decimals).unwrap_or(2);
    let mut text = format!("{x:.dec$}");
    if crate::core::i18n::english() {
        // keep the dot
    } else {
        text = text.replace('.', ",");
    }
    if name == "Temperature" {
        format!("{text} K")
    } else if x > 0.0 {
        format!("+{text}")
    } else {
        text
    }
}

/// Lightroom Classic loads plugins in this folder automatically (if not, add it from the Plug-in Manager).
pub fn plugin_folder() -> PathBuf {
    if std::env::var("PADNOOK_DEV").as_deref() == Ok("1") {
        if let Ok(d) = std::env::var("PADNOOK_DEV_LR_PLUGIN_DIR") {
            if !d.is_empty() {
                return d.into();
            }
        }
    }
    let base = if cfg!(target_os = "macos") {
        dirs::home_dir().unwrap_or_default().join("Library").join("Application Support")
    } else {
        dirs::config_dir().unwrap_or_default()
    };
    base.join("Adobe").join("Lightroom").join("Modules").join("PadNook.lrplugin")
}

fn plugin_installed() -> bool {
    plugin_folder().join("Info.lua").is_file()
}

/// Copies the Lua files embedded in the exe into the plugin folder.
pub fn install_plugin() -> AResult<()> {
    let dir = plugin_folder();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for (name, text) in PLUGIN_FILES {
        std::fs::write(dir.join(name), text).map_err(|e| e.to_string())?;
    }
    log_info!("Lightroom plugin installed in {}", dir.display());
    Ok(())
}

pub struct Lightroom {
    live: Arc<LiveService>,
    ranges: Mutex<HashMap<String, (f64, f64)>>,
    values: Mutex<HashMap<String, f64>>,
    tx: Mutex<Option<mpsc::UnboundedSender<String>>>,
    connected: AtomicBool,
    presets_wait: Mutex<Option<oneshot::Sender<Vec<String>>>>,
    last_error: Mutex<Option<String>>,
}

impl Lightroom {
    pub fn new(live: Arc<LiveService>) -> Arc<Self> {
        Arc::new(Self {
            live,
            ranges: Mutex::new(HashMap::new()),
            values: Mutex::new(HashMap::new()),
            tx: Mutex::new(None),
            connected: AtomicBool::new(false),
            presets_wait: Mutex::new(None),
            last_error: Mutex::new(None),
        })
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                me.disconnected();
                let _ = me.run().await;
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
    }

    async fn run(self: &Arc<Self>) -> std::io::Result<()> {
        let connect = async {
            let cmd = TcpStream::connect(("127.0.0.1", COMMAND_PORT)).await?;
            let state = TcpStream::connect(("127.0.0.1", STATE_PORT)).await?;
            Ok::<_, std::io::Error>((cmd, state))
        };
        let (cmd, state) = tokio::time::timeout(Duration::from_secs(2), connect).await.map_err(|_| std::io::ErrorKind::TimedOut)??;
        cmd.set_nodelay(true)?;
        let (_, mut write) = cmd.into_split();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let writer = tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                if write.write_all(format!("{line}\n").as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        *self.tx.lock() = Some(tx);
        self.connected.store(true, Ordering::SeqCst);
        *self.last_error.lock() = None;
        self.live.publish("lr.conn", v(tr!("Connesso")).state(true).j());
        let _ = self.send("hello");
        self.send_watch();

        let mut lines = BufReader::new(state).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            self.on_line(&line);
        }
        writer.abort();
        Ok(())
    }

    fn disconnected(&self) {
        self.connected.store(false, Ordering::SeqCst);
        *self.tx.lock() = None;
        let off = v(tr!("Lightroom non connesso")).state(false).j();
        self.live.publish("lr.conn", off.clone());
        for src in self.live.referenced().iter().filter(|s| s.starts_with("lr.") && *s != "lr.conn") {
            self.live.publish(src.clone(), off.clone());
        }
    }

    fn on_line(&self, line: &str) {
        let f: Vec<&str> = line.split('\t').collect();
        let parse = |i: usize| f.get(i).and_then(|s| s.trim().parse::<f64>().ok());
        match f[0] {
            "val" if f.len() >= 3 => {
                if let Some(x) = parse(2) {
                    self.values.lock().insert(f[1].to_string(), x);
                    self.publish_param(f[1], x);
                }
            }
            "range" if f.len() >= 4 => {
                if let (Some(min), Some(max)) = (parse(2), parse(3)) {
                    if max > min {
                        self.ranges.lock().insert(f[1].to_string(), (min, max));
                        let cur = self.values.lock().get(f[1]).copied();
                        if let Some(c) = cur {
                            self.publish_param(f[1], c);
                        }
                    }
                }
            }
            "photo" => self.publish_photo(&f),
            "module" if f.len() >= 2 => self.live.publish("lr.module", v(module_name(f[1])).sub(f[1]).j()),
            "presets" => {
                if let Some(tx) = self.presets_wait.lock().take() {
                    let _ = tx.send(f[1..].iter().filter(|s| !s.is_empty()).map(|s| s.to_string()).collect());
                }
            }
            "err" if f.len() >= 2 => {
                let e = f[1..].join(" ");
                log_info!("Lightroom: {e}");
                *self.last_error.lock() = Some(e);
            }
            _ => {}
        }
    }

    fn range(&self, name: &str) -> (f64, f64) {
        if let Some(r) = self.ranges.lock().get(name) {
            return *r;
        }
        param(name).map(|p| (p.min, p.max)).unwrap_or((-100.0, 100.0))
    }

    fn publish_param(&self, name: &str, x: f64) {
        let label = param(name).map(|p| tr!(p.label)).unwrap_or_else(|| name.to_string());
        let (min, max) = self.range(name);
        self.live.publish(format!("lr.param:{name}"), v(format(name, x)).value(x).sub(label.clone()).j());
        let pct = ((x - min) / (max - min) * 100.0).clamp(0.0, 100.0);
        // The phone shows the dragged value in the parameter's unit.
        let o = v(format(name, x))
            .value(pct)
            .sub(label)
            .set("min", json!(min))
            .set("max", json!(max))
            .set("decimals", json!(param(name).map(|p| p.decimals).unwrap_or(2)))
            .set("unit", json!(if name == "Temperature" { " K" } else { "" }))
            .j();
        self.live.publish(format!("lr.pct:{name}"), o);
    }

    fn publish_photo(&self, f: &[&str]) {
        if f.len() < 4 {
            self.live.publish("lr.rating", v("—").value(0.0).sub(tr!("nessuna foto")).j());
            self.live.publish("lr.flag", v("—").value(0.0).state(false).j());
            self.live.publish("lr.label", v("—").j());
            return;
        }
        let rating = f[1].trim().parse::<f64>().unwrap_or(0.0).clamp(0.0, 5.0) as usize;
        self.live.publish("lr.rating", v(format!("{}{}", "★".repeat(rating), "☆".repeat(5 - rating))).value(rating as f64).j());
        let pick = f[2].trim().parse::<f64>().unwrap_or(0.0) as i64;
        let text = if pick > 0 {
            tr!("Scelta")
        } else if pick < 0 {
            tr!("Rifiutata")
        } else {
            tr!("Senza bandierina")
        };
        self.live.publish("lr.flag", v(text).value(pick as f64).state(pick > 0).j());
        self.live.publish("lr.label", v(label_name(f[3])).sub(f[3]).j());
    }

    // ---- Commands -----------------------------------------------------------------------------

    pub fn send(&self, line: &str) -> AResult<()> {
        let tx = self.tx.lock().clone().ok_or_else(|| tr!("Lightroom non connesso: apri Lightroom Classic con il plugin PadNook"))?;
        tx.send(line.to_string()).map_err(|_| tr!("Lightroom non connesso"))
    }

    /// Tells the plugin which develop parameters are shown on the keys.
    pub fn send_watch(&self) {
        if !self.connected.load(Ordering::SeqCst) {
            return;
        }
        let mut names: Vec<String> = self.live.referenced().iter().filter(|s| s.starts_with("lr.param:") || s.starts_with("lr.pct:")).map(|s| s[s.find(':').unwrap() + 1..].to_string()).collect();
        names.sort();
        names.dedup();
        let _ = self.send(&format!("watch\t{}", names.join(",")));
    }

    /// Slider: percentage of the parameter's range.
    pub fn set_percent(&self, name: &str, pct: f64) -> AResult<Value> {
        let (min, max) = self.range(name);
        let dec = param(name).map(|p| p.decimals).unwrap_or(2) as i32;
        let f = 10f64.powi(dec);
        let x = ((min + pct.clamp(0.0, 100.0) / 100.0 * (max - min)) * f).round() / f;
        self.send(&format!("set\t{name}\t{}", num(x)))?;
        self.values.lock().insert(name.to_string(), x);
        self.publish_param(name, x);
        Ok(self.live.get(&format!("lr.pct:{name}")).unwrap_or(Value::Null))
    }

    pub async fn presets(&self) -> AResult<Vec<String>> {
        let (tx, rx) = oneshot::channel();
        *self.presets_wait.lock() = Some(tx);
        self.send("presets")?;
        match tokio::time::timeout(Duration::from_secs(5), rx).await {
            Ok(Ok(list)) => Ok(list),
            _ => Err(tr!("Lightroom non ha risposto con l'elenco dei preset")),
        }
    }

    pub fn info(&self) -> Value {
        json!({
            "connected": self.connected.load(Ordering::SeqCst),
            "error": self.last_error.lock().clone(),
            "installed": plugin_installed(),
            "folder": plugin_folder().to_string_lossy(),
        })
    }

    /// Action "lightroom": Lightroom Classic commands through the PadNook plugin.
    pub fn run_action(&self, a: &Value) -> AResult<()> {
        let cmd = a.s("command").unwrap_or("");
        match cmd {
            "inc" | "dec" => {
                let p = check_param(a.s("param"))?;
                let step = a.num("step").map(f64::abs).unwrap_or_else(|| param(p).map(|x| x.step).unwrap_or(1.0));
                self.send(&format!("{cmd}\t{p}\t{}", num(step)))
            }
            "set" => {
                let p = check_param(a.s("param"))?;
                self.send(&format!("set\t{p}\t{}", num(a.num("value").unwrap_or(0.0))))
            }
            "reset" => self.send(&format!("reset\t{}", check_param(a.s("param"))?)),
            "preset" => {
                let name = a.s("preset").unwrap_or("").trim();
                if name.is_empty() {
                    return Err(tr!("Nessun preset scelto"));
                }
                self.send(&format!("preset\t{}", name.replace('\t', " ")))
            }
            "rating" => self.send(&format!("rating\t{}", a.int("rating").unwrap_or(0).clamp(0, 5))),
            "flag" => self.send(&format!("flag\t{}", a.s("flag").filter(|f| *f == "pick" || *f == "reject").unwrap_or("none"))),
            "label" => self.send(&format!("label\t{}", a.s("label").filter(|l| LABELS.contains(l)).unwrap_or("none"))),
            "module" => self.send(&format!("module\t{}", a.s("module").filter(|m| MODULES.contains(m)).unwrap_or("library"))),
            c if SIMPLE.contains(&c) => self.send(c),
            _ => Err(tr!("Comando Lightroom non valido")),
        }
    }
}

fn label_name(l: &str) -> String {
    match l {
        "red" => tr!("Rosso"),
        "yellow" => tr!("Giallo"),
        "green" => tr!("Verde"),
        "blue" => tr!("Blu"),
        "purple" => tr!("Viola"),
        _ => tr!("Nessuna"),
    }
}

fn module_name(m: &str) -> String {
    match m {
        "library" => tr!("Libreria"),
        "develop" => tr!("Sviluppo"),
        "map" => tr!("Mappa"),
        "book" => tr!("Libro"),
        "slideshow" => tr!("Presentazione"),
        "print" => tr!("Stampa"),
        "web" => "Web".into(),
        _ => m.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_for_the_plugin() {
        assert_eq!(num(0.05), "0.05");
        assert_eq!(num(5.0), "5");
        assert_eq!(num(-0.0), "0");
        assert_eq!(check_param(Some("Exposure")).unwrap(), "Exposure");
        assert!(check_param(Some("Nope")).is_err());
    }
}
