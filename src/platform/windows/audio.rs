//! Windows Core Audio: master volume/mute, microphone, per-app volume (audio sessions), specific
//! devices and the default output device.

use super::{com_init, process};
use crate::util::AResult;
use crate::{log_error, tr};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::core::{GUID, HRESULT, Interface, PCWSTR, PWSTR};

#[derive(Clone, Debug)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Undocumented but stable since Windows 7: the only way to change the default device.
#[windows_core::interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: windows_core::IUnknown {
    fn GetMixFormat(&self) -> HRESULT;
    fn GetDeviceFormat(&self) -> HRESULT;
    fn ResetDeviceFormat(&self) -> HRESULT;
    fn SetDeviceFormat(&self) -> HRESULT;
    fn GetProcessingPeriod(&self) -> HRESULT;
    fn SetProcessingPeriod(&self) -> HRESULT;
    fn GetShareMode(&self) -> HRESULT;
    fn SetShareMode(&self) -> HRESULT;
    fn GetPropertyValue(&self) -> HRESULT;
    fn SetPropertyValue(&self) -> HRESULT;
    fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
}
const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

static SESSION_GATE: Mutex<()> = Mutex::new(());
static LAST_FAILURE: LazyLock<Mutex<HashMap<&'static str, Instant>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn check(e: windows::core::Error) -> String {
    tr!("Errore Core Audio (0x{0:X8})", format!("{:08X}", e.code().0 as u32))
}

/// Logs a swallowed Core Audio error (at most every 10 minutes per kind).
fn log_failure(kind: &'static str, e: &str) {
    let mut g = LAST_FAILURE.lock();
    if g.get(kind).is_some_and(|t| t.elapsed() < Duration::from_secs(600)) {
        return;
    }
    g.insert(kind, Instant::now());
    log_error!("Core Audio ({kind}) failed: {e}");
}

fn enumerator() -> AResult<IMMDeviceEnumerator> {
    com_init();
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(check)
}

fn pwstr_take(p: PWSTR) -> String {
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn default_device(e: &IMMDeviceEnumerator, flow: EDataFlow) -> AResult<IMMDevice> {
    let role = if flow == eCapture { eCommunications } else { eMultimedia };
    unsafe { e.GetDefaultAudioEndpoint(flow, role) }
        .or_else(|err| if flow == eCapture { unsafe { e.GetDefaultAudioEndpoint(flow, eConsole) } } else { Err(err) })
        .map_err(|_| if flow == eCapture { tr!("Nessun microfono trovato") } else { tr!("Nessun dispositivo audio di uscita trovato") })
}

fn with_endpoint<T>(flow: EDataFlow, device_id: Option<&str>, f: impl FnOnce(&IAudioEndpointVolume) -> AResult<T>) -> AResult<T> {
    let e = enumerator()?;
    let dev = match device_id {
        Some(id) => {
            let w = wide(id);
            unsafe { e.GetDevice(PCWSTR(w.as_ptr())) }.map_err(|_| tr!("Dispositivo audio non trovato (scollegato?)"))?
        }
        None => default_device(&e, flow)?,
    };
    let vol: IAudioEndpointVolume = unsafe { dev.Activate(CLSCTX_ALL, None) }.map_err(check)?;
    f(&vol)
}

fn read_state(vol: &IAudioEndpointVolume) -> AResult<(f32, bool)> {
    unsafe { Ok((vol.GetMasterVolumeLevelScalar().map_err(check)?, vol.GetMute().map_err(check)?.as_bool())) }
}

fn set_level(vol: &IAudioEndpointVolume, level: f32, unmute: bool) -> AResult<()> {
    unsafe {
        vol.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), &GUID::zeroed()).map_err(check)?;
        if unmute && level > 0.0 && vol.GetMute().map(|m| m.as_bool()).unwrap_or(false) {
            vol.SetMute(false, &GUID::zeroed()).map_err(check)?;
        }
    }
    Ok(())
}

fn set_mute(vol: &IAudioEndpointVolume, mute: Option<bool>) -> AResult<bool> {
    unsafe {
        let next = mute.unwrap_or(!vol.GetMute().map_err(check)?.as_bool());
        vol.SetMute(next, &GUID::zeroed()).map_err(check)?;
        Ok(next)
    }
}

