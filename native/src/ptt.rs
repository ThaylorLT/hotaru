//! Push-to-talk's key: which one (the settings menu picks it, saved by name), and noticing it
//! while other apps have focus.
//!
//! Windows: the key's state is polled (works for any key and the mouse's side buttons, games
//! included). Linux: the desktop's global-shortcuts portal; the desktop decides the key (KDE and
//! GNOME ask, Hyprland: `bind = , F13, global, :push-to-talk` or similar, see `hyprctl
//! globalshortcuts`). Everywhere: the key also works while our window has focus.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Held according to the window, and according to the system (Windows / the portal).
static IN_WINDOW: AtomicBool = AtomicBool::new(false);
static GLOBAL: AtomicBool = AtomicBool::new(false);
/// The key, by name ("" = none picked yet).
static KEY: Mutex<String> = Mutex::new(String::new());

fn update() {
    crate::voice::set_talking(IN_WINDOW.load(Ordering::Relaxed) || GLOBAL.load(Ordering::Relaxed));
}

/// What the settings menu shows for a key name.
pub fn label(key: &str) -> String {
    match key {
        "" => "Not set".into(),
        "Mouse4" => "Mouse button 4".into(),
        "Mouse5" => "Mouse button 5".into(),
        k => k.into(),
    }
}

/// A key from the window (a Slint key event's text) as a name we save, or None for keys that
/// can't be push-to-talk (Escape cancels picking).
pub fn key_name(text: &str) -> Option<String> {
    use slint::platform::Key;
    let mut chars = text.chars();
    let (c, rest) = (chars.next()?, chars.next());
    if rest.is_some() {
        return None;
    }
    let named: &[(Key, &str)] = &[
        (Key::Space, "Space"),
        (Key::Tab, "Tab"),
        (Key::CapsLock, "CapsLock"),
        (Key::Shift, "Shift"),
        (Key::ShiftR, "Shift"),
        (Key::Control, "Ctrl"),
        (Key::ControlR, "Ctrl"),
        (Key::Alt, "Alt"),
        (Key::AltGr, "Alt"),
        (Key::Insert, "Insert"),
        (Key::Delete, "Delete"),
        (Key::Home, "Home"),
        (Key::End, "End"),
        (Key::PageUp, "PageUp"),
        (Key::PageDown, "PageDown"),
        (Key::Pause, "Pause"),
        (Key::ScrollLock, "ScrollLock"),
        (Key::LeftArrow, "Left"),
        (Key::RightArrow, "Right"),
        (Key::UpArrow, "Up"),
        (Key::DownArrow, "Down"),
    ];
    if let Some((_, name)) = named.iter().find(|(k, _)| char::from(*k) == c) {
        return Some(name.to_string());
    }
    let functions = [
        Key::F1, Key::F2, Key::F3, Key::F4, Key::F5, Key::F6, Key::F7, Key::F8, Key::F9, Key::F10, Key::F11, Key::F12,
        Key::F13, Key::F14, Key::F15, Key::F16, Key::F17, Key::F18, Key::F19, Key::F20, Key::F21, Key::F22, Key::F23, Key::F24,
    ];
    if let Some(i) = functions.iter().position(|k| char::from(*k) == c) {
        return Some(format!("F{}", i + 1));
    }
    match c {
        'a'..='z' | 'A'..='Z' | '0'..='9' => Some(c.to_ascii_uppercase().to_string()),
        '`' | '~' => Some("`".into()),
        _ => None,
    }
}

/// Where the portal's listening runs (Linux): the window's runtime.
static RUNTIME: std::sync::OnceLock<tokio::runtime::Handle> = std::sync::OnceLock::new();

pub fn init(runtime: tokio::runtime::Handle) {
    let _ = RUNTIME.set(runtime);
}

/// The key to listen for (the settings, with push-to-talk on), and from now on: the system-wide
/// watch starts once.
pub fn watch(key: &str) {
    *KEY.lock().unwrap() = key.to_string();
    static STARTED: AtomicBool = AtomicBool::new(false);
    // (Linux: a later key change doesn't reach the portal, the desktop owns the shortcut)
    if key.is_empty() || STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    #[cfg(target_os = "windows")]
    std::thread::spawn(windows::poll);
    #[cfg(target_os = "linux")]
    if let Some(runtime) = RUNTIME.get() {
        runtime.spawn(async {
            if let Err(e) = linux::listen().await {
                eprintln!("[voice] push-to-talk only works while hotaru has focus: no global shortcut ({e})");
            }
        });
    }
}

