//! Desktop side: tray icon and menu, editor window, pairing window, notifications. Everything here
//! runs on the main thread inside the tao event loop; other threads post UiEvents through post().

mod editor;
mod info;
#[cfg(windows)]
pub mod install;
mod update;

use crate::app::App;
use crate::platform;
use crate::{log_error, tr};
use parking_lot::Mutex;
use std::sync::{Arc, OnceLock};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

pub enum UiEvent {
    Tray(TrayIconEvent),
    Menu(MenuEvent),
    ShowInfo,
    OpenEditor,
    /// Script to run in the editor page (bridge replies).
    EditorScript(String),
    EditorBrowse { id: i64, kind: String, current: String },
    InfoMessage(String),
    UpdateMessage(String),
    InfoPaired,
    Connections(usize),
    DevicesChanged,
    Toast(String, String),
    /// Another PadNook (installer, updater) asked this one to exit.
    Quit,
    UpdateAvailable(crate::core::updater::ReleaseInfo),
    /// Found by "Cerca aggiornamenti": shown even when that version was skipped.
    UpdateFound(crate::core::updater::ReleaseInfo),
    /// The new version is in place: start it and exit.
    #[allow(dead_code)]
    Restart(std::path::PathBuf, String),
    UpdateFailed(String),
    UpToDate,
}

static PROXY: OnceLock<Mutex<EventLoopProxy<UiEvent>>> = OnceLock::new();

/// Sends an event to the UI thread (no-op before the event loop exists).
pub fn post(e: UiEvent) {
    if let Some(p) = PROXY.get() {
        let _ = p.lock().send_event(e);
    }
}

/// A desktop notification (toast).
pub fn toast(title: &str, body: &str) {
    let (t, b) = (title.to_string(), body.to_string());
    std::thread::spawn(move || {
        if let Err(e) = notify_rust::Notification::new().summary(&t).body(&b).show() {
            log_error!("Notification failed: {e}");
        }
    });
}

pub fn icon_rgba(size: u32) -> (Vec<u8>, u32, u32) {
    let img = image::load_from_memory(include_bytes!("../../assets/padnook-icon.png")).expect("icon");
    let img = img.resize_exact(size, size, image::imageops::FilterType::Lanczos3).to_rgba8();
    (img.into_raw(), size, size)
}

pub fn window_icon() -> Option<tao::window::Icon> {
    let (rgba, w, h) = icon_rgba(64);
    tao::window::Icon::from_rgba(rgba, w, h).ok()
}

/// Puts a webview in a tao window. On Linux it goes in the window's GTK box (needed on Wayland).
pub fn build_webview(b: wry::WebViewBuilder, window: &tao::window::Window) -> wry::Result<wry::WebView> {
    #[cfg(target_os = "linux")]
    {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        match window.default_vbox() {
            Some(vbox) => b.build_gtk(vbox),
            None => b.build(window),
        }
    }
    #[cfg(not(target_os = "linux"))]
    b.build(window)
}

pub fn open_url(url: &str) {
    if let Err(e) = platform::launch(url, None, None) {
        log_error!("Unable to open {url}: {e}");
    }
}

struct MenuIds {
    show: MenuItem,
    editor: MenuItem,
    devices: Submenu,
    revoke: Vec<(tray_icon::menu::MenuId, String, String)>,
    autostart: CheckMenuItem,
    firewall: MenuItem,
    data: MenuItem,
    langs: Vec<(CheckMenuItem, &'static str)>,
    legal: MenuItem,
    update: MenuItem,
    check: MenuItem,
    quit: MenuItem,
}

struct Ui {
    app: Arc<App>,
    tray: Option<TrayIcon>,
    menu: Option<MenuIds>,
    editor: Option<editor::Editor>,
    info: Option<info::InfoWindow>,
    update: Option<update::UpdateWindow>,
    web_context: wry::WebContext,
    start_error: Option<String>,
}

/// Runs the event loop on the calling (main) thread. Never returns.
pub fn run(app: Arc<App>, start_error: Option<String>, show_info: bool, open_editor: bool) -> ! {
    #[allow(unused_mut)]
    let mut event_loop = EventLoopBuilder::<UiEvent>::with_user_event().build();
    // A menu bar app on macOS: no Dock icon, no app menu.
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }
    let _ = PROXY.set(Mutex::new(event_loop.create_proxy()));
    TrayIconEvent::set_event_handler(Some(|e| post(UiEvent::Tray(e))));
    MenuEvent::set_event_handler(Some(|e| post(UiEvent::Menu(e))));
    {
        app.hub.connections_changed.subscribe(|n| post(UiEvent::Connections(*n)));
        app.security.devices_changed.subscribe(|_| post(UiEvent::DevicesChanged));
        app.pairing.tray_code_consumed.subscribe(|_| post(UiEvent::InfoPaired));
        app.updater.update_available.subscribe(|info| post(UiEvent::UpdateAvailable(info.clone())));
        let config = app.config.clone();
        app.live.state.timer_finished.subscribe(move |done| {
            if done.pc {
                let title = crate::live::state::timer_title(&config.profiles(), &done.name);
                let body = if title == "Timer" { tr!("Il timer è finito.") } else { tr!("{0}: il timer è finito.", title) };
                post(UiEvent::Toast(tr!("Tempo scaduto"), body));
            }
        });
    }
    let web_context = wry::WebContext::new(Some(app.paths.root.join("editor-webview")));
    let mut ui = Ui { app, tray: None, menu: None, editor: None, info: None, update: None, web_context, start_error };

