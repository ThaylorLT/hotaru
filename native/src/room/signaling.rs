//! Signaling: the server's messages, who connects to whom, and offers and answers (the
//! "perfect negotiation" pattern, as in the website).

use super::*;

pub(super) fn on_server_message(app: &Arc<App>, v: Value) -> Result<()> {
    let id = |key: &str| v[key].as_str().unwrap_or("").to_string();
    match v["type"].as_str() {
        Some("welcome") => {
            *app.my_id.lock().unwrap() = id("id"); // run() announces it once this returns
            app.pending.lock().unwrap().clear(); // ids from an earlier server session
            for peer_id in v["peers"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                app.pending.lock().unwrap().insert(peer_id.to_string(), (true, false));
                app.signal_id(peer_id, hello(app));
            }
        }
        Some("peer-joined") => {
            app.pending.lock().unwrap().insert(id("id"), (false, true));
            app.signal_id(&id("id"), hello(app));
        }
        Some("peer-left") => {
            app.pending.lock().unwrap().remove(&id("id"));
            let peer = app.peers.lock().unwrap().remove(&id("id"));
            if let Some(peer) = peer {
                close_peer(app, &peer, PeerChange::Left);
            }
        }
        Some("full") => bail!("this room is full (8 people)"),
        Some("signal") => {
            let from = id("from");
            match app.room.unseal(v["data"].as_str().unwrap_or(""), &from, &app.my_id()) {
                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(payload) => on_signal(app, &from, payload),
                    Err(_) => app.problem("room", "dropped a malformed message"),
                },
                Err(_) => app.problem("room", "dropped a message that failed decryption"),
            }
        }
        _ => {}
    }
    Ok(())
}

/// "keep": everyone we still have a working connection to (PROTOCOL.md: Server restarts)
pub(super) fn hello(app: &App) -> Value {
    let keep: Vec<String> = app
        .all_peers()
        .iter()
        .filter(|p| !p.retired.load(Ordering::SeqCst))
        .map(|p| p.cid.lock().unwrap().clone())
        .filter(|c| !c.is_empty())
        .collect();
    json!({ "hello": { "name": app.name, "rollback": false, "cid": app.cid, "keep": keep, "reconnect": true } })
}

/// Their hello, on a server id we have no connection for yet: keep the connection we already have
/// to them, if both sides still have it (each side's hello lists who it keeps), or make a new one.
pub(super) fn connection_for(app: &Arc<App>, from: &str, hello: &Value) -> Option<Arc<Peer>> {
    let (initiator, is_new) = app.pending.lock().unwrap().remove(from)?;
    let cid = hello["cid"].as_str().unwrap_or("");
    let they_keep = hello["keep"].as_array().is_some_and(|k| k.iter().any(|c| c.as_str() == Some(app.cid.as_str())));
    if !cid.is_empty() && they_keep
        && let Some(peer) = adopt(app, from, cid) {
            return Some(peer);
        }
    match create_peer(app, from, initiator) {
        Ok(peer) => {
            peer.is_new.store(is_new, Ordering::SeqCst);
            Some(peer)
        }
        Err(e) => {
            app.problem("webrtc", format!("{e:#}"));
            None
        }
    }
}

/// Keep a working connection to this person (from before a server reconnect, ours or theirs) on
/// their new server id: nothing is torn down, their screen and voice play on.
pub(super) fn adopt(app: &Arc<App>, id: &str, cid: &str) -> Option<Arc<Peer>> {
    let same = |p: &Arc<Peer>| *p.cid.lock().unwrap() == cid && !peer_dead(p) && !p.retired.load(Ordering::SeqCst);
    let peer = {
        let mut orphans = app.orphans.lock().unwrap();
        match orphans.iter().position(same) {
            Some(i) => Some(orphans.remove(i)),
            None => {
                let mut peers = app.peers.lock().unwrap();
                let old = peers.iter().find(|(_, p)| same(p)).map(|(k, _)| k.clone());
                old.and_then(|k| peers.remove(&k))
            }
        }
    }?;
    debug(format!("peer {}: kept as peer {id} (same connection, new server id)", peer.id()));
    *peer.id.lock().unwrap() = id.to_string();
    let number = |s: &str| s.parse::<u64>().unwrap_or(0);
    peer.polite.store(number(&app.my_id()) > number(id), Ordering::SeqCst); // a browser: see on_signal
    peer.is_new.store(false, Ordering::SeqCst);
    app.peers.lock().unwrap().insert(id.to_string(), peer.clone());
    peer.orphan.store(false, Ordering::SeqCst);
    app.ui.event(Event::Peer { id: peer.key.clone(), name: peer.name(), change: PeerChange::Kept });
    // whatever changed while it couldn't be renegotiated (voice started, an offer that waited)
    let app2 = app.clone();
    let peer2 = peer.clone();
    app.runtime.spawn_blocking(move || {
        attach_voice(&app2, &peer2);
        negotiate_if_wanted(&app2, &peer2);
    });
    Some(peer)
}

