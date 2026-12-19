//! Sharing our screen: starting, switching and stopping it, and handing the encoded video and
//! sound to everyone's connection.

use super::*;

pub(super) async fn start_share(app: &Arc<App>) {
    if app.voice.lock().unwrap().is_none() {
        app.ui.event(Event::ShareStopped { reason: "join voice to share your screen: screens are for the people in the call".into() });
        return;
    }
    if app.share.lock().unwrap().is_some() {
        app.say("media", "already sharing (/switch to pick something else)");
        return;
    }
    app.say("media", "pick a screen or window in the dialog…");
    let since = SystemTime::now();
    let media = app.media.lock().unwrap().clone();
    let bitrate = app.bitrate_kbps.unwrap_or_else(|| media.bitrate_kbps());
    let share = match Share::start(bitrate, quality(&media), app.ui.clone()).await {
        Ok(share) => share,
        Err(e) if e.is::<crate::events::Cancelled>() => {
            app.ui.event(Event::ShareStopped { reason: crate::events::SHARE_CANCELLED.into() });
            return;
        }
        Err(e) => {
            app.ui.event(Event::ShareStopped { reason: format!("could not share: {e:#}") });
            return;
        }
    };
    app.ui.event(Event::Sharing { description: share.description.clone() });
    super::voice::set_voice(app, |v| v.sharing = true); // people outside the call see it in the list
    // the capture can also end on its own (closed window, compositor's "stop" button, an error)
    let (bus, weak_app) = (share.bus(), Arc::downgrade(app));
    std::thread::spawn(move || {
        for msg in bus.iter_timed(gst::ClockTime::NONE) {
            if crate::util::is_bus_watch_done(&msg) {
                break; // stopped with /stop
            }
            let reason = match msg.view() {
                gst::MessageView::Eos(_) => "the shared screen or window went away".to_string(),
                gst::MessageView::Error(e) => format!("screen capture failed: {} ({:?})", e.error(), e.debug()),
                gst::MessageView::Warning(w) => {
                    let from = msg.src().map(|s| s.name().to_string()).unwrap_or_default();
                    debug(format!("share warning from {from}: {} ({:?})", w.error(), w.debug()));
                    continue;
                }
                _ => continue,
            };
            if let Some(app) = weak_app.upgrade() {
                stop_share(&app, &reason);
            }
            break;
        }
    });
    // Windows: we know exactly what was picked, so its sound needs no questions
    #[cfg(target_os = "windows")]
    {
        let _ = since;
        share.start_audio();
    }
    #[cfg(not(target_os = "windows"))]
    if let Some(target) = audio_target(app, since).await {
        share.set_audio_target(target);
    }
    *app.share.lock().unwrap() = Some(share);
    let peers: Vec<_> = app.peers.lock().unwrap().values().cloned().collect();
    for peer in peers {
        attach_media(app, &peer);
    }
}

/// Whose audio goes with this share: what the picker wrapper saw (see picker.rs), or ask.
#[cfg_attr(target_os = "windows", allow(dead_code))] // Linux only (Windows: start_audio)
pub(super) async fn audio_target(app: &Arc<App>, since: SystemTime) -> Option<picker::Target> {
    if !cfg!(target_os = "linux") {
        app.ui.event(Event::Audio("no audio: sharing an app's sound isn't supported on this system yet".into()));
        return None;
    }
    if let Ok(pid) = std::env::var("HOTARU_FAKE_AUDIO_PID") {
        // tests: like picking the window of this process
        return Some(picker::Target::Window { pid: pid.parse().ok()?, name: "test app".into() });
    }
    if let Some(pick) = picker::last_pick(since) {
        let hypr = picker::Hypr::query().unwrap_or_default();
        match picker::target_for(&pick, &hypr) {
            Some(target) => return Some(target),
            None => app.ui.event(Event::Audio("couldn't tell which app that window belongs to".into())),
        }
    } else if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        app.ui.event(Event::Audio("tip: run `hotaru setup` once, and the audio will match what you pick".into()));
    }
    // ask: the apps playing sound right now
    let streams = match crate::share::app_audio::list_app_streams() {
        Ok(s) => s,
        Err(e) => {
            debug(format!("can't list apps' audio: {e:#}"));
            app.ui.event(Event::Audio("no audio (couldn't list the apps playing sound)".into()));
            return None;
        }
    };
    let mut apps: Vec<String> = Vec::new();
    for s in streams.iter().filter(|s| !picker::is_voice_chat(&s.app) && !picker::is_voice_chat(&s.binary)) {
        if !apps.contains(&s.app) {
            apps.push(s.app.clone());
        }
    }
    if apps.is_empty() {
        app.ui.event(Event::Audio("no app is playing sound, so the share has no audio".into()));
        return None;
    }
    let (reply, answer) = tokio::sync::oneshot::channel();
    app.ui.event(Event::AskAudioApp { apps, reply });
    answer.await.ok().flatten().map(|name| picker::Target::App { name })
}

