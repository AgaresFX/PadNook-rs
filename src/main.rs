#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! PadNook: turn a phone or tablet into a macro pad for the PC.

mod actions;
mod app;
mod core;
mod install;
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
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let autostart = has("--autostart");
    let dev = std::env::var("PADNOOK_DEV").as_deref() == Ok("1");

    // Installation (Windows): install, uninstall, or offer to install when started from elsewhere.
    #[cfg(windows)]
    {
        install::ensure_webview_loader();
        if has("--remove-firewall") {
            std::process::exit(platform::remove_firewall_rule());
        }
        if has("--uninstall") {
            std::process::exit(install::uninstall(has("--quiet")));
        }
        if has("--install") {
            std::process::exit(if install::install_now(false) { 0 } else { 1 });
        }
        if !dev && !install::is_running_installed() && !has("--restart") && !autostart {
            // PadNook-Setup.exe is the same exe under another name: it only offers to install.
            let setup = has("--setup") || std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase().contains("setup"))).unwrap_or(false);
            match install::prompt_install(setup) {
                install::Prompt::RunPortable => {}
                _ => return,
            }
        }
    }

    // One copy per user: a second start shows the pairing window of the running one.
    // After an install or update the new copy waits for the old one to close.
    // Started with the system: never open a window, not even the running copy's.
    let instance = if has("--restart") || has("--installed") {
        platform::SingleInstance::acquire_wait(std::time::Duration::from_secs(15))
    } else {
        platform::SingleInstance::acquire_with(!autostart)
    };
    let Some(instance) = instance else { return };
    // Right after the login Windows may start PadNook a second time (apps restored from the last
    // session): that start must not open the pairing window, so it is ignored for a minute.
    let started = std::time::Instant::now();
    instance.on_show_request(move || {
        if autostart && started.elapsed() < std::time::Duration::from_secs(60) {
            return;
        }
        ui::post(ui::UiEvent::ShowInfo)
    });
    instance.on_exit_request(|| ui::post(ui::UiEvent::Quit));

    let paths = core::paths::AppPaths::new();
    core::log::init(&paths.logs_dir());
    log_info!("PadNook {} starting (data: {})", env!("CARGO_PKG_VERSION"), paths.root.display());
    let app = app::App::build(paths);
    let first_run = app.config.is_first_run;
    let installed = cfg!(windows) && install::is_installed_copy();
    #[cfg(windows)]
    if installed {
        install::cleanup_after_update();
        install::cleanup_setup_files();
        install::register(); // refresh the version shown in Settings → Apps
        if has("--installed") {
            platform::set_autostart(true);
        }
    }

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
    let start_error = rt.block_on(async {
        app.start();
        core::updater::init_runtime();
        // Updates: the installed copy on Windows, every copy on macOS and Linux (they only show the page).
        if !dev && (installed || !cfg!(windows)) {
            app.updater.start();
        }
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

    // The installed copy runs from a new path: the firewall rule must name it.
    if (first_run || has("--installed")) && !app.dev && start_error.is_none() {
        ui::setup_firewall(app.port(), false);
    }
    if let Some(v) = args.iter().position(|a| a == "--updated").and_then(|i| args.get(i + 1)) {
        ui::toast("PadNook", &tr!("PadNook è stato aggiornato alla versione {0}.", v));
    }
    let open_editor = app.dev && args.iter().any(|a| a == "--open-editor");
    ui::run(app, start_error, first_run && !autostart, open_editor);
}
