//! Minimal bindings to the macOS C APIs (CoreFoundation, CoreGraphics, Accessibility, Core Audio) and
//! to the Objective-C runtime. Messages are sent through objc_msgSend cast to the real signature.

#![allow(non_upper_case_globals, non_snake_case, dead_code)]

use std::ffi::{CStr, CString, c_char, c_void};

pub type Id = *mut c_void;
pub type CFRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CGPoint {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CGSize {
    pub width: f64,
    pub height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CGRect {
    pub origin: CGPoint,
    pub size: CGSize,
}

impl CGRect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { origin: CGPoint { x, y }, size: CGSize { width: w, height: h } }
    }
    pub fn xywh(&self) -> (i32, i32, i32, i32) {
        (self.origin.x.round() as i32, self.origin.y.round() as i32, self.size.width.round() as i32, self.size.height.round() as i32)
    }
    pub fn from_xywh(r: (i32, i32, i32, i32)) -> Self {
        Self::new(r.0 as f64, r.1 as f64, r.2 as f64, r.3 as f64)
    }
}

// ---- CoreFoundation -----------------------------------------------------------------------------

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub fn CFRelease(cf: CFRef);
    pub fn CFRetain(cf: CFRef) -> CFRef;
    pub fn CFGetTypeID(cf: CFRef) -> usize;
    pub fn CFStringGetTypeID() -> usize;
    pub fn CFStringCreateWithBytes(alloc: CFRef, bytes: *const u8, len: isize, encoding: u32, external: bool) -> CFRef;
    pub fn CFStringGetLength(s: CFRef) -> isize;
    pub fn CFStringGetMaximumSizeForEncoding(len: isize, encoding: u32) -> isize;
    pub fn CFStringGetCString(s: CFRef, buf: *mut c_char, size: isize, encoding: u32) -> bool;
    pub fn CFArrayGetCount(a: CFRef) -> isize;
    pub fn CFArrayGetValueAtIndex(a: CFRef, i: isize) -> CFRef;
    pub fn CFDictionaryGetValue(d: CFRef, key: CFRef) -> CFRef;
    pub fn CFDictionaryCreate(alloc: CFRef, keys: *const CFRef, values: *const CFRef, n: isize, kcb: *const c_void, vcb: *const c_void) -> CFRef;
    pub fn CFNumberGetValue(n: CFRef, kind: isize, out: *mut c_void) -> bool;
    pub fn CFBooleanGetValue(b: CFRef) -> bool;
    pub fn CFDataGetLength(d: CFRef) -> isize;
    pub fn CFDataGetBytePtr(d: CFRef) -> *const u8;
    pub static kCFBooleanTrue: CFRef;
    pub static kCFBooleanFalse: CFRef;
    pub static kCFTypeDictionaryKeyCallBacks: c_void;
    pub static kCFTypeDictionaryValueCallBacks: c_void;
}

pub const UTF8: u32 = 0x0800_0100;

/// A CFString (caller releases it).
pub fn cfstr(s: &str) -> CFRef {
    unsafe { CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as isize, UTF8, false) }
}

pub fn from_cfstr(s: CFRef) -> Option<String> {
    if s.is_null() || unsafe { CFGetTypeID(s) != CFStringGetTypeID() } {
        return None;
    }
    unsafe {
        let len = CFStringGetLength(s);
        let size = CFStringGetMaximumSizeForEncoding(len, UTF8) + 1;
        let mut buf = vec![0 as c_char; size.max(1) as usize];
        if !CFStringGetCString(s, buf.as_mut_ptr(), size, UTF8) {
            return None;
        }
        Some(CStr::from_ptr(buf.as_ptr()).to_string_lossy().to_string())
    }
}

/// Owned CF object, released on drop.
pub struct Cf(pub CFRef);
impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}
impl Cf {
    pub fn is_null(&self) -> bool {
        self.0.is_null()
    }
}

/// Value of a CF dictionary for a string key (not retained).
pub fn dict_get(d: CFRef, key: &str) -> CFRef {
    if d.is_null() {
        return std::ptr::null();
    }
    let k = Cf(cfstr(key));
    unsafe { CFDictionaryGetValue(d, k.0) }
}

