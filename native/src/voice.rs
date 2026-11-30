//! Voice (PROTOCOL.md: Voice): our microphone while we're in voice, and how loud voices are.
//!
//! One pipeline for everyone: microphone → mute → level meter → Opus → appsink, and every
//! connection gets a copy (`add_output`, like the screen share's fan-out in share.rs). Incoming
//! voices are played by incoming.rs; their level meters post the same "level" messages, which
//! `Meter` turns into speaking / not speaking.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

type Outputs = Arc<Mutex<Vec<(String, gst_app::AppSrc)>>>;

/// How often the level meters report (and so how quickly the speaking ring reacts).
pub const METER_INTERVAL: Duration = Duration::from_millis(100);
/// Louder than this (RMS, dB) is speaking.
const SPEAKING_DB: f64 = -45.0;
/// Speaking stays on this long after the last loud moment, so words don't make it flicker.
const HOLD: Duration = Duration::from_millis(300);

pub struct Voice {
    pipeline: gst::Pipeline,
    outputs: Outputs,
    mute: gst::Element,
}

impl Voice {
    /// Open the microphone. `on_speaking` hears when we start and stop speaking.
    pub fn start(on_speaking: impl Fn(bool) + Send + 'static) -> Result<Voice> {
        let desc = format!(
            "{} ! queue max-size-time=200000000 leaky=downstream ! audioconvert ! audioresample \
             ! audio/x-raw,rate=48000,channels=1 ! volume name=mute \
             ! level name=mymeter interval={} post-messages=true \
             ! opusenc name=enc bitrate=48000 frame-size=20 inband-fec=true \
             ! appsink name=out sync=false async=false",
            mic_source(),
            METER_INTERVAL.as_nanos()
        );
        let pipeline = gst::parse::launch(&desc)
            .context("can't set up the microphone (missing GStreamer plugins?)")?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow::anyhow!("not a pipeline"))?;
        crate::util::use_shared_clock(&pipeline);
        if let Some(enc) = pipeline.by_name("enc") {
            crate::util::set_if_supported(&enc, "audio-type", "voice");
        }
        let mute = pipeline.by_name("mute").context("mute missing")?;
        let outputs = fan_out(&pipeline)?;

        let bus = pipeline.bus().context("no bus")?;
        pipeline.set_state(gst::State::Playing).context("can't open the microphone")?;
        // a microphone that can't open says so right away (no device, no permission)
        if let Some(msg) = bus.timed_pop_filtered(gst::ClockTime::from_mseconds(500), &[gst::MessageType::Error]) {
            if let gst::MessageView::Error(e) = msg.view() {
                let _ = pipeline.set_state(gst::State::Null);
                anyhow::bail!("{}", e.error());
            }
        }
        std::thread::spawn(move || {
            let mut meter = Meter::default();
            for msg in bus.iter_timed(gst::ClockTime::NONE) {
                if crate::util::is_bus_watch_done(&msg) {
                    break;
                }
                match msg.view() {
                    gst::MessageView::Element(e) => {
                        if let Some(change) = e.structure().and_then(|s| meter.update(s)) {
                            on_speaking(change);
                        }
                    }
                    gst::MessageView::Error(e) => {
                        eprintln!("[voice] microphone: {} ({:?})", e.error(), e.debug());
                        break;
                    }
                    _ => {}
                }
            }
            on_speaking(false);
        });
        Ok(Voice { pipeline, outputs, mute })
    }

    /// Silence the microphone (muted or deafened): others get silence, not nothing.
    pub fn set_muted(&self, muted: bool) {
        self.mute.set_property("mute", muted);
    }

    /// Send to one more connection (or again, after leaving voice and coming back).
    pub fn add_output(&self, peer: &str, appsrc: &gst_app::AppSrc) {
        let mut outs = self.outputs.lock().unwrap();
        outs.retain(|(id, _)| id != peer);
        outs.push((peer.to_string(), appsrc.clone()));
    }

    pub fn stop(self) {
        let _ = self.pipeline.set_state(gst::State::Null);
        crate::util::release_bus_watch(&self.pipeline);
        self.outputs.lock().unwrap().clear();
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// The microphone: the system's default one. HOTARU_FAKE_MIC: a steady tone instead (tests).
fn mic_source() -> String {
    if std::env::var_os("HOTARU_FAKE_MIC").is_some() {
        return "audiotestsrc is-live=true wave=sine freq=440 volume=0.4".into();
    }
    if cfg!(target_os = "windows") {
        "wasapi2src low-latency=true".into()
    } else {
        "autoaudiosrc".into()
    }
}

/// Every Opus packet to every connection, stamped with its running time (all pipelines share one
/// clock, see util::use_shared_clock), as share.rs does for the screen's sound.
fn fan_out(pipeline: &gst::Pipeline) -> Result<Outputs> {
    let outputs: Outputs = Arc::default();
    let appsink = pipeline.by_name("out").context("output missing")?.downcast::<gst_app::AppSink>().unwrap();
    let outs = outputs.clone();
    appsink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let (Some(mut buffer), Some(caps)) = (sample.buffer_owned(), sample.caps()) else { return Ok(gst::FlowSuccess::Ok) };
                if let Some(segment) = sample.segment().and_then(|s| s.downcast_ref::<gst::ClockTime>()) {
                    let b = buffer.make_mut();
                    let (pts, dts) = (segment.to_running_time(b.pts()), segment.to_running_time(b.dts()));
                    b.set_pts(pts);
                    b.set_dts(dts);
                }
                outs.lock().unwrap().retain(|(_, src)| {
                    if src.caps().as_deref() != Some(caps) {
                        src.set_caps(Some(&caps.to_owned()));
                    }
                    src.push_buffer(buffer.clone()).is_ok() // fails once that connection is gone
                });
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    Ok(outputs)
}

/// Speaking or not, from a level meter's messages (RMS of the first channel, in dB).
#[derive(Default)]
pub struct Meter {
    speaking: bool,
    loud_at: Option<Instant>,
}

impl Meter {
    /// A "level" message: returns the new state when it changed.
    pub fn update(&mut self, s: &gst::StructureRef) -> Option<bool> {
        if s.name() != "level" {
            return None;
        }
        let rms = s.get::<gst::glib::ValueArray>("rms").ok()?.first()?.get::<f64>().ok()?;
        Some(rms).and_then(|db| self.level(db))
    }

    fn level(&mut self, db: f64) -> Option<bool> {
        if db > SPEAKING_DB {
            self.loud_at = Some(Instant::now());
        }
        let now = self.loud_at.is_some_and(|t| t.elapsed() < HOLD);
        (now != self.speaking).then(|| {
            self.speaking = now;
            now
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaking_holds_briefly() {
        let mut m = Meter::default();
        assert_eq!(m.level(-80.0), None, "quiet stays quiet");
        assert_eq!(m.level(-20.0), Some(true));
        assert_eq!(m.level(-80.0), None, "still within the hold");
        std::thread::sleep(HOLD + Duration::from_millis(20));
        assert_eq!(m.level(-80.0), Some(false));
    }
}
