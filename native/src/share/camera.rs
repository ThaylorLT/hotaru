//! The camera (PROTOCOL.md: Camera): captured, encoded as its own H.264 stream (720p at most,
//! 30 fps) and handed to everyone's connection, plus a small picture of it for our own tile.
//! It runs next to the screen share, not instead of it.
//!
//! The encoder is x264 (the CPU): a 720p camera is light work, and the GPU's encoders want their
//! frames in GPU memory, which cameras don't give. `HOTARU_FAKE_CAMERA=1` uses a moving test
//! picture instead of a real camera (for tests, and for trying it without one).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_video as gst_video;

use crate::events::Frame;
use crate::voice::Outputs;

/// What we send: enough for a face, light on everyone's upload.
const KBPS: u32 = 1500;

pub struct Camera {
    pipeline: gst::Pipeline,
    encoder: gst::Element,
    outputs: Outputs,
    last_keyframe: Mutex<Option<Instant>>,
    /// which camera, for the terminal and the window
    pub name: String,
    /// keeps our own picture's branch alive
    _preview: Option<crate::incoming::Branch>,
}

/// The cameras there are, by name (for the settings menu).
pub fn cameras() -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for device in camera_devices() {
        let name = device.display_name().to_string();
        if !names.contains(&name) {
            names.push(name); // V4L2 and PipeWire can both list the same one
        }
    }
    names
}

/// Linux: V4L2's cameras first (PipeWire lists the same ones again, and V4L2 works without a
/// portal). Windows: Media Foundation's.
fn camera_devices() -> Vec<gst::Device> {
    let monitor = gst::DeviceMonitor::new();
    monitor.add_filter(Some("Video/Source"), None);
    if monitor.start().is_err() {
        return Vec::new();
    }
    let mut devices = monitor.devices().into_iter().collect::<Vec<_>>();
    monitor.stop();
    let api = |d: &gst::Device| {
        let props = d.properties();
        props.as_ref().and_then(|p| p.get::<String>("device.api").ok()).unwrap_or_default()
    };
    devices.sort_by_key(|d| match api(d).as_str() {
        "v4l2" | "mediafoundation" => 0,
        _ => 1,
    });
    devices
}

/// What we ask the camera for, best first: 720p at 30 fps (raw, else MJPEG), then 480p, then
/// whatever it has. (Cameras often give 720p raw only at 5–10 fps: then MJPEG it is.)
pub fn wanted_caps() -> gst::Caps {
    let rates = gst::List::new([gst::Fraction::new(30, 1), gst::Fraction::new(30000, 1001), gst::Fraction::new(25, 1), gst::Fraction::new(24, 1)]);
    let mut caps = gst::Caps::new_empty();
    {
        let caps = caps.get_mut().unwrap();
        for (w, h) in [(1280, 720), (960, 540), (640, 480), (640, 360)] {
            for name in ["video/x-raw", "image/jpeg"] {
                caps.append_structure(gst::Structure::builder(name).field("width", w).field("height", h).field("framerate", rates.clone()).build());
            }
        }
        caps.append_structure(gst::Structure::builder("video/x-raw").field("width", gst::IntRange::new(1, 1280)).build());
        caps.append_structure(gst::Structure::builder("image/jpeg").field("width", gst::IntRange::new(1, 1280)).build());
        caps.append_structure(gst::Structure::new_empty("video/x-raw"));
        caps.append_structure(gst::Structure::new_empty("image/jpeg"));
    }
    caps
}

