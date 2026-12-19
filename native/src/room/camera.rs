//! Our camera (PROTOCOL.md: Camera): turning it on and off, and handing it to everyone's
//! connection as its own stream (its own tile on their side, next to our screen's).

use super::*;
use crate::share::camera::Camera;

pub(super) fn start_camera(app: &Arc<App>, name: &str) {
    if app.camera.lock().unwrap().is_some() {
        return;
    }
    if app.voice.lock().unwrap().is_none() {
        app.ui.event(Event::CameraOff { reason: "join voice to turn your camera on: cameras are for the people in the call".into() });
        return;
    }
    let ui = app.ui.clone();
    let camera = match Camera::start(name, move |frame| ui.event(Event::Frame { id: format!("{}/camera", crate::events::ME), frame })) {
        Ok(camera) => camera,
        Err(e) => {
            app.ui.event(Event::CameraOff { reason: format!("could not turn the camera on: {e:#}") });
            return;
        }
    };
    // unplugged, or taken by another app: it goes off by itself
    let (bus, weak_app) = (camera.bus(), Arc::downgrade(app));
    std::thread::spawn(move || {
        for msg in bus.iter_timed(gst::ClockTime::NONE) {
            if crate::util::is_bus_watch_done(&msg) {
                break;
            }
            let reason = match msg.view() {
                gst::MessageView::Eos(_) => "the camera went away".to_string(),
                gst::MessageView::Error(e) => format!("the camera stopped: {}", e.error()),
                _ => continue,
            };
            if let Some(app) = weak_app.upgrade() {
                stop_camera(&app, &reason);
            }
            break;
        }
    });
    let name = camera.name.clone();
    *app.camera.lock().unwrap() = Some(camera);
    app.ui.event(Event::CameraOn { name });
    super::voice::set_voice(app, |v| v.camera = true);
    for peer in app.all_peers() {
        attach_camera(app, &peer);
    }
}

pub(super) fn stop_camera(app: &Arc<App>, reason: &str) {
    let Some(camera) = app.camera.lock().unwrap().take() else { return };
    camera.stop();
    for peer in app.all_peers() {
        let had = match peer.camera_out.lock().unwrap().as_ref() {
            Some((_, transceiver)) => {
                transceiver.set_property("direction", WebRTCRTPTransceiverDirection::Inactive);
                true
            }
            None => false,
        };
        if had {
            app.signal(&peer, json!({ "cameraOff": true })); // their tile goes away right now
            negotiate(app, &peer);
        }
    }
    super::voice::set_voice(app, |v| v.camera = false);
    app.ui.event(Event::CameraOff { reason: reason.to_string() });
}

/// Send our camera to this peer, if it's on and it's our turn to offer (as attach_media).
pub(super) fn attach_camera(app: &Arc<App>, peer: &Arc<Peer>) {
    if !peer.can_offer.load(Ordering::SeqCst) || peer.orphan.load(Ordering::SeqCst) || !super::media::in_call(peer) {
        return;
    }
    let guard = app.camera.lock().unwrap();
    let Some(camera) = guard.as_ref() else { return };
    let mut unchanged = false; // already going to them: no new offer (as attach_voice)
    let existing = peer.camera_out.lock().unwrap().as_ref().map(|(appsrc, transceiver)| {
        unchanged = transceiver.property::<WebRTCRTPTransceiverDirection>("direction") == WebRTCRTPTransceiverDirection::Sendonly;
        transceiver.set_property("direction", WebRTCRTPTransceiverDirection::Sendonly);
        appsrc.clone()
    });
    let appsrc = match existing {
        Some(appsrc) => appsrc,
        None => match create_camera_out(app, peer) {
            Ok((appsrc, transceiver)) => {
                *peer.camera_out.lock().unwrap() = Some((appsrc.clone(), transceiver));
                appsrc
            }
            Err(e) => {
                drop(guard);
                return app.problem("media", format!("could not send your camera to {}: {e:#}", peer.name()));
            }
        },
    };
    camera.add_output(&peer.key, &appsrc);
    drop(guard);
    if !unchanged {
        negotiate(app, peer);
    }
}

/// Inside this peer's pipeline: appsrc (our camera, H.264) → RTP → webrtcbin, in our camera's
/// stream. Lost pictures on their side ask our encoder for a keyframe.
fn create_camera_out(app: &Arc<App>, peer: &Arc<Peer>) -> Result<(gst_app::AppSrc, WebRTCRTPTransceiver)> {
    let (pt, _) = pick_payload_types(peer);
    let prefs = gst::Caps::builder("application/x-rtp")
        .field("media", "video")
        .field("encoding-name", "H264")
        .field("clock-rate", 90000i32)
        .field("payload", pt as i32)
        .field("packetization-mode", "1")
        .field("level-asymmetry-allowed", "1")
        .field("rtcp-fb-nack-pli", true)
        .field("rtcp-fb-ccm-fir", true)
        .build();
    let pay = gst::ElementFactory::make("rtph264pay")
        .property("pt", pt)
        .property("mtu", 1200u32)
        .property("config-interval", -1i32)
        .property_from_str("aggregate-mode", "zero-latency")
        .build()
        .context("rtph264pay missing (gst-plugins-good)")?;
    peer.media_waiting.fetch_add(1, Ordering::SeqCst);
    let (appsrc, transceiver) = add_input(app, peer, "camera", pay, &prefs, &app.camera_msid).inspect_err(|_| {
        peer.media_waiting.fetch_sub(1, Ordering::SeqCst);
    })?;
    let weak_app = Arc::downgrade(app);
    appsrc.static_pad("src").context("appsrc has no src pad")?.add_probe(gst::PadProbeType::EVENT_UPSTREAM, move |_, info| {
        let is_keyframe_request = info.event().and_then(|e| e.structure()).is_some_and(|s| s.name() == "GstForceKeyUnit");
        if is_keyframe_request
            && let Some(app) = weak_app.upgrade()
            && let Some(camera) = app.camera.lock().unwrap().as_ref() {
                camera.request_keyframe();
            }
        gst::PadProbeReturn::Ok
    });
    Ok((appsrc, transceiver))
}
