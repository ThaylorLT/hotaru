//! Voice (PROTOCOL.md: Voice) and the settings menu's microphone and stream settings.

use super::*;

/// The terminal's /set (the window's settings menu).
pub(super) fn set(media: &mut MediaSettings, what: &str) -> Result<()> {
    let (key, value) = what.split_once(' ').map(|(k, v)| (k, v.trim())).unwrap_or((what, ""));
    let on = || match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => bail!("{key} is on or off"),
    };
    match key {
        "mic" => media.mic = if value == "default" { String::new() } else { value.to_string() },
        "noise" => media.noise_suppression = on()?,
        "gain" => media.auto_gain = on()?,
        "volume" => media.mic_volume = value.parse::<u32>().ok().filter(|v| *v <= 200).context("volume is a percentage, 0 to 200")?,
        "ptt" => media.push_to_talk = on()?,
        "sensitivity" => media.sensitivity = value.parse::<u32>().ok().filter(|v| *v <= 100).context("sensitivity is 0 to 100 (0: always send)")?,
        "height" => media.max_height = value.parse().context("height is a number of pixels, or 0")?,
        "fps" => media.fps = value.parse::<u32>().ok().filter(|f| (1..=60).contains(f)).context("fps is 1 to 60")?,
        _ => bail!("no setting {key:?}"),
    }
    Ok(())
}

pub(super) fn quality(media: &MediaSettings) -> crate::share::Quality {
    crate::share::Quality { max_height: media.max_height, fps: media.fps }
}

/// When the microphone goes out: push-to-talk, or above the sensitivity.
pub(super) fn apply_gate(media: &MediaSettings) {
    crate::voice::set_gate(media.push_to_talk, media.sensitivity.min(100) as f32 / 100.0);
}

pub(super) fn mic_settings(media: &MediaSettings) -> crate::voice::MicSettings {
    crate::voice::MicSettings {
        device: media.mic.clone(),
        noise_suppression: media.noise_suppression,
        auto_gain: media.auto_gain,
        // automatic volume sets the level itself: our own volume then stays out of it
        volume: if media.auto_gain && crate::voice::processing_available() { 1.0 } else { media.mic_volume.min(200) as f64 / 100.0 },
    }
}

/// The settings menu changed something: a microphone in use switches at once (everyone keeps
/// hearing us); the stream settings are for the next share or switch.
pub(super) fn change_settings(app: &Arc<App>, media: MediaSettings) {
    apply_gate(&media);
    let old = std::mem::replace(&mut *app.media.lock().unwrap(), media.clone());
    if old.mic_volume != media.mic_volume
        && let Some(voice) = app.voice.lock().unwrap().as_ref() {
            voice.set_volume(mic_settings(&media).volume);
        }
    if !old.voice_changed(&media) {
        return;
    }
    let mut voice = app.voice.lock().unwrap();
    let Some(current) = voice.as_ref() else { return };
    match current.restart(&mic_settings(&media)) {
        Ok(new) => {
            if let Some(old) = voice.replace(new) {
                old.close();
            }
            drop(voice);
            app.say("voice", "microphone switched");
        }
        Err(e) => {
            drop(voice);
            app.problem("voice", format!("couldn't switch the microphone: {e:#}"));
        }
    }
}

pub(super) fn join_voice(app: &Arc<App>) {
    if app.voice.lock().unwrap().is_some() {
        return;
    }
    let weak = Arc::downgrade(app);
    apply_gate(&app.media.lock().unwrap());
    let mic = mic_settings(&app.media.lock().unwrap());
    let voice = match crate::voice::Voice::start(&mic, move |speaking| {
        if let Some(app) = weak.upgrade() {
            app.ui.event(Event::Speaking { id: crate::events::ME.into(), speaking });
        }
    }) {
        Ok(voice) => voice,
        Err(e) => return app.problem("voice", format!("couldn't join voice: {e:#}")),
    };
    if let Some(why) = voice.mic_missing()
        && app.phone_mic_cid.lock().unwrap().is_none()
    {
        app.problem("voice", format!("no microphone, so you're in voice listening only: others can't hear you ({why})"));
    }
    *app.voice.lock().unwrap() = Some(voice);
    set_voice(app, |v| v.on = true); // muted or deafened before joining: still so
    for peer in app.peers.lock().unwrap().values().cloned().collect::<Vec<_>>() {
        attach_voice(app, &peer);
    }
}