pub(super) fn peer_dead(peer: &Peer) -> bool {
    matches!(
        peer.webrtc.property::<WebRTCPeerConnectionState>("connection-state"),
        WebRTCPeerConnectionState::Failed | WebRTCPeerConnectionState::Closed
    )
}

pub(super) fn on_signal(app: &Arc<App>, from: &str, data: Value) {
    let peer = match (app.peer(from), data.get("hello")) {
        (Some(peer), _) => peer,
        (None, Some(hello)) => match connection_for(app, from, hello) {
            Some(peer) => peer,
            None => return,
        },
        (None, None) => return,
    };
    if data.get("reconnect").is_some() {
        // their connection to us failed: they're making a fresh one; so do we (once: a second
        // request for the same trouble comes while the fresh one is young)
        if peer.made.elapsed() > Duration::from_secs(5) {
            rebuild(app, &peer);
        }
        return;
    }
    if let Some(hello) = data.get("hello") {
        let name = truncate(hello["name"].as_str().unwrap_or("anon"), 32);
        peer.can_rebuild.store(hello["reconnect"] == true, Ordering::SeqCst);
        *peer.name.lock().unwrap() = name.clone();
        if hello["rollback"] != false {
            peer.polite.store(false, Ordering::SeqCst); // a browser: it rolls back, we don't
        }
        // the same person as an old connection from before a reconnect: this one replaces it
        let cid = truncate(hello["cid"].as_str().unwrap_or(""), 64);
        // (or one whose old connection just ended: they dropped it first). Both lists are looked at
        // under the orphans lock, which drop_orphan holds while moving one from the first to the second.
        let (replaces, was_gone) = if cid.is_empty() {
            (None, None)
        } else {
            let orphans = app.orphans.lock().unwrap();
            match orphans.iter().find(|o| *o.cid.lock().unwrap() == cid) {
                Some(old) => (Some(old.clone()), None),
                None => (None, app.gone.lock().unwrap().remove(&cid)),
            }
        };
        // or the same person on another current connection: the old one died without the server
        // noticing yet (it says peer-left for it later). One connection per person, the newest.
        let stale = if cid.is_empty() {
            None
        } else {
            let mut peers = app.peers.lock().unwrap();
            let old = peers.iter().find(|(_, p)| !Arc::ptr_eq(p, &peer) && *p.cid.lock().unwrap() == cid).map(|(k, _)| k.clone());
            old.and_then(|k| peers.remove(&k))
        };
        if let Some(old) = &stale {
            close_peer(app, old, PeerChange::Replaced);
        }
        *peer.cid.lock().unwrap() = cid.clone();
        if let Some(old) = &replaces {
            drop_orphan(app, old, PeerChange::Replaced);
        } else if let Some((old_key, old_name)) = &was_gone {
            app.ui.event(Event::Peer { id: old_key.clone(), name: old_name.clone(), change: PeerChange::Replaced });
        }
        let change = match (replaces.is_some() || was_gone.is_some() || stale.is_some(), peer.is_new.swap(false, Ordering::SeqCst)) {
            (true, _) => PeerChange::Here, // no "joined" for someone who never left
            (false, true) => PeerChange::Joined,
            (false, false) => PeerChange::Here,
        };
        app.ui.event(Event::Peer { id: peer.key.clone(), name, change });
        if let Some(owner_cid) = app.mic_owners.lock().unwrap().get(&cid).cloned() {
            app.ui.event(Event::PeerMicHidden { id: peer.key.clone(), hidden: true });
            if let Some(owner) = app.all_peers().into_iter().find(|p| *p.cid.lock().unwrap() == owner_cid) {
                let gain = *owner.voice_gain.lock().unwrap();
                *peer.voice_gain.lock().unwrap() = gain;
                if let Some(vol) = peer.voice_in.lock().unwrap().as_ref() {
                    vol.set_property("volume", gain);
                }
            }
        }
    } else if data.get("cameraOff").is_some() {
        app.ui.event(Event::RemoteCameraOff { id: format!("{}/camera", peer.key), name: peer.name() });
    } else if data.get("stopped").is_some() {
        app.ui.event(Event::RemoteStopped { id: peer.key.clone(), name: peer.name() });
    } else if let Some(desc) = data.get("description") {
        on_description(app, &peer, desc);
    } else if let Some(c) = data.get("candidate") {
        let candidate = c["candidate"].as_str().unwrap_or("");
        if !candidate.is_empty() {
            let mline = c["sdpMLineIndex"].as_u64().unwrap_or(0) as u32;
            peer.webrtc.emit_by_name::<()>("add-ice-candidate", &[&mline, &candidate]);
        }
    }
}