    event_loop.run(move |event, target, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => {
                ui.build_tray();
                // OS checks that may need the user (GNOME extension, permissions): off the UI thread.
                std::thread::spawn(|| {
                    for (title, body) in platform::startup_checks() {
                        post(UiEvent::Toast(title, body));
                    }
                });
                if let Some(e) = ui.start_error.clone() {
                    toast(&tr!("PadNook non è attivo"), &tr!("Impossibile avviare il server sulla porta {0}: {1}", ui.app.port(), e));
                } else if show_info {
                    ui.show_info(target);
                }
                if open_editor {
                    ui.open_editor(target);
                }
            }
            Event::UserEvent(e) => ui.on_event(e, target),
            Event::WindowEvent { window_id, event: WindowEvent::CloseRequested, .. } => {
                if ui.editor.as_ref().is_some_and(|e| e.window.id() == window_id) {
                    ui.editor = None;
                }
                if ui.info.as_ref().is_some_and(|i| i.window.id() == window_id) {
                    ui.info = None;
                }
                // While downloading the window stays: closing it would hide the result.
                if ui.update.as_ref().is_some_and(|u| u.window.id() == window_id && !u.busy) {
                    ui.update = None;
                }
            }
            _ => {}
        }
    })
}

impl Ui {
    fn build_tray(&mut self) {
        let (menu, ids) = self.build_menu();
        let (rgba, w, h) = icon_rgba(32);
        let icon = tray_icon::Icon::from_rgba(rgba, w, h).expect("tray icon");
        match TrayIconBuilder::new().with_menu(Box::new(menu)).with_menu_on_left_click(false).with_icon(icon).with_tooltip("PadNook").build() {
            Ok(t) => self.tray = Some(t),
            Err(e) => log_error!("Tray icon failed: {e}"),
        }
        self.menu = Some(ids);
        self.update_tooltip(self.app.hub.online_count());
    }

    fn build_menu(&self) -> (Menu, MenuIds) {
        let menu = Menu::new();
        let show = MenuItem::new(tr!("Mostra indirizzo e QR code…"), true, None);
        let editor = MenuItem::new(tr!("Apri editor…"), true, None);
        let devices = Submenu::new(tr!("Dispositivi associati"), true);
        let revoke = self.fill_devices(&devices);
        let autostart_label = if cfg!(windows) { tr!("Avvia con Windows") } else { tr!("Apri all'accesso") };
        let autostart = CheckMenuItem::new(autostart_label, true, platform::autostart_enabled(), None);
        let firewall = MenuItem::new(tr!("Configura firewall…"), true, None);
        let data = MenuItem::new(tr!("Apri cartella dei dati"), true, None);
        let language = Submenu::new("Lingua · Language", true);
        let current = crate::core::i18n::setting();
        let mut langs = Vec::new();
        for (code, label) in [("auto", tr!("Automatica (sistema)")), ("it", "Italiano".to_string()), ("en", "English".to_string())] {
            let item = CheckMenuItem::new(label, true, current == code, None);
            let _ = language.append(&item);
            langs.push((item, code));
        }
        let legal = MenuItem::new(tr!("Licenza e crediti…"), true, None);
        let available = self.app.updater.available();
        let update = MenuItem::new(
            available.as_ref().map(|i| tr!("Aggiorna alla versione {0}…", i.version)).unwrap_or_default(),
            true,
            None,
        );
        let check = MenuItem::new(tr!("Cerca aggiornamenti"), true, None);
        let quit = MenuItem::new(tr!("Esci"), true, None);
        let sep = PredefinedMenuItem::separator;
        let _ = menu.append_items(&[&show, &editor, &sep(), &devices, &sep(), &autostart]);
        if platform::firewall_needed() {
            let _ = menu.append(&firewall);
        }
        let _ = menu.append_items(&[&data, &sep(), &language, &legal]);
        if available.is_some() {
            let _ = menu.append(&update);
        }
        let _ = menu.append_items(&[&check, &sep(), &quit]);
        (menu, MenuIds { show, editor, devices, revoke, autostart, firewall, data, langs, legal, update, check, quit })
    }

