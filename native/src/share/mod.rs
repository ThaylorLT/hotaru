//! Sending our screen and its audio to the room.
//!
//! One capture and one encoder per kind, whatever the number of viewers: the encoded H.264 and
//! Opus are handed to every peer's connection (`add_outputs`).
//!
//! Video: PipeWire hands over GPU buffers, OpenGL converts them to
//! NV12, NVENC encodes. Frames above 60 fps, and frames OpenGL couldn't upload (see
//! `filter_frames`), are dropped before any work is done on them.
//! Browsers only all agree on H.264 "constrained baseline" (Firefox's decoder needs it).
//!
//! Audio: the apps that go with what you picked (see picker.rs, app_audio.rs) are captured one
//! PipeWire stream each, mixed, and encoded as stereo Opus. A silent source keeps the mix
//! running, so viewers get an audio track even when nothing plays, and apps can come and go
//! without renegotiating.
//! Every 2 s the list of apps is checked again: a game that restarts its audio, or a new app on
//! the shared screen, is picked up on its own.
//!
//! Windows: our own picker (wincapture.rs), Windows Graphics Capture, D3D11 converts to NV12 on
//! the GPU, the GPU's encoder (Quick Sync, NVENC, AMF) encodes; the picked window's app (or, for
//! a whole screen, everything but Hotaru) is recorded with WASAPI loopback (wasapi.rs).

use std::collections::{BTreeSet, HashMap};
#[cfg(target_os = "windows")]
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;

use crate::events::{Event, Frontend};
use crate::util::set_if_supported;
use app_audio::{AppStream, list_app_streams};
use encoder::{configure_encoder, pick_encoder, takes_gpu_frames, webrtc_profile};
use picker::{Hypr, Target, parent_from_proc, wanted};
use portal::Portal;

pub mod app_audio;
pub mod camera;
mod encoder;
pub mod picker;
mod portal;
pub mod pwcapture;
#[cfg(target_os = "windows")]
pub mod wasapi;
#[cfg(target_os = "windows")]
pub mod wincapture;

/// The most frames a second we ever send (the settings can ask for fewer: `Quality`).
pub const MAX_FPS: u64 = 60;

/// The settings menu's stream choices.
#[derive(Clone, Copy, Debug)]
pub struct Quality {
    /// scale the picture down to this height at most; 0: as captured
    pub max_height: u32,
    pub fps: u32,
}

impl Quality {
    fn fps(&self) -> u64 {
        (self.fps as u64).clamp(1, MAX_FPS)
    }

    /// The size to scale a capture of `size` to (keeping its shape, even numbers for the
    /// encoder), or None: it's small enough already, or its size is unknown.
    fn scaled(&self, size: Option<(i32, i32)>) -> Option<(i32, i32)> {
        let (w, h) = size?;
        let max = self.max_height as i32;
        if max == 0 || h <= max || w <= 0 {
            return None;
        }
        let width = ((w as i64 * max as i64 / h as i64) as i32 + 1) & !1;
        Some((width, max & !1))
    }
}
pub const AUDIO_BITRATE: u32 = 256_000; // same as the website's stereo Opus

/// Where one peer's connection takes our media in (one per kind).
pub struct Inputs {
    pub video: gst_app::AppSrc,
    pub audio: gst_app::AppSrc,
}

type Outputs = Arc<Mutex<Vec<(String, gst_app::AppSrc)>>>;

pub struct Share {
    pipeline: gst::Pipeline,
    /// the capture (a bin, so it can be swapped: `switch_to`) and the queue it feeds
    source_bin: gst::Bin,
    queue: gst::Element,
    encoder: gst::Element,
    gpu_frames: bool,
    bitrate_kbps: u32,
    counts: Arc<Counts>,
    video_out: Outputs,
    audio_out: Outputs,
    mix: Arc<Mix>,
    last_keyframe: Mutex<Option<Instant>>,
    portal: Option<Portal>,
    /// Windows: whose sound goes with what was picked (`start_audio`)
    #[cfg(target_os = "windows")]
    loopback: Option<wasapi::Loopback>,
    /// what we're sending, for the terminal ("1920×1080, up to 60 fps, …")
    pub description: String,
}

