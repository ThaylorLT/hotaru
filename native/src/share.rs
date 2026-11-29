//! Sending our screen and its audio to the room (step 4c, parts 2 and 3).
//!
//! One capture and one encoder per kind, whatever the number of viewers: the encoded H.264 and
//! Opus are handed to every peer's connection (`add_outputs`).
//!
//! Video: same path as `capture-test`. PipeWire hands over GPU buffers, OpenGL converts them to
//! NV12, NVENC encodes. On Windows: our own picker (wincapture.rs), Windows Graphics Capture,
//! D3D11 converts to NV12 on the GPU, the GPU's encoder (Quick Sync, NVENC, AMF) encodes. Frames above 60 fps, and frames OpenGL couldn't upload (see
//! `filter_frames`), are dropped before any work is done on them.
//! Browsers only all agree on H.264 "constrained baseline" (Firefox's decoder needs it).
//!
//! Audio: the apps that go with what you picked (see picker.rs) are captured one PipeWire stream
//! each, mixed, and encoded as stereo Opus. A silent source keeps the mix running, so viewers get
//! an audio track even when nothing plays, and apps can come and go without renegotiating.
//! Every 2 s the list of apps is checked again: a game that restarts its audio, or a new app on
//! the shared screen, is picked up on its own.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;

use crate::audio::{AppStream, list_app_streams};
use crate::events::{Event, Frontend};
use crate::picker::{Hypr, Target, parent_from_proc, wanted};
use crate::pwcapture;
use crate::util::set_if_supported;
use crate::video::{Portal, configure_encoder, pick_encoder, takes_gpu_frames, webrtc_profile};

pub const MAX_FPS: u64 = 60;
pub const AUDIO_BITRATE: u32 = 256_000; // same as the website's stereo Opus

/// Where one peer's connection takes our media in (one per kind).
pub struct Inputs {
    pub video: gst_app::AppSrc,
    pub audio: gst_app::AppSrc,
}

type Outputs = Arc<Mutex<Vec<(String, gst_app::AppSrc)>>>;

pub struct Share {
    pipeline: gst::Pipeline,
    encoder: gst::Element,
    video_out: Outputs,
    audio_out: Outputs,
    mix: Arc<Mix>,
    last_keyframe: Mutex<Option<Instant>>,
    portal: Option<Portal>,
    /// what we're sending, for the terminal ("1920×1080, up to 60 fps, …")
    pub description: String,
}

impl Share {
    /// Opens the screen picker and starts capturing + encoding (audio: silence until
    /// `set_audio_target`). `TELINHA_FAKE_SCREEN=1` uses a moving test picture instead (for
    /// tests, and for trying it without a desktop).
    pub async fn start(bitrate_kbps: u32, ui: Arc<dyn Frontend>) -> Result<Share> {
        let fake = std::env::var_os("TELINHA_FAKE_SCREEN").is_some();
        let encoder_name = pick_encoder(std::env::var("TELINHA_ENCODER").ok().as_deref())?;
        let gpu_encoder = takes_gpu_frames(&encoder_name);

        let (portal, source, size) = if fake {
            let src = "videotestsrc name=src is-live=true pattern=ball ! video/x-raw,width=1280,height=720,framerate=30/1 \
                       ! videoconvert ! video/x-raw,format=(string)NV12";
            (None, src.to_string(), Some((1280, 720)))
        } else if cfg!(target_os = "windows") {
            #[cfg(target_os = "windows")]
            {
                let picked = crate::wincapture::pick(&ui).await?;
                // D3D11 textures → NV12 on the GPU; a CPU encoder gets them copied out
                let to_encoder = if gpu_encoder { "" } else { " ! d3d11download ! videoconvert" };
                let src = format!(
                    "{} ! capsfilter name=rate ! d3d11convert ! video/x-raw(memory:D3D11Memory),format=(string)NV12{to_encoder}",
                    picked.element()
                );
                (None, src, picked.size)
            }
            #[cfg(not(target_os = "windows"))]
            unreachable!()
        } else {
            let p = crate::video::open_portal().await.context("screen-share portal failed")?;
            // see video.rs: GPU buffers → OpenGL NV12 (this also hands PipeWire its buffer back)
            let to_encoder = if gpu_encoder { "" } else { " ! gldownload ! videoconvert" };
            let src = format!(
                "{} ! glupload ! glcolorconvert ! video/x-raw(memory:GLMemory),format=(string)NV12{to_encoder}",
                p.source()
            );
            let size = p.size;
            (Some(p), src, size)
        };

        let profile = webrtc_profile(&encoder_name);
        let pcm = "audio/x-raw,format=(string)F32LE,rate=(int)48000,channels=(int)2,layout=(string)interleaved";
        let description = format!(
            "{source} ! queue max-size-buffers=2 leaky=downstream ! {encoder_name} name=enc \
             ! video/x-h264,profile=(string){profile} ! h264parse config-interval=-1 \
             ! video/x-h264,stream-format=(string)byte-stream,alignment=(string)au \
             ! appsink name=out sync=false max-buffers=8 drop=true \
             audiotestsrc name=silence wave=silence is-live=true samplesperbuffer=960 ! {pcm} \
             ! audiomixer name=mix ! {pcm} ! audioconvert ! opusenc name=opus \
             ! appsink name=aout sync=false max-buffers=50 drop=true"
        );
        let pipeline = gst::parse::launch(&description)
            .context("could not build the sharing pipeline")?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("not a pipeline"))?;
        crate::util::use_shared_clock(&pipeline);
        let encoder = pipeline.by_name("enc").context("encoder missing")?;
        configure_encoder(&encoder, &encoder_name, bitrate_kbps);
        if !fake {
            let src = pipeline.by_name("src").context("capture source missing")?;
            if let Some(rate) = pipeline.by_name("rate") {
                ask_for_max_fps(&src, &rate);
            }
            filter_frames(&src);
        }

