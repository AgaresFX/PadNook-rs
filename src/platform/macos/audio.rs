//! Volume and mute of the output and input devices through Core Audio (AudioObject API). Device ids
//! are the Core Audio UIDs, which stay the same across restarts. Per-app volume needs a virtual audio
//! driver on macOS: those calls report that it is not available.

use super::ffi::{CFRef, CFRelease, from_cfstr};
use crate::tr;
use crate::util::AResult;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;

#[derive(Clone, Debug)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyDataSize(id: u32, a: *const Address, qs: u32, q: *const c_void, size: *mut u32) -> i32;
    fn AudioObjectGetPropertyData(id: u32, a: *const Address, qs: u32, q: *const c_void, size: *mut u32, data: *mut c_void) -> i32;
    fn AudioObjectSetPropertyData(id: u32, a: *const Address, qs: u32, q: *const c_void, size: u32, data: *const c_void) -> i32;
    fn AudioObjectHasProperty(id: u32, a: *const Address) -> bool;
    fn AudioObjectIsPropertySettable(id: u32, a: *const Address, settable: *mut u8) -> i32;
}

const fn fcc(s: &[u8; 4]) -> u32 {
    ((s[0] as u32) << 24) | ((s[1] as u32) << 16) | ((s[2] as u32) << 8) | s[3] as u32
}

const SYSTEM: u32 = 1;
const GLOBAL: u32 = fcc(b"glob");
const OUTPUT: u32 = fcc(b"outp");
const INPUT: u32 = fcc(b"inpt");
const DEVICES: u32 = fcc(b"dev#");
const DEFAULT_OUT: u32 = fcc(b"dOut");
const DEFAULT_IN: u32 = fcc(b"dIn ");
const DEFAULT_SYSTEM_OUT: u32 = fcc(b"sOut");
const NAME: u32 = fcc(b"lnam");
const UID: u32 = fcc(b"uid ");
const STREAMS: u32 = fcc(b"stm#");
const VOLUME: u32 = fcc(b"volm");
const MUTE: u32 = fcc(b"mute");

static GATE: Mutex<()> = Mutex::new(());
// Input level saved when a microphone without a mute control is "muted" at 0.
static MIC_RESTORE: Mutex<Option<(u32, f32)>> = Mutex::new(None);

fn addr(selector: u32, scope: u32, element: u32) -> Address {
    Address { selector, scope, element }
}

fn has(id: u32, a: Address) -> bool {
    unsafe { AudioObjectHasProperty(id, &a) }
}

fn settable(id: u32, a: Address) -> bool {
    let mut ok = 0u8;
    has(id, a) && unsafe { AudioObjectIsPropertySettable(id, &a, &mut ok) } == 0 && ok != 0
}

fn get_u32(id: u32, a: Address) -> Option<u32> {
    if !has(id, a) {
        return None;
    }
    let mut v = 0u32;
    let mut size = 4u32;
    (unsafe { AudioObjectGetPropertyData(id, &a, 0, std::ptr::null(), &mut size, &mut v as *mut _ as *mut c_void) } == 0).then_some(v)
}

fn set_u32(id: u32, a: Address, v: u32) -> bool {
    settable(id, a) && unsafe { AudioObjectSetPropertyData(id, &a, 0, std::ptr::null(), 4, &v as *const _ as *const c_void) } == 0
}

fn get_f32(id: u32, a: Address) -> Option<f32> {
    if !has(id, a) {
        return None;
    }
    let mut v = 0f32;
    let mut size = 4u32;
    (unsafe { AudioObjectGetPropertyData(id, &a, 0, std::ptr::null(), &mut size, &mut v as *mut _ as *mut c_void) } == 0).then_some(v)
}

fn set_f32(id: u32, a: Address, v: f32) -> bool {
    settable(id, a) && unsafe { AudioObjectSetPropertyData(id, &a, 0, std::ptr::null(), 4, &v as *const _ as *const c_void) } == 0
}

fn get_string(id: u32, a: Address) -> Option<String> {
    if !has(id, a) {
        return None;
    }
    let mut cf: CFRef = std::ptr::null();
    let mut size = size_of::<CFRef>() as u32;
    if unsafe { AudioObjectGetPropertyData(id, &a, 0, std::ptr::null(), &mut size, &mut cf as *mut _ as *mut c_void) } != 0 || cf.is_null() {
        return None;
    }
    let s = from_cfstr(cf);
    unsafe { CFRelease(cf) };
    s
}

