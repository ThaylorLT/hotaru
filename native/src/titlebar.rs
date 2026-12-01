//! Windows: our own title bar (the system one is white and doesn't match the app). The window
//! has no frame; app.slint draws the bar, and here it moves, resizes, minimizes, maximizes and
//! closes the window through winit.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::ComponentHandle;
use slint::winit_030::winit::window::ResizeDirection;
use slint::winit_030::WinitWindowAccessor;

use crate::ui::MainWindow;

/// Before the window exists: no frame, but keep the shadow around it.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn select_backend() -> anyhow::Result<()> {
    slint::BackendSelector::new()
        .with_winit_window_attributes_hook(|attrs| {
            #[cfg(target_os = "windows")]
            let attrs = {
                use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
                attrs.with_undecorated_shadow(true)
            };
            attrs.with_decorations(false)
        })
        .select()?;
    Ok(())
}

/// `close` runs what the system close button would (leave the room), then hides the window.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn attach(ui: &MainWindow, close: impl Fn() + 'static) {
    ui.set_custom_frame(true);

    let last_press = Rc::new(Cell::new(None::<Instant>));
    ui.on_drag_window({
        let ui = ui.as_weak();
        move || {
            let Some(ui) = ui.upgrade() else { return };
            // a second press soon after the first is a double click: maximize / restore
            let now = Instant::now();
            if last_press.replace(Some(now)).is_some_and(|t| now - t < Duration::from_millis(400)) {
                last_press.set(None);
                toggle_maximized(&ui);
                return;
            }
            ui.window().with_winit_window(|w| {
                let _ = w.drag_window();
            });
        }
    });
    ui.on_minimize({
        let ui = ui.as_weak();
        move || {
            if let Some(ui) = ui.upgrade() {
                ui.window().set_minimized(true);
            }
        }
    });
    ui.on_toggle_maximize({
        let ui = ui.as_weak();
        move || {
            if let Some(ui) = ui.upgrade() {
                toggle_maximized(&ui);
            }
        }
    });
    ui.on_close_window({
        let ui = ui.as_weak();
        move || {
            close();
            if let Some(ui) = ui.upgrade() {
                let _ = ui.hide();
            }
        }
    });
    ui.on_resize_window({
        let ui = ui.as_weak();
        move |edge| {
            let dir = match edge.as_str() {
                "n" => ResizeDirection::North,
                "s" => ResizeDirection::South,
                "e" => ResizeDirection::East,
                "w" => ResizeDirection::West,
                "ne" => ResizeDirection::NorthEast,
                "nw" => ResizeDirection::NorthWest,
                "se" => ResizeDirection::SouthEast,
                _ => ResizeDirection::SouthWest,
            };
            if let Some(ui) = ui.upgrade() {
                ui.window().with_winit_window(|w| {
                    let _ = w.drag_resize_window(dir);
                });
            }
        }
    });
    // the maximize/restore button follows Windows maximizing too (Win+Up, snapping): ui.rs's
    // window_events, since a window has one winit event hook
}

fn toggle_maximized(ui: &MainWindow) {
    let max = !ui.window().is_maximized();
    ui.window().set_maximized(max);
    ui.set_is_maximized(max);
}

/// Aero: the blurred desktop behind the window's see-through parts (Windows' acrylic, or the
/// older blur where there's no acrylic). Linux compositors blur see-through windows themselves
/// (Hyprland does by default), so there it's nothing to do.
///
/// Windows 11 draws its backdrop only in the window's frame, and ours has none: extending the
/// frame over the whole window ("sheet of glass") lets it show behind everything we draw.
#[cfg(target_os = "windows")]
pub fn set_glass(ui: &MainWindow, on: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea;
    use windows_sys::Win32::UI::Controls::MARGINS;

    let done = ui.window().with_winit_window(|w| {
        let Ok(handle) = w.window_handle() else { return "no window handle".to_string() };
        let RawWindowHandle::Win32(h) = handle.as_raw() else { return "not a Win32 window".to_string() };
        let hwnd = h.hwnd.get() as windows_sys::Win32::Foundation::HWND;
        let m = if on { -1 } else { 0 };
        let margins = MARGINS { cxLeftWidth: m, cxRightWidth: m, cyTopHeight: m, cyBottomHeight: m };
        let extended = unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) };
        let effect = if on {
            match window_vibrancy::apply_acrylic(w, Some((200, 230, 250, 40))) {
                Ok(()) => "acrylic".to_string(),
                Err(_) => match window_vibrancy::apply_blur(w, Some((200, 230, 250, 40))) {
                    Ok(()) => "blur".to_string(),
                    Err(e) => format!("none ({e:?})"),
                },
            }
        } else {
            let _ = window_vibrancy::clear_acrylic(w);
            let _ = window_vibrancy::clear_blur(w);
            "off".to_string()
        };
        format!("{effect}, frame extended: {}", extended >= 0)
    });
    if std::env::var_os("HOTARU_DEBUG").is_some() {
        eprintln!("[debug] glass: {}", done.unwrap_or_else(|| "the window isn't open yet".into()));
    }
}

#[cfg(not(target_os = "windows"))]
pub fn set_glass(_ui: &MainWindow, _on: bool) {}
