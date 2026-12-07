#![windows_subsystem = "windows"]
//! PadNook-Setup.exe: one file to download from GitHub. It carries PadNook.exe and WebView2Loader.dll,
//! puts them in a temporary folder and starts PadNook with --setup, which shows the install window
//! and copies both files into %LOCALAPPDATA%\Programs\PadNook-rs.

use std::path::PathBuf;
use std::process::Command;

const EXE: &[u8] = include_bytes!("../../dist/PadNook.exe");
const DLL: &[u8] = include_bytes!("../../dist/WebView2Loader.dll");

#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBoxW(hwnd: *mut core::ffi::c_void, text: *const u16, caption: *const u16, kind: u32) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn error(text: &str) {
    let (t, c) = (wide(text), wide("PadNook"));
    unsafe {
        MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), 0x10);
    }
}

/// Same folder every time: the installed PadNook removes it at its first start.
fn folder() -> PathBuf {
    std::env::temp_dir().join("PadNook-rs-setup-files")
}

fn run() -> std::io::Result<()> {
    let dir = folder();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("PadNook.exe"), EXE)?;
    std::fs::write(dir.join("WebView2Loader.dll"), DLL)?;
    Command::new(dir.join("PadNook.exe")).arg("--setup").current_dir(&dir).spawn()?;
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        error(&if !sys_is_english() { format!("Impossibile avviare l'installazione di PadNook:\n{e}") } else { format!("Unable to start the PadNook setup:\n{e}") });
    }
}

/// Windows UI language: English unless it is Italian (PadNook speaks Italian and English).
fn sys_is_english() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    let lang = unsafe { GetUserDefaultUILanguage() };
    (lang & 0x3ff) != 0x10 // LANG_ITALIAN
}
