fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/app.ico");
        res.set("FileDescription", "PadNook");
        res.set("ProductName", "PadNook");
        if let Err(e) = res.compile() {
            println!("cargo:warning=icon resource not embedded: {e}");
        }
        embed_webview_loader();
    }
}

/// The gnullvm build needs WebView2Loader.dll. It is loaded only when first used (delay load) and a
/// copy travels inside the exe, so PadNook.exe also works on its own (downloaded alone from GitHub).
fn embed_webview_loader() {
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("WebView2Loader.dll");
    let found = find_loader();
    match &found {
        Some(p) => {
            println!("cargo:rerun-if-changed={}", p.display());
            std::fs::copy(p, &out).expect("copy WebView2Loader.dll");
        }
        None => {
            println!("cargo:warning=WebView2Loader.dll not found: PadNook.exe will need it next to it");
            std::fs::write(&out, []).expect("write placeholder");
        }
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=-Wl,-Xlink=-delayload:WebView2Loader.dll");
    }
}

fn find_loader() -> Option<std::path::PathBuf> {
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => "x64",
        Ok("aarch64") => "arm64",
        _ => "x86",
    };
    let home = std::env::var_os("CARGO_HOME").map(std::path::PathBuf::from).or_else(|| std::env::var_os("USERPROFILE").map(|h| std::path::PathBuf::from(h).join(".cargo")))?;
    let mut best: Option<std::path::PathBuf> = None;
    for index in std::fs::read_dir(home.join("registry").join("src")).ok()?.flatten() {
        for krate in std::fs::read_dir(index.path()).ok()?.flatten() {
            let name = krate.file_name().to_string_lossy().to_string();
            if name.starts_with("webview2-com-sys-") {
                let dll = krate.path().join(arch).join("WebView2Loader.dll");
                if dll.is_file() && best.as_ref().is_none_or(|b| b.to_string_lossy() < dll.to_string_lossy()) {
                    best = Some(dll);
                }
            }
        }
    }
    best
}