fn device_ids() -> Vec<u32> {
    let a = addr(DEVICES, GLOBAL, 0);
    let mut size = 0u32;
    if unsafe { AudioObjectGetPropertyDataSize(SYSTEM, &a, 0, std::ptr::null(), &mut size) } != 0 || size == 0 {
        return Vec::new();
    }
    let mut ids = vec![0u32; size as usize / 4];
    if unsafe { AudioObjectGetPropertyData(SYSTEM, &a, 0, std::ptr::null(), &mut size, ids.as_mut_ptr() as *mut c_void) } != 0 {
        return Vec::new();
    }
    ids.truncate(size as usize / 4);
    ids
}

fn has_streams(id: u32, scope: u32) -> bool {
    let a = addr(STREAMS, scope, 0);
    let mut size = 0u32;
    unsafe { AudioObjectGetPropertyDataSize(id, &a, 0, std::ptr::null(), &mut size) == 0 && size > 0 }
}

fn default(scope: u32) -> Option<u32> {
    get_u32(SYSTEM, addr(if scope == OUTPUT { DEFAULT_OUT } else { DEFAULT_IN }, GLOBAL, 0)).filter(|d| *d != 0)
}

fn by_uid(uid: &str, scope: u32) -> Option<u32> {
    device_ids().into_iter().filter(|d| has_streams(*d, scope)).find(|d| get_string(*d, addr(UID, GLOBAL, 0)).as_deref() == Some(uid))
}

// Volume: the main element when the device has one, otherwise the first two channels.
fn read_volume(id: u32, scope: u32) -> Option<f32> {
    if let Some(v) = get_f32(id, addr(VOLUME, scope, 0)) {
        return Some(v);
    }
    let ch: Vec<f32> = [1, 2].iter().filter_map(|c| get_f32(id, addr(VOLUME, scope, *c))).collect();
    (!ch.is_empty()).then(|| ch.iter().sum::<f32>() / ch.len() as f32)
}

fn write_volume(id: u32, scope: u32, level: f32) -> bool {
    let level = level.clamp(0.0, 1.0);
    if set_f32(id, addr(VOLUME, scope, 0), level) {
        return true;
    }
    let mut any = false;
    for c in [1, 2] {
        any |= set_f32(id, addr(VOLUME, scope, c), level);
    }
    any
}

fn read_mute(id: u32, scope: u32) -> Option<bool> {
    get_u32(id, addr(MUTE, scope, 0)).map(|m| m != 0)
}

fn write_mute(id: u32, scope: u32, mute: bool) -> bool {
    set_u32(id, addr(MUTE, scope, 0), mute as u32)
}

fn state(id: u32, scope: u32) -> Option<(f32, bool)> {
    let v = read_volume(id, scope);
    let m = read_mute(id, scope);
    if v.is_none() && m.is_none() {
        return None;
    }
    Some((v.unwrap_or(1.0), m.unwrap_or(false)))
}

fn with_default<T>(scope: u32, f: impl FnOnce(u32) -> AResult<T>) -> AResult<T> {
    let _g = GATE.lock();
    let id = default(scope).ok_or_else(|| if scope == OUTPUT { tr!("Nessun dispositivo audio di uscita trovato") } else { tr!("Nessun microfono trovato") })?;
    f(id)
}

fn no_volume() -> String {
    tr!("Questo dispositivo audio non permette di cambiare il volume")
}

// ---- Master output ------------------------------------------------------------------------------

pub fn step_volume(delta: f32) -> AResult<f32> {
    with_default(OUTPUT, |id| {
        let now = (read_volume(id, OUTPUT).unwrap_or(0.5) + delta).clamp(0.0, 1.0);
        if !write_volume(id, OUTPUT, now) {
            return Err(no_volume());
        }
        if delta > 0.0 && read_mute(id, OUTPUT) == Some(true) {
            write_mute(id, OUTPUT, false);
        }
        Ok(now)
    })
}

pub fn set_volume(level: f32) -> AResult<()> {
    with_default(OUTPUT, |id| {
        if !write_volume(id, OUTPUT, level) {
            return Err(no_volume());
        }
        if level > 0.0 && read_mute(id, OUTPUT) == Some(true) {
            write_mute(id, OUTPUT, false);
        }
        Ok(())
    })
}

pub fn toggle_mute() -> AResult<bool> {
    set_mute_of(OUTPUT, None)
}

pub fn master_state() -> Option<(f32, bool)> {
    let _g = GATE.lock();
    default(OUTPUT).and_then(|id| state(id, OUTPUT))
}

// ---- Microphone ---------------------------------------------------------------------------------

pub fn set_mic_mute(mute: Option<bool>) -> AResult<bool> {
    set_mute_of(INPUT, mute)
}

pub fn mic_state() -> Option<(f32, bool)> {
    let _g = GATE.lock();
    let id = default(INPUT)?;
    let st = state(id, INPUT)?;
    // Many Mac microphones have no mute control: PadNook mutes them by setting the input level to 0.
    if read_mute(id, INPUT).is_none() {
        return Some((st.0, st.0 <= 0.001));
    }
    Some(st)
}