impl Share {
    /// Opens the screen picker and starts capturing + encoding (audio: silence until
    /// `set_audio_target`). `HOTARU_FAKE_SCREEN=1` uses a moving test picture instead (for
    /// tests, and for trying it without a desktop).
    pub async fn start(bitrate_kbps: u32, quality: Quality, ui: Arc<dyn Frontend>) -> Result<Share> {
        let encoder_name = pick_encoder(std::env::var("HOTARU_ENCODER").ok().as_deref())?;
        let gpu_frames = takes_gpu_frames(&encoder_name);
        let mut source = Source::open(&ui, gpu_frames, quality).await?;

        let profile = webrtc_profile(&encoder_name);
        let pcm = "audio/x-raw,format=(string)F32LE,rate=(int)48000,channels=(int)2,layout=(string)interleaved";
        let description = format!(
            "queue name=vq max-size-buffers=2 leaky=downstream ! {encoder_name} name=enc \
             ! video/x-h264,profile=(string){profile} ! h264parse config-interval=-1 \
             ! video/x-h264,stream-format=(string)byte-stream,alignment=(string)au \
             ! appsink name=out sync=false async=false max-buffers=8 drop=true \
             audiotestsrc name=silence wave=silence is-live=true samplesperbuffer=960 ! {pcm} \
             ! audiomixer name=mix ! {pcm} ! audioconvert ! opusenc name=opus \
             ! appsink name=aout sync=false async=false max-buffers=50 drop=true"
        );
        let pipeline = gst::parse::launch(&description)
            .context("could not build the sharing pipeline")?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("not a pipeline"))?;
        crate::util::use_shared_clock(&pipeline);
        let encoder = pipeline.by_name("enc").context("encoder missing")?;
        configure_encoder(&encoder, &encoder_name, bitrate_kbps);
        let counts = Arc::new(Counts::default());
        let queue = pipeline.by_name("vq").context("video queue missing")?;
        let source_bin = plug(&pipeline, &queue, &source, &counts)?;

