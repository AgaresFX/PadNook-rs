fn main() {
    println!("cargo:rerun-if-changed=../dist/PadNook.exe");
    println!("cargo:rerun-if-changed=../dist/WebView2Loader.dll");
    println!("cargo:rerun-if-changed=../assets/app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../assets/app.ico");
        res.set("FileDescription", "PadNook Setup");
        res.set("ProductName", "PadNook");
        if let Err(e) = res.compile() {
            println!("cargo:warning=icon resource not embedded: {e}");
        }
    }
}
