//! Chat (PROTOCOL.md: Chat): the history, and the `chat` data channel, which also carries voice
//! states, typing and files.

use super::*;

#[derive(Default)]
pub(super) struct Chat {
    pub(super) log: Vec<ChatMsg>, // sorted by ts
    pub(super) seen: HashSet<String>,
    /// something new since the history was last saved (history.rs)
    pub(super) dirty: bool,
}

impl Chat {
    /// Adds a message unless we've seen its id; returns whether it was new.
    pub(super) fn add(&mut self, m: ChatMsg) -> bool {
        if !self.seen.insert(m.id.clone()) {
            return false;
        }
        let i = self.log.partition_point(|x| x.ts <= m.ts);
        self.log.insert(i, m);
        self.dirty = true;
        if self.log.len() > MAX_HISTORY {
            let oldest = self.log.remove(0);
            self.seen.remove(&oldest.id);
        }
        true
    }
}

/// A thumbnail's most characters (the website's limit too).
pub(super) const MAX_THUMB_CHARS: usize = 60_000;

/// Validate a chat frame from a peer, with the same limits as the website.
pub(super) fn parse_chat(v: &Value) -> Option<ChatMsg> {
    if v["type"] != "chat" {
        return None;
    }
    let id = v["id"].as_str()?;
    let text = truncate(v["text"].as_str().unwrap_or(""), 2000);
    let file = v.get("file").and_then(|f| {
        // a picture's thumbnail: a JPEG data URL, kept small (PROTOCOL.md: Files)
        let thumb = f["thumb"].as_str().filter(|t| t.starts_with("data:image/jpeg;base64,") && t.len() <= MAX_THUMB_CHARS);
        let side = |k: &str| f[k].as_u64().filter(|v| *v <= 100_000).unwrap_or(0) as u32;
        Some(crate::events::FileInfo {
            name: crate::files::safe_name(f["name"].as_str()?),
            size: f["size"].as_u64()?,
            from: truncate(f["from"].as_str()?, 64),
            thumb: thumb.map(str::to_string),
            w: if thumb.is_some() { side("w") } else { 0 },
            h: if thumb.is_some() { side("h") } else { 0 },
        })
    });
    if text.trim().is_empty() && file.is_none() {
        return None;
    }
    let reply = v.get("reply").and_then(|r| {
        Some(crate::events::Reply {
            id: truncate(r["id"].as_str()?, 64),
            name: truncate(r["name"].as_str()?, 32),
            text: truncate(r["text"].as_str().unwrap_or(""), REPLY_CHARS),
        })
    });
    Some(ChatMsg {
        id: truncate(id, 64),
        ts: v["ts"].as_f64().map(|t| t as i64).unwrap_or_else(now_ms),
        name: truncate(v["name"].as_str().unwrap_or("anon"), 32),
        text,
        file,
        reply,
    })
}

/// How much of the answered message a reply carries.
pub(super) const REPLY_CHARS: usize = 100;

pub(super) fn chat_json(m: &ChatMsg) -> String {
    let mut frame = json!({ "type": "chat", "id": m.id, "ts": m.ts, "name": m.name, "text": m.text });
    if let Some(f) = &m.file {
        frame["file"] = json!({ "name": f.name, "size": f.size, "from": f.from });
        if let Some(thumb) = &f.thumb {
            frame["file"]["thumb"] = json!(thumb);
            frame["file"]["w"] = json!(f.w);
            frame["file"]["h"] = json!(f.h);
        }
    }
    if let Some(r) = &m.reply {
        frame["reply"] = json!({ "id": r.id, "name": r.name, "text": r.text });
    }
    frame.to_string()
}