impl Camera {
    /// Start the camera with this name ("" = the first one). `on_preview` gets our own picture,
    /// small, for our tile.
    pub fn start(wanted: &str, on_preview: impl Fn(Frame) + Send + Sync + 'static) -> Result<Camera> {
        let fake = std::env::var_os("HOTARU_FAKE_CAMERA").is_some();
        let (source, name) = if fake {
            let src = gst::ElementFactory::make("videotestsrc").property("is-live", true).property_from_str("pattern", "ball").build()?;
            (src, "Test camera".to_string())
        } else {
            let devices = camera_devices();
            let device = devices
                .iter()
                .find(|d| d.display_name() == wanted)
                .or_else(|| devices.first())
                .ok_or_else(|| anyhow!("no camera found"))?;
            let src = device.create_element(None).context("could not open the camera")?;
            (src, device.display_name().to_string())
        };
        let encoder_name = ["x264enc", "openh264enc"]
            .into_iter()
            .find(|n| gst::ElementFactory::find(n).is_some())
            .ok_or_else(|| anyhow!("no H.264 encoder for the camera (x264enc, gst-plugins-ugly)"))?;

        let pipeline = gst::Pipeline::new();
        crate::util::use_shared_clock(&pipeline);
        let filter = gst::ElementFactory::make("capsfilter").property("caps", wanted_caps()).build()?;
        let decode = gst::ElementFactory::make("decodebin").build().context("decodebin missing (gst-plugins-base)")?;
        // (videoconvert, not videoconvertscale, before the tee: a scaler there would size the
        // camera down to what the small preview branch prefers)
        let rest = gst::parse::bin_from_description(
            &format!(
                "videoconvert name=first ! video/x-raw,format=I420 ! tee name=t \
                 t. ! queue max-size-buffers=2 leaky=downstream ! {encoder_name} name=enc \
                 ! video/x-h264,profile=(string)constrained-baseline ! h264parse config-interval=-1 \
                 ! video/x-h264,stream-format=(string)byte-stream,alignment=(string)au \
                 ! appsink name=out sync=false async=false max-buffers=8 drop=true \
                 t. ! queue max-size-buffers=1 leaky=downstream ! videoconvertscale add-borders=true \
                 ! video/x-raw,width=480,height=270,pixel-aspect-ratio=1/1 ! identity name=preview"
            ),
            false,
        )
        .context("could not build the camera pipeline")?;
        pipeline.add_many([&source, &filter, &decode, rest.upcast_ref()])?;
        if fake {
            let caps = gst::Caps::builder("video/x-raw").field("width", 1280).field("height", 720).field("framerate", gst::Fraction::new(30, 1)).build();
            filter.set_property("caps", caps);
        }
        source.link(&filter)?;
        filter.link(&decode)?;
        let first = rest.by_name("first").context("converter missing")?;
        let sink = first.static_pad("sink").context("converter has no input")?;
        let ghost = gst::GhostPad::with_target(&sink)?;
        rest.add_pad(&ghost)?;
        let ghost_weak = ghost.downgrade();
        decode.connect_pad_added(move |_, src| {
            let is_video = src.current_caps().and_then(|c| c.structure(0).map(|s| s.name().starts_with("video/"))).unwrap_or(false);
            if let (true, Some(ghost)) = (is_video, ghost_weak.upgrade())
                && !ghost.is_linked() {
                    let _ = src.link(&ghost);
                }
        });

        let encoder = rest.by_name("enc").context("encoder missing")?;
        let kbps = KBPS.to_string();
        let settings: &[(&str, &str)] = if encoder_name == "x264enc" {
            &[("bitrate", &kbps), ("tune", "zerolatency"), ("speed-preset", "veryfast"), ("key-int-max", "60")]
        } else {
            &[("bitrate", "1500000"), ("gop-size", "60"), ("rate-control", "bitrate")]
        };
        for (k, v) in settings {
            crate::util::set_if_supported(&encoder, k, v);
        }

        // the encoded camera → everyone's appsrc (as the voice: voice::fan_out)
        let out = rest.by_name("out").context("output missing")?;
        let outputs: Outputs = Arc::default();
        crate::voice::fan_out_sink(&out, outputs.clone())?;

        // our own picture: small, through the same path as a received one (incoming.rs)
        let preview = rest.by_name("preview").context("preview missing")?;
        let pad = gst::GhostPad::with_target(&preview.static_pad("src").context("preview has no output")?)?;
        rest.add_pad(&pad)?; // (out of the bin, to show_video's elements in the pipeline)
        let preview = crate::incoming::show_video(&pipeline, pad.upcast_ref(), on_preview).ok();

        pipeline.set_state(gst::State::Playing).context("could not start the camera")?;
        // a camera that's busy (another app has it) or gone fails here, not later
        let (result, state, _) = pipeline.state(gst::ClockTime::from_seconds(5));
        if result.is_err() || state != gst::State::Playing {
            let reason = pipeline
                .bus()
                .and_then(|bus| bus.pop_filtered(&[gst::MessageType::Error]))
                .and_then(|m| match m.view() {
                    gst::MessageView::Error(e) => Some(e.error().to_string()),
                    _ => None,
                })
                .unwrap_or_else(|| "it didn't start (is another app using it?)".into());
            let _ = pipeline.set_state(gst::State::Null);
            bail!("{name}: {reason}");
        }
        Ok(Camera { pipeline, encoder, outputs, last_keyframe: Mutex::new(None), name, _preview: preview })
    }

    pub fn bus(&self) -> gst::Bus {
        self.pipeline.bus().expect("pipelines have a bus")
    }

    pub fn add_output(&self, peer: &str, appsrc: &gstreamer_app::AppSrc) {
        let mut outs = self.outputs.lock().unwrap();
        outs.retain(|(id, _)| id != peer);
        outs.push((peer.to_string(), appsrc.clone()));
        drop(outs);
        self.request_keyframe(); // so they can start right away
    }

    pub fn remove_output(&self, peer: &str) {
        self.outputs.lock().unwrap().retain(|(id, _)| id != peer);
    }

    /// Someone joined or lost a picture: the next frame is a keyframe (one for several asking).
    pub fn request_keyframe(&self) {
        let mut last = self.last_keyframe.lock().unwrap();
        if last.is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
            return;
        }
        *last = Some(Instant::now());
        if let Some(pad) = self.encoder.static_pad("src") {
            pad.send_event(gst_video::UpstreamForceKeyUnitEvent::builder().all_headers(true).build());
        }
    }

    pub fn stop(self) {
        self.outputs.lock().unwrap().clear();
        let _ = self.pipeline.set_state(gst::State::Null);
        crate::util::release_bus_watch(&self.pipeline);
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn asks_for_720p30_first_raw_then_mjpeg() {
        gst::init().unwrap();
        let caps = wanted_caps();
        let first = caps.structure(0).unwrap();
        assert_eq!((first.name().as_str(), first.get::<i32>("width").unwrap(), first.get::<i32>("height").unwrap()), ("video/x-raw", 1280, 720));
        assert_eq!(caps.structure(1).unwrap().name().as_str(), "image/jpeg");
        // a camera with 720p raw only at 10 fps and MJPEG at 30: MJPEG 720p30 wins
        let camera = gst::Caps::from_str(
            "video/x-raw, format=YUY2, width=1280, height=720, framerate=10/1; \
             image/jpeg, width=1280, height=720, framerate=30/1; \
             video/x-raw, format=YUY2, width=640, height=480, framerate=30/1",
        )
        .unwrap();
        let mut picked = caps.intersect_with_mode(&camera, gst::CapsIntersectMode::First);
        picked.fixate();
        let s = picked.structure(0).unwrap();
        assert_eq!((s.name().as_str(), s.get::<i32>("width").unwrap()), ("image/jpeg", 1280));
    }
}
