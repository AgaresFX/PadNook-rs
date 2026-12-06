//! Soundboard ("Soundpad"). Sounds play on the default output (the user's headphones) and, when a virtual
//! cable is installed (VB-CABLE on Windows), also into the cable together with the real microphone, so apps
//! like Discord that use "CABLE Output" as their microphone hear both the voice and the sounds.
//! The system default devices are never changed.
//!
//! Audio streams are not Send on every platform: one thread owns them and takes commands from a channel.

use crate::core::config::ConfigStore;
use crate::util::{AResult, JsonExt, expand_env};
use crate::{log_error, tr};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

/// Longest sound kept in memory (about 10 minutes of stereo 48 kHz).
const MAX_SAMPLES: usize = 48_000 * 2 * 600;

#[derive(Clone, PartialEq)]
struct Settings {
    cable: String, // output device id; "" = auto (VB-CABLE)
    mic: String,   // input device id; "" = system default (never a cable)
    to_mic: bool,
    passthrough: bool,
    monitor: bool,
    monitor_volume: i64,
    mic_volume: i64,
}

impl Settings {
    fn read(o: &Value) -> Self {
        Self {
            cable: o.s("cable").unwrap_or("").to_string(),
            mic: o.s("mic").unwrap_or("").to_string(),
            to_mic: o.bool_("toMic").unwrap_or(true),
            passthrough: o.bool_("passthrough").unwrap_or(true),
            monitor: o.bool_("monitor").unwrap_or(true),
            monitor_volume: o.int("monitorVolume").unwrap_or(100).clamp(0, 100),
            mic_volume: o.int("micVolume").unwrap_or(100).clamp(0, 100),
        }
    }
    fn json(&self) -> Value {
        json!({
            "cable": self.cable, "mic": self.mic, "toMic": self.to_mic, "passthrough": self.passthrough,
            "monitor": self.monitor, "monitorVolume": self.monitor_volume, "micVolume": self.mic_volume,
        })
    }
}

pub fn is_cable_name(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("cable") || n.contains("vb-audio") || n.contains("voicemeeter") || n.contains("blackhole")
}

// ---- Decoded sounds ---------------------------------------------------------------------------

struct Decoded {
    rate: u32,
    channels: usize,
    samples: Vec<f32>,
}

fn decode(path: &Path) -> AResult<Decoded> {
    use symphonia::core::codecs::CodecParameters;
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    let bad = |e: &dyn std::fmt::Display| tr!("Impossibile riprodurre il file: {0}", e);
    let file = std::fs::File::open(path).map_err(|e| bad(&e))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe().probe(&hint, mss, FormatOptions::default(), MetadataOptions::default()).map_err(|e| bad(&e))?;
    let track = format.default_track(TrackType::Audio).ok_or_else(|| bad(&"no audio"))?;
    let track_id = track.id;
    let Some(CodecParameters::Audio(params)) = track.codec_params.clone() else { return Err(bad(&"no audio")) };
    let mut decoder = symphonia::default::get_codecs().make_audio_decoder(&params, &AudioDecoderOptions::default()).map_err(|e| bad(&e))?;
    let mut out = Decoded { rate: params.sample_rate.unwrap_or(44_100), channels: 0, samples: Vec::new() };
    let mut chunk: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(_) => break,
        };
        if packet.track_id != track_id {
            continue;
        }
        let buf = match decoder.decode(&packet) {
            Ok(b) => b,
            Err(_) => continue, // a damaged packet: skip it
        };
        out.rate = buf.spec().rate();
        out.channels = buf.spec().channels().count().max(1);
        chunk.clear();
        buf.copy_to_vec_interleaved(&mut chunk);
        out.samples.extend_from_slice(&chunk);
        if out.samples.len() > MAX_SAMPLES {
            break;
        }
    }
    if out.channels == 0 || out.samples.is_empty() {
        return Err(bad(&"empty"));
    }
    Ok(out)
}