/// Share something else without stopping: viewers keep their connection and just see the new
/// picture (and hear its sound). Cancelling the picker keeps sharing what was shared.
pub(super) async fn switch_share(app: &Arc<App>) {
    let Some(gpu_frames) = app.share.lock().unwrap().as_ref().map(|s| s.gpu_frames()) else {
        app.say("media", "not sharing (/share first)");
        return;
    };
    app.say("media", "pick what to share instead…");
    let since = SystemTime::now();
    let quality = quality(&app.media.lock().unwrap());
    let source = match crate::share::Source::open(&app.ui, gpu_frames, quality).await {
        Ok(source) => source,
        Err(e) if e.is::<crate::events::Cancelled>() => {
            app.say("media", "still sharing the same thing");
            return;
        }
        Err(e) => {
            app.say("media", format!("could not switch: {e:#}"));
            return;
        }
    };
    let switched = {
        let mut guard = app.share.lock().unwrap();
        let Some(share) = guard.as_mut() else { return }; // stopped meanwhile
        share.switch_to(source).map(|old_portal| {
            #[cfg(target_os = "windows")]
            share.start_audio(); // the new window's app, or everything for a screen
            (old_portal, share.description.clone())
        })
    };
    match switched {
        Ok((old_portal, description)) => {
            if let Some(portal) = old_portal {
                app.runtime.spawn(portal.close());
            }
            app.say("media", format!("now sharing: {description}"));
            app.ui.event(Event::Sharing { description });
            #[cfg(not(target_os = "windows"))]
            if let Some(target) = audio_target(app, since).await
                && let Some(share) = app.share.lock().unwrap().as_ref() {
                    share.set_audio_target(target);
                }
            #[cfg(target_os = "windows")]
            let _ = since;
        }
        Err(e) => stop_share(app, &format!("could not switch: {e:#}")),
    }
}

pub(super) fn stop_share(app: &Arc<App>, reason: &str) {
    let Some(share) = app.share.lock().unwrap().take() else { return };
    if let Some(portal) = share.stop() {
        app.runtime.spawn(portal.close());
    }
    let peers: Vec<_> = app.peers.lock().unwrap().values().cloned().collect();
    for peer in peers {
        let had_media = match peer.media.lock().unwrap().as_ref() {
            Some(m) => {
                for t in &m.transceivers {
                    t.set_property("direction", WebRTCRTPTransceiverDirection::Inactive);
                }
                true
            }
            None => false,
        };
        if had_media {
            app.signal(&peer, json!({ "stopped": true })); // their tile goes away right now
            negotiate(app, &peer);
        }
    }
    super::voice::set_voice(app, |v| v.sharing = false);
    app.ui.event(Event::ShareStopped { reason: reason.to_string() });
}

/// Whether they're in the call: screens and cameras go only to them (PROTOCOL.md: Calls).
pub(super) fn in_call(peer: &Peer) -> bool {
    peer.voice_state.lock().unwrap().is_some_and(|s| s.on)
}