fn try_state(flow: EDataFlow, id: Option<&str>, kind: &'static str) -> Option<(f32, bool)> {
    match with_endpoint(flow, id, read_state) {
        Ok(s) => Some(s),
        Err(e) => {
            log_failure(kind, &e);
            None
        }
    }
}

// ---- Master volume / microphone ---------------------------------------------------------------

pub fn step_volume(delta: f32) -> AResult<f32> {
    with_endpoint(eRender, None, |vol| {
        let cur = unsafe { vol.GetMasterVolumeLevelScalar() }.map_err(check)?;
        let next = (cur + delta).clamp(0.0, 1.0);
        unsafe { vol.SetMasterVolumeLevelScalar(next, &GUID::zeroed()) }.map_err(check)?;
        if delta > 0.0 && unsafe { vol.GetMute() }.map(|m| m.as_bool()).unwrap_or(false) {
            unsafe { vol.SetMute(false, &GUID::zeroed()) }.map_err(check)?;
        }
        Ok(next)
    })
}

pub fn set_volume(level: f32) -> AResult<()> {
    with_endpoint(eRender, None, |v| set_level(v, level, true))
}

pub fn toggle_mute() -> AResult<bool> {
    with_endpoint(eRender, None, |v| set_mute(v, None))
}

/// Volume (0..1) and mute of the default output, or None if there is none.
pub fn master_state() -> Option<(f32, bool)> {
    try_state(eRender, None, "out")
}

/// mute: None = toggle. Returns the new state (true = muted).
pub fn set_mic_mute(mute: Option<bool>) -> AResult<bool> {
    with_endpoint(eCapture, None, |v| set_mute(v, mute))
}

pub fn mic_state() -> Option<(f32, bool)> {
    try_state(eCapture, None, "mic")
}

pub fn set_mic_volume(level: f32) -> AResult<()> {
    with_endpoint(eCapture, None, |v| set_level(v, level, false))
}

// ---- A specific device (slider keys) ----------------------------------------------------------

pub fn device_state(id: &str) -> Option<(f32, bool)> {
    try_state(eRender, Some(id), "dev")
}

pub fn set_device_volume(id: &str, level: f32) -> AResult<()> {
    with_endpoint(eRender, Some(id), |v| set_level(v, level, false))
}

pub fn toggle_device_mute(id: &str) -> AResult<bool> {
    with_endpoint(eRender, Some(id), |v| set_mute(v, None))
}

// ---- Devices ----------------------------------------------------------------------------------

pub fn list_outputs() -> Vec<AudioDevice> {
    list_devices(eRender).unwrap_or_else(|e| {
        log_failure("list", &e);
        Vec::new()
    })
}

pub fn list_inputs() -> Vec<AudioDevice> {
    list_devices(eCapture).unwrap_or_default()
}

fn friendly_name(dev: &IMMDevice) -> Option<String> {
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        let pv = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let s = pv.to_string();
        (!s.is_empty()).then_some(s)
    }
}

fn list_devices(flow: EDataFlow) -> AResult<Vec<AudioDevice>> {
    let e = enumerator()?;
    let default_id = default_device(&e, flow).ok().and_then(|d| unsafe { d.GetId() }.ok()).map(pwstr_take);
    let coll = unsafe { e.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }.map_err(check)?;
    let n = unsafe { coll.GetCount() }.map_err(check)?;
    let mut list = Vec::new();
    for i in 0..n {
        let Ok(dev) = (unsafe { coll.Item(i) }) else { continue };
        let Ok(id) = (unsafe { dev.GetId() }).map(pwstr_take) else { continue };
        let name = friendly_name(&dev).unwrap_or_else(|| id.clone());
        list.push(AudioDevice { is_default: Some(&id) == default_id.as_ref(), id, name });
    }
    Ok(list)
}

/// Makes a device the default output for all roles (console, multimedia, communications).
pub fn set_default_output(id: &str) -> AResult<()> {
    com_init();
    let policy: IPolicyConfig = unsafe { CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL) }.map_err(check)?;
    let w = wide(id);
    for role in [eConsole, eMultimedia, eCommunications] {
        unsafe { policy.SetDefaultEndpoint(PCWSTR(w.as_ptr()), role) }.ok().map_err(check)?;
    }
    Ok(())
}