/// Converts interleaved audio to another channel count and sample rate (linear interpolation).
fn convert(src: &[f32], in_ch: usize, in_rate: u32, out_ch: usize, out_rate: u32) -> Vec<f32> {
    let frames = src.len() / in_ch;
    let frame = |i: usize, c: usize| -> f32 {
        if in_ch == 2 && out_ch == 1 {
            (src[i * 2] + src[i * 2 + 1]) * 0.5
        } else {
            src[i * in_ch + (c % in_ch)]
        }
    };
    if in_rate == out_rate {
        let mut out = Vec::with_capacity(frames * out_ch);
        for i in 0..frames {
            for c in 0..out_ch {
                out.push(frame(i, c));
            }
        }
        return out;
    }
    let ratio = in_rate as f64 / out_rate as f64;
    let out_frames = ((frames as f64) / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_frames * out_ch);
    for j in 0..out_frames {
        let pos = j as f64 * ratio;
        let i = pos as usize;
        let t = (pos - i as f64) as f32;
        let n = (i + 1).min(frames - 1);
        for c in 0..out_ch {
            out.push(frame(i, c) * (1.0 - t) + frame(n, c) * t);
        }
    }
    out
}

// ---- Mixer ------------------------------------------------------------------------------------

struct Part {
    voice: u64,
    samples: Arc<Vec<f32>>,
    pos: usize,
    gain: f32,
}

/// Microphone samples waiting to go into the cable (already in the cable's format).
struct MicQueue {
    queue: VecDeque<f32>,
    target: usize, // samples (~40 ms)
    max: usize,    // above this something stalled: drop back to the target
    primed: bool,
}

#[derive(Default)]
struct MixState {
    parts: Vec<Part>,
    mic: Option<MicQueue>,
    last_use: Option<Instant>,
}

struct Bus {
    device_id: String,
    rate: u32,
    channels: usize,
    mix: Arc<Mutex<MixState>>,
    alive: Arc<AtomicBool>,
    _stream: cpal::Stream,
}

fn mix_into(out: &mut [f32], st: &mut MixState, channels: usize) {
    out.iter_mut().for_each(|s| *s = 0.0);
    st.parts.retain_mut(|p| {
        let n = (p.samples.len() - p.pos).min(out.len());
        for i in 0..n {
            out[i] += p.samples[p.pos + i] * p.gain;
        }
        p.pos += n;
        p.pos < p.samples.len()
    });
    if let Some(m) = st.mic.as_mut() {
        if !m.primed && m.queue.len() >= m.target {
            m.primed = true;
        }
        if m.queue.len() > m.max {
            let drop = m.queue.len() - m.target;
            let drop = drop - drop % channels.max(1);
            m.queue.drain(..drop);
        }
        if m.primed {
            for s in out.iter_mut() {
                match m.queue.pop_front() {
                    Some(x) => *s += x,
                    None => {
                        m.primed = false; // underrun: wait for the queue to refill
                        break;
                    }
                }
            }
        }
    }
    for s in out.iter_mut() {
        *s = s.clamp(-1.0, 1.0);
    }
}

fn find_device(host: &cpal::Host, output: bool, id: &str) -> Option<cpal::Device> {
    let list = if output { host.output_devices().ok()?.collect::<Vec<_>>() } else { host.input_devices().ok()?.collect() };
    list.into_iter().find(|d| device_id(d) == id)
}

fn device_id(d: &cpal::Device) -> String {
    d.id().map(|i| i.id().to_string()).unwrap_or_default()
}

fn device_name(d: &cpal::Device) -> String {
    d.description().map(|x| x.name().to_string()).unwrap_or_default()
}

