//! Per-user installation on Windows (no admin rights): %LOCALAPPDATA%\Programs\PadNook-rs with
//! PadNook.exe and WebView2Loader.dll, a Start menu shortcut and an entry in Settings → Apps.
//! The same exe installs, runs and uninstalls (PadNook.exe --uninstall).

#[cfg(windows)]
pub use imp::*;

#[cfg(not(windows))]
pub fn is_installed_copy() -> bool {
    false
}

#[cfg(windows)]
mod imp {
    use crate::{log_error, log_info, tr};
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::*;
    use windows::core::PCWSTR;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const UNINSTALL_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\PadNook-rs";
    const SETTINGS_KEY: &str = "Software\\PadNook-rs";
    pub const FILES: [&str; 2] = ["PadNook.exe", "WebView2Loader.dll"];

    pub fn install_dir() -> PathBuf {
        dirs::data_local_dir().unwrap_or_default().join("Programs").join("PadNook-rs")
    }

    pub fn installed_exe() -> PathBuf {
        install_dir().join("PadNook.exe")
    }

    fn current_exe() -> PathBuf {
        std::env::current_exe().unwrap_or_default()
    }

    fn shortcut_path() -> PathBuf {
        dirs::data_dir().unwrap_or_default().join("Microsoft\\Windows\\Start Menu\\Programs\\PadNook (Rust).lnk")
    }

    fn same_path(a: &Path, b: &Path) -> bool {
        let n = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_lowercase();
        n(a) == n(b)
    }

    /// This copy runs from the install folder.
    pub fn is_installed_copy() -> bool {
        is_running_installed()
    }