pub fn cf_i64(n: CFRef) -> Option<i64> {
    let mut v: i64 = 0;
    (!n.is_null() && unsafe { CFNumberGetValue(n, 4 /* kCFNumberSInt64Type */, &mut v as *mut _ as *mut c_void) }).then_some(v)
}

pub fn cf_f64(n: CFRef) -> f64 {
    let mut v: f64 = 0.0;
    if !n.is_null() && unsafe { CFNumberGetValue(n, 13 /* kCFNumberDoubleType */, &mut v as *mut _ as *mut c_void) } {
        v
    } else {
        0.0
    }
}

pub fn cf_bool(b: CFRef) -> bool {
    !b.is_null() && unsafe { CFBooleanGetValue(b) }
}

// ---- CoreGraphics -------------------------------------------------------------------------------

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    pub fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFRef;
    pub fn CGEventCreate(source: CFRef) -> CFRef;
    pub fn CGEventCreateKeyboardEvent(source: CFRef, keycode: u16, down: bool) -> CFRef;
    pub fn CGEventCreateMouseEvent(source: CFRef, kind: u32, pos: CGPoint, button: u32) -> CFRef;
    pub fn CGEventCreateScrollWheelEvent2(source: CFRef, units: u32, count: u32, w1: i32, w2: i32, w3: i32) -> CFRef;
    pub fn CGEventGetLocation(ev: CFRef) -> CGPoint;
    pub fn CGEventSetFlags(ev: CFRef, flags: u64);
    pub fn CGEventSetIntegerValueField(ev: CFRef, field: u32, value: i64);
    pub fn CGEventKeyboardSetUnicodeString(ev: CFRef, len: usize, chars: *const u16);
    pub fn CGEventPost(tap: u32, ev: CFRef);
    pub fn CGWarpMouseCursorPosition(pos: CGPoint) -> i32;
    pub fn CGAssociateMouseAndMouseCursorPosition(connected: bool) -> i32;
    pub fn CGRequestPostEventAccess() -> bool;
    pub fn CGPreflightScreenCaptureAccess() -> bool;
    pub fn CGMainDisplayID() -> u32;
    pub fn CGGetOnlineDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    pub fn CGDisplayIsBuiltin(display: u32) -> bool;
}

// ---- Accessibility (ApplicationServices) --------------------------------------------------------

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    pub fn AXIsProcessTrusted() -> bool;
    pub fn AXIsProcessTrustedWithOptions(options: CFRef) -> bool;
    pub fn AXUIElementCreateApplication(pid: i32) -> CFRef;
    pub fn AXUIElementCopyAttributeValue(el: CFRef, attr: CFRef, value: *mut CFRef) -> i32;
    pub fn AXUIElementSetAttributeValue(el: CFRef, attr: CFRef, value: CFRef) -> i32;
    pub fn AXUIElementPerformAction(el: CFRef, action: CFRef) -> i32;
    pub fn AXValueCreate(kind: u32, value: *const c_void) -> CFRef;
    pub fn AXValueGetValue(value: CFRef, kind: u32, out: *mut c_void) -> bool;
}

pub const AX_POINT: u32 = 1;
pub const AX_SIZE: u32 = 2;

// ---- Objective-C runtime ------------------------------------------------------------------------

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> *const c_void;
    pub fn objc_msgSend();
    #[cfg(target_arch = "x86_64")]
    pub fn objc_msgSend_stret();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

// AppKit holds NSWorkspace, NSScreen, NSEvent, NSRunningApplication, NSBitmapImageRep.
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}
#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {}

pub fn class(name: &str) -> Id {
    let c = CString::new(name).unwrap_or_default();
    unsafe { objc_getClass(c.as_ptr()) }
}

pub fn sel(name: &str) -> *const c_void {
    let c = CString::new(name).unwrap_or_default();
    unsafe { sel_registerName(c.as_ptr()) }
}

/// Sends an Objective-C message with the given signature:
/// `msg!(obj, "selector:with:", a => T1, b => T2; Ret)`.
#[macro_export]
macro_rules! objc_msg {
    ($obj:expr, $sel:expr $(, $arg:expr => $t:ty)* ; $ret:ty) => {{
        let f: unsafe extern "C" fn($crate::platform::macos::ffi::Id, *const ::std::ffi::c_void $(, $t)*) -> $ret =
            unsafe { ::std::mem::transmute($crate::platform::macos::ffi::objc_msgSend as unsafe extern "C" fn()) };
        unsafe { f($obj, $crate::platform::macos::ffi::sel($sel) $(, $arg)*) }
    }};
}
pub use crate::objc_msg as msg;

