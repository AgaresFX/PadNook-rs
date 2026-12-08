//! Last-resort input for Wayland desktops other than GNOME (KDE Plasma, Sway, Hyprland…): a virtual
//! keyboard and mouse through /dev/uinput. It needs write access to /dev/uinput, which the udev rule
//! installed with the .deb package gives to the logged-in user. The cursor can only move relatively.

use crate::tr;
use crate::util::AResult;
use parking_lot::Mutex;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::time::Duration;

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const REL_HWHEEL: u16 = 6;
const REL_WHEEL: u16 = 8;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;

// ioctl numbers from linux/uinput.h (_IOW('U', n, int) and friends).
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct Setup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct Event {
    time: libc::timeval,
    kind: u16,
    code: u16,
    value: i32,
}

struct Device {
    file: File,
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe { libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY as _) };
    }
}

impl Device {
    fn open() -> Result<Self, String> {
        let file = OpenOptions::new().write(true).open("/dev/uinput").map_err(|e| e.to_string())?;
        let fd = file.as_raw_fd();
        let io = |req: libc::c_ulong, arg: libc::c_ulong| -> Result<(), String> {
            if unsafe { libc::ioctl(fd, req as _, arg) } < 0 { Err(std::io::Error::last_os_error().to_string()) } else { Ok(()) }
        };
        io(UI_SET_EVBIT, EV_KEY as _)?;
        io(UI_SET_EVBIT, EV_REL as _)?;
        for code in 1..=248u16 {
            io(UI_SET_KEYBIT, code as _)?;
        }
        for b in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
            io(UI_SET_KEYBIT, b as _)?;
        }
        for r in [REL_X, REL_Y, REL_WHEEL, REL_HWHEEL] {
            io(UI_SET_RELBIT, r as _)?;
        }
        let mut setup = Setup { id: InputId { bustype: 0x06 /* BUS_VIRTUAL */, vendor: 0x1209, product: 0x5044, version: 1 }, name: [0; 80], ff_effects_max: 0 };
        let name = b"PadNook virtual input";
        setup.name[..name.len()].copy_from_slice(name);
        if unsafe { libc::ioctl(fd, UI_DEV_SETUP as _, &setup as *const Setup) } < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        io(UI_DEV_CREATE, 0)?;
        // The compositor needs a moment to pick up the new device.
        std::thread::sleep(Duration::from_millis(200));
        Ok(Self { file })
    }

    fn emit(&mut self, kind: u16, code: u16, value: i32) -> Result<(), String> {
        let ev = Event { time: libc::timeval { tv_sec: 0, tv_usec: 0 }, kind, code, value };
        let bytes = unsafe { std::slice::from_raw_parts(&ev as *const Event as *const u8, size_of::<Event>()) };
        self.file.write_all(bytes).map_err(|e| e.to_string())
    }

    fn sync(&mut self) -> Result<(), String> {
        self.emit(EV_SYN, 0, 0)
    }
}

static DEVICE: Mutex<Option<Device>> = Mutex::new(None);

/// /dev/uinput can be opened for writing.
pub fn available() -> bool {
    OpenOptions::new().write(true).open("/dev/uinput").is_ok()
}

fn with(f: impl FnOnce(&mut Device) -> Result<(), String>) -> AResult<()> {
    let mut g = DEVICE.lock();
    if g.is_none() {
        match Device::open() {
            Ok(d) => *g = Some(d),
            Err(e) => {
                crate::log_error!("uinput: {e}");
                return Err(tr!("Tasti e mouse non disponibili: installa PadNook dal pacchetto .deb o .rpm o consenti l'accesso a /dev/uinput"));
            }
        }
    }
    let r = f(g.as_mut().unwrap());
    if let Err(e) = &r {
        crate::log_error!("uinput write: {e}");
        *g = None;
    }
    r.map_err(|_| tr!("Impossibile inviare l'input"))
}

pub fn key(code: u16, down: bool) -> AResult<()> {
    with(|d| {
        d.emit(EV_KEY, code, down as i32)?;
        d.sync()
    })
}

pub fn button(code: u16, down: bool) -> AResult<()> {
    key(code, down)
}

pub fn move_by(dx: i32, dy: i32) -> AResult<()> {
    with(|d| {
        d.emit(EV_REL, REL_X, dx)?;
        d.emit(EV_REL, REL_Y, dy)?;
        d.sync()
    })
}

/// Positive notches = up (or right when horizontal).
pub fn wheel(notches: i32, horizontal: bool) -> AResult<()> {
    with(|d| {
        d.emit(EV_REL, if horizontal { REL_HWHEEL } else { REL_WHEEL }, notches)?;
        d.sync()
    })
}
