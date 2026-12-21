//! One person's connection: the webrtcbin, its data channel and what it receives.

use super::*;

pub(super) fn create_peer(app: &Arc<App>, id: &str, initiator: bool) -> Result<Arc<Peer>> {
    // "<session>-<id>", unless that's the failed connection this one replaces (`rebuild`)
    let mut key = format!("{}-{id}", app.session.load(Ordering::SeqCst));
    if app.all_peers().iter().any(|p| p.key == key) || app.orphans.lock().unwrap().iter().any(|p| p.key == key) {
        key = format!("{key}-{}", app.rebuilds.fetch_add(1, Ordering::SeqCst) + 1);
    }
    let pipeline = gst::Pipeline::with_name(&format!("peer-{id}"));
    crate::util::use_shared_clock(&pipeline);
    let webrtc = gst::ElementFactory::make("webrtcbin")
        .name("webrtc")
        .property_from_str("bundle-policy", "max-bundle") // what browsers use
        .property("latency", 100u32) // ms of jitter buffer for what we receive (default 200)
        .build()
        .context("webrtcbin missing (gst-plugins-bad)")?;
    if let Some(stun) = &app.ice.stun {
        webrtc.set_property("stun-server", stun);
    }
    for turn in &app.ice.turn {
        webrtc.emit_by_name::<bool>("add-turn-server", &[turn]);
    }
    pipeline.add(&webrtc)?;

    let number = |s: &str| s.parse::<u64>().unwrap_or(0);
    let peer = Arc::new(Peer {
        id: Mutex::new(id.to_string()),
        key,
        orphan: AtomicBool::new(false),
        retired: AtomicBool::new(false),
        can_rebuild: AtomicBool::new(false),
        made: Instant::now(),
        cid: Mutex::default(),
        polite: AtomicBool::new(number(&app.my_id()) > number(id)),
        pipeline: pipeline.clone(),
        webrtc: webrtc.clone(),
        name: Mutex::new("…".into()),
        is_new: AtomicBool::new(false),
        nego: Mutex::default(),
        can_offer: AtomicBool::new(false),
        dtls_server: AtomicBool::new(false),
        dc: Mutex::new(None),
        media: Mutex::new(None),
        media_waiting: AtomicU32::new(0),
        payload_types: Mutex::default(),
        branches: Mutex::default(),
        volume: Mutex::new((1.0, false)),
        volume_element: Mutex::new(None),
        voice_out: Mutex::new(None),
        camera_out: Mutex::new(None),
        voice_in: Mutex::new(None),
        voice_state: Mutex::new(None),
        avatar: Mutex::default(),
        code: Mutex::default(),
        voice_gain: Mutex::new(1.0),
    });

    // callbacks hold weak references: when someone leaves, their connection can be freed
    let (weak_app, weak_peer) = (Arc::downgrade(app), Arc::downgrade(&peer));
    let both = move || Some((weak_app.upgrade()?, weak_peer.upgrade()?));

    let get = both.clone();
    webrtc.connect("on-negotiation-needed", false, move |_| {
        if let Some((app, peer)) = get() {
            negotiate(&app, &peer);
        }
        None
    });
    let get = both.clone();
    webrtc.connect("on-ice-candidate", false, move |values| {
        if let (Some((app, peer)), Ok(mline), Ok(candidate)) = (get(), values[1].get::<u32>(), values[2].get::<String>()) {
            app.signal(&peer, json!({ "candidate": { "candidate": candidate, "sdpMLineIndex": mline } }));
        }
        None
    });
    let get = both.clone();
    webrtc.connect("on-data-channel", false, move |values| {
        if let (Some((app, peer)), Ok(dc)) = (get(), values[1].get::<WebRTCDataChannel>())
            && dc.label().as_deref() == Some("chat") {
                setup_chat_channel(&app, &peer, dc);
            }
        None
    });
    let get = both.clone();
    webrtc.connect_notify(Some("connection-state"), move |w, _| {
        let Some((app, peer)) = get() else { return };
        let state = w.property::<WebRTCPeerConnectionState>("connection-state");
        if peer.orphan.load(Ordering::SeqCst) {
            // an old connection (from before a reconnect) that ends: they're gone
            if matches!(state, WebRTCPeerConnectionState::Failed | WebRTCPeerConnectionState::Closed) {
                let app2 = app.clone();
                app.runtime.spawn_blocking(move || drop_orphan(&app2, &peer, PeerChange::Left));
            }
            return;
        }
        if peer.retired.load(Ordering::SeqCst) {
            return;
        }
        let change = match state {
            WebRTCPeerConnectionState::Connected => PeerChange::Connected,
            WebRTCPeerConnectionState::Failed => PeerChange::Failed,
            WebRTCPeerConnectionState::Disconnected => {
                // a dropped network often comes back by itself; if it hasn't in 10 s, start over
                let (app2, peer2) = (app.clone(), peer.clone());
                app.runtime.spawn(async move {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    let still = peer2.webrtc.property::<WebRTCPeerConnectionState>("connection-state") == WebRTCPeerConnectionState::Disconnected;
                    if still && peer2.can_rebuild.load(Ordering::SeqCst) {
                        let app3 = app2.clone();
                        app2.runtime.spawn_blocking(move || rebuild(&app3, &peer2));
                    }
                });
                return;
            }
            _ => return,
        };
        app.ui.event(Event::Peer { id: peer.key.clone(), name: peer.name(), change });
        if change == PeerChange::Failed && peer.can_rebuild.load(Ordering::SeqCst) {
            let app2 = app.clone();
            app.runtime.spawn_blocking(move || rebuild(&app2, &peer));
        }
    });
    // incoming media (someone shares their screen): the window shows the picture and plays the
    // sound (see incoming.rs); the terminal sends both to a sink that drops them
    let get = both.clone();
    let weak_pipeline = pipeline.downgrade();
    webrtc.connect_pad_added(move |_, pad| {
        if pad.direction() != gst::PadDirection::Src {
            return; // that's our own video going in
        }
        let (Some(pipeline), Some((app, peer))) = (weak_pipeline.upgrade(), get()) else { return };
        let kind = pad
            .current_caps()
            .and_then(|c| c.structure(0).and_then(|s| s.get::<String>("media").ok()))
            .unwrap_or_else(|| "media".into());
        // their voice (PROTOCOL.md: Voice): played (and metered), never a tile or the screen's sound
        let stream = incoming_stream(&peer.webrtc, pad).unwrap_or_default();
        if kind == "audio" && stream.starts_with("hotaru-voice-") {
            // heard only once we're in voice (and not deafened); who's speaking shows either way
            let silent = { let v = app.voice_state.lock().unwrap(); v.deaf || !v.on };
            let voice_gain = *peer.voice_gain.lock().unwrap();
            match crate::incoming::play_voice(&pipeline, pad, app.ui.wants_media(), silent, voice_gain) {
                Ok((branch, volume)) => {
                    *peer.voice_in.lock().unwrap() = Some(volume);
                    if let Some(old) = peer.branches.lock().unwrap().insert("voice".into(), branch)
                        && old.pad != *pad {
                            old.remove(&pipeline);
                        }
                }
                Err(e) => {
                    app.problem("voice", format!("can't play {}'s voice: {e:#}", peer.name()));
                    if let Ok(sink) = gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build()
                        && pipeline.add(&sink).is_ok() && sink.sync_state_with_parent().is_ok() {
                            let _ = pad.link(&sink.static_pad("sink").expect("fakesink has a sink pad"));
                        }
                }
            }
            app.ui.event(Event::Hearing { name: peer.name() });
            return;
        }
        // their camera (PROTOCOL.md: Camera): its own tile, next to their screen's
        if kind == "video" && stream.starts_with("hotaru-camera-") {
            let id = format!("{}/camera", peer.key);
            let branch = if app.ui.wants_media() {
                let (ui, id) = (app.ui.clone(), id.clone());
                crate::incoming::show_video(&pipeline, pad, move |frame| ui.event(Event::Frame { id: id.clone(), frame }))
            } else {
                Err(anyhow::anyhow!("not shown"))
            };
            match branch {
                Ok(branch) => {
                    if let Some(old) = peer.branches.lock().unwrap().insert("camera".into(), branch)
                        && old.pad != *pad {
                            old.remove(&pipeline);
                        }
                }
                Err(e) => {
                    if app.ui.wants_media() {
                        app.problem("media", format!("can't show {}'s camera: {e:#}", peer.name()));
                    }
                    if let Ok(sink) = gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build()
                        && pipeline.add(&sink).is_ok() && sink.sync_state_with_parent().is_ok() {
                            let _ = pad.link(&sink.static_pad("sink").expect("fakesink has a sink pad"));
                        }
                }
            }
            app.ui.event(Event::RemoteMedia { id, name: peer.name(), kind: "camera".into() });
            return;
        }
        let branch = match kind.as_str() {
            "video" if app.ui.wants_media() => {
                let (ui, id) = (app.ui.clone(), peer.key.clone());
                crate::incoming::show_video(&pipeline, pad, move |frame| ui.event(Event::Frame { id: id.clone(), frame }))
            }
            "audio" if app.ui.wants_media() => {
                let (volume, muted) = *peer.volume.lock().unwrap();
                crate::incoming::play_audio(&pipeline, pad, volume, muted).map(|(branch, level)| {
                    *peer.volume_element.lock().unwrap() = Some(level);
                    branch
                })
            }
            _ => Err(anyhow::anyhow!("not shown")),
        };
        match branch {
            // one stream of each kind per person: a new one (they shared again) replaces the old
            Ok(branch) => {
                if let Some(old) = peer.branches.lock().unwrap().insert(kind.clone(), branch)
                    && old.pad != *pad {
                        old.remove(&pipeline);
                    }
            }
            Err(e) => {
                if app.ui.wants_media() && (kind == "video" || kind == "audio") {
                    app.problem("media", format!("can't play {}'s {kind}: {e:#}", peer.name()));
                }
                let Ok(sink) = gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build() else { return };
                if pipeline.add(&sink).is_ok() && sink.sync_state_with_parent().is_ok() {
                    let _ = pad.link(&sink.static_pad("sink").expect("fakesink has a sink pad"));
                }
            }
        }
        app.ui.event(Event::RemoteMedia { id: peer.key.clone(), name: peer.name(), kind });
    });

    // errors inside webrtcbin are posted on the bus, not returned: print them
    let bus = pipeline.bus().expect("pipelines have a bus");
    let (peer_id, ui, get) = (id.to_string(), app.ui.clone(), both.clone());
    std::thread::spawn(move || {
        let mut meter = crate::voice::Meter::default();
        for msg in bus.iter_timed(gst::ClockTime::NONE) {
            if crate::util::is_bus_watch_done(&msg) {
                break;
            }
            match msg.view() {
                // their voice's level: speaking or not
                gst::MessageView::Element(e) if msg.src().is_some_and(|s| s.name().starts_with("voicemeter")) => {
                    if let (Some(change), Some((app, peer))) = (e.structure().and_then(|s| meter.update(s)), get()) {
                        let speaking_id = {
                            let peer_cid = peer.cid.lock().unwrap().clone();
                            let owner_cid = if !peer_cid.is_empty() {
                                app.mic_owners.lock().unwrap().get(&peer_cid).cloned()
                            } else {
                                None
                            };
                            match owner_cid {
                                Some(ocid) if ocid == app.cid => crate::events::ME.to_string(),
                                Some(ocid) => app
                                    .all_peers()
                                    .into_iter()
                                    .find(|p| *p.cid.lock().unwrap() == ocid)
                                    .map(|p| p.key.clone())
                                    .unwrap_or_else(|| peer.key.clone()),
                                None => peer.key.clone(),
                            }
                        };
                        ui.event(Event::Speaking { id: speaking_id, speaking: change });
                    }
                }
                // the chat transport errors out whenever someone leaves abruptly: that's
                // "X left", not a problem. For an old connection (from before a server
                // reconnect) it's the only sign they left: no server tells us any more.
                gst::MessageView::Error(e) if msg.src().is_some_and(|s| s.name().starts_with("sctp")) => {
                    debug(format!("peer {peer_id}: chat transport closed: {}", e.error()));
                    if let Some((app, peer)) = get()
                        && peer.orphan.load(Ordering::SeqCst) {
                            drop_orphan(&app, &peer, PeerChange::Left);
                            break;
                        }
                }
                gst::MessageView::Error(e) => ui.event(Event::Problem("webrtc", format!("peer {peer_id}: {} ({:?})", e.error(), e.debug()))),
                gst::MessageView::Warning(w) => debug(format!("peer {peer_id} warning: {} ({:?})", w.error(), w.debug())),
                gst::MessageView::Eos(_) => break,
                _ => {}
            }
        }
    });
    let get = both.clone();
    webrtc.connect_notify(Some("signaling-state"), move |w, _| {
        if let Some((_, peer)) = get() {
            debug(format!("peer {}: signaling {:?}", peer.id(), w.property::<WebRTCSignalingState>("signaling-state")));
        }
    });

    app.peers.lock().unwrap().insert(id.to_string(), peer.clone());
    pipeline.set_state(gst::State::Playing).context("could not start WebRTC")?;

    if initiator {
        // the newcomer opens the chat channel, which also makes it send the first offer
        let dc = webrtc.emit_by_name::<WebRTCDataChannel>("create-data-channel", &[&"chat", &None::<gst::Structure>]);
        setup_chat_channel(app, &peer, dc);
        peer.can_offer.store(true, Ordering::SeqCst);
        attach_media(app, &peer); // if we're already sharing, the first offer carries it too
        attach_voice(app, &peer); // the same for our voice
        attach_camera(app, &peer); // and our camera
        negotiate(app, &peer); // in case webrtcbin's request came before we were ready
    }
    Ok(peer)
}