fn open_bus(device: &cpal::Device) -> AResult<Bus> {
    let cfg = device.default_output_config().map_err(|e| e.to_string())?;
    let channels = cfg.channels() as usize;
    let rate = cfg.sample_rate();
    let config = cfg.config();
    let mix = Arc::new(Mutex::new(MixState::default()));
    let alive = Arc::new(AtomicBool::new(true));
    let name = device_name(device);
    let err = {
        let alive = alive.clone();
        move |e: cpal::Error| {
            if alive.swap(false, Ordering::SeqCst) {
                log_error!("Soundpad output stopped ({name}): {e}");
            }
        }
    };
    let m = mix.clone();
    let stream = match cfg.sample_format() {
        cpal::SampleFormat::F32 => device.build_output_stream(config, move |out: &mut [f32], _: &_| mix_into(out, &mut m.lock(), channels), err, None),
        cpal::SampleFormat::I16 => {
            let mut buf: Vec<f32> = Vec::new();
            device.build_output_stream(
                config,
                move |out: &mut [i16], _: &_| {
                    buf.resize(out.len(), 0.0);
                    mix_into(&mut buf, &mut m.lock(), channels);
                    for (o, s) in out.iter_mut().zip(&buf) {
                        *o = (s * i16::MAX as f32) as i16;
                    }
                },
                err,
                None,
            )
        }
        f => return Err(format!("sample format {f:?}")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(Bus { device_id: device_id(device), rate, channels, mix, alive, _stream: stream })
}

struct Mic {
    device_id: String,
    name: String,
    alive: Arc<AtomicBool>,
    _stream: cpal::Stream,
}

/// Captures the microphone into the cable bus (converted to the cable's channels and rate).
fn open_mic(device: &cpal::Device, bus: &Bus) -> AResult<Mic> {
    let cfg = device.default_input_config().map_err(|e| e.to_string())?;
    let in_ch = cfg.channels() as usize;
    let in_rate = cfg.sample_rate();
    let (out_ch, out_rate) = (bus.channels, bus.rate);
    {
        let target = (out_rate as usize * 40 / 1000) * out_ch;
        bus.mix.lock().mic = Some(MicQueue { queue: VecDeque::with_capacity(target * 4), target, max: target + (out_rate as usize * 300 / 1000) * out_ch, primed: false });
    }
    let alive = Arc::new(AtomicBool::new(true));
    let name = device_name(device);
    let err = {
        let alive = alive.clone();
        let name = name.clone();
        move |e: cpal::Error| {
            if alive.swap(false, Ordering::SeqCst) {
                log_error!("Soundpad microphone stopped ({name}): {e}");
            }
        }
    };
    let mix = bus.mix.clone();
    let push = move |data: &[f32]| {
        let converted = convert(data, in_ch, in_rate, out_ch, out_rate);
        if let Some(q) = mix.lock().mic.as_mut() {
            q.queue.extend(converted);
        }
    };
    let config = cfg.config();
    let stream = match cfg.sample_format() {
        cpal::SampleFormat::F32 => device.build_input_stream(config, move |d: &[f32], _: &_| push(d), err, None),
        cpal::SampleFormat::I16 => device.build_input_stream(
            config,
            move |d: &[i16], _: &_| {
                let f: Vec<f32> = d.iter().map(|s| *s as f32 / i16::MAX as f32).collect();
                push(&f)
            },
            err,
            None,
        ),
        f => return Err(format!("sample format {f:?}")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(Mic { device_id: device_id(device), name, alive, _stream: stream })
}

// ---- Engine thread ----------------------------------------------------------------------------

struct Voice {
    id: u64,
    path: PathBuf,
}

struct Engine {
    host: cpal::Host,
    settings: Settings,
    monitor: Option<Bus>,
    cable: Option<Bus>,
    mic: Option<Mic>,
    mic_error: Option<String>,
    voices: Vec<Voice>,
    cache: HashMap<PathBuf, (SystemTime, Arc<Decoded>)>,
    next_voice: AtomicU64,
}

enum Cmd {
    Play { file: String, volume: i64, mode: String, reply: mpsc::Sender<AResult<()>> },
    StopAll,
    Settings(Value),
    Refresh,
    Status(mpsc::Sender<Value>),
}

impl Engine {
    fn find_cable(&self) -> Option<cpal::Device> {
        let all: Vec<cpal::Device> = self.host.output_devices().ok()?.collect();
        if !self.settings.cable.is_empty() {
            return all.into_iter().find(|d| device_id(d) == self.settings.cable);
        }
        let named = |d: &cpal::Device, f: &dyn Fn(&str) -> bool| f(&device_name(d).to_lowercase());
        let pos = all
            .iter()
            .position(|d| named(d, &|n| n.starts_with("cable input")))
            .or_else(|| all.iter().position(|d| named(d, &|n| n.contains("vb-audio virtual cable"))))
            .or_else(|| all.iter().position(|d| named(d, &|n| n.starts_with("blackhole"))));
        pos.map(|i| all.into_iter().nth(i).unwrap())
    }

    fn find_mic(&self) -> Option<cpal::Device> {
        if !self.settings.mic.is_empty() {
            return find_device(&self.host, false, &self.settings.mic);
        }
        // Default mic, unless it is the cable itself (that would loop the cable into itself).
        if let Some(d) = self.host.default_input_device() {
            if !is_cable_name(&device_name(&d)) {
                return Some(d);
            }
        }
        self.host.input_devices().ok()?.find(|d| !is_cable_name(&device_name(d)))
    }

    fn stop_mic(&mut self) {
        self.mic = None;
        if let Some(c) = &self.cable {
            c.mix.lock().mic = None;
        }
    }

    /// Opens the cable bus and the mic passthrough according to the settings.
    fn apply_routing(&mut self) {
        let want_cable = self.settings.to_mic || self.settings.passthrough;
        let Some(dev) = want_cable.then(|| self.find_cable()).flatten() else {
            self.stop_mic();
            self.cable = None;
            return;
        };
        let id = device_id(&dev);
        if self.cable.as_ref().is_none_or(|c| c.device_id != id || !c.alive.load(Ordering::SeqCst)) {
            self.stop_mic();
            self.cable = None;
            match open_bus(&dev) {
                Ok(b) => self.cable = Some(b),
                Err(e) => {
                    self.mic_error = Some(e.clone());
                    log_error!("Soundpad: unable to open the cable: {e}");
                    return;
                }
            }
        }
        if !self.settings.passthrough {
            self.stop_mic();
            return;
        }
        match self.find_mic() {
            None => {
                self.stop_mic();
                self.mic_error = Some(tr!("Nessun microfono trovato"));
            }
            Some(m) => {
                let mid = device_id(&m);
                if self.mic.as_ref().is_none_or(|x| x.device_id != mid || !x.alive.load(Ordering::SeqCst)) {
                    self.stop_mic();
                    match open_mic(&m, self.cable.as_ref().unwrap()) {
                        Ok(mic) => {
                            self.mic = Some(mic);
                            self.mic_error = None;
                        }
                        Err(e) => {
                            log_error!("Soundpad: unable to open the microphone: {e}");
                            self.mic_error = Some(e);
                        }
                    }
                }
            }
        }
    }

    /// Opens (or reopens) the bus on the current default output.
    fn ensure_monitor(&mut self) {
        let Some(def) = self.host.default_output_device() else {
            self.monitor = None;
            return;
        };
        let id = device_id(&def);
        if self.monitor.as_ref().is_some_and(|m| m.device_id == id && m.alive.load(Ordering::SeqCst)) {
            return;
        }
        self.monitor = None;
        match open_bus(&def) {
            Ok(b) => self.monitor = Some(b),
            Err(e) => log_error!("Soundpad: unable to open the output: {e}"),
        }
    }

    fn sound(&mut self, path: &Path) -> AResult<Arc<Decoded>> {
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
        if let Some((t, d)) = self.cache.get(path) {
            if *t == mtime {
                return Ok(d.clone());
            }
        }
        let d = Arc::new(decode(path)?);
        if self.cache.len() >= 24 {
            self.cache.clear();
        }
        self.cache.insert(path.to_path_buf(), (mtime, d.clone()));
        Ok(d)
    }

    fn remove_voice(&mut self, id: u64) {
        for bus in [&self.monitor, &self.cable].into_iter().flatten() {
            let mut st = bus.mix.lock();
            st.parts.retain(|p| p.voice != id);
            st.last_use = Some(Instant::now());
        }
    }

    fn playing(&self, id: u64) -> bool {
        [&self.monitor, &self.cable].into_iter().flatten().any(|b| b.mix.lock().parts.iter().any(|p| p.voice == id))
    }

    /// mode: restart = play again from the start; toggle = stop if playing; overlap = always a new copy.
    fn play(&mut self, file: &str, volume: i64, mode: &str) -> AResult<()> {
        let path = PathBuf::from(expand_env(file.trim().trim_matches('"')));
        if path.as_os_str().is_empty() {
            return Err(tr!("Nessun file audio configurato"));
        }
        if !path.is_file() {
            return Err(tr!("File audio non trovato: {0}", path.display()));
        }
        let voices = std::mem::take(&mut self.voices);
        self.voices = voices.into_iter().filter(|v| self.playing(v.id)).collect();
        let same: Vec<u64> = self.voices.iter().filter(|v| v.path.to_string_lossy().eq_ignore_ascii_case(&path.to_string_lossy())).map(|v| v.id).collect();
        if mode != "overlap" && !same.is_empty() {
            for id in &same {
                self.remove_voice(*id);
            }
            self.voices.retain(|v| !same.contains(&v.id));
            if mode == "toggle" {
                return Ok(());
            }
        }
        let sound = self.sound(&path)?;
        let gain = volume.clamp(0, 100) as f32 / 100.0;
        let s = self.settings.clone();
        if s.monitor {
            self.ensure_monitor();
        }
        if s.to_mic && self.cable.as_ref().is_none_or(|c| !c.alive.load(Ordering::SeqCst)) {
            self.apply_routing();
        }
        let id = self.next_voice.fetch_add(1, Ordering::Relaxed);
        let mut parts = 0;
        let add = |bus: &Bus, g: f32| {
            let samples = Arc::new(convert(&sound.samples, sound.channels, sound.rate, bus.channels, bus.rate));
            let mut st = bus.mix.lock();
            st.parts.push(Part { voice: id, samples, pos: 0, gain: g });
            st.last_use = Some(Instant::now());
        };
        let monitor_id = self.monitor.as_ref().map(|m| m.device_id.clone());
        if s.monitor {
            if let Some(m) = &self.monitor {
                add(m, gain * s.monitor_volume as f32 / 100.0);
                parts += 1;
            }
        }
        if s.to_mic {
            if let Some(c) = self.cable.as_ref().filter(|c| c.alive.load(Ordering::SeqCst) && Some(&c.device_id) != monitor_id.as_ref()) {
                add(c, gain * s.mic_volume as f32 / 100.0);
                parts += 1;
            }
        }
        if parts == 0 {
            return Err(tr!("Nessun dispositivo audio su cui riprodurre il suono"));
        }
        self.voices.push(Voice { id, path });
        Ok(())
    }

    fn stop_all(&mut self) {
        for bus in [&self.monitor, &self.cable].into_iter().flatten() {
            let mut st = bus.mix.lock();
            st.parts.clear();
            st.last_use = Some(Instant::now());
        }
        self.voices.clear();
    }

    /// Closes the headphone bus after a while without sounds, so the output is not kept busy.
    fn idle_check(&mut self) {
        if let Some(m) = &self.monitor {
            let st = m.mix.lock();
            let idle = st.parts.is_empty() && st.last_use.is_none_or(|t| t.elapsed() > Duration::from_secs(20));
            let dead = !m.alive.load(Ordering::SeqCst);
            drop(st);
            if idle || dead {
                self.monitor = None;
            }
        }
        // Cable unplugged / mic lost: try again.
        let cable_dead = self.cable.as_ref().is_some_and(|c| !c.alive.load(Ordering::SeqCst));
        let mic_dead = self.mic.as_ref().is_some_and(|m| !m.alive.load(Ordering::SeqCst));
        if cable_dead || mic_dead {
            self.apply_routing();
        }
    }

    fn status(&self) -> Value {
        let list = |output: bool| -> Vec<Value> {
            let devs: Vec<cpal::Device> = if output { self.host.output_devices().map(|i| i.collect()).unwrap_or_default() } else { self.host.input_devices().map(|i| i.collect()).unwrap_or_default() };
            devs.iter()
                .map(|d| {
                    let name = device_name(d);
                    json!({ "id": device_id(d), "name": name, "cable": is_cable_name(&name) })
                })
                .collect()
        };
        json!({
            "settings": self.settings.json(),
            "cableName": self.find_cable().map(|d| device_name(&d)),
            "cableActive": self.cable.as_ref().is_some_and(|c| c.alive.load(Ordering::SeqCst)),
            "micName": self.mic.as_ref().map(|m| m.name.clone()),
            "micActive": self.mic.as_ref().is_some_and(|m| m.alive.load(Ordering::SeqCst)),
            "micError": self.mic_error,
            "installing": cable::busy(),
            "outputs": list(true),
            "inputs": list(false),
            "canInstallCable": cfg!(windows),
        })
    }
}

pub struct SoundBoard {
    config: Arc<ConfigStore>,
    tx: Mutex<Option<mpsc::Sender<Cmd>>>,
}

impl SoundBoard {
    pub fn new(config: Arc<ConfigStore>) -> Arc<Self> {
        Arc::new(Self { config, tx: Mutex::new(None) })
    }

    pub fn start(&self) {
        let (tx, rx) = mpsc::channel::<Cmd>();
        let settings = Settings::read(&self.config.setting("soundpad"));
        let spawned = std::thread::Builder::new().name("soundboard".into()).spawn(move || {
            crate::platform::com_init();
            let mut e = Engine {
                host: cpal::default_host(),
                settings,
                monitor: None,
                cable: None,
                mic: None,
                mic_error: None,
                voices: Vec::new(),
                cache: HashMap::new(),
                next_voice: AtomicU64::new(1),
            };
            e.apply_routing();
            loop {
                match rx.recv_timeout(Duration::from_secs(5)) {
                    Ok(Cmd::Play { file, volume, mode, reply }) => {
                        let _ = reply.send(e.play(&file, volume, &mode));
                    }
                    Ok(Cmd::StopAll) => e.stop_all(),
                    Ok(Cmd::Settings(v)) => {
                        e.settings = Settings::read(&v);
                        e.apply_routing();
                    }
                    Ok(Cmd::Refresh) => {
                        e.stop_mic();
                        e.cable = None;
                        e.apply_routing();
                    }
                    Ok(Cmd::Status(reply)) => {
                        let _ = reply.send(e.status());
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => e.idle_check(),
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        match spawned {
            Ok(_) => *self.tx.lock() = Some(tx),
            Err(e) => log_error!("Soundpad thread failed: {e}"),
        }
    }

    fn send(&self, cmd: Cmd) -> AResult<()> {
        self.tx.lock().as_ref().ok_or_else(|| tr!("Soundboard non disponibile"))?.send(cmd).map_err(|_| tr!("Soundboard non disponibile"))
    }

    /// Action "sound": play a file, or stop every sound.
    pub async fn action(&self, a: &Value) -> AResult<()> {
        if a.s("command") == Some("stopAll") {
            return self.send(Cmd::StopAll);
        }
        let (reply, rx) = mpsc::channel();
        self.send(Cmd::Play { file: a.s("file").unwrap_or("").to_string(), volume: a.int("volume").unwrap_or(100), mode: a.s("mode").unwrap_or("restart").to_string(), reply })?;
        tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| Err(tr!("Soundboard non disponibile"))))
            .await
            .unwrap_or_else(|_| Err(tr!("Soundboard non disponibile")))
    }

    pub async fn status(&self) -> Value {
        let (reply, rx) = mpsc::channel();
        if self.send(Cmd::Status(reply)).is_err() {
            return json!({});
        }
        tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(10)).unwrap_or(json!({}))).await.unwrap_or(json!({}))
    }

    pub fn update_settings(&self, o: &Value) {
        let s = Settings::read(o);
        let v = s.json();
        self.config.update_settings(|root| {
            root.insert("soundpad".into(), v.clone());
        });
        let _ = self.send(Cmd::Settings(v));
    }

    /// Re-reads the devices (e.g. after installing the cable).
    pub fn refresh(&self) {
        let _ = self.send(Cmd::Refresh);
    }
}

/// VB-CABLE: downloads the official driver pack from vb-audio.com and runs its setup (Windows asks for
/// administrator rights). The user stays on their own devices: the cable is only an extra pair of devices.
pub mod cable {
    use super::*;
    use std::sync::atomic::AtomicBool;

    static BUSY: AtomicBool = AtomicBool::new(false);
    pub const HOME_PAGE: &str = "https://vb-audio.com/Cable/";
    #[cfg(windows)]
    const PACKS: &[&str] = &[
        "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip",
        "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack45.zip",
        "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack43.zip",
    ];

    pub fn busy() -> bool {
        BUSY.load(Ordering::SeqCst)
    }

    pub fn open_home_page() {
        let _ = crate::platform::launch(HOME_PAGE, None, None);
    }

    /// Ok when the setup was started, otherwise an error for the user.
    #[cfg(windows)]
    pub async fn install() -> AResult<()> {
        if BUSY.swap(true, Ordering::SeqCst) {
            return Err(tr!("Installazione già in corso"));
        }
        let r = run().await;
        BUSY.store(false, Ordering::SeqCst);
        r
    }

    #[cfg(not(windows))]
    pub async fn install() -> AResult<()> {
        open_home_page();
        Ok(())
    }

    #[cfg(windows)]
    async fn run() -> AResult<()> {
        let dir = std::env::temp_dir().join(format!("PadNook-VBCABLE-{}", hex::encode(crate::util::random_bytes(4))));
        std::fs::create_dir_all(&dir).map_err(|e| tr!("Installazione non riuscita: {0}", e))?;
        let http = reqwest::Client::builder().timeout(Duration::from_secs(60)).user_agent("PadNook").build().unwrap_or_default();
        let mut zip_bytes = None;
        for url in PACKS {
            match http.get(*url).send().await {
                Ok(r) if r.status().is_success() => {
                    if let Ok(b) = r.bytes().await {
                        zip_bytes = Some(b);
                        break;
                    }
                }
                Ok(_) => {}
                Err(e) => log_error!("VB-CABLE download failed: {url}: {e}"),
            }
        }
        let Some(bytes) = zip_bytes else {
            open_home_page();
            return Err(tr!("Download non riuscito: ho aperto la pagina ufficiale di VB-CABLE, scaricalo da lì."));
        };
        let zip = dir.join("vbcable.zip");
        std::fs::write(&zip, &bytes).map_err(|e| tr!("Installazione non riuscita: {0}", e))?;
        let extract = dir.join("pack");
        std::fs::create_dir_all(&extract).map_err(|e| tr!("Installazione non riuscita: {0}", e))?;
        // Windows 10+ ships tar.exe, which also extracts zip files.
        let ok = std::process::Command::new("tar").arg("-xf").arg(&zip).arg("-C").arg(&extract).status().map(|s| s.success()).unwrap_or(false);
        if !ok {
            open_home_page();
            return Err(tr!("Programma di installazione non trovato: ho aperto la pagina ufficiale di VB-CABLE."));
        }
        let wanted = if std::env::consts::ARCH == "aarch64" { "vbcable_setup_arm64.exe" } else { "vbcable_setup_x64.exe" };
        let mut found: Vec<PathBuf> = Vec::new();
        collect_exe(&extract, &mut found);
        found.sort_by_key(|p| {
            let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            (n != wanted, !n.contains("x64"))
        });
        let Some(setup) = found.into_iter().find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().starts_with("vbcable_setup"))) else {
            open_home_page();
            return Err(tr!("Programma di installazione non trovato: ho aperto la pagina ufficiale di VB-CABLE."));
        };
        crate::platform::launch_elevated(&setup).map_err(|_| tr!("Installazione annullata (permessi di amministratore negati)."))
    }

    #[cfg(windows)]
    fn collect_exe(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    collect_exe(&p, out);
                } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")) {
                    out.push(p);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_channels_and_rate() {
        let mono = vec![0.0, 1.0, 0.0, -1.0];
        let st = convert(&mono, 1, 48_000, 2, 48_000);
        assert_eq!(st, vec![0.0, 0.0, 1.0, 1.0, 0.0, 0.0, -1.0, -1.0]);
        let half = convert(&mono, 1, 48_000, 1, 24_000);
        assert_eq!(half.len(), 2);
        let down = convert(&[1.0, 0.0, 1.0, 0.0], 2, 8000, 1, 8000);
        assert_eq!(down, vec![0.5, 0.5]);
        assert!(is_cable_name("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(!is_cable_name("Speakers (Realtek)"));
    }
}