/// They left the call: our screen and camera stop going to them.
pub(super) fn detach_call(app: &Arc<App>, peer: &Arc<Peer>) {
    let mut changed = false;
    if let Some(share) = app.share.lock().unwrap().as_ref() {
        share.remove_outputs(&peer.key);
    }
    if let Some(m) = peer.media.lock().unwrap().as_ref() {
        for t in &m.transceivers {
            t.set_property("direction", WebRTCRTPTransceiverDirection::Inactive);
        }
        changed = true;
    }
    if let Some(camera) = app.camera.lock().unwrap().as_ref() {
        camera.remove_output(&peer.key);
    }
    if let Some((_, t)) = peer.camera_out.lock().unwrap().as_ref() {
        t.set_property("direction", WebRTCRTPTransceiverDirection::Inactive);
        changed = true;
    }
    if changed {
        negotiate(app, peer);
    }
}

/// Send our screen and its audio to this peer, if we're sharing, they're in the call, and it's
/// our turn to offer (PROTOCOL.md).
pub(super) fn attach_media(app: &Arc<App>, peer: &Arc<Peer>) {
    if !peer.can_offer.load(Ordering::SeqCst) || !in_call(peer) {
        return; // after we've answered their first offer; in the call
    }
    let guard = app.share.lock().unwrap();
    let Some(share) = guard.as_ref() else { return };
    // already going to them: nothing changes, no new offer (as attach_voice)
    let mut unchanged = false;
    let existing = peer.media.lock().unwrap().as_ref().map(|m| {
        unchanged = m.transceivers.iter().all(|t| t.property::<WebRTCRTPTransceiverDirection>("direction") == WebRTCRTPTransceiverDirection::Sendonly);
        for t in &m.transceivers {
            t.set_property("direction", WebRTCRTPTransceiverDirection::Sendonly);
        }
        Inputs { video: m.inputs.video.clone(), audio: m.inputs.audio.clone() }
    });
    let inputs = match existing {
        Some(inputs) => inputs,
        None => match create_media_out(app, peer) {
            Ok(m) => {
                let inputs = Inputs { video: m.inputs.video.clone(), audio: m.inputs.audio.clone() };
                *peer.media.lock().unwrap() = Some(m);
                inputs
            }
            Err(e) => {
                app.problem("media", format!("could not send to {}: {e:#}", peer.name()));
                return;
            }
        },
    };
    share.add_outputs(&peer.key, &inputs);
    drop(guard);
    if !unchanged {
        negotiate(app, peer);
    }
}

