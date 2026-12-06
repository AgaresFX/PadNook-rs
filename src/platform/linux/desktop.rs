//! Desktop entries (.desktop files) and icon themes: app display names and icons, and launching apps
//! by name. Covers system packages, Flatpak and Snap.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Entry {
    /// File name without .desktop, lowercased ("org.gnome.nautilus").
    pub id: String,
    pub path: PathBuf,
    pub name: String,
    pub icon: String,
    /// Program the entry runs, normalized ("firefox"; the app id's last part for Flatpak).
    pub program: String,
    pub wm_class: String,
    pub hidden: bool,
}

fn data_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = dirs::data_dir() {
        v.push(d.clone());
        v.push(d.join("flatpak/exports/share"));
    }
    let sys = std::env::var("XDG_DATA_DIRS").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    v.extend(sys.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    for extra in ["/var/lib/flatpak/exports/share", "/var/lib/snapd/desktop"] {
        let p = PathBuf::from(extra);
        if !v.contains(&p) {
            v.push(p);
        }
    }
    v
}

fn lang() -> Vec<String> {
    let l = sys_locale::get_locale().unwrap_or_default().replace('-', "_");
    let short = l.split('_').next().unwrap_or("").to_string();
    [l, short].into_iter().filter(|s| !s.is_empty()).collect()
}

fn program_of(exec: &str) -> String {
    let parts = crate::platform::unix::split_args(exec);
    let mut it = parts.iter().filter(|p| !p.starts_with('%'));
    let mut first = it.next().cloned().unwrap_or_default();
    if crate::platform::normalize_app(&first) == "env" {
        first = it.find(|p| !p.contains('=') && !p.starts_with('-')).cloned().unwrap_or_default();
    }
    let prog = crate::platform::normalize_app(&first);
    if prog == "flatpak" {
        // flatpak run [options] org.mozilla.firefox [args]
        let app = parts.iter().skip(1).filter(|p| !p.starts_with('-') && !p.starts_with('%') && *p != "run").next().cloned().unwrap_or_default();
        return app.rsplit('.').next().unwrap_or("").to_lowercase();
    }
    prog
}

fn parse(path: &Path, langs: &[String]) -> Option<Entry> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut in_main = false;
    let mut kv: HashMap<String, String> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            kv.entry(k.trim().to_string()).or_insert_with(|| v.trim().to_string());
        }
    }
    if kv.get("Type").map(String::as_str) != Some("Application") {
        return None;
    }
    let name = langs.iter().find_map(|l| kv.get(&format!("Name[{l}]"))).or_else(|| kv.get("Name")).cloned().unwrap_or_default();
    let yes = |k: &str| kv.get(k).is_some_and(|v| v == "true");
    Some(Entry {
        id: path.file_stem()?.to_string_lossy().to_lowercase(),
        path: path.to_path_buf(),
        name,
        icon: kv.get("Icon").cloned().unwrap_or_default(),
        program: kv.get("Exec").map(|e| program_of(e)).unwrap_or_default(),
        wm_class: kv.get("StartupWMClass").map(|s| s.to_lowercase()).unwrap_or_default(),
        hidden: yes("NoDisplay") || yes("Hidden"),
    })
}

static ENTRIES: LazyLock<Mutex<Option<(Instant, Vec<Entry>)>>> = LazyLock::new(|| Mutex::new(None));

/// Every application entry (the user's first; cached for a minute).
pub fn entries() -> Vec<Entry> {
    let mut g = ENTRIES.lock();
    if let Some((t, v)) = g.as_ref() {
        if t.elapsed() < Duration::from_secs(60) {
            return v.clone();
        }
    }
    let langs = lang();
    let mut seen = std::collections::HashSet::new();
    let mut list = Vec::new();
    for d in data_dirs() {
        let dir = d.join("applications");
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "desktop")).collect();
        files.sort();
        for f in files {
            if let Some(e) = parse(&f, &langs) {
                if seen.insert(e.id.clone()) {
                    list.push(e);
                }
            }
        }
    }
    *g = Some((Instant::now(), list.clone()));
    list
}

/// The entry of an app by the name PadNook uses ("firefox", "nautilus", "code").
pub fn for_app(name: &str) -> Option<Entry> {
    let n = crate::platform::normalize_app(name);
    if n.is_empty() {
        return None;
    }
    let all = entries();
    let score = |e: &Entry| -> u8 {
        if e.program == n || e.id == n {
            3
        } else if e.wm_class == n {
            2
        } else if e.id.rsplit('.').next() == Some(n.as_str()) {
            1
        } else {
            0
        }
    };
    all.iter().filter(|e| score(e) > 0).max_by_key(|e| (score(e), !e.hidden)).cloned()
}