    fn fill_devices(&self, sub: &Submenu) -> Vec<(tray_icon::menu::MenuId, String, String)> {
        while sub.remove_at(0).is_some() {}
        let list = self.app.security.devices();
        let mut ids = Vec::new();
        if list.is_empty() {
            let _ = sub.append(&MenuItem::new(tr!("Nessun dispositivo"), false, None));
        }
        let online: std::collections::HashSet<String> = list.iter().filter(|d| self.app.hub.is_online_pub(&d.id)).map(|d| d.id.clone()).collect();
        for d in list {
            let label = if online.contains(&d.id) { tr!("{0}  (connesso)", d.name) } else { d.name.clone() };
            let item = Submenu::new(label, true);
            let when = tr!(
                "Associato il {0}, ultimo accesso {1}",
                d.paired_at.with_timezone(&chrono::Local).format("%d/%m/%Y"),
                d.last_seen.with_timezone(&chrono::Local).format("%d/%m/%Y %H:%M")
            );
            let _ = item.append(&MenuItem::new(when, false, None));
            let rev = MenuItem::new(tr!("Revoca accesso…"), true, None);
            ids.push((rev.id().clone(), d.id.clone(), d.name.clone()));
            let _ = item.append(&rev);
            let _ = sub.append(&item);
        }
        ids
    }

    fn update_tooltip(&self, n: usize) {
        let text = if self.start_error.is_some() {
            tr!("PadNook – server non attivo")
        } else {
            match n {
                0 => tr!("PadNook – nessun dispositivo connesso"),
                1 => tr!("PadNook – 1 dispositivo connesso"),
                _ => tr!("PadNook – {0} dispositivi connessi", n),
            }
        };
        if let Some(t) = &self.tray {
            let _ = t.set_tooltip(Some(crate::util::truncate_chars(&text, 63)));
        }
    }

    fn rebuild_menu(&mut self) {
        let (menu, ids) = self.build_menu();
        if let Some(t) = &self.tray {
            t.set_menu(Some(Box::new(menu)));
        }
        self.menu = Some(ids);
    }