/// [obj selector] returning an object.
pub fn send(obj: Id, selector: &str) -> Id {
    if obj.is_null() {
        return std::ptr::null_mut();
    }
    msg!(obj, selector; Id)
}

/// [obj selector:arg] returning an object.
pub fn send1(obj: Id, selector: &str, arg: Id) -> Id {
    if obj.is_null() {
        return std::ptr::null_mut();
    }
    msg!(obj, selector, arg => Id; Id)
}

/// -[NSScreen frame] and similar CGRect getters (struct return: stret on Intel).
pub fn send_rect(obj: Id, selector: &str) -> CGRect {
    if obj.is_null() {
        return CGRect::default();
    }
    #[cfg(target_arch = "x86_64")]
    {
        let f: unsafe extern "C" fn(*mut CGRect, Id, *const c_void) = unsafe { std::mem::transmute(objc_msgSend_stret as unsafe extern "C" fn()) };
        let mut r = CGRect::default();
        unsafe { f(&mut r, obj, sel(selector)) };
        r
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        msg!(obj, selector; CGRect)
    }
}

pub fn nsstring(s: &str) -> Id {
    let c = CString::new(s.replace('\0', "")).unwrap_or_default();
    msg!(class("NSString"), "stringWithUTF8String:", c.as_ptr() => *const c_char; Id)
}

pub fn from_nsstring(s: Id) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let p = msg!(s, "UTF8String"; *const c_char);
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().to_string())
}

/// Runs f inside an autorelease pool (needed on threads that are not the AppKit main thread).
pub fn pool<T>(f: impl FnOnce() -> T) -> T {
    struct Pop(*mut c_void);
    impl Drop for Pop {
        fn drop(&mut self) {
            unsafe { objc_autoreleasePoolPop(self.0) }
        }
    }
    let _p = Pop(unsafe { objc_autoreleasePoolPush() });
    f()
}

// ---- Dynamic loading (private frameworks) -------------------------------------------------------

/// A symbol of a library loaded at runtime (private frameworks can't be linked).
pub fn dlsym(lib: &str, symbol: &str) -> Option<*mut c_void> {
    let l = CString::new(lib).ok()?;
    let s = CString::new(symbol).ok()?;
    unsafe {
        let h = libc::dlopen(l.as_ptr(), libc::RTLD_LAZY);
        if h.is_null() {
            return None;
        }
        let p = libc::dlsym(h, s.as_ptr());
        (!p.is_null()).then_some(p)
    }
}

// ---- Processes ----------------------------------------------------------------------------------

/// Full path of a process's executable.
pub fn path_of_pid(pid: i32) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    let mut buf = vec![0u8; 4096];
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr() as *mut c_void, buf.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).to_string())
}

/// "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" -> "/Applications/Google Chrome.app".
pub fn bundle_of(exe: &str) -> Option<String> {
    exe.find(".app/").map(|i| exe[..i + 4].to_string()).or_else(|| exe.ends_with(".app").then(|| exe.to_string()))
}

/// Name PadNook uses for an app: the bundle name ("google chrome"), or the executable name.
pub fn app_name_of(exe: &str) -> String {
    if exe.is_empty() {
        return String::new();
    }
    match bundle_of(exe) {
        Some(b) => crate::platform::normalize_app(&b),
        None => crate::platform::normalize_app(exe),
    }
}

pub fn name_of_pid(pid: i32) -> String {
    path_of_pid(pid).map(|p| app_name_of(&p)).unwrap_or_default()
}

/// Every process id of the user.
pub fn all_pids() -> Vec<i32> {
    let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if n <= 0 {
        return Vec::new();
    }
    let mut pids = vec![0i32; n as usize + 64];
    let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr() as *mut c_void, (pids.len() * 4) as i32) };
    pids.truncate(n.max(0) as usize);
    pids.retain(|p| *p > 0);
    pids
}
