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

/// Aero: the blurred desktop behind the window's see-through parts (Windows' acrylic; where that
/// isn't there, the plain blur). Linux compositors blur see-through windows themselves
/// (Hyprland does by default), so there it's nothing to do.
#[cfg(target_os = "windows")]
pub fn set_glass(ui: &MainWindow, on: bool) {
    let _ = ui.window().with_winit_window(|w| {
        if on {
            if window_vibrancy::apply_acrylic(w, Some((200, 230, 250, 40))).is_err() {
                let _ = window_vibrancy::apply_blur(w, Some((200, 230, 250, 40)));
            }
        } else {
            let _ = window_vibrancy::clear_acrylic(w);
            let _ = window_vibrancy::clear_blur(w);
        }
    });
}

#[cfg(not(target_os = "windows"))]
pub fn set_glass(_ui: &MainWindow, _on: bool) {}
