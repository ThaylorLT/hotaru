//! App audio on Windows: WASAPI process loopback through GStreamer's wasapi2src.
//!
//! Windows can record what one process (and its children) plays: browsers and Electron apps play
//! from a child process, so the window's process tree is the right unit. For a whole screen we
//! record everything except Telinha itself, so nobody hears their own voice or screen echoed back.
//! (Process loopback needs Windows 10 2004 or newer.)
//!
//! Like pwcapture.rs on Linux: each capture runs in its own small pipeline and hands its audio to
//! an appsrc in the share's mixer, so a capture failing never ends the share.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

/// Whose sound goes with the share.
#[derive(Clone, Debug)]
pub enum Loopback {
    /// a window's app: its process and the processes it started
    App { pid: u32, name: String },
    /// everything playing, except Telinha
    AllButUs,
}

impl Loopback {
    pub fn describe(&self) -> String {
        match self {
            Loopback::App { name, .. } => name.clone(),
            Loopback::AllButUs => "everything except Telinha".into(),
        }
    }
}

/// A running capture; stops when dropped.
pub struct Capture {
    pipeline: gst::Pipeline,
    failed: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    buffers: Arc<AtomicU64>,
}

impl Capture {
    /// buffers captured so far
    pub fn buffers(&self) -> u64 {
        self.buffers.load(Ordering::Relaxed)
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }

    /// Why it failed, if it did.
    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
        if let Some(bus) = self.pipeline.bus() {
            bus.unset_sync_handler();
        }
    }
}

pub fn spawn(source: &Loopback, appsrc: gst_app::AppSrc) -> Result<Capture> {
    let (mode, pid) = match source {
        Loopback::App { pid, .. } => ("include-process-tree", *pid),
        Loopback::AllButUs => ("exclude-process-tree", std::process::id()),
    };
    let caps = crate::pwcapture::caps();
    let description = format!(
        "wasapi2src name=src loopback=true loopback-mode={mode} loopback-target-pid={pid} low-latency=true provide-clock=false \
         ! audioconvert ! audioresample ! {caps} ! appsink name=sink sync=false max-buffers=10 drop=true"
    );
    let pipeline = gst::parse::launch(&description)
        .context("could not build the audio capture (is GStreamer's wasapi2src installed?)")?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("not a pipeline"))?;

    let sink = pipeline.by_name("sink").context("appsink missing")?.downcast::<gst_app::AppSink>().map_err(|_| anyhow!("not an appsink"))?;
    let buffers = Arc::new(AtomicU64::new(0));
    let counted = buffers.clone();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                counted.fetch_add(1, Ordering::Relaxed);
                if let Some(buffer) = sample.buffer_owned() {
                    // the share's appsrc stamps it on arrival (and drops the oldest past 100 ms)
                    let _ = appsrc.push_buffer(crate::share::for_mixer(buffer));
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );

    let (failed, error) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(None)));
    let bus = pipeline.bus().context("pipeline has no bus")?;
    bus.set_sync_handler({
        let (failed, error) = (failed.clone(), error.clone());
        move |_, msg| {
            if let gst::MessageView::Error(e) = msg.view() {
                *error.lock().unwrap() = Some(e.error().to_string());
                failed.store(true, Ordering::SeqCst);
            }
            gst::BusSyncReply::Drop
        }
    });
    let capture = Capture { pipeline, failed, error, buffers };
    capture.pipeline.set_state(gst::State::Playing).context("could not start capturing the audio")?;
    Ok(capture)
}