pub(super) fn send_description(app: &App, peer: &Peer, desc: &WebRTCSessionDescription) {
    let kind = if desc.type_() == WebRTCSDPType::Offer { "offer" } else { "answer" };
    match desc.sdp().as_text() {
        Ok(sdp) => {
            record_payload_types(peer, &sdp);
            let sdp = for_browsers(&sdp);
            let summary: Vec<&str> = sdp.lines().filter(|l| l.starts_with("m=") || matches!(*l, "a=sendrecv" | "a=sendonly" | "a=recvonly" | "a=inactive") || l.starts_with("a=rtpmap")).collect();
            if debug_sdp() {
                debug(format!("peer {}: our {kind}:\n{sdp}", peer.id()));
            } else {
                debug(format!("peer {}: our {kind}:\n    {}", peer.id(), summary.join("\n    ")));
            }
            app.signal(peer, json!({ "description": { "type": kind, "sdp": sdp } }))
        }
        Err(e) => app.problem("webrtc", format!("could not serialize {kind}: {e}")),
    }
}

/// Perfect negotiation, same rules as the website.
pub(super) fn on_description(app: &Arc<App>, peer: &Arc<Peer>, desc: &Value) {
    let sdp_type = match desc["type"].as_str() {
        Some("offer") => WebRTCSDPType::Offer,
        Some("answer") => WebRTCSDPType::Answer,
        _ => return,
    };
    let Ok(sdp) = gst_sdp::SDPMessage::parse_buffer(desc["sdp"].as_str().unwrap_or("").as_bytes()) else {
        app.problem("webrtc", "could not parse the remote description");
        return;
    };
    if debug_sdp() {
        debug(format!("peer {}: their {}:\n{}", peer.id(), desc["type"].as_str().unwrap_or("?"), desc["sdp"].as_str().unwrap_or("")));
    }
    record_payload_types(peer, desc["sdp"].as_str().unwrap_or(""));
    let description = WebRTCSessionDescription::new(sdp_type, sdp);

    if sdp_type == WebRTCSDPType::Answer {
        debug(format!("peer {}: got answer", peer.id()));
        note_dtls_role(peer, desc["sdp"].as_str().unwrap_or(""));
        {
            // Our offer is answered. An offer of theirs that came before this answer was taken
            // back on their side; one that comes after it is new, and webrtcbin applies it after
            // this answer (in order), even though that hasn't happened yet.
            let mut nego = peer.nego.lock().unwrap();
            nego.outstanding = false;
            nego.set_aside = None;
        }
        let (peer2, ui, app2) = (peer.clone(), app.ui.clone(), app.clone());
        let applied = gst::Promise::with_change_func(move |reply| {
            if let Some(e) = promise_error(&reply) {
                ui.event(Event::Problem("webrtc", format!("could not apply {}'s answer: {e}", peer2.name())));
            }
            negotiate_if_wanted(&app2, &peer2);
        });
        peer.webrtc.emit_by_name::<()>("set-remote-description", &[&description, &applied]);
        return;
    }

    let polite = peer.polite.load(Ordering::SeqCst);
    let collision = {
        let mut nego = peer.nego.lock().unwrap();
        let collision = nego.creating || nego.outstanding;
        if collision && !polite {
            // we're impolite: the other side drops its offer and answers ours
            nego.set_aside = Some(desc.clone());
            debug(format!("peer {}: their offer set aside, ours is on its way", peer.id()));
            return;
        }
        nego.generation += 1; // an offer of ours still being created won't go out
        nego.outstanding = false;
        collision
    };
    if collision {
        // we're polite: drop our own pending offer, then take theirs
        let rollback = WebRTCSessionDescription::new(WebRTCSDPType::Rollback, gst_sdp::SDPMessage::new());
        let (peer2, ui) = (peer.clone(), app.ui.clone());
        let rolled_back = gst::Promise::with_change_func(move |reply| {
            if let Some(e) = promise_error(&reply) {
                ui.event(Event::Problem("webrtc", format!("could not take back our offer to {}: {e}", peer2.name())));
            }
        });
        peer.webrtc.emit_by_name::<()>("set-local-description", &[&rollback, &rolled_back]);
    }
    note_dtls_role(peer, desc["sdp"].as_str().unwrap_or(""));
    debug(format!("peer {}: got offer (polite={polite}, collision={collision})", peer.id()));
    let (app, peer2) = (app.clone(), peer.clone());
    let after_remote = gst::Promise::with_change_func(move |reply| {
        if let Some(e) = promise_error(&reply) {
            app.problem("webrtc", format!("could not apply {}'s offer: {e}", peer2.name()));
            return;
        }
        receive_only(&peer2);
        debug(format!("peer {}: offer applied, creating answer", peer2.id()));
        let (app, peer3) = (app.clone(), peer2.clone());
        let answered = gst::Promise::with_change_func(move |reply| match reply {
            Ok(Some(s)) => match s.get::<WebRTCSessionDescription>("answer") {
                Ok(answer) => {
                    let answer = keep_dtls_role(&peer3, answer);
                    // queue it in webrtcbin before sending it: their next offer could otherwise
                    // get queued ahead of it. Our ICE candidates still come after the answer: this
                    // runs on webrtcbin's own thread, which only applies it once we return.
                    let (app4, peer4) = (app.clone(), peer3.clone());
                    let applied = gst::Promise::with_change_func(move |_| negotiate_if_wanted(&app4, &peer4));
                    peer3.webrtc.emit_by_name::<()>("set-local-description", &[&answer, &applied]);
                    send_description(&app, &peer3, &answer);
                    debug(format!("peer {}: answer sent", peer3.id()));
                    // first offer answered: from now on we may offer too, e.g. our screen
                    if !peer3.can_offer.swap(true, Ordering::SeqCst) {
                        attach_media(&app, &peer3);
                        attach_voice(&app, &peer3);
                        attach_camera(&app, &peer3);
                    }
                }
                Err(_) => app.problem("webrtc", format!("could not create an answer: {s}")),
            },
            _ => app.problem("webrtc", "could not create an answer"),
        });
        peer2.webrtc.emit_by_name::<()>("create-answer", &[&None::<gst::Structure>, &answered]);
    });
    peer.webrtc.emit_by_name::<()>("set-remote-description", &[&description, &after_remote]);
}

