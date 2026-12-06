//! macOS implementation of the platform layer (Apple Silicon and Intel, macOS 12+).

pub mod audio;
#[macro_use]
pub mod ffi;
pub mod input;
mod integration;
mod system;
mod window;

pub use integration::*;
pub use system::*;
pub use window::*;

/// What the webapp calls this host (it hides the options macOS lacks).
pub const OS: &str = "mac";

/// Asks for the Accessibility permission at start if it is missing (keys, mouse and windows need it).
/// Returns notices (title, text) to show the user: none on macOS, the system dialog says it all.
pub fn startup_checks() -> Vec<(String, String)> {
    if !input::is_trusted() {
        input::ask_trust();
    }
    Vec::new()
}
