//! Everything that talks to the operating system. The rest of the app only uses the functions
//! re-exported here: each OS module (windows, macos, linux) has the same names.

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::*;

#[cfg(unix)]
mod unix;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use self::macos::*;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use self::linux::*;

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
compile_error!("PadNook (Rust) builds for Windows, macOS and Linux only");

/// The app in front: process name without extension, lowercased ("chrome"), and window title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForegroundApp {
    pub exe: String,
    pub title: String,
}

/// Window "move" command: monitor index (0 = the window's own) and offset/size in its work area.
#[derive(Clone, Copy, Debug)]
pub struct Placement {
    pub monitor: i32,
    pub x: i32,
    pub y: i32,
    pub w: Option<i32>,
    pub h: Option<i32>,
}

/// "C:\\Apps\\Spotify.exe", "Spotify.exe", "/Applications/Spotify.app", "spotify.desktop" -> "spotify".
pub fn normalize_app(app: &str) -> String {
    let s = app.trim().trim_matches('"').trim_end_matches(['/', '\\']);
    let s = s.rsplit(['\\', '/']).next().unwrap_or(s);
    let lower = s.to_lowercase();
    for ext in [".exe", ".app", ".desktop"] {
        if lower.len() > ext.len() && lower.ends_with(ext) {
            return lower[..lower.len() - ext.len()].to_string();
        }
    }
    lower
}

/// The rectangle of a snap region inside a work area (x, y, w, h). `cur` is the window's current
/// rectangle (used by "center"). None for an unknown region.
#[cfg_attr(windows, allow(dead_code))]
pub fn snap_rect(region: &str, wa: (i32, i32, i32, i32), cur: (i32, i32, i32, i32)) -> Option<(i32, i32, i32, i32)> {
    let (x, y, w, h) = wa;
    let (hw, hh, t) = (w / 2, h / 2, w / 3);
    Some(match region {
        "left" => (x, y, hw, h),
        "right" => (x + hw, y, w - hw, h),
        "top" => (x, y, w, hh),
        "bottom" => (x, y + hh, w, h - hh),
        "topLeft" => (x, y, hw, hh),
        "topRight" => (x + hw, y, w - hw, hh),
        "bottomLeft" => (x, y + hh, hw, h - hh),
        "bottomRight" => (x + hw, y + hh, w - hw, h - hh),
        "leftThird" => (x, y, t, h),
        "centerThird" => (x + t, y, t, h),
        "rightThird" => (x + 2 * t, y, w - 2 * t, h),
        "center" => {
            let (cw, ch) = (cur.2.min(w), cur.3.min(h));
            (x + (w - cw) / 2, y + (h - ch) / 2, cw, ch)
        }
        _ => return None,
    })
}

/// Where a window lands on the next monitor: same relative position and size, scaled to the new work area.
#[cfg_attr(windows, allow(dead_code))]
pub fn next_monitor_rect(cur: (i32, i32, i32, i32), from: (i32, i32, i32, i32), to: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    let sx = to.2 as f64 / from.2.max(1) as f64;
    let sy = to.3 as f64 / from.3.max(1) as f64;
    let w = to.2.min((cur.2 as f64 * sx).round() as i32);
    let h = to.3.min((cur.3 as f64 * sy).round() as i32);
    let x = (to.0 + ((cur.0 - from.0) as f64 * sx).round() as i32).clamp(to.0, (to.0 + to.2 - w).max(to.0));
    let y = (to.1 + ((cur.1 - from.1) as f64 * sy).round() as i32).clamp(to.1, (to.1 + to.3 - h).max(to.1));
    (x, y, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize() {
        assert_eq!(normalize_app("C:\\Apps\\Spotify.exe"), "spotify");
        assert_eq!(normalize_app("/Applications/Google Chrome.app/"), "google chrome");
        assert_eq!(normalize_app("org.gnome.Nautilus.desktop"), "org.gnome.nautilus");
        assert_eq!(normalize_app("obs"), "obs");
    }

    #[test]
    fn snap() {
        assert_eq!(snap_rect("left", (0, 0, 1000, 800), (0, 0, 10, 10)), Some((0, 0, 500, 800)));
        assert_eq!(snap_rect("center", (0, 0, 1000, 800), (5, 5, 200, 100)), Some((400, 350, 200, 100)));
        assert_eq!(snap_rect("nope", (0, 0, 1, 1), (0, 0, 1, 1)), None);
    }
}
