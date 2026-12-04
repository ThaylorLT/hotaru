//! The chat: messages and how they're grouped, pictures and GIFs, file cards, who is typing, and
//! getting attention for new messages while the window is behind others.

use super::*;

impl View {
    pub(super) fn add_chat(&mut self, msg: ChatMsg, mine: bool) {
        if let Some(thumb) = msg.file.as_ref().and_then(|f| f.thumb.as_deref()).and_then(crate::preview::decode_thumb) {
            self.thumbs.insert(msg.id.clone(), thumb);
        }
        let me = mine || msg.name == self.my_name;
        let own_file = mine && msg.file.is_some();
        if !me {
            if self.typing.remove(&msg.name).is_some() {
                self.show_typing();
            }
            // new (not history from before we came), and we're looking elsewhere
            if !self.focused && msg.ts > now_ms() - 60_000 {
                if self.settings.message_sound {
                    crate::attention::chime();
                }
                if !self.unread {
                    self.unread = true;
                    if let Some(ui) = self.ui.upgrade() {
                        crate::attention::set_unread_dot(ui.window(), true);
                    }
                }
            }
        }
        self.insert_chat(ChatEntry { ts: msg.ts, name: msg.name, text: msg.text, me, sys: false, id: msg.id, file: msg.file, own_file, reply: msg.reply });
    }

    /// The window came to the front or went behind others.
    pub(super) fn window_focused(&mut self, focused: bool) {
        self.focused = focused;
        if !focused && !self.ptt_global.is_available() {
            self.set_ptt(false);
        }
        if focused && self.unread {
            self.unread = false;
            if let Some(ui) = self.ui.upgrade() {
                crate::attention::set_unread_dot(ui.window(), false);
            }
        }
    }