    fn on_event(&mut self, e: UiEvent, target: &EventLoopWindowTarget<UiEvent>) {
        match e {
            UiEvent::Tray(TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }) => self.open_editor(target),
            UiEvent::Tray(_) => {}
            UiEvent::Menu(m) => self.on_menu(m, target),
            UiEvent::ShowInfo => self.show_info(target),
            UiEvent::OpenEditor => self.open_editor(target),
            UiEvent::EditorScript(js) => {
                if let Some(ed) = &self.editor {
                    let _ = ed.webview.evaluate_script(&js);
                }
            }
            UiEvent::EditorBrowse { id, kind, current } => {
                if let Some(ed) = &self.editor {
                    let result = editor::browse(&ed.window, &kind, &current);
                    ed.reply(id, serde_json::json!(result));
                }
            }
            UiEvent::InfoMessage(m) => {
                let mut open_editor = false;
                if let Some(i) = &mut self.info {
                    open_editor = i.on_message(&self.app, &m);
                }
                if open_editor {
                    self.open_editor(target);
                }
            }
            UiEvent::InfoPaired => {
                if let Some(i) = &mut self.info {
                    i.render(&self.app, true, Some(tr!("Dispositivo associato. Nuovo codice generato.")));
                }
            }
            UiEvent::Connections(n) => {
                self.update_tooltip(n);
                self.rebuild_menu();
            }
            UiEvent::DevicesChanged => self.rebuild_menu(),
            UiEvent::Toast(t, b) => toast(&t, &b),
            UiEvent::Quit => {
                self.app.flush_all();
                std::process::exit(0);
            }
            UiEvent::UpdateAvailable(info) => {
                self.rebuild_menu();
                if !self.is_skipped(&info.version) {
                    self.show_update(target, info);
                }
            }
            UiEvent::UpdateFound(info) => {
                self.rebuild_menu();
                self.show_update(target, info);
            }
            UiEvent::UpdateMessage(m) => {
                let action = self.update.as_mut().map(|u| u.on_message(&m));
                match action {
                    Some(update::Action::Skip) => {
                        if let Some(u) = self.update.take() {
                            let v = u.info.version.clone();
                            self.app.config.update_settings(|s| {
                                s.insert("skippedUpdate".into(), serde_json::json!(v));
                            });
                        }
                    }
                    Some(update::Action::Later) => self.update = None,
                    Some(update::Action::Install) => self.install_update(),
                    _ => {}
                }
            }
            UiEvent::UpToDate => {
                rfd::MessageDialog::new()
                    .set_title("PadNook")
                    .set_description(tr!("Hai già l'ultima versione ({0}).", env!("CARGO_PKG_VERSION")))
                    .set_level(rfd::MessageLevel::Info)
                    .show();
            }
            UiEvent::UpdateFailed(e) => {
                if let Some(u) = self.update.as_mut().filter(|u| u.busy) {
                    u.set_error(&e);
                    return;
                }
                rfd::MessageDialog::new().set_title("PadNook").set_description(tr!("Aggiornamento non riuscito:\n{0}", e)).set_level(rfd::MessageLevel::Error).show();
            }
            UiEvent::Restart(exe, version) => {
                self.app.flush_all();
                let started = std::process::Command::new(&exe).args(["--restart", "--updated", &version]).current_dir(exe.parent().unwrap_or(std::path::Path::new("."))).spawn();
                if let Err(e) = started {
                    log_error!("Unable to start the new version: {e}");
                    return;
                }
                std::process::exit(0);
            }
        }
    }

    fn on_menu(&mut self, m: MenuEvent, target: &EventLoopWindowTarget<UiEvent>) {
        let Some(ids) = &self.menu else { return };
        let id = &m.id;
        if id == ids.show.id() {
            self.show_info(target);
        } else if id == ids.editor.id() {
            self.open_editor(target);
        } else if id == ids.autostart.id() {
            let on = ids.autostart.is_checked();
            platform::set_autostart(on);
            ids.autostart.set_checked(platform::autostart_enabled());
        } else if id == ids.firewall.id() {
            setup_firewall(self.app.port(), true);
        } else if id == ids.data.id() {
            open_url(&self.app.paths.root.to_string_lossy());
        } else if id == ids.legal.id() {
            self.show_legal();
        } else if id == ids.update.id() {
            if let Some(info) = self.app.updater.available() {
                self.show_update(target, info);
            }
        } else if id == ids.check.id() {
            let updater = self.app.updater.clone();
            crate::core::updater::spawn(async move {
                match updater.check(true).await {
                    Ok(Some(info)) => post(UiEvent::UpdateFound(info)),
                    Ok(None) => post(UiEvent::UpToDate),
                    Err(e) => post(UiEvent::UpdateFailed(e)),
                }
            });
        } else if id == ids.quit.id() {
            self.app.flush_all();
            std::process::exit(0);
        } else if let Some((_, code)) = ids.langs.iter().find(|(i, _)| i.id() == id) {
            let code = code.to_string();
            self.app.config.update_settings(|s| {
                s.insert("language".into(), serde_json::json!(code));
            });
            crate::core::i18n::init(Some(&code));
            self.rebuild_menu();
            self.update_tooltip(self.app.hub.online_count());
        } else if let Some((_, dev, name)) = ids.revoke.iter().find(|(i, _, _)| i == id).cloned() {
            let yes = rfd::MessageDialog::new()
                .set_title(tr!("PadNook – Revoca dispositivo"))
                .set_description(tr!("Revocare l'accesso a \"{0}\"?\n\nIl dispositivo verrà disconnesso e dovrà essere associato di nuovo.", name))
                .set_buttons(rfd::MessageButtons::YesNo)
                .set_level(rfd::MessageLevel::Warning)
                .show();
            if yes == rfd::MessageDialogResult::Yes {
                self.app.hub.kick_device(&dev);
                self.app.security.revoke(&dev);
            }
        }
    }

    fn show_info(&mut self, target: &EventLoopWindowTarget<UiEvent>) {
        if let Some(i) = &self.info {
            i.window.set_minimized(false);
            i.window.set_focus();
            return;
        }
        match info::InfoWindow::open(target, &mut self.web_context) {
            Ok(w) => self.info = Some(w),
            Err(e) => log_error!("Info window failed: {e}"),
        }
    }

    fn open_editor(&mut self, target: &EventLoopWindowTarget<UiEvent>) {
        if let Some(ed) = &self.editor {
            ed.window.set_minimized(false);
            ed.window.set_focus();
            return;
        }
        let port = self.app.port();
        match editor::Editor::open(target, &mut self.web_context, port) {
            Ok(ed) => self.editor = Some(ed),
            Err(e) => {
                log_error!("Editor window failed: {e}");
                rfd::MessageDialog::new()
                    .set_title("PadNook – Editor")
                    .set_description(format!(
                        "{}{}",
                        if cfg!(windows) {
                            tr!("Per la finestra dell'editor serve «Microsoft Edge WebView2 Runtime», che non risulta installato.\n\n")
                        } else {
                            tr!("Non è stato possibile aprire la finestra dell'editor.\n\n")
                        },
                        if cfg!(windows) {
                            tr!("L'editor verrà aperto nel browser. Puoi installare WebView2 dal sito Microsoft.")
                        } else if cfg!(target_os = "linux") {
                            tr!("L'editor verrà aperto nel browser. Per la finestra serve il pacchetto libwebkit2gtk-4.1.")
                        } else {
                            tr!("L'editor verrà aperto nel browser.")
                        }
                    ))
                    .set_level(rfd::MessageLevel::Info)
                    .show();
                open_url(&format!("http://localhost:{port}/"));
            }
        }
    }

    fn is_skipped(&self, version: &str) -> bool {
        self.app.config.setting("skippedUpdate").as_str() == Some(version)
    }

    fn show_update(&mut self, target: &EventLoopWindowTarget<UiEvent>, info: crate::core::updater::ReleaseInfo) {
        if let Some(u) = &self.update {
            if u.info.version == info.version || u.busy {
                u.focus();
                return;
            }
        }
        self.update = None;
        match update::UpdateWindow::open(target, &mut self.web_context, info) {
            Ok(w) => self.update = Some(w),
            Err(e) => log_error!("Update window failed: {e}"),
        }
    }

    /// "Aggiorna ora" in the update window: installs in place (Windows) or opens the release page.
    fn install_update(&mut self) {
        let Some(u) = self.update.as_mut() else { return };
        let info = u.info.clone();
        if !update::installs_in_place() {
            open_url(&info.page_url);
            self.update = None;
            return;
        }
        u.set_busy();
        #[cfg(windows)]
        crate::core::updater::spawn(async move {
            match crate::core::updater::download_and_swap(&info).await {
                Ok(exe) => post(UiEvent::Restart(exe, info.version.clone())),
                Err(e) => post(UiEvent::UpdateFailed(e)),
            }
        });
    }

    fn show_legal(&self) {
        let file = self.app.paths.root.join(tr!("Licenza e crediti.txt"));
        let text = format!(
            "PadNook {}\n\n{}\n\n{}",
            env!("CARGO_PKG_VERSION"),
            include_str!("../../LICENSE"),
            include_str!("../../assets/credits.txt")
        );
        let text = if cfg!(windows) { text.replace('\n', "\r\n") } else { text };
        if std::fs::write(&file, text).is_ok() {
            open_url(&file.to_string_lossy());
        }
    }
}

