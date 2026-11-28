//! Someone's screen, decoded for the window.
//!
//! webrtcbin gives us RTP; decodebin picks the depayloader and the decoder (VP8 from browsers by
//! default, H.264 from the native app; NVIDIA's decoders when they're installed). The picture is
//! converted to RGBA and handed over one frame at a time. appsink keeps only the newest frame:
//! if the window can't keep up, old frames are skipped instead of piling up.

use anyhow::{Context, Result};
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;

use crate::events::Frame;

pub fn show_video(pipeline: &gst::Pipeline, pad: &gst::Pad, on_frame: impl Fn(Frame) + Send + Sync + 'static) -> Result<()> {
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
    Ok(())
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