pub(super) fn leave_voice(app: &Arc<App>) {
    if app.voice.lock().unwrap().is_none() {
        return;
    }
    // screens and cameras are part of the call: leaving it ends ours
    super::media::stop_share(app, "you left voice");
    super::camera::stop_camera(app, "you left voice");
    let Some(voice) = app.voice.lock().unwrap().take() else { return };
    let forced_mute = voice.mic_missing().is_some();
    voice.stop();
    for peer in app.peers.lock().unwrap().values().cloned().collect::<Vec<_>>() {
        let had = match peer.voice_out.lock().unwrap().as_ref() {
            Some((_, transceiver)) => {
                transceiver.set_property("direction", WebRTCRTPTransceiverDirection::Inactive);
                true
            }
            None => false,
        };
        if had {
            negotiate(app, &peer);
        }
    }
    set_voice(app, |v| {
        v.on = false; // muted or deafened stays for next time…
        if forced_mute {
            v.muted = false; // …unless it was only for having no microphone
        }
    });
}

/// Change our voice state, apply it (mic, others' voices) and tell everyone.
pub(super) fn set_voice(app: &Arc<App>, change: impl FnOnce(&mut VoiceState)) {
    // in voice without a microphone: muted, whatever was asked (unless a phone mic is bound)
    let phone_mic = app.phone_mic_cid.lock().unwrap().clone();
    let no_mic = phone_mic.is_none() && app.voice.lock().unwrap().as_ref().is_some_and(|v| v.mic_missing().is_some());
    let state = {
        let mut current = app.voice_state.lock().unwrap();
        let mut next = *current;
        change(&mut next);
        if no_mic && next.on && !next.muted {
            if current.muted && current.on {
                app.problem("voice", "no microphone: plug one in, or pick one in Settings → Audio");
            }
            next.muted = true;
        }
        if next == *current {
            return;
        }
        *current = next;
        next
    };
    if let Some(voice) = app.voice.lock().unwrap().as_ref() {
        voice.set_muted(phone_mic.is_some() || state.muted || state.deaf);
    }
    if let Some(mic_cid) = phone_mic {
        let msg = json!({ "type": "micControl", "muted": !state.on || state.muted || state.deaf }).to_string();
        for peer in app.all_peers() {
            if *peer.cid.lock().unwrap() == mic_cid {
                if let Some(dc) = peer.dc.lock().unwrap().as_ref() {
                    dc.send_string(Some(&msg));
                }
            }
        }
    }
    for peer in app.all_peers() {
        if let Some(volume) = peer.voice_in.lock().unwrap().as_ref() {
            volume.set_property("mute", state.deaf || !state.on); // in voice to hear it
        }
    }
    let frame = voice_json(&state);
    for peer in app.all_peers() {
        if let Some(dc) = peer.dc.lock().unwrap().as_ref()
            && dc.property::<gst_webrtc::WebRTCDataChannelState>("ready-state") == gst_webrtc::WebRTCDataChannelState::Open {
                dc.send_string(Some(&frame));
            }
    }
    app.ui.event(Event::VoiceState { id: crate::events::ME.into(), name: app.name.clone(), state });
}

pub(super) fn voice_json(state: &VoiceState) -> String {
    json!({ "type": "voice", "on": state.on, "muted": state.muted, "deaf": state.deaf, "sharing": state.sharing, "camera": state.camera }).to_string()
}

