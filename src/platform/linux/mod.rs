//! Linux implementation of the platform layer. Best on GNOME (Ubuntu, Fedora…, Wayland or X11) with
//! the PadNook GNOME Shell extension, which PadNook installs by itself; also complete on any X11
//! desktop (Linux Mint, Xfce, KDE on X11). Other Wayland desktops get keys and mouse through uinput
//! but no window control.

pub mod audio;
mod dbus;
mod desktop;
mod gnome;
pub mod input;
mod integration;
mod keys;
mod process;
mod system;
mod uinput;
mod window;
mod x11;

pub use integration::*;
pub use system::*;
pub use window::{
    ForegroundWatcher, current_placement, foreground_app, foreground_handle, handle_already_open, is_shell_app, monitors, window_execute, window_title, windowed_apps,
};

/// What the webapp calls this host.
pub const OS: &str = "linux";

/// Installs the GNOME extension and checks that input works. Returns notices (title, text) to show.
pub fn startup_checks() -> Vec<(String, String)> {
    let mut notes = Vec::new();
    if let Some(n) = gnome::install() {
        notes.push(n);
    }
    if !gnome::is_gnome() && !x11::is_x11() && !uinput::available() {
        notes.push((
            crate::tr!("PadNook: tasti e mouse non disponibili"),
            crate::tr!("Su questo desktop PadNook usa /dev/uinput: installalo dal pacchetto .deb o .rpm, che aggiunge il permesso necessario."),
        ));
    }
    notes
}