    pub fn is_running_installed() -> bool {
        same_path(&current_exe(), &installed_exe())
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn reg_set(key: &str, name: &str, value: &str) {
        let (k, n, v) = (wide(key), wide(name), wide(value));
        let r = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), REG_SZ.0, Some(v.as_ptr() as *const _), (v.len() * 2) as u32) };
        if r != ERROR_SUCCESS {
            log_error!("Registry write {key}\\{name} failed: {}", r.0);
        }
    }

    fn reg_set_dword(key: &str, name: &str, value: u32) {
        let (k, n) = (wide(key), wide(name));
        unsafe {
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), REG_DWORD.0, Some(&value as *const u32 as *const _), 4);
        }
    }

    fn reg_get(key: &str, name: &str) -> Option<String> {
        let (k, n) = (wide(key), wide(name));
        let mut buf = vec![0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)) };
        if r != ERROR_SUCCESS {
            return None;
        }
        let len = buf.iter().position(|c| *c == 0).unwrap_or(0);
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    fn reg_delete_tree(key: &str) {
        let k = wide(key);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()));
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()));
        }
    }

    // ---- Install ------------------------------------------------------------------------------

    pub enum Prompt {
        Installed,
        RunPortable,
        Cancel,
    }

    /// Shown when the exe is started from outside the install folder (e.g. Downloads).
    /// setup: started by PadNook-Setup.exe from a temporary folder (no "run without installing").
    pub fn prompt_install(setup: bool) -> Prompt {
        let me = current_exe().to_string_lossy().to_string();
        if !setup && reg_get(SETTINGS_KEY, "SkipInstallPrompt").is_some_and(|s| s.eq_ignore_ascii_case(&me)) {
            return Prompt::RunPortable;
        }
        if let Some(choice) = crate::ui::install::run(
            crate::ui::install::Texts {
                installed_version: installed_exe().is_file().then(|| reg_get(UNINSTALL_KEY, "DisplayVersion").unwrap_or_default()),
                folder: install_dir().display().to_string(),
                setup,
            },
            install_files,
        ) {
            return match choice {
                crate::ui::install::Choice::Installed => Prompt::Installed,
                crate::ui::install::Choice::Portable => {
                    // Whoever runs this copy without installing it wants it that way: don't ask again.
                    reg_set(SETTINGS_KEY, "SkipInstallPrompt", &me);
                    Prompt::RunPortable
                }
                crate::ui::install::Choice::Cancel => Prompt::Cancel,
            };
        }
        // No WebView2: a plain dialog.
        let update = installed_exe().is_file();
        let heading = if update {
            tr!("PadNook è già installato: vuoi sostituirlo con questa versione ({0})?", env!("CARGO_PKG_VERSION"))
        } else {
            tr!("Installare PadNook su questo PC?")
        };
        let text = format!(
            "{}\n\n{}{}{}{}{}",
            heading,
            tr!("PadNook verrà copiato in:\n{0}\n\n", install_dir().display()),
            tr!("Verranno creati il collegamento nel menu Start e la voce in Impostazioni → App (per disinstallarlo), "),
            tr!("e si avvierà con Windows. Non servono permessi di amministratore.\n\n"),
            tr!("Gli aggiornamenti verranno cercati automaticamente su GitHub.\n"),
            tr!("Tasti, impostazioni e dispositivi associati restano quelli che hai già."),
        );
        // Plain Yes / No / Cancel: Windows shows them in its own language, and custom labels are not
        // available without the common controls v6 manifest. The text says what each one does.
        let text = format!("{text}\n\n{}", tr!("Sì: installa · No: avvia senza installare · Annulla: esci"));
        let r = rfd::MessageDialog::new()
            .set_title("PadNook")
            .set_description(text)
            .set_level(rfd::MessageLevel::Info)
            .set_buttons(rfd::MessageButtons::YesNoCancel)
            .show();
        match r {
            rfd::MessageDialogResult::Yes => {
                if install_now(true) {
                    Prompt::Installed
                } else {
                    Prompt::Cancel
                }
            }
            rfd::MessageDialogResult::No => {
                let again = rfd::MessageDialog::new()
                    .set_title("PadNook")
                    .set_description(tr!("Chiedere di nuovo di installare quando avvii questa copia?"))
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show();
                if again == rfd::MessageDialogResult::No {
                    reg_set(SETTINGS_KEY, "SkipInstallPrompt", &me);
                }
                Prompt::RunPortable
            }
            _ => Prompt::Cancel,
        }
    }

    /// Copies this exe (and its DLL) into the install folder, registers it and starts the installed copy.
    pub fn install_now(interactive: bool) -> bool {
        match install_files() {
            Ok(()) => true,
            Err(e) => {
                if interactive {
                    rfd::MessageDialog::new()
                        .set_title("PadNook")
                        .set_description(tr!("Installazione non riuscita:\n{0}", e))
                        .set_level(rfd::MessageLevel::Error)
                        .show();
                }
                false
            }
        }
    }

    /// Copies, registers and starts the installed copy.
    pub fn install_files() -> Result<(), String> {
        let r = (|| -> Result<(), String> {
            stop_other_instances();
            let dir = install_dir();
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let src_dir = current_exe().parent().map(Path::to_path_buf).unwrap_or_default();
            copy_with_retry(&current_exe(), &dir.join(FILES[0]))?;
            let dll = src_dir.join(FILES[1]);
            if dll.is_file() {
                copy_with_retry(&dll, &dir.join(FILES[1]))?;
            } else if !LOADER.is_empty() {
                // PadNook.exe (or PadNook-Setup.exe) downloaded alone: the dll comes from inside the exe.
                std::fs::write(dir.join(FILES[1]), LOADER).map_err(|e| e.to_string())?;
            }
            register();
            log_info!("Installed to {}", dir.display());
            Command::new(installed_exe()).arg("--installed").current_dir(&dir).spawn().map_err(|e| e.to_string())?;
            Ok(())
        })();
        if let Err(e) = &r {
            log_error!("Install failed: {e}");
        }
        r
    }

    fn copy_with_retry(from: &Path, to: &Path) -> Result<(), String> {
        if same_path(from, to) {
            return Ok(());
        }
        for i in 0.. {
            match std::fs::copy(from, to) {
                Ok(_) => return Ok(()),
                Err(_) if i < 20 => std::thread::sleep(Duration::from_millis(250)), // the old exe may still be closing
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(())
    }

    /// Start menu shortcut + Settings → Apps entry (refreshed at every start of the installed copy).
    pub fn register() {
        let exe = installed_exe();
        let exe_s = exe.to_string_lossy().to_string();
        reg_set(UNINSTALL_KEY, "DisplayName", "PadNook (Rust)");
        reg_set(UNINSTALL_KEY, "DisplayVersion", env!("CARGO_PKG_VERSION"));
        reg_set(UNINSTALL_KEY, "Publisher", "AgaresFX");
        reg_set(UNINSTALL_KEY, "DisplayIcon", &format!("{exe_s},0"));
        reg_set(UNINSTALL_KEY, "InstallLocation", &install_dir().to_string_lossy());
        reg_set(UNINSTALL_KEY, "UninstallString", &format!("\"{exe_s}\" --uninstall"));
        reg_set(UNINSTALL_KEY, "URLInfoAbout", &format!("https://github.com/{}", crate::core::updater::REPO));
        reg_set_dword(UNINSTALL_KEY, "NoModify", 1);
        reg_set_dword(UNINSTALL_KEY, "NoRepair", 1);
        let kb = FILES.iter().filter_map(|f| std::fs::metadata(install_dir().join(f)).ok()).map(|m| m.len() / 1024).sum::<u64>();
        reg_set_dword(UNINSTALL_KEY, "EstimatedSize", kb as u32);
        create_shortcut(&shortcut_path(), &exe);
    }

    fn create_shortcut(lnk: &Path, target: &Path) {
        let script = "$s = (New-Object -ComObject WScript.Shell).CreateShortcut($env:PN_LNK); $s.TargetPath = $env:PN_TARGET; \
                      $s.WorkingDirectory = $env:PN_DIR; $s.IconLocation = \"$($env:PN_TARGET),0\"; $s.Description = $env:PN_DESC; $s.Save()";
        let r = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
            .env("PN_LNK", lnk)
            .env("PN_TARGET", target)
            .env("PN_DIR", target.parent().unwrap_or(Path::new("")))
            .env("PN_DESC", tr!("PadNook – pannello di tasti per il PC"))
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        if !r.is_ok_and(|s| s.success()) {
            log_error!("Unable to create the Start menu shortcut");
        }
    }

    // ---- Uninstall ----------------------------------------------------------------------------

    /// quiet: no questions, keeps the data, skips the firewall (needs admin) and the final message.
    pub fn uninstall(quiet: bool) -> i32 {
        if !quiet {
            let yes = rfd::MessageDialog::new()
                .set_title("PadNook")
                .set_description(format!(
                    "{}\n\n{}{}",
                    tr!("Disinstallare PadNook?"),
                    tr!("Vengono rimossi il programma, il collegamento nel menu Start, l'avvio automatico e la regola del firewall "),
                    tr!("(Windows chiederà l'autorizzazione di amministratore).")
                ))
                .set_level(rfd::MessageLevel::Warning)
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if yes != rfd::MessageDialogResult::Yes {
                return 1;
            }
        }
        let delete_data = !quiet
            && rfd::MessageDialog::new()
                .set_title("PadNook")
                .set_description(tr!("Eliminare anche tasti, impostazioni, immagini e plugin?"))
                .set_level(rfd::MessageLevel::Warning)
                .set_buttons(rfd::MessageButtons::YesNo)
                .show()
                == rfd::MessageDialogResult::Yes;

        stop_other_instances();
        crate::platform::set_autostart(false);
        let _ = std::fs::remove_file(shortcut_path());
        reg_delete_tree(UNINSTALL_KEY);
        reg_delete_tree(SETTINGS_KEY);
        if !quiet {
            crate::platform::request_firewall_removal();
        }
        if delete_data {
            if let Err(e) = std::fs::remove_dir_all(crate::core::paths::AppPaths::data_root()) {
                rfd::MessageDialog::new().set_title("PadNook").set_description(tr!("Alcuni dati non sono stati eliminati:\n{0}", e)).show();
            }
        }
        // A running exe cannot delete itself: a hidden cmd removes the folder once this process has exited.
        let dir = install_dir();
        let _ = Command::new("cmd.exe")
            .raw_arg(format!("/c ping 127.0.0.1 -n 3 > nul & rmdir /s /q \"{}\"", dir.display()))
            .current_dir(std::env::temp_dir())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
        if !quiet {
            rfd::MessageDialog::new().set_title("PadNook").set_description(tr!("PadNook è stato disinstallato.")).set_level(rfd::MessageLevel::Info).show();
        }
        0
    }

    // ---- Helpers ------------------------------------------------------------------------------

    /// Asks the running PadNook to exit, then waits for it.
    pub fn stop_other_instances() {
        crate::platform::request_exit_of_other_instance();
        let me = std::process::id();
        for _ in 0..40 {
            if !other_padnook_running(me) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn other_padnook_running(me: u32) -> bool {
        let out = Command::new("tasklist")
            .args(["/FI", "IMAGENAME eq PadNook.exe", "/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let Ok(out) = out else { return false };
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines().filter_map(|l| l.split(',').nth(1)).map(|p| p.trim_matches('"').parse::<u32>().unwrap_or(0)).any(|pid| pid != 0 && pid != me && is_installed_process(pid))
    }

    /// Only the Rust edition counts (the C# PadNook has the same exe name in another folder).
    fn is_installed_process(pid: u32) -> bool {
        crate::platform::process_path(pid).is_some_and(|p| same_path(Path::new(&p), &installed_exe()))
    }

    /// WebView2Loader.dll, carried inside the exe (see build.rs).
    const LOADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/WebView2Loader.dll"));

    /// The dll is delay-loaded: when it is not next to the exe (PadNook.exe downloaded alone), the copy
    /// inside the exe is written to the temp folder and loaded from there before any window opens.
    pub fn ensure_webview_loader() {
        let beside = current_exe().with_file_name(FILES[1]);
        if beside.is_file() || LOADER.is_empty() {
            return;
        }
        let dir = std::env::temp_dir().join("PadNook-rs-runtime");
        let path = dir.join(FILES[1]);
        if std::fs::metadata(&path).map(|m| m.len() as usize).ok() != Some(LOADER.len()) {
            let _ = std::fs::create_dir_all(&dir);
            if let Err(e) = std::fs::write(&path, LOADER) {
                log_error!("Unable to write {}: {e}", path.display());
                return;
            }
        }
        let w = wide(&path.to_string_lossy());
        unsafe {
            let _ = windows::Win32::System::LibraryLoader::LoadLibraryW(PCWSTR(w.as_ptr()));
        }
    }

    /// Removes what the 2.1.0 setup left in the temp folder (once it has exited).
    pub fn cleanup_setup_files() {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(10));
            for name in ["PadNook-rs-setup-files", "PadNook-rs-setup"] {
                let dir = std::env::temp_dir().join(name);
                if dir.exists() {
                    let _ = std::fs::remove_dir_all(&dir);
                }
            }
        });
    }

    /// Removes the .old files left by the previous update.
    pub fn cleanup_after_update() {
        let dir = current_exe().parent().map(Path::to_path_buf).unwrap_or_default();
        for f in FILES {
            let old = dir.join(format!("{f}.old"));
            for _ in 0..10 {
                if !old.exists() || std::fs::remove_file(&old).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            let _ = std::fs::remove_file(dir.join(format!("{f}.new")));
        }
    }
}