/// An entry by display name or id ("Firefox", "org.gnome.Nautilus").
pub fn by_name(name: &str) -> Option<Entry> {
    let l = name.trim().to_lowercase();
    let l = l.trim_end_matches(".desktop");
    entries().into_iter().filter(|e| !e.hidden).find(|e| e.id == l || e.name.to_lowercase() == l).or_else(|| for_app(l))
}

// ---- Icons --------------------------------------------------------------------------------------

fn icon_theme() -> String {
    super::super::unix::run_ok("gsettings", &["get", "org.gnome.desktop.interface", "icon-theme"])
        .map(|s| s.trim().trim_matches('\'').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "hicolor".into())
}

static THEME: LazyLock<String> = LazyLock::new(icon_theme);

/// The file of an icon by name ("firefox") or path, preferring sizes at least `size` pixels.
pub fn icon_file(icon: &str, size: u32) -> Option<PathBuf> {
    if icon.is_empty() {
        return None;
    }
    if icon.starts_with('/') {
        return Path::new(icon).is_file().then(|| PathBuf::from(icon));
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(h) = dirs::home_dir() {
        roots.push(h.join(".icons"));
    }
    roots.extend(data_dirs().into_iter().map(|d| d.join("icons")));
    let mut themes = vec![THEME.clone()];
    for t in ["hicolor", "Yaru", "Adwaita", "breeze", "Papirus"] {
        if !themes.iter().any(|x| x == t) {
            themes.push(t.into());
        }
    }
    let sizes: Vec<u32> = {
        let all = [16u32, 22, 24, 32, 48, 64, 96, 128, 256, 512];
        let mut big: Vec<u32> = all.iter().copied().filter(|s| *s >= size).collect();
        let mut small: Vec<u32> = all.iter().copied().filter(|s| *s < size).collect();
        small.reverse();
        big.append(&mut small);
        big
    };
    for theme in &themes {
        for root in &roots {
            let base = root.join(theme);
            if !base.is_dir() {
                continue;
            }
            for s in &sizes {
                for sub in [format!("{s}x{s}/apps"), format!("{s}x{s}@2/apps"), format!("apps/{s}")] {
                    let f = base.join(&sub).join(format!("{icon}.png"));
                    if f.is_file() {
                        return Some(f);
                    }
                }
            }
            for sub in ["scalable/apps", "apps/scalable", "symbolic/apps"] {
                for ext in ["svg", "svgz"] {
                    let f = base.join(sub).join(format!("{icon}.{ext}"));
                    if f.is_file() {
                        return Some(f);
                    }
                }
            }
        }
    }
    for d in data_dirs() {
        for ext in ["png", "svg"] {
            let f = d.join("pixmaps").join(format!("{icon}.{ext}"));
            if f.is_file() {
                return Some(f);
            }
        }
    }
    None
}

/// A PNG of size×size pixels from a PNG or SVG file.
pub fn render_png(file: &Path, size: u32) -> Option<Vec<u8>> {
    let data = std::fs::read(file).ok()?;
    let ext = file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if ext == "svg" || ext == "svgz" {
        let tree = resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default()).ok()?;
        let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)?;
        let s = tree.size();
        let scale = size as f32 / s.width().max(s.height()).max(1.0);
        let dx = (size as f32 - s.width() * scale) / 2.0;
        let dy = (size as f32 - s.height() * scale) / 2.0;
        resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(dx, dy), &mut pixmap.as_mut());
        return pixmap.encode_png().ok();
    }
    let img = image::load_from_memory(&data).ok()?;
    let img = if img.width() > size || img.height() > size { img.resize(size, size, image::imageops::FilterType::Lanczos3) } else { img };
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).ok()?;
    Some(out)
}

/// The icon of an app entry as PNG.
pub fn entry_icon_png(e: &Entry, size: u32) -> Option<Vec<u8>> {
    icon_file(&e.icon, size).and_then(|f| render_png(&f, size))
}

/// A generic icon by name (e.g. "folder", "text-x-generic") from the themes' other sections.
pub fn named_icon_png(names: &[&str], size: u32) -> Option<Vec<u8>> {
    let mut roots: Vec<PathBuf> = data_dirs().into_iter().map(|d| d.join("icons")).collect();
    if let Some(h) = dirs::home_dir() {
        roots.insert(0, h.join(".icons"));
    }
    for theme in [THEME.as_str(), "Yaru", "Adwaita", "hicolor", "breeze"] {
        for root in &roots {
            let base = root.join(theme);
            if !base.is_dir() {
                continue;
            }
            for name in names {
                for sub in ["256x256/places", "128x128/places", "48x48/places", "scalable/places", "256x256/mimetypes", "48x48/mimetypes", "scalable/mimetypes"] {
                    for ext in ["png", "svg"] {
                        let f = base.join(sub).join(format!("{name}.{ext}"));
                        if f.is_file() {
                            if let Some(p) = render_png(&f, size) {
                                return Some(p);
                            }
                        }
                    }
                }
            }
        }
    }
    None
}