/// Their a=setup tells us our DTLS role (actpass decides nothing). See `Peer::dtls_server`.
pub(super) fn note_dtls_role(peer: &Peer, remote_sdp: &str) {
    if remote_sdp.contains("a=setup:active") {
        peer.dtls_server.store(true, Ordering::SeqCst);
    } else if remote_sdp.contains("a=setup:passive") {
        peer.dtls_server.store(false, Ordering::SeqCst);
    }
}

/// While we're the DTLS server, our answers must say passive and our offers actpass (never active).
pub(super) fn keep_dtls_role(peer: &Peer, desc: WebRTCSessionDescription) -> WebRTCSessionDescription {
    if !peer.dtls_server.load(Ordering::SeqCst) {
        return desc;
    }
    let Ok(text) = desc.sdp().as_text() else { return desc };
    if !text.contains("a=setup:active") {
        return desc;
    }
    let kind = desc.type_();
    let keep = if kind == WebRTCSDPType::Answer { "a=setup:passive" } else { "a=setup:actpass" };
    match gst_sdp::SDPMessage::parse_buffer(text.replace("a=setup:active", keep).as_bytes()) {
        Ok(sdp) => {
            debug(format!("peer {}: {keep} kept in our SDP (we're the DTLS server)", peer.id()));
            WebRTCSessionDescription::new(kind, sdp)
        }
        Err(_) => desc,
    }
}