        // Every viewer needs a keyframe to start from. Ask for one as soon as the first frame
        // reaches the encoder: some hardware encoders (Intel QSV) hold their first output back
        // until asked, and a viewer may not ask while it has nothing to decode yet.
        if let (Some(sink_pad), Some(src_pad)) = (encoder.static_pad("sink"), encoder.static_pad("src")) {
            let (asked, counts_in) = (AtomicBool::new(false), counts.clone());
            sink_pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                counts_in.into_encoder.fetch_add(1, Ordering::Relaxed);
                if !asked.swap(true, Ordering::SeqCst) {
                    let src_pad = src_pad.clone();
                    // not from inside the encoder's own streaming thread
                    std::thread::spawn(move || {
                        src_pad.send_event(gst_video::UpstreamForceKeyUnitEvent::builder().all_headers(true).build());
                    });
                }
                gst::PadProbeReturn::Ok
            });
        }
        count_buffers(&encoder, &counts, |c| &c.out_of_encoder);
        for (name, counter) in [("silence", (|c| &c.silence) as fn(&Counts) -> &AtomicU64), ("mix", |c| &c.mixed), ("opus", |c| &c.opus)] {
            if let Some(element) = pipeline.by_name(name) {
                count_buffers(&element, &counts, counter);
            }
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

        let video_out = fan_out(&pipeline, "out", counts.clone(), true)?;
        let audio_out = fan_out(&pipeline, "aout", counts.clone(), false)?;
        let mix = Arc::new(Mix {
            pipeline: pipeline.clone(),
            mixer,
            captures: Mutex::default(),
            stop: AtomicBool::new(false),
            audio_generation: AtomicU64::new(0),
            ui,
        });
        if std::env::var_os("HOTARU_DEBUG").is_some() {
            report_counts(mix.clone(), counts.clone());
        }

        pipeline.set_state(gst::State::Playing).context("could not start screen capture")?;
        Ok(Share {
            pipeline,
            source_bin,
            queue,
            encoder,
            gpu_frames,
            bitrate_kbps,
            counts,
            video_out,
            audio_out,
            mix,
            last_keyframe: Mutex::new(None),
            portal: source.portal.take(),
            #[cfg(target_os = "windows")]
            loopback: source.loopback.take(),
            description: describe(&source, gpu_frames, bitrate_kbps),
        })
    }

    /// Whether the encoder takes GPU frames (what `Source::open` needs to know).
    pub fn gpu_frames(&self) -> bool {
        self.gpu_frames
    }

    /// Share something else, without stopping: the new capture replaces the old one in front of
    /// the encoder, so every viewer's connection stays as it is. Returns the old portal session,
    /// to be closed. On Windows, call `start_audio` after (the sound follows); on Linux, set
    /// the new audio target.
    pub fn switch_to(&mut self, mut source: Source) -> Result<Option<Portal>> {
        let _ = self.source_bin.set_state(gst::State::Null);
        self.source_bin.unlink(&self.queue);
        self.pipeline.remove(&self.source_bin).context("could not remove the old capture")?;
        let bin = plug(&self.pipeline, &self.queue, &source, &self.counts)?;
        bin.sync_state_with_parent().context("could not start the new capture")?;
        self.source_bin = bin;
        // a new picture, maybe of a new size: viewers need a keyframe of it right away
        *self.last_keyframe.lock().unwrap() = None;
        self.request_keyframe();
        self.description = describe(&source, self.gpu_frames, self.bitrate_kbps);
        #[cfg(target_os = "windows")]
        {
            self.loopback = source.loopback.take();
        }
        Ok(std::mem::replace(&mut self.portal, source.portal.take()))
    }

    pub fn bus(&self) -> gst::Bus {
        self.pipeline.bus().expect("pipelines have a bus")
    }

    /// Start (or switch) sending the audio of these apps; follows them until we stop sharing.
    #[cfg_attr(target_os = "windows", allow(dead_code))] // Linux only (Windows: start_audio)
    pub fn set_audio_target(&self, target: Target) {
        let mix = self.mix.clone();
        let generation = mix.audio_generation.fetch_add(1, Ordering::SeqCst) + 1; // the previous follower steps aside
        std::thread::Builder::new()
            .name("audio-follower".into())
            .spawn(move || mix.follow(target, generation))
            .expect("could not start a thread");
    }

    /// Windows: start sending the sound of what was picked (the window's app, or for a screen
    /// everything but Hotaru). Keeps it going until we stop sharing or switch (call it again).
    #[cfg(target_os = "windows")]
    pub fn start_audio(&self) {
        let generation = self.mix.audio_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let Some(source) = self.loopback.clone() else {
            self.mix.ui.event(Event::Audio("no audio".into()));
            return;
        };
        let mix = self.mix.clone();
        std::thread::Builder::new()
            .name("audio-loopback".into())
            .spawn(move || match source {
                wasapi::Loopback::Screen => mix.follow_screen_apps(generation),
                source => mix.follow_loopback(source, generation),
            })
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
fn fan_out(pipeline: &gst::Pipeline, name: &str, counts: Arc<Counts>, video: bool) -> Result<Outputs> {
    let outputs: Outputs = Arc::default();
    let appsink = pipeline.by_name(name).context("output missing")?.downcast::<gst_app::AppSink>().unwrap();
    let outs = outputs.clone();
    appsink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let (Some(mut buffer), Some(caps)) = (sample.buffer_owned(), sample.caps()) else { return Ok(gst::FlowSuccess::Ok) };
                let (count, viewers) = if video { (&counts.encoded, &counts.video_viewers) } else { (&counts.audio, &counts.audio_viewers) };
                count.fetch_add(1, Ordering::Relaxed);
                if let Some(segment) = sample.segment().and_then(|s| s.downcast_ref::<gst::ClockTime>()) {
                    let b = buffer.make_mut(); // only the metadata is copied, not the data
                    let (pts, dts) = (segment.to_running_time(b.pts()), segment.to_running_time(b.dts()));
                    b.set_pts(pts);
                    b.set_dts(dts);
                }
                let mut outs = outs.lock().unwrap();
                outs.retain(|(_, src)| {
                    if src.caps().as_deref() != Some(caps) {
                        src.set_caps(Some(&caps.to_owned()));
                    }
                    src.push_buffer(buffer.clone()).is_ok() // fails once that connection is gone: drop it
                });
                viewers.store(outs.len() as u64, Ordering::Relaxed);
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    Ok(outputs)
}

/// How many buffers got through each stage of the share (HOTARU_DEBUG prints them).
#[derive(Default)]
struct Counts {
    captured: AtomicU64,
    /// dropped for coming faster than MAX_FPS
    limited: AtomicU64,
    into_encoder: AtomicU64,
    out_of_encoder: AtomicU64,
    encoded: AtomicU64,
    silence: AtomicU64,
    mixed: AtomicU64,
    opus: AtomicU64,
    audio: AtomicU64,
    video_viewers: AtomicU64,
    audio_viewers: AtomicU64,
}

/// Count the buffers leaving this element.
fn count_buffers(element: &gst::Element, counts: &Arc<Counts>, counter: fn(&Counts) -> &AtomicU64) {
    let Some(pad) = element.static_pad("src") else { return };
    let counts = counts.clone();
    pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        counter(&counts).fetch_add(1, Ordering::Relaxed);
        gst::PadProbeReturn::Ok
    });
}

