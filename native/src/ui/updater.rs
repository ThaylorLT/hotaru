//! Updates (see update.rs): the sidebar's banner, and the settings menu's Version.

use super::*;

/// The updater (update.rs): ask GitHub in the background; a newer release shows on the start
/// screen and in the settings. "Update" installs it (installed on Windows, the Linux package) or
/// opens its download page.
pub(super) fn updater(ui: &MainWindow) {
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    ui.set_can_update(crate::update::enabled());
    if !crate::update::enabled() {
        return;
    }
    let found: Arc<Mutex<Option<crate::update::Release>>> = Arc::default();
    check(ui, &found, false);
    ui.on_check_updates({
        let ui = ui.as_weak();
        let found = found.clone();
        move || {
            if let Some(ui) = ui.upgrade() {
                check(&ui, &found, true);
            }
        }
    });
    ui.on_update_now({
        let ui = ui.as_weak();
        move || {
            let (Some(release), Some(window)) = (found.lock().unwrap().clone(), ui.upgrade()) else { return };
            if !crate::update::installs_itself(&release) {
                crate::update::open_page(&release);
                window.set_update_status(format!("Opened hotaru {}'s download page in your browser.", release.version).into());
                return;
            }
            window.set_update_busy(true);
            window.set_update_status("Downloading the update…".into());
            let ui = ui.clone();
            std::thread::spawn(move || {
                let progress = {
                    let ui = ui.clone();
                    move |p: u8| {
                        let _ = ui.upgrade_in_event_loop(move |ui| {
                            ui.set_update_status(format!("Downloading the update… {p}%").into())
                        });
                    }
                };
                match crate::update::install(&release, progress, true) {
                    // Windows: the installer takes it from here, and opens hotaru again when it's
                    // done; Linux: the new version is already starting
                    Ok(()) => std::process::exit(0),
                    Err(e) => {
                        let text = format!("Update failed: {e:#}");
                        let _ = ui.upgrade_in_event_loop(move |ui| {
                            ui.set_update_busy(false);
                            ui.set_update_status(text.into());
                        });
                    }
                }
            });
        }
    });
}

/// Ask GitHub for the latest release (in the background). On start this is quiet; from the
/// settings' "Check for updates", it says what it found.
fn check(ui: &MainWindow, found: &Arc<Mutex<Option<crate::update::Release>>>, asked: bool) {
    if asked {
        ui.set_update_check("Checking…".into());
    }
    let ui = ui.as_weak();
    let found = found.clone();
    std::thread::spawn(move || {
        let result = crate::update::check();
        let _ = ui.upgrade_in_event_loop(move |ui| match result {
            Ok(Some(release)) => {
                ui.set_update_version(release.version.clone().into());
                ui.set_update_check("".into());
                *found.lock().unwrap() = Some(release);
            }
            Ok(None) => ui.set_update_check(if asked { "You're up to date." } else { "" }.into()),
            Err(e) => {
                eprintln!("update check: {e:#}");
                // say why (rate limited, no network…), so a screenshot tells what went wrong
                let text = if asked { format!("Couldn't check: {e:#}") } else { String::new() };
                ui.set_update_check(text.into());
            }
        });
    });
}