    /// "Dani is typing", cleared 5 seconds after they last said so.
    pub(super) fn show_typing(&mut self) {
        let now = Instant::now();
        self.typing.retain(|_, until| *until > now);
        let mut names: Vec<&str> = self.typing.keys().map(String::as_str).collect();
        names.sort_unstable();
        if let Some(ui) = self.ui.upgrade() {
            ui.set_typing(typing_text(&names).into());
        }
        if self.typing.is_empty() {
            self.typing_timer.stop();
        } else if !self.typing_timer.running() {
            self.typing_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), || with_view(|v| v.show_typing()));
        }
    }

    /// Keep the log sorted by time (history arrives out of order) and the grouping right.
    /// The Reply button on a message: the bar above the message box says what we're answering.
    pub(super) fn reply_to(&mut self, id: &str) {
        let Some(e) = self.chat.iter().find(|e| e.id == id && !e.sys) else { return };
        let text = match &e.file {
            Some(f) => format!("📎 {}", f.name),
            None => e.text.clone(),
        };
        let reply = crate::events::Reply { id: e.id.clone(), name: e.name.clone(), text: text.chars().take(100).collect() };
        if let Some(ui) = self.ui.upgrade() {
            ui.set_replying_name(reply.name.clone().into());
            ui.set_replying_text(reply.text.replace('\n', " ").into());
        }
        self.replying = Some(reply);
    }

    /// Done answering (sent, ✕ or Esc): the bar goes.
    pub(super) fn take_reply(&mut self) -> Option<crate::events::Reply> {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_replying_name("".into());
            ui.set_replying_text("".into());
        }
        self.replying.take()
    }

    /// A reply's quote was clicked: scroll to the message it answers and light it up a moment
    /// (if it's still in the history).
    pub(super) fn jump_to(&mut self, id: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        if !self.chat.iter().any(|e| e.id == id) {
            return;
        }
        ui.set_jump_id("".into());
        ui.set_jump_id(id.into());
        let weak = self.ui.clone();
        slint::Timer::single_shot(Duration::from_millis(1500), move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_jump_id("".into());
            }
        });
    }

    /// Every line again, in place (someone's picture changed).
    pub(super) fn redraw_chat(&mut self) {
        for j in 0..self.chat.len() {
            self.lines.set_row_data(j, self.line(j));
        }
    }

    /// A line into the chat, in time order (history arrives out of order). The model is changed
    /// in place, not replaced: replacing it rebuilt every row and could reset the scroll. The
    /// window keeps the chat at the bottom if it was (app.slint: chat-stuck).
    pub(super) fn insert_chat(&mut self, entry: ChatEntry) {
        let mine = entry.me && !entry.sys;
        let i = self.chat.partition_point(|e| e.ts <= entry.ts);
        self.chat.insert(i, entry);
        self.lines.insert(i, self.line(i));
        if i + 1 < self.chat.len() {
            self.lines.set_row_data(i + 1, self.line(i + 1)); // its grouping may have changed
        }
        if self.chat.len() > 400 {
            self.chat.remove(0);
            self.lines.remove(0);
            self.lines.set_row_data(0, self.line(0));
        }
        // what we send ourselves: always shown
        if mine && let Some(ui) = self.ui.upgrade() {
            ui.invoke_scroll_chat_to_bottom();
        }
    }

    /// Ctrl+V in the room: files copied in a file manager, or a copied picture (a screenshot), are
    /// shared like files. Anything else (text) is left to the chat box: returns false.
    pub(super) fn paste_files(&mut self) -> bool {
        let Ok(mut clipboard) = arboard::Clipboard::new() else { return false };
        let files: Vec<_> = clipboard.get().file_list().unwrap_or_default().into_iter().filter(|p| p.is_file()).collect();
        if !files.is_empty() {
            for path in files {
                self.command(Command::SendFile(path));
            }
            return true;
        }
        let Ok(image) = clipboard.get().image() else { return false };
        match save_pasted_image(&image) {
            Ok(path) => self.command(Command::SendFile(path)),
            Err(e) => self.system(&format!("Couldn't share the pasted picture: {e:#}")),
        }
        true
    }

    /// Chat entry `j` as the window shows it.
    pub(super) fn line(&self, j: usize) -> Line {
        let e = &self.chat[j];
        let cont = j > 0 && same_run(&self.chat[j - 1], e);
        let mut line = Line {
            time: hhmm(e.ts).into(),
            name: e.name.clone().into(),
            text: e.text.clone().into(),
            me: e.me,
            sys: e.sys,
            cont,
            avatar: self.avatar(&e.name, e.me),
            reply: e.reply.is_some(),
            id: e.id.clone().into(),
            ..Default::default()
        };
        if let Some(r) = &e.reply {
            line.reply_id = r.id.clone().into();
            line.reply_name = r.name.clone().into();
            line.reply_text = r.text.replace('\n', " ").into();
            line.reply_avatar = self.avatar(&r.name, r.name == self.my_name);
        }
        if let Some(f) = &e.file {
            line.file = true;
            line.file_name = f.name.clone().into();
            line.file_size = crate::files::human_size(f.size).into();
            let (state, action, failed) = match (e.own_file, self.files.get(&e.id)) {
                (true, _) => ("you shared this".to_string(), "", false),
                (false, None | Some(FileState::Cancelled)) => (String::new(), "Download", false),
                (false, Some(FileState::Downloading { percent, speed })) => {
                    let left = f.size - f.size * (*percent as u64) / 100;
                    let rate = crate::files::speed_and_eta(*speed, left);
                    let rate = if rate.is_empty() { rate } else { format!(" · {rate}") };
                    (format!("downloading… {percent}%{rate}"), "Cancel", false)
                }
                (false, Some(FileState::Done(_))) => ("saved to Downloads".to_string(), "Show", false),
                (false, Some(FileState::Failed(why))) => (format!("failed: {why}"), "Retry", true),
            };
            line.file_state = state.into();
            line.file_action = action.into();
            line.file_failed = failed;
            let picture = self.gifs.get(&e.id).map(|g| g.frames[g.at].0.clone()).or_else(|| self.thumbs.get(&e.id).cloned());
            if let Some(picture) = picture {
                let size = picture.size();
                let (w, h) = if f.w > 0 && f.h > 0 { (f.w, f.h) } else { (size.width, size.height) };
                let (w, h) = crate::preview::display_size(w, h);
                line.preview = picture;
                line.has_preview = w > 0.0;
                line.preview_w = w;
                line.preview_h = h;
            }
        }
        line
    }

    /// A download moved on: update its line.
    pub(super) fn file_state(&mut self, id: String, state: FileState) {
        self.files.insert(id.clone(), state);
        if let Some(j) = self.chat.iter().position(|e| e.id == id) {
            self.lines.set_row_data(j, self.line(j));
        }
    }

    /// A GIF from the chat, downloaded: play it on its line.
    pub(super) fn play_gif(&mut self, id: String, path: std::path::PathBuf, frames: Vec<(slint::SharedPixelBuffer<slint::Rgba8Pixel>, Duration)>) {
        let frames: Vec<_> = frames.into_iter().map(|(b, d)| (slint::Image::from_rgba8(b), d)).collect();
        let next = std::time::Instant::now() + frames[0].1;
        self.gifs.insert(id.clone(), Gif { frames, at: 0, next, path });
        if let Some(j) = self.chat.iter().position(|e| e.id == id) {
            self.lines.set_row_data(j, self.line(j));
        }
        if !self.gif_timer.running() {
            self.gif_timer.start(slint::TimerMode::Repeated, Duration::from_millis(20), || {
                VIEW.with(|v| {
                    if let Some(view) = v.borrow().as_ref() {
                        view.borrow_mut().next_gif_frames();
                    }
                })
            });
        }
    }

    pub(super) fn next_gif_frames(&mut self) {
        let now = std::time::Instant::now();
        let mut due = Vec::new();
        for (id, g) in self.gifs.iter_mut() {
            if g.frames.len() > 1 && now >= g.next {
                g.at = (g.at + 1) % g.frames.len();
                g.next = now + g.frames[g.at].1;
                due.push(id.clone());
            }
        }
        for id in due {
            if let Some(j) = self.chat.iter().position(|e| e.id == id) {
                self.lines.set_row_data(j, self.line(j));
            }
        }
    }

    /// A file line's button.
    pub(super) fn file_action(&self, id: &str, action: &str) {
        match action {
            // its picture: open it, if we have it; otherwise download it
            "Preview" => match (self.files.get(id), self.gifs.get(id)) {
                (Some(FileState::Done(path)), _) => crate::files::open(path),
                (_, Some(gif)) => crate::files::open(&gif.path),
                (Some(FileState::Downloading { .. }), _) => {}
                _ if self.chat.iter().any(|e| e.id == id && e.own_file) => {}
                _ => self.command(Command::GetFile(id.to_string())),
            },
            "Download" | "Retry" => self.command(Command::GetFile(id.to_string())),
            "Cancel" => self.command(Command::CancelFile(id.to_string())),
            "Show" => {
                if let Some(FileState::Done(path)) = self.files.get(id) {
                    crate::files::show(path);
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone)]
/// A GIF playing in the chat: its frames, the one showing, and when the next one's due; and
/// where it was saved (clicking it opens that).
pub(super) struct Gif {
    pub(super) frames: Vec<(slint::Image, Duration)>,
    pub(super) at: usize,
    pub(super) next: Instant,
    pub(super) path: std::path::PathBuf,
}

pub(super) struct ChatEntry {
    pub(super) ts: i64,
    pub(super) name: String,
    pub(super) text: String,
    pub(super) me: bool,
    pub(super) sys: bool,
    /// the message's id (files need it)
    pub(super) id: String,
    /// a shared file, and whether we shared it
    pub(super) file: Option<FileInfo>,
    pub(super) own_file: bool,
    /// the message it answers
    pub(super) reply: Option<crate::events::Reply>,
}

/// Who is typing, for the line over the message box (the dots are drawn after it).
pub(super) fn typing_text(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [a] => format!("{a} is typing"),
        [a, b] => format!("{a} and {b} are typing"),
        [a, b, c] => format!("{a}, {b} and {c} are typing"),
        _ => "Several people are typing".into(),
    }
}

pub(super) fn same_run(prev: &ChatEntry, e: &ChatEntry) -> bool {
    // a reply starts its own run: its quote goes above its name
    !prev.sys && !e.sys && e.reply.is_none() && prev.name == e.name && e.ts - prev.ts < 5 * 60_000
}

/// A pasted picture, as a PNG file to share: "pasted 20-42-11.png" in a temporary folder (it's
/// read again each time someone downloads it, so it stays until the system clears it).
pub(super) fn save_pasted_image(image: &arboard::ImageData) -> anyhow::Result<std::path::PathBuf> {
    let dir = std::env::temp_dir().join("hotaru-pasted");
    std::fs::create_dir_all(&dir)?;
    // "pasted 14-05-09.png" (hours, minutes, seconds)
    let now = now_ms();
    let name = format!("pasted {}-{:02}.png", hhmm(now).replace(':', "-"), now / 1000 % 60);
    let path = crate::files::free_path(&dir, &name);
    let pixels = image::RgbaImage::from_raw(image.width as u32, image.height as u32, image.bytes.to_vec())
        .ok_or_else(|| anyhow::anyhow!("the pasted picture's size doesn't match its pixels"))?;
    pixels.save_with_format(&path, image::ImageFormat::Png)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_is_typing() {
        assert_eq!(typing_text(&[]), "");
        assert_eq!(typing_text(&["Dani"]), "Dani is typing");
        assert_eq!(typing_text(&["Dani", "Lucas"]), "Dani and Lucas are typing");
        assert_eq!(typing_text(&["Ana", "Dani", "Lucas"]), "Ana, Dani and Lucas are typing");
        assert_eq!(typing_text(&["Ana", "Bia", "Dani", "Lucas"]), "Several people are typing");
    }

    #[test]
    fn chat_runs() {
        let e = |name: &str, ts: i64, sys: bool| ChatEntry {
            ts,
            name: name.into(),
            text: "x".into(),
            me: false,
            sys,
            id: String::new(),
            file: None,
            own_file: false,
            reply: None,
        };
        assert!(same_run(&e("a", 0, false), &e("a", 60_000, false)));
        assert!(!same_run(&e("a", 0, false), &e("a", 6 * 60_000, false)));
        assert!(!same_run(&e("a", 0, false), &e("b", 1, false)));
        assert!(!same_run(&e("", 0, true), &e("a", 1, false)));
    }
}