pub(super) fn setup_chat_channel(app: &Arc<App>, peer: &Arc<Peer>, dc: WebRTCDataChannel) {
    *peer.dc.lock().unwrap() = Some(dc.clone());
    // an old connection (from before a server reconnect) whose chat closes: they left
    let (weak_app, weak_peer) = (Arc::downgrade(app), Arc::downgrade(peer));
    dc.connect_on_close(move |_| {
        if let (Some(app), Some(peer)) = (weak_app.upgrade(), weak_peer.upgrade())
            && peer.orphan.load(Ordering::SeqCst) {
                let app2 = app.clone();
                app.runtime.spawn_blocking(move || drop_orphan(&app2, &peer, PeerChange::Left));
            }
    });
    if peer.can_offer.load(Ordering::SeqCst) {
        // an offer may have been waiting for this channel. Not from inside webrtcbin's
        // "on-data-channel" callback though (webrtcbin is locked there): from another thread
        let (app2, peer2) = (app.clone(), peer.clone());
        app.runtime.spawn_blocking(move || negotiate(&app2, &peer2));
    }
    let weak_app = Arc::downgrade(app);
    // whoever is already here sends the newcomer the recent history (duplicates are dropped by id)
    let sync_history = {
        let weak_app = weak_app.clone();
        move |dc: &WebRTCDataChannel| {
            let Some(app) = weak_app.upgrade() else { return };
            for m in app.chat.lock().unwrap().log.iter() {
                dc.send_string(Some(&chat_json(m)));
            }
            dc.send_string(Some(&voice_json(&app.voice_state.lock().unwrap())));
            let avatar = app.avatar.lock().unwrap().clone();
            if !avatar.is_empty() {
                dc.send_string(Some(&avatar_json(&avatar)));
            }
            if !app.friend_code.is_empty() {
                dc.send_string(Some(&json!({ "type": "id", "code": app.friend_code }).to_string()));
            }
            if let Some(mic_cid) = app.phone_mic_cid.lock().unwrap().clone() {
                dc.send_string(Some(&json!({ "type": "micBound", "micCid": mic_cid }).to_string()));
            }
        }
    };
    // webrtcbin sometimes loses the first messages that arrive on a channel it's still setting
    // up (seen ~1 in 25 joins, upstream race), and their history is exactly those. So once our
    // side is open we also ask for it again ("sync"); duplicates are dropped by id.
    let on_open = {
        let sync_history = sync_history.clone();
        move |dc: &WebRTCDataChannel| {
            sync_history(dc);
            dc.send_string(Some(&json!({ "type": "sync" }).to_string()));
        }
    };
    dc.connect_on_open(on_open.clone());
    if dc.property::<gst_webrtc::WebRTCDataChannelState>("ready-state") == gst_webrtc::WebRTCDataChannelState::Open {
        on_open(&dc);
    }
    let weak_for_data = weak_app.clone();
    let weak_voice_peer = Arc::downgrade(peer);
    dc.connect_on_message_data(move |_, data| {
        if let (Some(app), Some(data)) = (weak_for_data.upgrade(), data) {
            receive_file_data(&app, data);
        }
    });
    dc.connect_on_message_string(move |dc, text| {
        let (Some(app), Some(text)) = (weak_app.upgrade(), text) else { return };
        let Ok(frame) = serde_json::from_str::<Value>(text) else { return };
        if frame["type"] == "sync" {
            sync_history(dc);
            return;
        }
        if frame["type"] == "typing" {
            if let Some(peer) = weak_voice_peer.upgrade() {
                app.ui.event(Event::Typing { name: peer.name() });
            }
            return;
        }
        if frame["type"] == "id" {
            // their friend code, for "Add friend" (checked when the server hands over their keys)
            let Some(peer) = weak_voice_peer.upgrade() else { return };
            if let Some(code) = frame["code"].as_str().and_then(crate::friends::normalize_code) {
                *peer.code.lock().unwrap() = code.clone();
                app.ui.event(Event::PeerCode { name: peer.name(), code });
            }
            return;
        }
        if frame["type"] == "avatar" {
            let Some(peer) = weak_voice_peer.upgrade() else { return };
            let data = frame["data"].as_str().filter(|d| valid_avatar(d)).unwrap_or("").to_string();
            let changed = *peer.avatar.lock().unwrap() != data;
            if changed {
                *peer.avatar.lock().unwrap() = data.clone();
                app.ui.event(Event::Avatar { name: peer.name(), data });
            }
            return;
        }
        if frame["type"] == "voice" {
            let Some(peer) = weak_voice_peer.upgrade() else { return };
            let state = VoiceState {
                on: frame["on"].as_bool().unwrap_or(false),
                muted: frame["muted"].as_bool().unwrap_or(false),
                deaf: frame["deaf"].as_bool().unwrap_or(false),
                sharing: frame["sharing"].as_bool().unwrap_or(false),
                camera: frame["camera"].as_bool().unwrap_or(false),
            };
            let before = peer.voice_state.lock().unwrap().replace(state);
            if before != Some(state) {
                app.ui.event(Event::VoiceState { id: peer.key.clone(), name: peer.name(), state });
            }
            // they joined the call: our screen and camera go to them now; they left: no longer
            let was_on = before.is_some_and(|s| s.on);
            if state.on != was_on {
                let (app, peer) = (app.clone(), peer.clone());
                app.runtime.clone().spawn(async move {
                    if state.on {
                        // joining the call, their side adds its voice to our connection: let that
                        // offer go through first (their voice arriving says it has). Both sides
                        // offering at once mixes up webrtcbin's m-lines, and between two apps neither
                        // can take its offer back (upstream behavior; PROTOCOL.md: WebRTC)
                        for _ in 0..80 {
                            if peer.voice_in.lock().unwrap().is_some() {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        for _ in 0..50 {
                            if peer.signaling_state() == WebRTCSignalingState::Stable {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        if !super::media::in_call(&peer) {
                            return; // left again meanwhile
                        }
                        let app2 = app.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            super::media::attach_media(&app2, &peer);
                            super::camera::attach_camera(&app2, &peer);
                        })
                        .await;
                    } else {
                        let _ = tokio::task::spawn_blocking(move || super::media::detach_call(&app, &peer)).await;
                    }
                });
            }
            return;
        }
        if frame["type"] == "micRequest" {
            let Some(peer) = weak_voice_peer.upgrade() else { return };
            let offered = frame["code"].as_str().unwrap_or("").trim().to_uppercase();
            let matched = {
                let mut guard = app.phone_mic_code.lock().unwrap();
                if !offered.is_empty() && guard.as_deref() == Some(offered.as_str()) {
                    *guard = None;
                    true
                } else {
                    false
                }
            };
            if matched {
                let mic_cid = peer.cid.lock().unwrap().clone();
                if mic_cid.is_empty() {
                    dc.send_string(Some(&json!({ "type": "micReject" }).to_string()));
                    return;
                }
                *app.phone_mic_cid.lock().unwrap() = Some(mic_cid.clone());
                if let Some(voice) = app.voice.lock().unwrap().as_ref() {
                    voice.set_muted(true);
                }
                app.mic_owners.lock().unwrap().insert(mic_cid.clone(), app.cid.clone());
                broadcast(&app, &json!({ "type": "micBound", "micCid": mic_cid }).to_string());
                let muted = {
                    let vs = app.voice_state.lock().unwrap();
                    !vs.on || vs.muted || vs.deaf
                };
                dc.send_string(Some(&json!({ "type": "micControl", "muted": muted }).to_string()));
                app.ui.event(Event::PhoneMicCode { code: String::new() });
                app.ui.event(Event::PhoneMicBound { name: peer.name() });
                app.ui.event(Event::PeerMicHidden { id: peer.key.clone(), hidden: true });
            } else {
                dc.send_string(Some(&json!({ "type": "micReject" }).to_string()));
                let has_code = app.phone_mic_code.lock().unwrap().is_some();
                if has_code && app.phone_mic_attempts.fetch_add(1, Ordering::SeqCst) + 1 >= 5 {
                    *app.phone_mic_code.lock().unwrap() = None;
                    app.phone_mic_attempts.store(0, Ordering::SeqCst);
                    app.ui.event(Event::PhoneMicCode { code: String::new() });
                }
            }
            return;
        }
        if frame["type"] == "micBound" {
            let Some(peer) = weak_voice_peer.upgrade() else { return };
            if let Some(mic_cid) = frame["micCid"].as_str().filter(|s| !s.is_empty()) {
                let raw_cid = peer.cid.lock().unwrap().clone();
                let owner_cid = if raw_cid.is_empty() { peer.key.clone() } else { raw_cid };
                app.mic_owners.lock().unwrap().insert(mic_cid.to_string(), owner_cid);
                let owner_gain = *peer.voice_gain.lock().unwrap();
                let target = app
                    .peers
                    .lock()
                    .unwrap()
                    .values()
                    .find(|p| p.cid.lock().unwrap().as_str() == mic_cid)
                    .cloned();
                if let Some(target) = target {
                    *target.voice_gain.lock().unwrap() = owner_gain;
                    if let Some(vol) = target.voice_in.lock().unwrap().as_ref() {
                        vol.set_property("volume", owner_gain);
                    }
                    app.ui.event(Event::PeerMicHidden { id: target.key.clone(), hidden: true });
                }
            }
            return;
        }
        if frame["type"] == "micControl" {
            let Some(peer) = weak_voice_peer.upgrade() else { return };
            let peer_cid = peer.cid.lock().unwrap().clone();
            let is_ours = !peer_cid.is_empty() && app.phone_mic_cid.lock().unwrap().as_deref() == Some(peer_cid.as_str());
            if is_ours {
                let muted = frame["muted"].as_bool().unwrap_or(false);
                set_voice(&app, |v| {
                    v.muted = muted;
                    if !muted {
                        v.deaf = false;
                    }
                });
            }
            return;
        }
        if frame["type"] == "micUnbound" {
            let Some(peer) = weak_voice_peer.upgrade() else { return };
            let peer_cid = peer.cid.lock().unwrap().clone();
            let mut unbound_cids = Vec::new();
            {
                let mut owners = app.mic_owners.lock().unwrap();
                owners.retain(|mcid, owner| {
                    let drop = (!peer_cid.is_empty() && (peer_cid == *mcid || peer_cid == *owner))
                        || owner == &peer.key;
                    if drop {
                        unbound_cids.push(mcid.clone());
                    }
                    !drop
                });
            }
            let was_ours = {
                let mut ours = app.phone_mic_cid.lock().unwrap();
                if ours.as_deref().is_some_and(|c| !peer_cid.is_empty() && peer_cid == c) {
                    *ours = None;
                    true
                } else {
                    false
                }
            };
            if was_ours {
                if let Some(voice) = app.voice.lock().unwrap().as_ref() {
                    let vs = *app.voice_state.lock().unwrap();
                    voice.set_muted(vs.muted || vs.deaf);
                }
                broadcast(&app, &json!({ "type": "micUnbound" }).to_string());
                app.ui.event(Event::PhoneMicBound { name: String::new() });
            }
            let peers = app.peers.lock().unwrap();
            for mcid in unbound_cids {
                if let Some(p) = peers.values().find(|p| *p.cid.lock().unwrap() == mcid) {
                    app.ui.event(Event::PeerMicHidden { id: p.key.clone(), hidden: false });
                }
            }
            return;
        }
        let tid = frame["tid"].as_str().and_then(crate::files::parse_tid);
        match (frame["type"].as_str(), tid) {
            (Some("file-get"), Some(tid)) => return serve_file(&app, dc, frame["id"].as_str().unwrap_or(""), tid),
            (Some("file-cancel"), Some(tid)) => {
                if let Some(stop) = app.files.sending.lock().unwrap().get(&tid) {
                    stop.store(true, Ordering::SeqCst);
                }
                return;
            }
            (Some("file-error"), Some(tid)) => {
                let why = truncate(frame["reason"].as_str().unwrap_or("they couldn't send it"), 200);
                return fail_download(&app, &tid, why);
            }
            _ => {}
        }
        let Some(m) = parse_chat(&frame) else { return };
        if app.chat.lock().unwrap().add(m.clone()) {
            // a small GIF: fetched by itself, to play in the chat
            let gif = m.file.as_ref().is_some_and(|f| crate::preview::is_gif(&f.name) && f.size <= crate::preview::GIF_AUTO_BYTES);
            let id = m.id.clone();
            app.ui.event(Event::Chat { msg: m, mine: false });
            // (the terminal shows no pictures; HOTARU_FETCH_PREVIEWS: it fetches them anyway, for tests)
            if gif && (app.ui.wants_media() || std::env::var_os("HOTARU_FETCH_PREVIEWS").is_some()) {
                let app2 = app.clone();
                app.runtime.spawn_blocking(move || get_file(&app2, &id, true));
            }
        }
    });
}

pub(super) fn send_chat(app: &Arc<App>, text: &str, reply: Option<crate::events::Reply>) {
    let reply = reply.map(|r| crate::events::Reply { id: truncate(&r.id, 64), name: truncate(&r.name, 32), text: truncate(&r.text, REPLY_CHARS) });
    let m = ChatMsg {
        id: uuid::Uuid::new_v4().to_string(),
        ts: now_ms(),
        name: app.name.clone(),
        text: truncate(&crate::emoji::shortcodes(text), 2000),
        file: None,
        reply,
    };
    post_chat(app, m);
}

pub(super) fn post_chat(app: &Arc<App>, m: ChatMsg) {
    app.chat.lock().unwrap().add(m.clone());
    let frame = chat_json(&m);
    app.ui.event(Event::Chat { msg: m, mine: true });
    broadcast(app, &frame);
}

/// A frame on everyone's chat channel; old connections too: chat goes directly to them, no
/// server needed.
pub(super) fn broadcast(app: &Arc<App>, frame: &str) {
    for peer in app.all_peers() {
        if let Some(dc) = peer.dc.lock().unwrap().as_ref()
            && dc.property::<gst_webrtc::WebRTCDataChannelState>("ready-state") == gst_webrtc::WebRTCDataChannelState::Open {
                dc.send_string(Some(frame));
            }
    }
}


/// A profile picture as sent (PROTOCOL.md: Avatar): a small JPEG, or "" for none.
pub(super) fn valid_avatar(data: &str) -> bool {
    data.is_empty() || (data.starts_with("data:image/jpeg;base64,") && data.len() <= MAX_AVATAR)
}

/// The most a picture may take, as text: a 96 px JPEG is ~5 KB.
pub(super) const MAX_AVATAR: usize = 40_000;

pub(super) fn avatar_json(data: &str) -> String {
    json!({ "type": "avatar", "data": data }).to_string()
}
#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: &str, ts: i64) -> ChatMsg {
        ChatMsg { id: id.into(), ts, name: "x".into(), text: "hi".into(), file: None, reply: None }
    }

    #[test]
    fn chat_dedupes_sorts_and_caps() {
        let mut chat = Chat::default();
        assert!(chat.add(msg("b", 20)));
        assert!(chat.add(msg("a", 10)));
        assert!(!chat.add(msg("a", 10)), "same id twice (history from two peers)");
        assert_eq!(chat.log.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        for i in 0..MAX_HISTORY + 5 {
            chat.add(msg(&format!("m{i}"), 100 + i as i64));
        }
        assert_eq!(chat.log.len(), MAX_HISTORY);
    }

    #[test]
    fn avatars_are_small_jpegs() {
        assert!(valid_avatar(""));
        assert!(valid_avatar("data:image/jpeg;base64,/9j/4AAQ"));
        assert!(!valid_avatar("data:image/png;base64,iVBOR"));
        assert!(!valid_avatar("https://example.com/me.jpg"));
        assert!(!valid_avatar(&format!("data:image/jpeg;base64,{}", "A".repeat(MAX_AVATAR))));
    }

    #[test]
    fn chat_frames_are_validated_like_the_website() {
        let ok = json!({ "type": "chat", "id": "1", "ts": 5.0, "name": "Suélen", "text": "oi" });
        assert_eq!(parse_chat(&ok).unwrap().name, "Suélen");
        assert!(parse_chat(&json!({ "type": "chat", "id": "1", "ts": 5, "name": "x", "text": "   " })).is_none());
        assert!(parse_chat(&json!({ "type": "other" })).is_none());
        let long = json!({ "type": "chat", "id": "1", "ts": 5, "name": "x", "text": "é".repeat(3000) });
        assert_eq!(parse_chat(&long).unwrap().text.chars().count(), 2000);
        // a reply: what it answers, with that message's start
        let reply = json!({ "type": "chat", "id": "2", "ts": 6, "name": "Dani", "text": "sim", "reply": { "id": "1", "name": "Suélen", "text": "x".repeat(300) } });
        let r = parse_chat(&reply).unwrap().reply.unwrap();
        assert_eq!((r.id.as_str(), r.name.as_str(), r.text.chars().count()), ("1", "Suélen", REPLY_CHARS));
        let again: Value = serde_json::from_str(&chat_json(&parse_chat(&reply).unwrap())).unwrap();
        assert_eq!(again["reply"]["name"], "Suélen");
        assert!(parse_chat(&json!({ "type": "chat", "id": "3", "ts": 7, "name": "x", "text": "y", "reply": { "id": 5 } })).unwrap().reply.is_none());
        let back: Value = serde_json::from_str(&chat_json(&parse_chat(&ok).unwrap())).unwrap();
        assert_eq!(back["text"], "oi");
    }
}
