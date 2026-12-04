//! The chat history, saved: every message we saw in a room, on our own disk (the app's config
//! folder: history/<room id>.json), so a room's chat survives everyone leaving. Whoever comes
//! back brings it, and everyone in the room sends it to newcomers as before (chat.rs), so the
//! history is what anyone there has seen. The room id is what the server knows too, never the key.

use super::*;

/// Saved at most this often while messages come in, and when we leave.
const SAVE_EVERY: Duration = Duration::from_secs(2);

pub(super) fn file(dir: &std::path::Path, room_id: &str) -> std::path::PathBuf {
    dir.join(format!("{room_id}.json"))
}

/// What we had of this room: into the chat (shown like history from others).
pub(super) fn load(app: &Arc<App>) {
    let Some(path) = &app.history else { return };
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let Ok(Value::Array(frames)) = serde_json::from_str::<Value>(&text) else { return };
    let mut chat = app.chat.lock().unwrap();
    let mut added = Vec::new();
    for m in frames.iter().filter_map(parse_chat) {
        if chat.add(m.clone()) {
            added.push(m);
        }
    }
    chat.dirty = false;
    drop(chat);
    for m in added {
        app.ui.event(Event::Chat { msg: m, mine: false });
    }
}

/// Keep the file up to date while we're in the room.
pub(super) fn keep_saved(app: &Arc<App>) {
    if app.history.is_none() {
        return;
    }
    let weak = Arc::downgrade(app);
    app.runtime.spawn(async move {
        loop {
            tokio::time::sleep(SAVE_EVERY).await;
            let Some(app) = weak.upgrade() else { break };
            save(&app);
        }
    });
}

/// Write it now, if anything changed (also when leaving).
pub(super) fn save(app: &Arc<App>) {
    let Some(path) = &app.history else { return };
    let body = {
        let mut chat = app.chat.lock().unwrap();
        if !chat.dirty {
            return;
        }
        chat.dirty = false;
        let frames: Vec<Value> = chat.log.iter().filter_map(|m| serde_json::from_str(&chat_json(m)).ok()).collect();
        Value::Array(frames).to_string()
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // whole or not at all: a new file, then put in place of the old one
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// The settings menu's "Delete saved chats": every room's file.
pub fn clear(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if entry.path().extension().is_some_and(|e| e == "json" || e == "tmp") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_is_named_by_room_id() {
        let p = file(std::path::Path::new("/x/history"), "abc123");
        assert_eq!(p, std::path::PathBuf::from("/x/history/abc123.json"));
    }
}
