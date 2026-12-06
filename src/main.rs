#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! PadNook: turn a phone or tablet into a macro pad for the PC.

mod actions;
mod app;
mod core;
mod live;
mod mcp;
mod platform;
mod plugins;
mod ui;
mod util;
mod web;


fn main() {
    let args: Vec<String> = std::env::args().collect();
    // "PadNook --mcp": stdio MCP server started by Claude Desktop / Claude Code (no window, no single-instance lock).
    if args.iter().any(|a| a == "--mcp") {
        std::process::exit(mcp::bridge::run());
    }
    // Elevated helper: creates the firewall rule and exits.
    if let Some(i) = args.iter().position(|a| a == "--setup-firewall") {
        let port = args.get(i + 1).and_then(|p| p.parse().ok()).unwrap_or(core::config::DEFAULT_PORT);
        std::process::exit(platform::apply_firewall_rule(port));
    }
    let autostart = args.iter().any(|a| a == "--autostart");

    // One copy per user: a second start shows the pairing window of the running one.
    let Some(instance) = platform::SingleInstance::acquire() else { return };
    instance.on_show_request(|| ui::post(ui::UiEvent::ShowInfo));

    let paths = core::paths::AppPaths::new();
    core::log::init(&paths.logs_dir());
    log_info!("PadNook {} starting (data: {})", env!("CARGO_PKG_VERSION"), paths.root.display());
    let app = app::App::build(paths);
    let first_run = app.config.is_first_run;

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
    let start_error = rt.block_on(async {
        app.start();
        match web::server::bind(app.port()).await {
            Ok(listener) => {
                tokio::spawn(web::server::serve(app.clone(), listener));
                None
            }
            Err(e) => {
                log_error!("Unable to listen on port {}: {e}", app.port());
                Some(e.to_string())
            }
        }
    });
    // The runtime keeps running on its worker threads while the UI owns the main thread.
    let _rt = Box::leak(Box::new(rt));

    if first_run && !app.dev && start_error.is_none() {
        ui::setup_firewall(app.port(), false);
    }
    let open_editor = app.dev && args.iter().any(|a| a == "--open-editor");
    ui::run(app, start_error, first_run && !autostart, open_editor);
}
