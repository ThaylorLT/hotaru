//! Someone's screen and its sound, decoded for the window.
//!
//! webrtcbin gives us RTP; decodebin picks the depayloader and the decoder (VP8 from browsers by
//! default, H.264 from the native app, Opus for sound; NVIDIA's video decoders when they're
//! installed). The picture is converted to RGBA and handed over one frame at a time: appsink
//! keeps only the newest, so if the window can't keep up, old frames are skipped instead of
//! piling up. The sound goes through a volume (the tile's slider) to the speakers, as an app
//! called "Telinha", which our own screen shares leave out (picker.rs), so nobody hears an echo.

use anyhow::{Context, Result};
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;

use crate::events::Frame;

/// The elements added for one incoming stream, so they can be taken out again.
pub struct Branch {
    pub pad: gst::Pad,
    elements: Vec<gst::Element>,
}

impl Branch {
    /// Take the elements out of the pipeline. Their input then goes to a sink that drops
    /// everything (an unlinked pad would be an error if anything still arrived on it).
    pub fn remove(self, pipeline: &gst::Pipeline) {
        if let Some(peer) = self.pad.peer() {
            let _ = self.pad.unlink(&peer);
        }
        for e in &self.elements {
            let _ = e.set_state(gst::State::Null);
            let _ = pipeline.remove(e);
        }
        if let Ok(sink) = gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build() {
            if pipeline.add(&sink).is_ok() && sink.sync_state_with_parent().is_ok() {
                let _ = self.pad.link(&sink.static_pad("sink").expect("fakesink has a sink pad"));
            }
        }
    }
}

pub fn show_video(pipeline: &gst::Pipeline, pad: &gst::Pad, on_frame: impl Fn(Frame) + Send + Sync + 'static) -> Result<Branch> {
    let queue = gst::ElementFactory::make("queue").build()?;
    let decode = gst::ElementFactory::make("decodebin").build().context("decodebin missing (gst-plugins-base)")?;
    let convert = gst::ElementFactory::make("videoconvertscale").build().context("videoconvertscale missing (gst-plugins-base)")?;
    let sink = gst_app::AppSink::builder()
        .caps(&gst::Caps::builder("video/x-raw").field("format", "RGBA").build())
        .max_buffers(1)
        .drop(true)
        .sync(true) // show each frame at its time (the jitter buffer evens out the network)
        .build();
    pipeline.add_many([&queue, &decode, &convert, sink.upcast_ref()])?;
    queue.link(&decode)?;
    convert.link(&sink)?;

    let convert_weak = convert.downgrade();
    decode.connect_pad_added(move |_, src| {
        let is_video = src.current_caps().and_then(|c| c.structure(0).map(|s| s.name().starts_with("video/"))).unwrap_or(false);
        if let (true, Some(convert)) = (is_video, convert_weak.upgrade()) {
            if let Some(sink) = convert.static_pad("sink") {
                if !sink.is_linked() {
                    let _ = src.link(&sink);
                }
            }
        }
    });

    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                if let Some(frame) = to_frame(&sample) {
                    on_frame(frame);
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );

    for element in [&queue, &decode, &convert, sink.upcast_ref()] {
        element.sync_state_with_parent()?;
    }
    pad.link(&queue.static_pad("sink").context("queue has no sink pad")?)?;
    Ok(Branch { pad: pad.clone(), elements: vec![queue, decode, convert, sink.upcast()] })
}

/// The speakers: on Linux through PulseAudio (pipewire-pulse), the dependable way from GStreamer
/// to PipeWire today, as an app called "Telinha"; elsewhere the system's default (WASAPI on
/// Windows). Checked before use: no sound server means no sound, not a broken connection.
fn audio_output() -> Result<gst::Element> {
    for name in ["pulsesink", "autoaudiosink"] {
        let Ok(sink) = gst::ElementFactory::make(name).build() else { continue };
        if name == "pulsesink" {
            sink.set_property("client-name", "Telinha");
        }
        let opens = sink.set_state(gst::State::Paused).is_ok(); // pulsesink connects here
        let _ = sink.set_state(gst::State::Null);
        if opens {
            return Ok(sink);
        }
    }
    anyhow::bail!("no sound output found")
}

/// The slider's position (0–1) to a gain: cubic, like Linux volume sliders (pavucontrol), so the
/// slider's middle sounds like half as loud instead of barely quieter.
pub fn gain(slider: f64) -> f64 {
    slider.clamp(0.0, 1.0).powi(3)
}

/// Play someone's sound. Returns the branch and its volume element (see `gain`, and `mute`).
pub fn play_audio(pipeline: &gst::Pipeline, pad: &gst::Pad, volume: f64, muted: bool) -> Result<(Branch, gst::Element)> {
    let queue = gst::ElementFactory::make("queue").build()?;
    let decode = gst::ElementFactory::make("decodebin").build().context("decodebin missing (gst-plugins-base)")?;
    let convert = gst::ElementFactory::make("audioconvert").build()?;
    let resample = gst::ElementFactory::make("audioresample").build()?;
    let level = gst::ElementFactory::make("volume").property("volume", gain(volume)).property("mute", muted).build()?;
    let sink = audio_output()?; // before touching the pipeline: a sink that fails in there would take the whole connection down
    let elements = [&queue, &decode, &convert, &resample, &level, &sink];
    pipeline.add_many(elements)?;
    let linked = queue.link(&decode).is_ok() && gst::Element::link_many([&convert, &resample, &level, &sink]).is_ok();
    if !linked {
        for e in elements {
            let _ = e.set_state(gst::State::Null);
            let _ = pipeline.remove(e);
        }
        anyhow::bail!("could not connect the sound elements");
    }

    let convert_weak = convert.downgrade();
    decode.connect_pad_added(move |_, src| {
        let is_audio = src.current_caps().and_then(|c| c.structure(0).map(|s| s.name().starts_with("audio/"))).unwrap_or(false);
        if let (true, Some(convert)) = (is_audio, convert_weak.upgrade()) {
            if let Some(sink) = convert.static_pad("sink") {
                if !sink.is_linked() {
                    let _ = src.link(&sink);
                }
            }
        }
    });
    for element in [&queue, &decode, &convert, &resample, &level, &sink] {
        element.sync_state_with_parent()?;
    }
    pad.link(&queue.static_pad("sink").context("queue has no sink pad")?)?;
    Ok((Branch { pad: pad.clone(), elements: vec![queue, decode, convert, resample, level.clone(), sink] }, level))
}

/// Copy one RGBA picture out of GStreamer (row by row: GStreamer may pad the rows).
fn to_frame(sample: &gst::Sample) -> Option<Frame> {
    let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
    let buffer = sample.buffer()?;
    let video = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info).ok()?;
    let (width, height) = (info.width(), info.height());
    let stride = video.plane_stride()[0] as usize;
    let data = video.plane_data(0).ok()?;
    let row = width as usize * 4;
    let mut frame = Frame::new(width, height);
    let out = frame.make_mut_bytes();
    if stride == row {
        out.copy_from_slice(&data[..row * height as usize]);
    } else {
        for y in 0..height as usize {
            out[y * row..(y + 1) * row].copy_from_slice(&data[y * stride..y * stride + row]);
        }
    }
    Some(frame)
}