// ---- Per-app volume (audio sessions) ----------------------------------------------------------

/// Runs f on every audio session of every active output device, with the app's normalized name.
fn for_each_session(mut f: impl FnMut(&str, &ISimpleAudioVolume)) -> AResult<()> {
    let _g = SESSION_GATE.lock();
    let e = enumerator()?;
    let coll = unsafe { e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }.map_err(check)?;
    let n = unsafe { coll.GetCount() }.map_err(check)?;
    for i in 0..n {
        let Ok(dev) = (unsafe { coll.Item(i) }) else { continue };
        let Ok(mgr) = (unsafe { dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) }) else { continue };
        let Ok(sessions) = (unsafe { mgr.GetSessionEnumerator() }) else { continue };
        let count = unsafe { sessions.GetCount() }.unwrap_or(0);
        for j in 0..count {
            let Ok(ctl) = (unsafe { sessions.GetSession(j) }) else { continue };
            let Ok(ctl2) = ctl.cast::<IAudioSessionControl2>() else { continue };
            let pid = unsafe { ctl2.GetProcessId() }.unwrap_or(0);
            if pid == 0 {
                continue;
            }
            let name = process::cached_name(pid);
            if name.is_empty() {
                continue;
            }
            if let Ok(vol) = ctl.cast::<ISimpleAudioVolume>() {
                f(&name, &vol);
            }
        }
    }
    Ok(())
}

/// Apps that currently have an audio session.
pub fn list_session_apps() -> Vec<String> {
    let mut set = std::collections::BTreeSet::new();
    let _ = for_each_session(|name, _| {
        set.insert(name.to_string());
    });
    set.into_iter().collect()
}

/// Like try_change_app, but an error when the app has no audio session.
pub fn change_app(app: &str, delta: Option<f32>, set: Option<f32>, toggle_mute: bool) -> AResult<(f32, bool)> {
    try_change_app(app, delta, set, toggle_mute, None)?.ok_or_else(|| tr!("«{0}» non sta riproducendo audio (apri l'app e avvia un suono)", app))
}

/// delta/set = volume change; toggle_mute flips, set_mute forces. None when the app has no session.
pub fn try_change_app(app: &str, delta: Option<f32>, set: Option<f32>, toggle_mute: bool, set_mute: Option<bool>) -> AResult<Option<(f32, bool)>> {
    let target = super::super::normalize_app(app);
    if target.is_empty() {
        return Err(tr!("Nessuna app configurata"));
    }
    let mut out: Option<(f32, bool)> = None;
    let mut mute_to = set_mute;
    for_each_session(|name, vol| unsafe {
        if name != target {
            return;
        }
        let ctx = GUID::zeroed();
        let mut v = vol.GetMasterVolume().unwrap_or(0.0);
        let mut m = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        if toggle_mute || set_mute.is_some() {
            let to = *mute_to.get_or_insert(!m); // all sessions of the app follow the first one
            let _ = vol.SetMute(to, &ctx);
            m = to;
        }
        if delta.is_some() || set.is_some() {
            v = set.unwrap_or_else(|| v + delta.unwrap_or(0.0)).clamp(0.0, 1.0);
            let _ = vol.SetMasterVolume(v, &ctx);
            if m && set_mute.is_none() && (delta.is_some_and(|d| d > 0.0) || set.is_some_and(|s| s > 0.0)) {
                let _ = vol.SetMute(false, &ctx);
                m = false;
            }
        }
        out = Some((v, m));
    })?;
    Ok(out)
}

/// Volume/mute of the given apps (normalized names) that have a session.
pub fn app_states(apps: &HashSet<String>) -> HashMap<String, (f32, bool)> {
    let mut res = HashMap::new();
    if apps.is_empty() {
        return res;
    }
    if let Err(e) = for_each_session(|name, vol| unsafe {
        if apps.contains(name) && !res.contains_key(name) {
            res.insert(name.to_string(), (vol.GetMasterVolume().unwrap_or(0.0), vol.GetMute().map(|b| b.as_bool()).unwrap_or(false)));
        }
    }) {
        log_failure("apps", &e);
    }
    res
}
