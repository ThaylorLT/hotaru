//! The start screen's update banner (see update.rs).

use super::*;

/// The updater (update.rs): ask GitHub in the background; a newer release shows on the start
/// screen. "Update" installs it (installed on Windows) or opens its download page.
pub(super) fn updater(ui: &MainWindow) {
    if !crate::update::enabled() {
        return;
    }
    let found: Arc<Mutex<Option<crate::update::Release>>> = Arc::default();
    std::thread::spawn({
        let ui = ui.as_weak();
        let found = found.clone();
        move || match crate::update::check() {
            Ok(Some(release)) => {
                let version = release.version.clone();
                *found.lock().unwrap() = Some(release);
                let _ = ui.upgrade_in_event_loop(move |ui| ui.set_update_version(version.into()));
            }
            Ok(None) => {}
            Err(e) => eprintln!("update check: {e:#}"),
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