/// Inside this peer's pipeline: appsrc (our H.264 / Opus) → RTP packets → webrtcbin.
pub(super) fn create_media_out(app: &Arc<App>, peer: &Arc<Peer>) -> Result<MediaOut> {
    let (video_pt, audio_pt) = pick_payload_types(peer);
    // what the offers say, whether or not data has gone through yet.
    // Video: asks browsers to report lost pictures (PLI/FIR): they become keyframe requests. No
    // profile-level-id here: rtph264pay would hold the encoder to that level (see for_browsers).
    let video_prefs = gst::Caps::builder("application/x-rtp")
        .field("media", "video")
        .field("encoding-name", "H264")
        .field("clock-rate", 90000i32)
        .field("payload", video_pt as i32)
        .field("packetization-mode", "1")
        .field("level-asymmetry-allowed", "1")
        .field("rtcp-fb-nack-pli", true)
        .field("rtcp-fb-ccm-fir", true)
        .build();
    // Audio: stereo Opus, like the website sends
    let audio_prefs = gst::Caps::builder("application/x-rtp")
        .field("media", "audio")
        .field("encoding-name", "OPUS")
        .field("clock-rate", 48000i32)
        .field("encoding-params", "2")
        .field("payload", audio_pt as i32)
        .field("minptime", "10")
        .field("useinbandfec", "1")
        .field("stereo", "1")
        .field("sprop-stereo", "1")
        .build();
    let video_pay = gst::ElementFactory::make("rtph264pay")
        .property("pt", video_pt)
        .property("mtu", 1200u32) // leaves room for TURN and VPN headers
        .property("config-interval", -1i32) // SPS/PPS with every keyframe
        .property_from_str("aggregate-mode", "zero-latency")
        .build()
        .context("rtph264pay missing (gst-plugins-good)")?;
    let audio_pay = gst::ElementFactory::make("rtpopuspay").property("pt", audio_pt).build().context("rtpopuspay missing (gst-plugins-good)")?;

    peer.media_waiting.fetch_add(2, Ordering::SeqCst);
    let (video, video_t) = add_input(app, peer, "screen-video", video_pay, &video_prefs, &app.msid)?;
    let (audio, audio_t) = add_input(app, peer, "screen-audio", audio_pay, &audio_prefs, &app.msid)?;

    // their browser lost a picture or just started: the encoder sends a keyframe
    let weak_app = Arc::downgrade(app);
    video.static_pad("src").context("appsrc has no src pad")?.add_probe(gst::PadProbeType::EVENT_UPSTREAM, move |_, info| {
        let is_keyframe_request = info.event().and_then(|e| e.structure()).is_some_and(|s| s.name() == "GstForceKeyUnit");
        if is_keyframe_request
            && let Some(share) = weak_app.upgrade().as_ref().and_then(|a| a.share.lock().ok())
                && let Some(share) = share.as_ref() {
                    debug("keyframe requested by a viewer");
                    share.request_keyframe();
                }
        gst::PadProbeReturn::Ok // appsrc just discards it
    });
    Ok(MediaOut { inputs: Inputs { video, audio }, transceivers: [video_t, audio_t] })
}

/// appsrc → payloader → a new sendonly transceiver of webrtcbin, in our stream (msid).
pub(super) fn add_input(app: &Arc<App>, peer: &Arc<Peer>, name: &str, pay: gst::Element, prefs: &gst::Caps, msid: &str) -> Result<(gst_app::AppSrc, WebRTCRTPTransceiver)> {
    // timestamps come from the sharing pipeline as they are (same clock: util::use_shared_clock)
    let appsrc = gst_app::AppSrc::builder().name(name).is_live(true).format(gst::Format::Time).build();
    // a stuck connection drops its oldest data instead of piling it up
    crate::util::set_if_supported(appsrc.upcast_ref(), "max-buffers", "60");
    crate::util::set_if_supported(appsrc.upcast_ref(), "leaky-type", "downstream");
    peer.pipeline.add_many([appsrc.upcast_ref(), &pay])?;
    appsrc.link(&pay)?;

    let sink = peer.webrtc.request_pad_simple("sink_%u").context("webrtcbin refused an input")?;
    if sink.find_property("msid").is_some() {
        sink.set_property("msid", msid); // the screen's video and audio: one stream, one tile
        debug(format!("{name}: msid {:?}", sink.property::<Option<String>>("msid")));
    }
    let transceiver = sink.property::<WebRTCRTPTransceiver>("transceiver");
    transceiver.set_property("direction", WebRTCRTPTransceiverDirection::Sendonly);
    transceiver.set_property("codec-preferences", prefs);

    let (weak_app, weak_peer) = (Arc::downgrade(app), Arc::downgrade(peer));
    sink.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        if !matches!(info.event().map(|e| e.type_()), Some(gst::EventType::Caps)) {
            return gst::PadProbeReturn::Ok;
        }
        if let (Some(app), Some(peer)) = (weak_app.upgrade(), weak_peer.upgrade())
            && peer.media_waiting.fetch_sub(1, Ordering::SeqCst) == 1 {
                let app2 = app.clone();
                app.runtime.spawn_blocking(move || negotiate(&app2, &peer)); // not on the media thread
            }
        gst::PadProbeReturn::Remove
    });
    pay.link_pads(Some("src"), &peer.webrtc, Some(&sink.name()))?;
    pay.sync_state_with_parent()?;
    appsrc.sync_state_with_parent()?;
    Ok((appsrc, transceiver))
}