/// The window saw a key go down or up: whether it's push-to-talk's. (Windows: the polling sees
/// it already.)
pub fn window_key(text: &str, down: bool) {
    if cfg!(target_os = "windows") {
        return;
    }
    let key = KEY.lock().unwrap().clone();
    if key.is_empty() || key_name(text).as_deref() != Some(key.as_str()) {
        return;
    }
    IN_WINDOW.store(down, Ordering::Relaxed);
    update();
}

#[cfg(target_os = "windows")]
mod windows {
    use super::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

    /// The Windows virtual-key code for a key name.
    pub fn virtual_key(name: &str) -> Option<i32> {
        let b = name.as_bytes();
        Some(match name {
            _ if b.len() == 1 && (b[0].is_ascii_uppercase() || b[0].is_ascii_digit()) => b[0] as i32,
            "Mouse4" => 0x05,
            "Mouse5" => 0x06,
            "Space" => 0x20,
            "Tab" => 0x09,
            "CapsLock" => 0x14,
            "Shift" => 0x10,
            "Ctrl" => 0x11,
            "Alt" => 0x12,
            "Insert" => 0x2D,
            "Delete" => 0x2E,
            "Home" => 0x24,
            "End" => 0x23,
            "PageUp" => 0x21,
            "PageDown" => 0x22,
            "Pause" => 0x13,
            "ScrollLock" => 0x91,
            "Left" => 0x25,
            "Up" => 0x26,
            "Right" => 0x27,
            "Down" => 0x28,
            "`" => 0xC0,
            f if f.starts_with('F') => {
                let n: i32 = f[1..].parse().ok().filter(|n| (1..=24).contains(n))?;
                0x70 + n - 1
            }
            _ => return None,
        })
    }

    /// Every 10 ms while push-to-talk is on: is the key down? (Any app in front, games too.)
    pub fn poll() {
        let mut was = false;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(10));
            let vk = virtual_key(&KEY.lock().unwrap());
            // SAFETY: GetAsyncKeyState only reads the key's state.
            let down = vk.is_some_and(|vk| unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000 != 0);
            if down != was {
                was = down;
                GLOBAL.store(down, Ordering::Relaxed);
                update();
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut};
    use futures_util::StreamExt;

    /// One shortcut, "push-to-talk", bound through the portal; held while it's activated.
    pub async fn listen() -> ashpd::Result<()> {
        // so the desktop knows it's hotaru (hotaru.desktop) and remembers the key
        let _ = ashpd::register_host_app("hotaru".parse().expect("valid app id")).await;
        let portal = GlobalShortcuts::new().await?;
        let session = portal.create_session(Default::default()).await?;
        let key = KEY.lock().unwrap().clone();
        let trigger = (!key.starts_with("Mouse")).then(|| key.clone());
        let shortcut = NewShortcut::new("push-to-talk", "Push to talk").preferred_trigger(trigger.as_deref());
        portal.bind_shortcuts(&session, &[shortcut], None, BindShortcutsOptions::default()).await?.response()?;
        let mut activated = portal.receive_activated().await?;
        let mut deactivated = portal.receive_deactivated().await?;
        loop {
            tokio::select! {
                Some(a) = activated.next() => if a.shortcut_id() == "push-to-talk" {
                    GLOBAL.store(true, Ordering::Relaxed);
                    update();
                },
                Some(d) = deactivated.next() => if d.shortcut_id() == "push-to-talk" {
                    GLOBAL.store(false, Ordering::Relaxed);
                    update();
                },
                else => break,
            }
        }
        let _ = session;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names() {
        assert_eq!(key_name("v").as_deref(), Some("V"));
        assert_eq!(key_name("4").as_deref(), Some("4"));
        assert_eq!(key_name(&char::from(slint::platform::Key::F13).to_string()).as_deref(), Some("F13"));
        assert_eq!(key_name(&char::from(slint::platform::Key::CapsLock).to_string()).as_deref(), Some("CapsLock"));
        assert_eq!(key_name(&char::from(slint::platform::Key::Escape).to_string()), None, "Escape cancels");
        assert_eq!(key_name("ç"), None);
        assert_eq!(label(""), "Not set");
    }
}