pub fn set_mic_volume(level: f32) -> AResult<()> {
    with_default(INPUT, |id| {
        if !write_volume(id, INPUT, level) {
            return Err(tr!("Questo microfono non permette di cambiare il volume"));
        }
        if level > 0.0 {
            *MIC_RESTORE.lock() = None;
        }
        Ok(())
    })
}

fn set_mute_of(scope: u32, mute: Option<bool>) -> AResult<bool> {
    with_default(scope, |id| {
        if let Some(cur) = read_mute(id, scope) {
            let target = mute.unwrap_or(!cur);
            if !write_mute(id, scope, target) {
                return Err(tr!("Impossibile cambiare il muto di questo dispositivo"));
            }
            return Ok(target);
        }
        if scope == OUTPUT {
            return Err(tr!("Questo dispositivo audio non ha il muto"));
        }
        let level = read_volume(id, scope).unwrap_or(1.0);
        let muted = level <= 0.001;
        let want = mute.unwrap_or(!muted);
        if want == muted {
            return Ok(want);
        }
        if want {
            *MIC_RESTORE.lock() = Some((id, level));
            write_volume(id, scope, 0.0);
        } else {
            let back = MIC_RESTORE.lock().take().filter(|(d, v)| *d == id && *v > 0.001).map(|(_, v)| v).unwrap_or(0.75);
            write_volume(id, scope, back);
        }
        Ok(want)
    })
}

// ---- A specific device (slider keys) ------------------------------------------------------------

pub fn device_state(uid: &str) -> Option<(f32, bool)> {
    let _g = GATE.lock();
    by_uid(uid, OUTPUT).and_then(|d| state(d, OUTPUT))
}

pub fn set_device_volume(uid: &str, level: f32) -> AResult<()> {
    let _g = GATE.lock();
    let d = by_uid(uid, OUTPUT).ok_or_else(|| tr!("Dispositivo audio non trovato (scollegato?)"))?;
    if write_volume(d, OUTPUT, level) { Ok(()) } else { Err(no_volume()) }
}

pub fn toggle_device_mute(uid: &str) -> AResult<bool> {
    let _g = GATE.lock();
    let d = by_uid(uid, OUTPUT).ok_or_else(|| tr!("Dispositivo audio non trovato (scollegato?)"))?;
    let target = !read_mute(d, OUTPUT).unwrap_or(false);
    if write_mute(d, OUTPUT, target) { Ok(target) } else { Err(tr!("Questo dispositivo audio non ha il muto")) }
}

// ---- Devices ------------------------------------------------------------------------------------

fn list_devices(scope: u32) -> Vec<AudioDevice> {
    let _g = GATE.lock();
    let def = default(scope);
    let mut list = Vec::new();
    for d in device_ids() {
        if !has_streams(d, scope) {
            continue;
        }
        let Some(uid) = get_string(d, addr(UID, GLOBAL, 0)).filter(|u| !u.is_empty()) else { continue };
        let name = get_string(d, addr(NAME, GLOBAL, 0)).unwrap_or_else(|| uid.clone());
        list.push(AudioDevice { id: uid, name, is_default: Some(d) == def });
    }
    list
}

pub fn list_outputs() -> Vec<AudioDevice> {
    list_devices(OUTPUT)
}

pub fn list_inputs() -> Vec<AudioDevice> {
    list_devices(INPUT)
}

pub fn set_default_output(uid: &str) -> AResult<()> {
    let _g = GATE.lock();
    let dev = by_uid(uid, OUTPUT).ok_or_else(|| tr!("Dispositivo non collegato: {0}", uid))?;
    if !set_u32(SYSTEM, addr(DEFAULT_OUT, GLOBAL, 0), dev) {
        return Err(tr!("Impossibile cambiare l'uscita audio"));
    }
    // System sounds follow the chosen output, like on Windows.
    set_u32(SYSTEM, addr(DEFAULT_SYSTEM_OUT, GLOBAL, 0), dev);
    Ok(())
}

// ---- Apps (not available on macOS) --------------------------------------------------------------

pub fn list_session_apps() -> Vec<String> {
    Vec::new()
}

pub fn change_app(_app: &str, _delta: Option<f32>, _set: Option<f32>, _toggle_mute: bool) -> AResult<(f32, bool)> {
    Err(tr!("Il volume delle singole app non è ancora disponibile su Mac"))
}

pub fn try_change_app(_app: &str, _delta: Option<f32>, _set: Option<f32>, _toggle_mute: bool, _set_mute: Option<bool>) -> AResult<Option<(f32, bool)>> {
    Ok(None)
}

pub fn app_states(_apps: &HashSet<String>) -> HashMap<String, (f32, bool)> {
    HashMap::new()
}