        let mixer = pipeline.by_name("mix").context("audio mixer missing")?;
        // live mixing: start from the first sound (not from 0), and wait up to 40 ms for each app
        set_if_supported(&mixer, "start-time-selection", "first");
        set_if_supported(&mixer, "latency", "40000000");
        set_if_supported(&mixer, "ignore-inactive-pads", "true");
        let opus = pipeline.by_name("opus").context("opus encoder missing")?;
        for (name, value) in [("bitrate", AUDIO_BITRATE.to_string()), ("audio-type", "generic".into()), ("bitrate-type", "constrained-vbr".into())] {
            set_if_supported(&opus, name, &value);
        }

        let video_out = fan_out(&pipeline, "out")?;
        let audio_out = fan_out(&pipeline, "aout")?;
        let mix = Arc::new(Mix { pipeline: pipeline.clone(), mixer, captures: Mutex::default(), stop: AtomicBool::new(false), ui });

        pipeline.set_state(gst::State::Playing).context("could not start screen capture")?;
        let kind = if gpu_encoder { "GPU" } else { "CPU" };
        let size = size.map(|(w, h)| format!("{w}×{h}, ")).unwrap_or_default();
        let description = format!("{size}up to {MAX_FPS} fps, H.264 on the {kind}, {} Mbps", bitrate_kbps / 1000);
        Ok(Share { pipeline, encoder, video_out, audio_out, mix, last_keyframe: Mutex::new(None), portal, description })
    }

    pub fn bus(&self) -> gst::Bus {
        self.pipeline.bus().expect("pipelines have a bus")
    }

    /// Start (or switch) sending the audio of these apps; follows them until we stop sharing.
    pub fn set_audio_target(&self, target: Target) {
        let mix = self.mix.clone();
        std::thread::Builder::new()
            .name("audio-follower".into())
            .spawn(move || mix.follow(target))
            .expect("could not start a thread");
    }

    /// Start sending to one more peer (or again, after a /stop).
    pub fn add_outputs(&self, peer_id: &str, inputs: &Inputs) {
        for (outputs, appsrc) in [(&self.video_out, &inputs.video), (&self.audio_out, &inputs.audio)] {
            let mut outs = outputs.lock().unwrap();
            outs.retain(|(id, _)| id != peer_id);
            outs.push((peer_id.to_string(), appsrc.clone()));
        }
        self.request_keyframe(); // so they can start decoding right away
    }

    pub fn remove_outputs(&self, peer_id: &str) {
        for outputs in [&self.video_out, &self.audio_out] {
            outputs.lock().unwrap().retain(|(id, _)| id != peer_id);
        }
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
        self.mix.stop.store(true, Ordering::SeqCst);
        self.mix.captures.lock().unwrap().clear(); // disconnects from the apps
        let _ = self.pipeline.set_state(gst::State::Null);
        crate::util::release_bus_watch(&self.pipeline);
        for outputs in [&self.video_out, &self.audio_out] {
            outputs.lock().unwrap().clear();
        }
        self.portal.take()
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.mix.stop.store(true, Ordering::SeqCst);
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Hand everything that reaches this appsink to each peer's appsrc. All pipelines share one
/// clock (util::use_shared_clock), so a buffer's running time means the same moment in each:
/// that's what goes across as its timestamp. (Not the raw timestamp: video encoders shift theirs
/// by 1000 hours and say so in the segment, which doesn't travel with the buffer.)
fn fan_out(pipeline: &gst::Pipeline, name: &str) -> Result<Outputs> {
    let outputs: Outputs = Arc::default();
    let appsink = pipeline.by_name(name).context("output missing")?.downcast::<gst_app::AppSink>().unwrap();
    let outs = outputs.clone();
    appsink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let (Some(mut buffer), Some(caps)) = (sample.buffer_owned(), sample.caps()) else { return Ok(gst::FlowSuccess::Ok) };
                if let Some(segment) = sample.segment().and_then(|s| s.downcast_ref::<gst::ClockTime>()) {
                    let b = buffer.make_mut(); // only the metadata is copied, not the data
                    let (pts, dts) = (segment.to_running_time(b.pts()), segment.to_running_time(b.dts()));
                    b.set_pts(pts);
                    b.set_dts(dts);
                }
                outs.lock().unwrap().retain(|(_, src)| {
                    if src.caps().as_deref() != Some(caps) {
                        src.set_caps(Some(&caps.to_owned()));
                    }
                    src.push_buffer(buffer.clone()).is_ok() // fails once that connection is gone: drop it
                });
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    Ok(outputs)
}

/// The audio mix: one PipeWire capture per app stream, added and removed as apps come and go.
struct Mix {
    pipeline: gst::Pipeline,
    mixer: gst::Element,
    captures: Mutex<HashMap<u64, Capturing>>,
    stop: AtomicBool,
    ui: Arc<dyn Frontend>,
}

struct Capturing {
    app: String,
    _capture: pwcapture::Capture,
    appsrc: gst_app::AppSrc,
    pad: gst::Pad,
    mixer: gst::Element,
    pipeline: gst::Pipeline,
}

impl Drop for Capturing {
    fn drop(&mut self) {
        // the PipeWire side stops with `_capture`; then take its input out of the mixer
        let _ = self.appsrc.set_state(gst::State::Null);
        if let Some(src) = self.appsrc.static_pad("src") {
            let _ = src.unlink(&self.pad);
        }
        self.mixer.release_request_pad(&self.pad);
        let _ = self.pipeline.remove(&self.appsrc);
    }
}

impl Mix {
    fn follow(&self, target: Target) {
        let say = |text: String| self.ui.event(Event::Audio(text));
        say(format!("audio: {}", target.describe()));
        let mut shown: Option<BTreeSet<String>> = None;
        let mut warned = false;
        while !self.stop.load(Ordering::SeqCst) {
            match self.update(&target) {
                Ok(apps) => {
                    if shown.as_ref() != Some(&apps) {
                        if apps.is_empty() {
                            say("audio: nothing playing there right now".into());
                        } else {
                            say(format!("sending audio from: {}", apps.iter().cloned().collect::<Vec<_>>().join(", ")));
                        }
                        shown = Some(apps);
                    }
                }
                Err(e) if !warned => {
                    say(format!("audio: {e:#}"));
                    warned = true;
                }
                Err(_) => {}
            }
            for _ in 0..20 {
                if self.stop.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        self.captures.lock().unwrap().clear();
    }

    /// Capture exactly the streams that belong to the target now. Returns their app names.
    fn update(&self, target: &Target) -> Result<BTreeSet<String>> {
        let streams = list_app_streams()?;
        let hypr = match target {
            Target::Screen { .. } | Target::Workspace { .. } => Hypr::query()?,
            _ => Hypr::default(),
        };
        let wanted: Vec<&AppStream> = wanted(target, &streams, &hypr, &parent_from_proc);
        let mut captures = self.captures.lock().unwrap();
        // gone (or failed: recaptured below if the stream is still there)
        captures.retain(|serial, c| !c._capture.failed() && wanted.iter().any(|s| s.serial == *serial));
        for s in wanted {
            if !captures.contains_key(&s.serial) {
                match self.capture(s) {
                    Ok(c) => {
                        captures.insert(s.serial, c);
                    }
                    Err(e) => self.ui.event(Event::Audio(format!("could not capture {}: {e:#}", s.app))),
                }
            }
        }
        Ok(captures.values().map(|c| c.app.clone()).collect())
    }

    fn capture(&self, stream: &AppStream) -> Result<Capturing> {
        let appsrc = gst_app::AppSrc::builder()
            .is_live(true)
            .format(gst::Format::Time)
            .do_timestamp(true)
            .caps(&pwcapture::caps())
            .build();
        // At most 100 ms waiting here, dropping the oldest. The app's sound card clock can run a hair
        // faster than the PC's, and do-timestamp stamps audio when it leaves this queue: without a
        // limit, the extra piled up unseen and the sound drifted further behind during long shares.
        set_if_supported(appsrc.upcast_ref(), "max-time", "100000000");
        set_if_supported(appsrc.upcast_ref(), "leaky-type", "downstream");
        self.pipeline.add(&appsrc)?;
        let pad = self.mixer.request_pad_simple("sink_%u").context("mixer refused an input")?;
        appsrc.static_pad("src").context("appsrc has no src pad")?.link(&pad)?;
        appsrc.sync_state_with_parent()?;
        let capture = match pwcapture::spawn(stream.serial, appsrc.clone()) {
            Ok(c) => c,
            Err(e) => {
                let _ = appsrc.set_state(gst::State::Null);
                self.mixer.release_request_pad(&pad);
                let _ = self.pipeline.remove(&appsrc);
                return Err(e);
            }
        };
        Ok(Capturing {
            app: stream.app.clone(),
            _capture: capture,
            appsrc,
            pad,
            mixer: self.mixer.clone(),
            pipeline: self.pipeline.clone(),
        })
    }
}

/// Right at the source, before any work is done on them:
///
/// - Drop frames OpenGL can't upload, which would end the whole share (viewers just keep the last
///   good picture instead):
///   - frames the compositor failed to capture: xdg-desktop-portal-hyprland still hands them
///     over, flagged corrupted and often empty;
///   - stale frames of the old size after the shared window was resized (e.g. made fullscreen):
///     pipewiresrc's keepalive re-sends its last frame when nothing new comes for a second, and
///     keeps that frame across a size change (upstream bug), so the frame's size no longer
///     matches the stream's.
/// - Drop frames that come faster than MAX_FPS (this also returns the buffer to the compositor at
///   once). Timing jitter is tolerated, so a 120 Hz screen gives exactly every other frame, and a
///   144 Hz one still averages 60.
fn filter_frames(src: &gst::Element) {
    let interval = gst::ClockTime::SECOND / MAX_FPS;
    let tolerance = interval / 4;
    let next: Mutex<Option<gst::ClockTime>> = Mutex::new(None);
    let size: Mutex<Option<(u32, u32)>> = Mutex::new(None);
    let (failed, stale) = (Skipped::new("frame(s) the compositor couldn't capture"), Skipped::new("stale frame(s) from before a resize"));
    let Some(pad) = src.static_pad("src") else { return };
    pad.add_probe(gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        let buffer = match &info.data {
            Some(gst::PadProbeData::Event(event)) => {
                if let gst::EventView::Caps(caps) = event.view() {
                    let s = caps.caps().structure(0);
                    let (w, h) = (s.and_then(|s| s.get::<i32>("width").ok()), s.and_then(|s| s.get::<i32>("height").ok()));
                    if let (Some(w), Some(h)) = (w, h) {
                        let new = (w as u32, h as u32);
                        let mut size = size.lock().unwrap();
                        if size.is_some_and(|old| old != new) {
                            eprintln!("[share] captured size is now {w}×{h}");
                        }
                        *size = Some(new);
                    }
                }
                return gst::PadProbeReturn::Ok;
            }
            Some(gst::PadProbeData::Buffer(buffer)) => buffer,
            _ => return gst::PadProbeReturn::Ok,
        };
        if buffer.n_memory() == 0 || buffer.size() == 0 || buffer.flags().contains(gst::BufferFlags::CORRUPTED) {
            return failed.skip();
        }
        if let (Some(meta), Some(size)) = (buffer.meta::<gst_video::VideoMeta>(), *size.lock().unwrap()) {
            if (meta.width(), meta.height()) != size {
                return stale.skip();
            }
        }
        let Some(pts) = buffer.pts() else { return gst::PadProbeReturn::Ok };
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

/// Windows' capture delivers a steady frame rate that defaults to 30: ask for MAX_FPS when it
/// can do that.
fn ask_for_max_fps(src: &gst::Element, rate: &gst::Element) {
    let Ok(want) = format!("video/x-raw(memory:D3D11Memory),framerate=(fraction){MAX_FPS}/1").parse::<gst::Caps>() else { return };
    let possible = src.static_pad("src").is_some_and(|pad| pad.query_caps(None).can_intersect(&want));
    if possible {
        rate.set_property("caps", &want);
    } else {
        eprintln!("[share] the capture can't do {MAX_FPS} fps here, using its default");
    }
}

/// Counts frames dropped for one reason, and says so in the terminal now and then.
struct Skipped {
    what: &'static str,
    count: std::sync::atomic::AtomicU64,
}

impl Skipped {
    fn new(what: &'static str) -> Skipped {
        Skipped { what, count: std::sync::atomic::AtomicU64::new(0) }
    }

    fn skip(&self) -> gst::PadProbeReturn {
        let n = self.count.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 || n % 300 == 0 {
            eprintln!("[share] skipped {n} {}", self.what);
        }
        gst::PadProbeReturn::Drop
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(width: i32) -> gst::Caps {
        gst::Caps::builder("video/x-raw").field("format", "RGBA").field("width", width).field("height", width).build()
    }

    fn frame(width: u32, ms: u64) -> gst::Buffer {
        let mut buffer = gst::Buffer::from_slice(vec![0u8; (width * width * 4) as usize]);
        let b = buffer.get_mut().unwrap();
        b.set_pts(gst::ClockTime::from_mseconds(ms));
        gst_video::VideoMeta::add(b, gst_video::VideoFrameFlags::empty(), gst_video::VideoFormat::Rgba, width, width).unwrap();
        buffer
    }

    #[test]
    fn frames_opengl_cannot_upload_are_dropped() {
        gst::init().unwrap();
        let pipeline = gst::parse::launch("appsrc name=src format=time ! appsink name=sink sync=false")
            .unwrap()
            .downcast::<gst::Pipeline>()
            .unwrap();
        let src = pipeline.by_name("src").unwrap().downcast::<gst_app::AppSrc>().unwrap();
        let sink = pipeline.by_name("sink").unwrap().downcast::<gst_app::AppSink>().unwrap();
        filter_frames(src.upcast_ref());
        pipeline.set_state(gst::State::Playing).unwrap();

        src.set_caps(Some(&caps(64)));
        let small = frame(64, 0);
        src.push_buffer(small.clone()).unwrap(); // kept
        let mut empty = gst::Buffer::new();
        empty.get_mut().unwrap().set_pts(gst::ClockTime::from_mseconds(33));
        src.push_buffer(empty).unwrap(); // capture failed, no data
        let mut corrupted = frame(64, 66);
        corrupted.get_mut().unwrap().set_flags(gst::BufferFlags::CORRUPTED);
        src.push_buffer(corrupted).unwrap();
        src.set_caps(Some(&caps(128))); // the window got bigger
        let mut stale = small.copy();
        stale.get_mut().unwrap().set_pts(gst::ClockTime::from_mseconds(100));
        src.push_buffer(stale).unwrap(); // keepalive re-sending the old size
        src.push_buffer(frame(128, 133)).unwrap(); // kept
        src.end_of_stream().unwrap();

        let mut widths = vec![];
        while let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_seconds(2)) {
            widths.push(sample.buffer().unwrap().meta::<gst_video::VideoMeta>().unwrap().width());
        }
        pipeline.set_state(gst::State::Null).unwrap();
        assert_eq!(widths, vec![64, 128]);
    }
}
