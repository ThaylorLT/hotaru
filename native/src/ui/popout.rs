//! Pop-outs: a tile (someone's screen or camera) in a small window of its own that stays on top
//! of other windows, so you can keep watching while you use other apps. The frames keep going to
//! the tile too; closing the window (or the tile going away) ends it.

use super::*;

impl View {
    pub(super) fn pop_out(&mut self, id: &str, view: &Rc<RefCell<View>>) {
        if let Some(window) = self.popouts.get(id) {
            let _ = window.show(); // already out: bring it back up
            return;
        }
        let Some(tile) = self.tiles.iter().find(|t| t.id == id) else { return };
        let Ok(window) = PopOutWindow::new() else { return };
        window.set_label(tile.name.clone());
        window.set_frame(tile.frame.clone());
        window.set_has_frame(tile.has_frame);
        window.set_aspect(tile.aspect);
        window.window().on_close_requested({
            let (view, id) = (view.clone(), id.to_string());
            move || {
                // dropped a moment later, not while its own callback runs
                let view = view.clone();
                let id = id.clone();
                slint::Timer::single_shot(Duration::ZERO, move || {
                    view.borrow_mut().popouts.remove(&id);
                });
                slint::CloseRequestResponse::HideWindow
            }
        });
        if window.show().is_err() {
            return;
        }
        use slint::winit_030::{WinitWindowAccessor, winit::window::WindowLevel};
        window.window().with_winit_window(|w| w.set_window_level(WindowLevel::AlwaysOnTop));
        self.popouts.insert(id.to_string(), window);
    }

    /// A new frame for a tile: its pop-out shows it too.
    pub(super) fn popout_frame(&self, id: &str, image: &slint::Image, aspect: f32) {
        if let Some(window) = self.popouts.get(id) {
            window.set_frame(image.clone());
            window.set_has_frame(true);
            window.set_aspect(aspect);
        }
    }

    pub(super) fn close_popout(&mut self, id: &str) {
        if let Some(window) = self.popouts.remove(id) {
            let _ = window.hide();
        }
    }

    pub(super) fn close_popouts(&mut self) {
        for (_, window) in self.popouts.drain() {
            let _ = window.hide();
        }
    }
}
