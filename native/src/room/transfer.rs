//! Sending and receiving files over the chat channel (PROTOCOL.md: Files); what was offered
//! and downloaded is kept in crate::files.

use super::*;

/// Offer a file to the room: a chat message others can download it from.
pub(super) fn send_file(app: &Arc<App>, path: &std::path::Path) {
    let size = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => meta.len(),
        _ => return app.ui.event(Event::Problem("room", format!("can't share {}: not a file", path.display()))),
    };
    let name = crate::files::safe_name(&path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let m = ChatMsg {
        id: uuid::Uuid::new_v4().to_string(),
        ts: now_ms(),
        name: app.name.clone(),
        text: format!("📎 {name} ({})", crate::files::human_size(size)),
        reply: None,
        file: Some({
            let thumb = crate::preview::thumbnail(path);
            let (w, h) = thumb.as_ref().map(|t| (t.1, t.2)).unwrap_or((0, 0));
            crate::events::FileInfo { name, size, from: app.cid.clone(), thumb: thumb.map(|t| t.0), w, h }
        }),
    };
    app.files.offered.lock().unwrap().insert(m.id.clone(), path.to_path_buf());
    post_chat(app, m);
}

/// Download the file offered in chat message `id`, from whoever shared it, into Downloads (or,
/// for a GIF to play in the chat: `preview`, quietly into a temporary folder).
pub(super) fn get_file(app: &Arc<App>, id: &str, preview: bool) {
    let fail = |why: String| {
        if preview {
            debug(format!("GIF preview {id}: {why}"));
        } else {
            app.ui.event(Event::File { id: id.to_string(), state: FileState::Failed(why) })
        }
    };
    let offer = app.chat.lock().unwrap().log.iter().find(|m| m.id == id).cloned();
    let Some((m, f)) = offer.and_then(|m| Some((m.clone(), m.file?))) else { return fail("no such file".into()) };
    if app.files.incoming.lock().unwrap().values().any(|d| d.offer == id && d.preview == preview) {
        return; // already coming
    }
    let open = |p: &Arc<Peer>| {
        p.dc.lock().unwrap().as_ref().is_some_and(|dc| {
            dc.property::<gst_webrtc::WebRTCDataChannelState>("ready-state") == gst_webrtc::WebRTCDataChannelState::Open
        })
    };
    let Some(peer) = app.all_peers().into_iter().find(|p| *p.cid.lock().unwrap() == f.from && open(p)) else {
        return fail(format!("{} isn't in the room anymore", m.name));
    };
    let dir = if preview { crate::files::previews_dir() } else { crate::files::downloads_dir() };
    let _ = std::fs::create_dir_all(&dir);
    let dest = crate::files::free_path(&dir, &f.name);
    let part = crate::files::part_of(&dest);
    let file = match std::fs::File::create(&part) {
        Ok(file) => file,
        Err(e) => return fail(format!("can't save to {}: {e}", dir.display())),
    };
    let tid = crate::files::new_tid();
    app.files.incoming.lock().unwrap().insert(
        tid,
        crate::files::Incoming {
            offer: id.to_string(),
            from: f.from.clone(),
            size: f.size,
            got: 0,
            shown: 0,
            shown_at: Instant::now(),
            speed: 0,
            rate_from: (Instant::now(), 0),
            last: Instant::now(),
            preview,
            file,
            part,
            dest,
        },
    );
    if !preview {
        app.ui.event(Event::File { id: id.to_string(), state: FileState::Downloading { percent: 0, speed: 0 } });
    }
    if f.size == 0 {
        return finish_download(app, &tid);
    }
    if let Some(dc) = peer.dc.lock().unwrap().as_ref() {
        dc.send_string(Some(&json!({ "type": "file-get", "id": id, "tid": crate::files::hex(&tid) }).to_string()));
    }
    // a transfer that stops coming (they left, their app closed) fails instead of hanging
    let app = app.clone();
    app.runtime.clone().spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let stalled = match app.files.incoming.lock().unwrap().get(&tid) {
                None => return, // done, failed or cancelled
                Some(d) => {
                    let here = app.all_peers().iter().any(|p| *p.cid.lock().unwrap() == d.from);
                    if !here { Some("they left before it finished") } else if d.last.elapsed() > Duration::from_secs(30) { Some("it stopped coming") } else { None }
                }
            };
            if let Some(why) = stalled {
                return fail_download(&app, &tid, why.to_string());
            }
        }
    });
}

/// Stop downloading the file in chat message `id`.
pub(super) fn cancel_file(app: &Arc<App>, id: &str) {
    let found = {
        let mut incoming = app.files.incoming.lock().unwrap();
        let tid = incoming.iter().find(|(_, d)| d.offer == id).map(|(tid, _)| *tid);
        tid.and_then(|tid| incoming.remove(&tid).map(|d| (tid, d)))
    };
    let Some((tid, d)) = found else { return };
    drop(d.file);
    let _ = std::fs::remove_file(&d.part);
    for peer in app.all_peers().iter().filter(|p| *p.cid.lock().unwrap() == d.from) {
        if let Some(dc) = peer.dc.lock().unwrap().as_ref() {
            dc.send_string(Some(&json!({ "type": "file-cancel", "tid": crate::files::hex(&tid) }).to_string()));
        }
    }
    app.ui.event(Event::File { id: id.to_string(), state: FileState::Cancelled });
}