/// Send our voice to this peer, if we're in voice and it's our turn to offer (as attach_media).
pub(super) fn attach_voice(app: &Arc<App>, peer: &Arc<Peer>) {
    if !peer.can_offer.load(Ordering::SeqCst) || peer.orphan.load(Ordering::SeqCst) {
        return;
    }
    let guard = app.voice.lock().unwrap();
    let Some(voice) = guard.as_ref() else { return };
    // already going to them (after a server restart, say): nothing changes, no new offer (two apps
    // offering at once collide, and webrtcbin can't take an offer back)
    let mut unchanged = false;
    let existing = peer.voice_out.lock().unwrap().as_ref().map(|(appsrc, transceiver)| {
        unchanged = transceiver.property::<WebRTCRTPTransceiverDirection>("direction") == WebRTCRTPTransceiverDirection::Sendonly;
        transceiver.set_property("direction", WebRTCRTPTransceiverDirection::Sendonly);
        appsrc.clone()
    });
    let appsrc = match existing {
        Some(appsrc) => appsrc,
        None => match create_voice_out(app, peer) {
            Ok((appsrc, transceiver)) => {
                *peer.voice_out.lock().unwrap() = Some((appsrc.clone(), transceiver));
                appsrc
            }
            Err(e) => {
                drop(guard);
                return app.problem("voice", format!("could not send your voice to {}: {e:#}", peer.name()));
            }
        },
    };
    voice.add_output(&peer.key, &appsrc);
    drop(guard);
    if !unchanged {
        negotiate(app, peer);
    }
}

/// Inside this peer's pipeline: appsrc (our voice, Opus) → RTP → webrtcbin, in our voice stream.
pub(super) fn create_voice_out(app: &Arc<App>, peer: &Arc<Peer>) -> Result<(gst_app::AppSrc, WebRTCRTPTransceiver)> {
    let (_, pt) = pick_payload_types(peer);
    let prefs = gst::Caps::builder("application/x-rtp")
        .field("media", "audio")
        .field("encoding-name", "OPUS")
        .field("clock-rate", 48000i32)
        .field("encoding-params", "2")
        .field("payload", pt as i32)
        .field("minptime", "10")
        .field("useinbandfec", "1")
        .build();
    let pay = gst::ElementFactory::make("rtpopuspay").property("pt", pt).build().context("rtpopuspay missing (gst-plugins-good)")?;
    peer.media_waiting.fetch_add(1, Ordering::SeqCst);
    add_input(app, peer, "voice", pay, &prefs, &app.voice_msid).inspect_err(|_| {
        peer.media_waiting.fetch_sub(1, Ordering::SeqCst);
    })
}

/// The stream (msid) of the media section with this mid, in an SDP.
pub(super) fn msid_for_mid(sdp: &str, mid: &str) -> Option<String> {
    let mid_line = format!("a=mid:{mid}");
    let section = sdp.split("\nm=").find(|section| section.lines().any(|l| l.trim_end() == mid_line))?;
    section.lines().find_map(|l| {
        let l = l.trim_end();
        if let Some(rest) = l.strip_prefix("a=msid:") {
            return rest.split_whitespace().next().map(String::from);
        }
        let (_, rest) = l.strip_prefix("a=ssrc:")?.split_once(" msid:")?;
        rest.split_whitespace().next().map(String::from)
    })
}

/// Which stream an incoming pad belongs to (its transceiver's mid, looked up in their SDP).
pub(super) fn incoming_stream(webrtc: &gst::Element, pad: &gst::Pad) -> Option<String> {
    pad.find_property("transceiver")?;
    let transceiver = pad.property::<Option<WebRTCRTPTransceiver>>("transceiver")?;
    let mid = transceiver.property::<Option<String>>("mid")?;
    let remote = webrtc.property::<Option<WebRTCSessionDescription>>("remote-description")?;
    msid_for_mid(&remote.sdp().as_text().ok()?, &mid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_stream_of_a_media_section() {
        let sdp = "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:0\r\n\
                   m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\na=msid:hotaru-voice-{abc} {t1}\r\n\
                   m=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:2\r\na=ssrc:5 msid:screen-x t2\r\n\
                   m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:10\r\na=msid:screen-x t3\r\n";
        assert_eq!(msid_for_mid(sdp, "1").as_deref(), Some("hotaru-voice-{abc}"));
        assert_eq!(msid_for_mid(sdp, "2").as_deref(), Some("screen-x"), "from an ssrc line");
        assert_eq!(msid_for_mid(sdp, "10").as_deref(), Some("screen-x"), "mid 1 isn't mid 10");
        assert_eq!(msid_for_mid(sdp, "0"), None);
        assert_eq!(msid_for_mid(sdp, "7"), None);
    }
}