pub(super) fn negotiate(app: &Arc<App>, peer: &Arc<Peer>) {
    if peer.orphan.load(Ordering::SeqCst) {
        // no server to send it through: once the connection is kept on a new id (adopt)
        peer.nego.lock().unwrap().wanted = true;
        return;
    }
    if !peer.can_offer.load(Ordering::SeqCst) {
        debug(format!("peer {}: negotiation-needed ignored (not our turn to offer yet)", peer.id()));
        return;
    }
    if peer.dc.lock().unwrap().is_none() {
        // webrtcbin leaves the chat out of offers until its channel is open on our side, and
        // browsers reject an offer that drops it: wait (setup_chat_channel calls us again)
        debug(format!("peer {}: offer waits for the chat channel", peer.id()));
        return;
    }
    if peer.media_waiting.load(Ordering::SeqCst) > 0 {
        debug(format!("peer {}: offer waits for our first audio/video data", peer.id()));
        return; // the caps probes in add_input call us again
    }
    let generation = {
        let mut nego = peer.nego.lock().unwrap();
        if nego.creating || nego.outstanding || peer.signaling_state() != WebRTCSignalingState::Stable {
            nego.wanted = true; // mid-negotiation: again once it's done
            return;
        }
        nego.creating = true;
        nego.wanted = false;
        nego.generation
    };
    let (app, peer2) = (app.clone(), peer.clone());
    let created = gst::Promise::with_change_func(move |reply| {
        let offer = match reply {
            Ok(Some(s)) => s.get::<WebRTCSessionDescription>("offer").ok(),
            _ => None,
        };
        let mut nego = peer2.nego.lock().unwrap();
        nego.creating = false;
        if let Some(offer) = offer {
            // media added while the offer was being made: its stream id (msid) isn't in it yet, and
            // browsers would show it as a separate, empty tile. Its first data asks again.
            let media_ready = peer2.media_waiting.load(Ordering::SeqCst) == 0;
            if nego.generation == generation && media_ready && peer2.signaling_state() == WebRTCSignalingState::Stable {
                nego.outstanding = true;
                // let go before webrtcbin sees it: on a connection that's closing, it refuses the
                // offer right away, on this thread, and `applied` below needs this lock (holding it
                // here deadlocked webrtcbin's thread, and with it closing the connection)
                drop(nego);
                let offer = keep_dtls_role(&peer2, offer);
                debug(format!("peer {}: sending offer", peer2.id()));
                let (peer3, app3) = (peer2.clone(), app.clone());
                let applied = gst::Promise::with_change_func(move |reply| {
                    if let Some(e) = promise_error(&reply) {
                        // a connection that's closing (they left meanwhile) refuses it: nothing to say
                        if app3.peer_by_key(&peer3.key).is_some() {
                            app3.ui.event(Event::Problem("webrtc", format!("could not apply our offer to {}: {e}", peer3.name())));
                        }
                        let set_aside = {
                            let mut nego = peer3.nego.lock().unwrap();
                            nego.outstanding = false;
                            nego.set_aside.take()
                        };
                        if let Some(desc) = set_aside {
                            on_description(&app3, &peer3, &desc);
                        }
                    }
                });
                // queued before it's sent, or a quick answer could get queued ahead of it (same as
                // for answers: this runs on webrtcbin's thread, so candidates still come after)
                peer2.webrtc.emit_by_name::<()>("set-local-description", &[&offer, &applied]);
                send_description(&app, &peer2, &offer);
                return;
            }
        }
        // ours isn't going out after all: take theirs if we set one aside for it, and offer again
        // once that's done
        nego.wanted = true;
        let set_aside = nego.set_aside.take();
        drop(nego);
        if let Some(desc) = set_aside {
            on_description(&app, &peer2, &desc);
        }
    });
    peer.webrtc.emit_by_name::<()>("create-offer", &[&None::<gst::Structure>, &created]);
}

/// Transceivers webrtcbin made for their media copy their offer's "sendonly", which would let it
/// hand one of them to our own video later: they only ever receive. Done once their offer is applied:
/// changing a direction from on-new-transceiver (while it's being applied) runs webrtcbin's
/// negotiation check mid-update, which aborts on an assertion (seen with GStreamer 1.28).
pub(super) fn receive_only(peer: &Peer) {
    let mut ours: Vec<WebRTCRTPTransceiver> = peer.media.lock().unwrap().as_ref().map(|m| m.transceivers.to_vec()).unwrap_or_default();
    ours.extend(peer.voice_out.lock().unwrap().as_ref().map(|(_, t)| t.clone())); // our voice sends too
    for i in 0.. {
        let Some(t) = peer.webrtc.emit_by_name::<Option<WebRTCRTPTransceiver>>("get-transceiver", &[&i]) else { break };
        if !ours.contains(&t) && t.property::<WebRTCRTPTransceiverDirection>("direction") == WebRTCRTPTransceiverDirection::Sendonly {
            t.set_property("direction", WebRTCRTPTransceiverDirection::Recvonly);
        }
    }
}

/// An offer was asked for while we were busy (see `Nego::wanted`): make it now.
pub(super) fn negotiate_if_wanted(app: &Arc<App>, peer: &Arc<Peer>) {
    let wanted = std::mem::take(&mut peer.nego.lock().unwrap().wanted);
    if wanted {
        negotiate(app, peer);
    }
}
