//! Sending our screen to the room (step 4c, part 2).
//!
//! One capture and one encoder, whatever the number of viewers: the encoded H.264 is handed to
//! every peer's connection (`add_output`). Same path as `capture-test`: PipeWire hands over GPU
//! buffers, OpenGL converts them to NV12, NVENC encodes. Frames above 60 fps are dropped before
//! any work is done on them (a 120 Hz screen would otherwise cost twice the bandwidth).
//!
//! Browsers only all agree on H.264 "constrained baseline" (Firefox's decoder needs it), so
//! that's the profile we ask the encoder for.

use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;

use crate::video::{Portal, configure_encoder, open_portal, pick_encoder};

pub const MAX_FPS: u64 = 60;

/// One peer's input: a name (their id) and where their connection takes the video in.
type Output = (String, gst_app::AppSrc);

pub struct Share {
    pipeline: gst::Pipeline,
    encoder: gst::Element,
    outputs: Arc<Mutex<Vec<Output>>>,
    last_keyframe: Mutex<Option<Instant>>,
    portal: Option<Portal>,
    /// what we're sending, for the terminal ("2560×1440, NVENC")
    pub description: String,
}

impl Share {
    /// Opens the screen picker and starts capturing + encoding. `TELINHA_FAKE_SCREEN=1` uses a
    /// moving test picture instead (for tests, and for trying it without a desktop).
    pub async fn start(bitrate_kbps: u32) -> Result<Share> {
        let fake = std::env::var_os("TELINHA_FAKE_SCREEN").is_some();
        let encoder_name = pick_encoder(std::env::var("TELINHA_ENCODER").ok().as_deref())?;
        let gpu_encoder = encoder_name.starts_with("nv");

        let (portal, source, size) = if fake {
            let src = "videotestsrc name=src is-live=true pattern=ball ! video/x-raw,width=1280,height=720,framerate=30/1 \
                       ! videoconvert ! video/x-raw,format=(string)NV12";
            (None, src.to_string(), Some((1280, 720)))
        } else {
            let p = open_portal().await.context("screen-share portal failed")?;
            // see video.rs: GPU buffers → OpenGL NV12 (this also hands PipeWire its buffer back)
            let to_encoder = if gpu_encoder { "" } else { " ! gldownload ! videoconvert" };
            let src = format!(
                "pipewiresrc name=src fd={} path={} do-timestamp=true keepalive-time=1000 resend-last=true \
                 ! glupload ! glcolorconvert ! video/x-raw(memory:GLMemory),format=(string)NV12{to_encoder}",
                p.fd.as_raw_fd(),
                p.node_id
            );
            let size = p.size;
            (Some(p), src, size)
        };

        let description = format!(
            "{source} ! queue max-size-buffers=2 leaky=downstream ! {encoder_name} name=enc \
             ! video/x-h264,profile=(string)constrained-baseline ! h264parse config-interval=-1 \
             ! video/x-h264,stream-format=(string)byte-stream,alignment=(string)au \
             ! appsink name=out sync=false max-buffers=8 drop=true"
        );
        let pipeline = gst::parse::launch(&description)
            .context("could not build the sharing pipeline")?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("not a pipeline"))?;
        let encoder = pipeline.by_name("enc").context("encoder missing")?;
        configure_encoder(&encoder, &encoder_name, bitrate_kbps);

        if !fake {
            limit_fps(&pipeline.by_name("src").context("capture source missing")?);
        }

        let outputs: Arc<Mutex<Vec<Output>>> = Arc::default();
        let appsink = pipeline.by_name("out").context("output missing")?.downcast::<gst_app::AppSink>().unwrap();
        let outs = outputs.clone();
        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let (Some(buffer), Some(caps)) = (sample.buffer(), sample.caps()) else { return Ok(gst::FlowSuccess::Ok) };
                    outs.lock().unwrap().retain(|(_, src)| {
                        if src.caps().as_deref() != Some(caps) {
                            src.set_caps(Some(&caps.to_owned()));
                        }
                        // every connection has its own clock: let each timestamp the frame on arrival
                        let mut copy = buffer.copy(); // shares the data, only the metadata is copied
                        if let Some(b) = copy.get_mut() {
                            b.set_pts(gst::ClockTime::NONE);
                            b.set_dts(gst::ClockTime::NONE);
                        }
                        src.push_buffer(copy).is_ok() // fails once that connection is gone: drop it
                    });
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline.set_state(gst::State::Playing).context("could not start screen capture")?;
        let (w, h) = size.unwrap_or((0, 0));
        let kind = if gpu_encoder { "GPU" } else { "CPU" };
        let description = if w > 0 {
            format!("{w}×{h}, up to {MAX_FPS} fps, H.264 on the {kind}, {} Mbps", bitrate_kbps / 1000)
        } else {
            format!("up to {MAX_FPS} fps, H.264 on the {kind}, {} Mbps", bitrate_kbps / 1000)
        };
        Ok(Share { pipeline, encoder, outputs, last_keyframe: Mutex::new(None), portal, description })
    }

    pub fn bus(&self) -> gst::Bus {
        self.pipeline.bus().expect("pipelines have a bus")
    }

    /// Start sending to one more peer (or again, after a /stop).
    pub fn add_output(&self, peer_id: &str, appsrc: gst_app::AppSrc) {
        let mut outs = self.outputs.lock().unwrap();
        outs.retain(|(id, _)| id != peer_id);
        outs.push((peer_id.to_string(), appsrc));
        drop(outs);
        self.request_keyframe(); // so they can start decoding right away
    }

    pub fn remove_output(&self, peer_id: &str) {
        self.outputs.lock().unwrap().retain(|(id, _)| id != peer_id);
    }

    /// Someone joined or lost packets (their browser asked): make the next frame a keyframe.
    /// Several viewers asking at once get one keyframe, not one each.
    pub fn request_keyframe(&self) {
        let mut last = self.last_keyframe.lock().unwrap();
        if last.is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
            return;
        }
        *last = Some(Instant::now());
        let event = gst_video::UpstreamForceKeyUnitEvent::builder().all_headers(true).build();
        if let Some(pad) = self.encoder.static_pad("src") {
            pad.send_event(event);
        }
    }

    /// Stop capturing; the portal session is handed back so it can be closed (that's async).
    pub fn stop(mut self) -> Option<Portal> {
        let _ = self.pipeline.set_state(gst::State::Null);
        crate::util::release_bus_watch(&self.pipeline);
        self.outputs.lock().unwrap().clear();
        self.portal.take()
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Drop frames that come faster than MAX_FPS, right at the source: dropping them there also
/// returns the buffer to the compositor at once. Timing jitter is tolerated, so a 120 Hz screen
/// gives exactly every other frame, and a 144 Hz one still averages 60.
fn limit_fps(src: &gst::Element) {
    let interval = gst::ClockTime::SECOND / MAX_FPS;
    let tolerance = interval / 4;
    let next: Mutex<Option<gst::ClockTime>> = Mutex::new(None);
    if let Some(pad) = src.static_pad("src") {
        pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            let Some(pts) = info.buffer().and_then(|b| b.pts()) else { return gst::PadProbeReturn::Ok };
            let mut next = next.lock().unwrap();
            match *next {
                Some(n) if pts + tolerance < n => gst::PadProbeReturn::Drop,
                Some(n) if pts < n + interval => {
                    *next = Some(n + interval);
                    gst::PadProbeReturn::Ok
                }
                _ => {
                    // first frame, or the screen was idle for a while: restart the schedule
                    *next = Some(pts + interval);
                    gst::PadProbeReturn::Ok
                }
            }
        });
    }
}