/// Asks (once, or always when forced) to create the firewall rule for incoming LAN connections.
pub fn setup_firewall(port: u16, force: bool) {
    if !platform::firewall_needed() {
        return;
    }
    let (intro, auth) = if cfg!(windows) {
        (tr!("PadNook deve aggiungere una regola a Windows Firewall per accettare le connessioni "), tr!("Windows chiederà l'autorizzazione di amministratore."))
    } else {
        (tr!("PadNook deve aggiungere una regola al firewall del sistema per accettare le connessioni "), tr!("Ti verrà chiesta la password di amministratore."))
    };
    let ok = rfd::MessageDialog::new()
        .set_title(tr!("PadNook – Firewall"))
        .set_description(format!("{}{}{}", intro, tr!("dai dispositivi della rete locale sulla porta {0}.\n\n", port), auth))
        .set_buttons(rfd::MessageButtons::OkCancel)
        .set_level(rfd::MessageLevel::Info)
        .show();
    if ok != rfd::MessageDialogResult::Ok {
        return;
    }
    std::thread::spawn(move || {
        if !platform::request_firewall_setup(port) && force {
            rfd::MessageDialog::new()
                .set_title(tr!("PadNook – Firewall"))
                .set_description(format!(
                    "{}{}",
                    tr!("La regola del firewall non è stata creata. iPhone e iPad potrebbero non riuscire a collegarsi.\n\n"),
                    tr!("Puoi riprovare dal menu dell'icona: «Configura firewall…».")
                ))
                .set_level(rfd::MessageLevel::Warning)
                .show();
        }
    });
}