pub(super) fn fail_download(app: &Arc<App>, tid: &crate::files::Tid, why: String) {
    let Some(d) = app.files.incoming.lock().unwrap().remove(tid) else { return };
    drop(d.file);
    let _ = std::fs::remove_file(&d.part);
    if d.preview {
        return debug(format!("GIF preview {}: {why}", d.offer));
    }
    app.ui.event(Event::File { id: d.offer, state: FileState::Failed(why) });
}

pub(super) fn finish_download(app: &Arc<App>, tid: &crate::files::Tid) {
    let Some(d) = app.files.incoming.lock().unwrap().remove(tid) else { return };
    let crate::files::Incoming { offer, mut file, part, dest, preview, .. } = d;
    let saved = std::io::Write::flush(&mut file).and_then(|_| {
        drop(file);
        std::fs::rename(&part, &dest)
    });
    if preview {
        return match saved {
            Ok(()) => app.ui.event(Event::Preview { id: offer, path: dest }),
            Err(e) => debug(format!("GIF preview {offer}: {e}")),
        };
    }
    let state = match saved {
        Ok(()) => FileState::Done(dest),
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            FileState::Failed(format!("couldn't save it: {e}"))
        }
    };
    app.ui.event(Event::File { id: offer, state });
}

/// A piece of a file we're downloading (binary frame: transfer id, then the bytes).
pub(super) fn receive_file_data(app: &Arc<App>, data: &[u8]) {
    if data.len() < 16 {
        return;
    }
    let tid: crate::files::Tid = data[..16].try_into().unwrap();
    let (progress, finished, broken) = {
        let mut incoming = app.files.incoming.lock().unwrap();
        let Some(d) = incoming.get_mut(&tid) else { return }; // cancelled, or not ours
        let bytes = &data[16..];
        let room = d.size.saturating_sub(d.got) as usize;
        match std::io::Write::write_all(&mut d.file, &bytes[..bytes.len().min(room)]) {
            Err(e) => (None, false, Some(format!("couldn't write it: {e}"))),
            Ok(()) => {
                d.got += bytes.len().min(room) as u64;
                d.last = Instant::now();
                let percent = (d.got * 100 / d.size.max(1)) as u8;
                let faster = crate::files::measure(&mut d.speed, &mut d.rate_from, d.got);
                // the window redraws for each: a new percentage or speed, at most 4 times a second
                let progress = (!d.preview && (percent != d.shown || faster) && d.shown_at.elapsed() >= Duration::from_millis(250)).then(|| {
                    d.shown = percent;
                    d.shown_at = Instant::now();
                    (d.offer.clone(), percent, d.speed)
                });
                (progress, d.got >= d.size, None)
            }
        }
    };
    if let Some(why) = broken {
        return fail_download(app, &tid, why);
    }
    if finished {
        return finish_download(app, &tid);
    }
    if let Some((id, percent, speed)) = progress {
        app.ui.event(Event::File { id, state: FileState::Downloading { percent, speed } });
    }
}

/// Someone asked for a file we shared: send it to them, paced so chat stays quick.
pub(super) fn serve_file(app: &Arc<App>, dc: &WebRTCDataChannel, id: &str, tid: crate::files::Tid) {
    let refuse = |why: &str| {
        dc.send_string(Some(&json!({ "type": "file-error", "tid": crate::files::hex(&tid), "reason": why }).to_string()))
    };
    let Some(path) = app.files.offered.lock().unwrap().get(id).cloned() else {
        return refuse("that file isn't shared anymore (the app was restarted)");
    };
    let mut file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(_) => return refuse("the file isn't there anymore"),
    };
    let stop = Arc::new(AtomicBool::new(false));
    app.files.sending.lock().unwrap().insert(tid, stop.clone());
    let (app, dc) = (app.clone(), dc.clone());
    std::thread::spawn(move || {
        use std::io::Read;
        let open = |dc: &WebRTCDataChannel| {
            dc.property::<gst_webrtc::WebRTCDataChannelState>("ready-state") == gst_webrtc::WebRTCDataChannelState::Open
        };
        let mut buf = vec![0u8; 16 + crate::files::CHUNK];
        buf[..16].copy_from_slice(&tid);
        'send: loop {
            while dc.buffered_amount() > crate::files::MAX_BUFFERED {
                if stop.load(Ordering::SeqCst) || !open(&dc) {
                    break 'send;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            if stop.load(Ordering::SeqCst) || !open(&dc) {
                break;
            }
            match file.read(&mut buf[16..]) {
                Ok(0) => break,
                Ok(n) => dc.send_data(Some(&gst::glib::Bytes::from(&buf[..16 + n]))),
                Err(_) => {
                    dc.send_string(Some(
                        &json!({ "type": "file-error", "tid": crate::files::hex(&tid), "reason": "couldn't read the file" })
                            .to_string(),
                    ));
                    break;
                }
            }
        }
        app.files.sending.lock().unwrap().remove(&tid);
    });
}