/// HOTARU_DEBUG: every 5 s, how much got through each stage, so a stalled share shows where.
fn report_counts(mix: Arc<Mix>, counts: Arc<Counts>) {
    std::thread::spawn(move || {
        let mut last = [0u64; 10];
        while !mix.stop.load(Ordering::SeqCst) {
            for _ in 0..50 {
                if mix.stop.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let app: u64 = mix.captures.lock().unwrap().values().filter_map(|c| c._capture.buffers()).sum();
            let now = [
                counts.captured.load(Ordering::Relaxed),
                counts.limited.load(Ordering::Relaxed),
                counts.into_encoder.load(Ordering::Relaxed),
                counts.out_of_encoder.load(Ordering::Relaxed),
                counts.encoded.load(Ordering::Relaxed),
                counts.audio.load(Ordering::Relaxed),
                app,
                counts.silence.load(Ordering::Relaxed),
                counts.mixed.load(Ordering::Relaxed),
                counts.opus.load(Ordering::Relaxed),
            ];
            let d: Vec<u64> = now.iter().zip(last).map(|(n, l)| n.saturating_sub(l)).collect();
            last = now;
            let (_, state, _) = mix.pipeline.state(gst::ClockTime::ZERO);
            eprintln!(
                "[debug] share, last 5 s: {} frames captured ({} over the fps limit), {} into the encoder, {} out, {} sent; {} audio packets sent, {} app-audio buffers (silence {}, mixed {}, opus {}); to {} (video) / {} (audio); pipeline {state:?}",
                d[0],
                d[1],
                d[2],
                d[3],
                d[4],
                d[5],
                d[6],
                d[7],
                d[8],
                d[9],
                counts.video_viewers.load(Ordering::Relaxed),
                counts.audio_viewers.load(Ordering::Relaxed),
            );
        }
    });
}

/// Prepare a captured app-audio buffer for the mixer's input: drop the timestamps it brought from
/// its own capture pipeline (which counts from that pipeline's start), so the input stamps it on
/// arrival in the share's time. Kept, they look minutes old and the mixer throws the sound away.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))] // PipeWire buffers come unstamped
pub(crate) fn for_mixer(mut buffer: gst::Buffer) -> gst::Buffer {
    let b = buffer.make_mut();
    b.set_pts(gst::ClockTime::NONE);
    b.set_dts(gst::ClockTime::NONE);
    b.set_offset(u64::MAX); // GST_BUFFER_OFFSET_NONE
    b.set_offset_end(u64::MAX);
    buffer
}

/// The audio mix: one PipeWire capture per app stream, added and removed as apps come and go.
struct Mix {
    pipeline: gst::Pipeline,
    mixer: gst::Element,
    captures: Mutex<HashMap<u64, Capturing>>,
    stop: AtomicBool,
    /// which audio follower is the current one: switching what's shared starts a new one, and
    /// the previous one steps aside
    audio_generation: AtomicU64,
    ui: Arc<dyn Frontend>,
}

/// A running app-audio capture (PipeWire on Linux, WASAPI loopback on Windows).
trait Running: Send {
    fn failed(&self) -> bool;
    /// buffers captured so far, when the capture counts them (for HOTARU_DEBUG)
    fn buffers(&self) -> Option<u64> {
        None
    }
}

impl Running for pwcapture::Capture {
    fn failed(&self) -> bool {
        pwcapture::Capture::failed(self)
    }
}

#[cfg(target_os = "windows")]
impl Running for wasapi::Capture {
    fn failed(&self) -> bool {
        wasapi::Capture::failed(self)
    }
    fn buffers(&self) -> Option<u64> {
        Some(wasapi::Capture::buffers(self))
    }
}

struct Capturing {
    app: String,
    _capture: Box<dyn Running>,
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
    #[cfg_attr(target_os = "windows", allow(dead_code))] // Linux only (Windows: start_audio)
    /// Still the audio follower that should run (not stopped, not replaced by a newer one).
    fn current(&self, generation: u64) -> bool {
        !self.stop.load(Ordering::SeqCst) && self.audio_generation.load(Ordering::SeqCst) == generation
    }

    fn follow(&self, target: Target, generation: u64) {
        let say = |text: String| self.ui.event(Event::Audio(text));
        say(format!("audio: {}", target.describe()));
        let mut shown: Option<BTreeSet<String>> = None;
        let mut warned = false;
        while self.current(generation) {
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
                if !self.current(generation) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        // stopped: let go of the apps. Replaced: the new follower keeps what it still wants and
        // drops the rest on its next round.
        if self.stop.load(Ordering::SeqCst) {
            self.captures.lock().unwrap().clear();
        }
    }

    /// Capture exactly the streams that belong to the target now. Returns their app names.
    #[cfg_attr(target_os = "windows", allow(dead_code))] // Linux only (Windows: start_audio)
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
            if let std::collections::hash_map::Entry::Vacant(e) = captures.entry(s.serial) {
                match self.capture(s) {
                    Ok(c) => {
                        e.insert(c);
                    }
                    Err(e) => self.ui.event(Event::Audio(format!("could not capture {}: {e:#}", s.app))),
                }
            }
        }
        Ok(captures.values().map(|c| c.app.clone()).collect())
    }

    #[cfg_attr(target_os = "windows", allow(dead_code))] // Linux only (Windows: start_audio)
    fn capture(&self, stream: &AppStream) -> Result<Capturing> {
        self.attach(&stream.app, |appsrc| Ok(Box::new(pwcapture::spawn(stream.serial, appsrc)?)))
    }

    /// Windows: capture the loopback source until we stop sharing; if it fails (the app closed
    /// its audio, the device changed), try again every 2 s.
    #[cfg(target_os = "windows")]
    fn follow_loopback(&self, source: wasapi::Loopback, generation: u64) {
        let say = |text: String| self.ui.event(Event::Audio(text));
        let name = source.describe();
        let mut warned = false;
        // this follower's one capture, under its own key: a newer follower never touches it
        let key = generation;
        while self.current(generation) {
            let running = self.captures.lock().unwrap().get(&key).is_some_and(|c| !c._capture.failed());
            if !running {
                self.captures.lock().unwrap().remove(&key);
                let attached = self.attach(&name, |appsrc| {
                    let capture = wasapi::spawn(&source, appsrc)?;
                    // a start that fails right away shows up as an error message, not a result
                    std::thread::sleep(Duration::from_millis(300));
                    match capture.failed() {
                        true => Err(anyhow!(capture.error().unwrap_or_else(|| "capture failed".into()))),
                        false => Ok(Box::new(capture) as Box<dyn Running>),
                    }
                });
                match attached {
                    Ok(c) if self.current(generation) => {
                        self.captures.lock().unwrap().insert(key, c);
                        say(format!("sending audio from: {name}"));
                        warned = false;
                    }
                    Err(e) if !warned => {
                        say(format!("audio: couldn't capture {name}: {e:#}"));
                        warned = true;
                    }
                    Ok(_) => {} // replaced while starting: dropped right here
                    Err(_) => {}
                }
            }
            for _ in 0..20 {
                if !self.current(generation) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        self.captures.lock().unwrap().remove(&key);
    }

    /// Windows, a whole screen: capture each app playing sound (not voice chat, not hotaru), one
    /// capture per app, and keep the list current every 2 s as apps start and stop playing.
    #[cfg(target_os = "windows")]
    fn follow_screen_apps(&self, generation: u64) {
        let say = |text: String| self.ui.event(Event::Audio(text));
        say(format!("audio: {}", wasapi::Loopback::Screen.describe()));
        // this follower's captures: its generation in the top half of the key, the pid below
        let key = |pid: u32| (generation << 32) | pid as u64;
        let mine = |k: u64| k >> 32 == generation;
        let mut shown: Option<BTreeSet<String>> = None;
        let mut refused: HashSet<u32> = HashSet::new(); // couldn't be captured: not retried while it lasts
        while self.current(generation) {
            let apps = match wasapi::audio_apps() {
                Ok(apps) => apps,
                Err(e) => {
                    // can't tell the apps apart: the old way, everything but hotaru
                    say(format!("audio: couldn't list the apps playing sound ({e:#}); sending everything except hotaru"));
                    self.captures.lock().unwrap().retain(|k, _| !mine(*k));
                    return self.follow_loopback(wasapi::Loopback::AllButUs, generation);
                }
            };
            refused.retain(|pid| apps.iter().any(|(p, _)| p == pid));
            // gone (stopped playing for good, closed) or broken: let go; broken ones come back below
            self.captures
                .lock()
                .unwrap()
                .retain(|k, c| !mine(*k) || (!c._capture.failed() && apps.iter().any(|(pid, _)| key(*pid) == *k)));
            for (pid, name) in &apps {
                if refused.contains(pid) || self.captures.lock().unwrap().contains_key(&key(*pid)) {
                    continue;
                }
                let source = wasapi::Loopback::App { pid: *pid, name: name.clone() };
                let attached = self.attach(name, |appsrc| {
                    let capture = wasapi::spawn(&source, appsrc)?;
                    std::thread::sleep(Duration::from_millis(300)); // a start that fails right away
                    match capture.failed() {
                        true => Err(anyhow!(capture.error().unwrap_or_else(|| "capture failed".into()))),
                        false => Ok(Box::new(capture) as Box<dyn Running>),
                    }
                });
                match attached {
                    Ok(c) if self.current(generation) => {
                        self.captures.lock().unwrap().insert(key(*pid), c);
                    }
                    Ok(_) => break, // replaced while starting: dropped right here
                    Err(e) => {
                        say(format!("audio: couldn't capture {name}: {e:#}"));
                        refused.insert(*pid);
                    }
                }
            }
            let now: BTreeSet<String> =
                self.captures.lock().unwrap().iter().filter(|(k, _)| mine(**k)).map(|(_, c)| c.app.clone()).collect();
            if shown.as_ref() != Some(&now) {
                if now.is_empty() {
                    say("audio: nothing playing right now".into());
                } else {
                    say(format!("sending audio from: {}", now.iter().cloned().collect::<Vec<_>>().join(", ")));
                }
                shown = Some(now);
            }
            for _ in 0..20 {
                if !self.current(generation) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        self.captures.lock().unwrap().retain(|k, _| !mine(*k));
    }

    /// Add one input to the mixer, fed by `spawn` (which gets the input's appsrc).
    fn attach(&self, app: &str, spawn: impl FnOnce(gst_app::AppSrc) -> Result<Box<dyn Running>>) -> Result<Capturing> {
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
        // Say so: with that queue, audio can wait here up to 100 ms. Left alone, appsrc reports a
        // maximum latency of 0, below the silence source's 20 ms, and the mixer then refuses to
        // run ("Impossible to configure latency"): GStreamer 1.24 only warns, 1.28 (our Windows
        // build) stops mixing, silence included.
        appsrc.set_min_latency(0);
        appsrc.set_max_latency(100_000_000);
        self.pipeline.add(&appsrc)?;
        let pad = self.mixer.request_pad_simple("sink_%u").context("mixer refused an input")?;
        appsrc.static_pad("src").context("appsrc has no src pad")?.link(&pad)?;
        appsrc.sync_state_with_parent()?;
        let capture = match spawn(appsrc.clone()) {
            Ok(c) => c,
            Err(e) => {
                let _ = appsrc.set_state(gst::State::Null);
                self.mixer.release_request_pad(&pad);
                let _ = self.pipeline.remove(&appsrc);
                return Err(e);
            }
        };
        Ok(Capturing {
            app: app.to_string(),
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
fn filter_frames(src: &gst::Element, fps: u64, counts: Arc<Counts>) {
    let interval = gst::ClockTime::SECOND / fps;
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
        if let (Some(meta), Some(size)) = (buffer.meta::<gst_video::VideoMeta>(), *size.lock().unwrap())
            && (meta.width(), meta.height()) != size {
                return stale.skip();
            }
        let Some(pts) = buffer.pts() else { return gst::PadProbeReturn::Ok };
        let mut next = next.lock().unwrap();
        match *next {
            Some(n) if pts + tolerance < n => {
                counts.limited.fetch_add(1, Ordering::Relaxed);
                gst::PadProbeReturn::Drop
            }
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

/// What a share captures: a screen or window. `Source::open` shows the picker; `Share::start`
/// or `Share::switch_to` plug it in.
pub struct Source {
    /// the capture, as GStreamer pipeline text ending in NV12 frames for the encoder
    description: String,
    /// what's sent: the captured size, or what it's scaled down to
    size: Option<(i32, i32)>,
    fps: u64,
    /// a real capture (not HOTARU_FAKE_SCREEN's test picture): its frames get checked
    real: bool,
    portal: Option<Portal>,
    /// Windows: whose sound goes with it
    #[cfg(target_os = "windows")]
    loopback: Option<wasapi::Loopback>,
}

impl Source {
    /// Ask what to share (our picker on Windows, the desktop's on Linux) and prepare capturing
    /// it. `gpu_frames`: the encoder takes GPU memory (no copy to the CPU in between).
    /// `HOTARU_FAKE_SCREEN=1` uses a moving test picture instead (tests, no desktop needed);
    /// `HOTARU_FAKE_SCREEN=2` alternates between two pictures of different sizes, so a test can
    /// tell a switch happened.
    pub async fn open(ui: &Arc<dyn Frontend>, gpu_frames: bool, quality: Quality) -> Result<Source> {
        let fps = quality.fps();
        if let Some(fake) = std::env::var_os("HOTARU_FAKE_SCREEN") {
            let _ = (ui, gpu_frames);
            // every other fake source: another picture and size, like switching to another window
            let second = fake == "2" && FAKE_OPENED.fetch_add(1, Ordering::SeqCst) % 2 == 1;
            let (pattern, w, h) = if second { ("snow", 960, 540) } else { ("ball", 1280, 720) };
            let scaled = quality.scaled(Some((w, h)));
            let scale = scaled.map(|(w, h)| format!(" ! videoscale ! video/x-raw,width={w},height={h},pixel-aspect-ratio=1/1")).unwrap_or_default();
            return Ok(Source {
                description: format!(
                    "videotestsrc name=src is-live=true pattern={pattern} ! video/x-raw,width={w},height={h},framerate=30/1{scale} \
                     ! videoconvert ! video/x-raw,format=(string)NV12"
                ),
                size: scaled.or(Some((w, h))),
                fps,
                real: false,
                portal: None,
                #[cfg(target_os = "windows")]
                loopback: std::env::var("HOTARU_FAKE_AUDIO_PID") // tests: this process's sound
                    .ok()
                    .and_then(|pid| pid.parse().ok())
                    .map(|pid| wasapi::Loopback::App { pid, name: "test app".into() }),
            });
        }
        #[cfg(target_os = "windows")]
        {
            let picked = wincapture::pick(ui).await?;
            // D3D11 textures → NV12 (and scaled, if asked) on the GPU; a CPU encoder gets them copied out
            let to_encoder = if gpu_frames { "" } else { " ! d3d11download ! videoconvert" };
            let scaled = quality.scaled(picked.size);
            let size = scaled.map(|(w, h)| format!(",width=(int){w},height=(int){h},pixel-aspect-ratio=(fraction)1/1")).unwrap_or_default();
            Ok(Source {
                description: format!(
                    "{} ! capsfilter name=rate ! d3d11convert ! video/x-raw(memory:D3D11Memory),format=(string)NV12{size}{to_encoder}",
                    picked.element()
                ),
                size: scaled.or(picked.size),
                fps,
                real: true,
                portal: None,
                loopback: Some(picked.audio()),
            })
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = ui; // the desktop's portal shows its own picker
            let p = portal::open_portal().await.context("screen-share portal failed")?;
            // PipeWire hands over GPU buffers (DMA-BUF), imported into OpenGL and converted to NV12
            // on the GPU. That conversion writes into our own textures, which hands PipeWire its
            // buffer back right away: it only has a few in rotation, and the compositor skips frames
            // when they're all held. (If DMA-BUF isn't offered, glupload uploads normal memory.)
            let to_encoder = if gpu_frames { "" } else { " ! gldownload ! videoconvert" };
            // scaled down (if asked) on the GPU too, before the conversion
            let scaled = quality.scaled(p.size);
            let scale = scaled
                .map(|(w, h)| format!(" ! glcolorscale ! video/x-raw(memory:GLMemory),width=(int){w},height=(int){h},pixel-aspect-ratio=(fraction)1/1"))
                .unwrap_or_default();
            Ok(Source {
                description: format!(
                    "{} ! glupload{scale} ! glcolorconvert ! video/x-raw(memory:GLMemory),format=(string)NV12{to_encoder}",
                    p.source()
                ),
                size: scaled.or(p.size),
                fps,
                real: true,
                portal: Some(p),
            })
        }
    }
}

/// Tests (HOTARU_FAKE_SCREEN=2): how many fake sources were opened so far.
static FAKE_OPENED: AtomicU64 = AtomicU64::new(0);

/// Put a capture in front of the encoder (linked to its queue, not started yet).
fn plug(pipeline: &gst::Pipeline, queue: &gst::Element, source: &Source, counts: &Arc<Counts>) -> Result<gst::Bin> {
    // the description ends in caps (a filter between two elements): give it an element to end on
    let description = format!("{} ! identity name=capture_out", source.description);
    let bin = gst::parse::bin_from_description(&description, true).context("could not build the capture")?;
    pipeline.add(&bin)?;
    bin.link(queue).context("could not connect the capture to the encoder")?;
    if source.real {
        let src = bin.by_name("src").context("capture source missing")?;
        if let Some(pad) = src.static_pad("src") {
            let counts = counts.clone();
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                counts.captured.fetch_add(1, Ordering::Relaxed);
                gst::PadProbeReturn::Ok
            });
        }
        if let Some(rate) = bin.by_name("rate") {
            ask_for_max_fps(&src, &rate);
        }
        filter_frames(&src, source.fps, counts.clone());
    }
    Ok(bin)
}

/// What we're sending, for people to read ("1920×1080, up to 60 fps, H.264 on the GPU, 8 Mbps").
fn describe(source: &Source, gpu_frames: bool, bitrate_kbps: u32) -> String {
    let (size, fps) = (source.size, source.fps);
    let kind = if gpu_frames { "GPU" } else { "CPU" };
    let size = size.map(|(w, h)| format!("{w}×{h}, ")).unwrap_or_default();
    format!("{size}up to {fps} fps, H.264 on the {kind}, {} Mbps", bitrate_kbps / 1000)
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
        if n == 1 || n.is_multiple_of(300) {
            eprintln!("[share] skipped {n} {}", self.what);
        }
        gst::PadProbeReturn::Drop
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaling_keeps_the_shape_and_never_grows() {
        let q = |max_height| Quality { max_height, fps: 60 };
        assert_eq!(q(1080).scaled(Some((2560, 1440))), Some((1920, 1080)));
        assert_eq!(q(720).scaled(Some((3440, 1440))), Some((1720, 720)));
        assert_eq!(q(720).scaled(Some((1366, 768))), Some((1280, 720)));
        assert_eq!(q(1080).scaled(Some((1920, 1080))), None);
        assert_eq!(q(1440).scaled(Some((1920, 1080))), None);
        assert_eq!(q(0).scaled(Some((3840, 2160))), None);
        assert_eq!(q(720).scaled(None), None);
    }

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

    /// The app's sound gets into the mix, also when it arrives with timestamps of its own
    /// (Windows' capture pipeline stamps from its own start): for_mixer clears them.
    /// How many of the mix's output buffers carry the app's sound (not just the silence).
    fn mix_output(stamped: bool) -> usize {
        gst::init().unwrap();
        let pcm = "audio/x-raw,format=(string)F32LE,rate=(int)48000,channels=(int)2,layout=(string)interleaved";
        let pipeline = gst::parse::launch(&format!(
            "audiotestsrc wave=silence is-live=true samplesperbuffer=960 ! {pcm} ! audiomixer name=mix start-time-selection=first \
             latency=40000000 ignore-inactive-pads=true ! appsink name=aout sync=false async=false"
        ))
        .unwrap()
        .downcast::<gst::Pipeline>()
        .unwrap();
        crate::util::use_shared_clock(&pipeline);
        std::thread::sleep(Duration::from_secs(2)); // the room has been running for a while
        let mixer = pipeline.by_name("mix").unwrap();
        let sink = pipeline.by_name("aout").unwrap().downcast::<gst_app::AppSink>().unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let mix = Mix {
            pipeline: pipeline.clone(),
            mixer,
            captures: Mutex::default(),
            stop: AtomicBool::new(false),
            audio_generation: AtomicU64::new(0),
            ui: Arc::new(crate::events::Terminal::default()),
        };
        struct Fake;
        impl Running for Fake {
            fn failed(&self) -> bool {
                false
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let _c = mix.attach("app", |appsrc| {
            tx.send(appsrc).unwrap();
            Ok(Box::new(Fake))
        });
        let appsrc = rx.recv().unwrap();
        let mut q = gst::query::Latency::new();
        assert!(appsrc.static_pad("src").unwrap().query(&mut q));
        let (_, min, max) = q.result();
        assert!(max.is_none_or(|max| max >= gst::ClockTime::from_mseconds(20)), "app input says max latency {max:?} (min {min})");
        let feeder = std::thread::spawn(move || {
            for i in 0..100u64 {
                // a constant 0.5 on both channels: the app's "sound"
                let samples: Vec<u8> = std::iter::repeat_n(0.5f32.to_le_bytes(), 960 * 2).flatten().collect();
                let mut b = gst::Buffer::from_slice(samples);
                if stamped {
                    let b = b.get_mut().unwrap();
                    b.set_pts(gst::ClockTime::from_mseconds(20 * i)); // its own pipeline's time
                    b.set_duration(gst::ClockTime::from_mseconds(20));
                }
                let _ = appsrc.push_buffer(if stamped { for_mixer(b) } else { b });
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let mut n = 0;
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(100)) else { continue };
            let map = sample.buffer().unwrap().map_readable().unwrap();
            if map.chunks_exact(4).any(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]) > 0.25) {
                n += 1;
            }
        }
        feeder.join().unwrap();
        pipeline.set_state(gst::State::Null).unwrap();
        n
    }

    #[test]
    fn mix_keeps_going_with_restamped_app_audio() {
        assert!(mix_output(false) > 50, "unstamped audio (Linux)");
        assert!(mix_output(true) > 50, "audio stamped by its own pipeline (Windows)");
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
        filter_frames(src.upcast_ref(), MAX_FPS, Arc::default());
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
