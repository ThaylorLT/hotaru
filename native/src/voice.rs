//! Voice (PROTOCOL.md: Voice): our microphone while we're in voice, and how loud voices are.
//!
//! One pipeline for everyone: microphone → noise suppression and automatic gain (webrtcdsp, when
//! the settings want them and GStreamer has it) → our volume → the gate's level meter → mute →
//! gate (mic sensitivity or push-to-talk) → level meter (speaking) → Opus → appsink, and every
//! connection gets a copy (`add_output`, like the screen share's fan-out in share/). Incoming
//! voices are played by incoming.rs; their level meters post the same "level" messages, which
//! `Meter` turns into speaking / not speaking.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

pub(crate) type Outputs = Arc<Mutex<Vec<(String, gst_app::AppSrc)>>>;

/// How often the level meters report (and so how quickly the speaking ring reacts).
pub const METER_INTERVAL: Duration = Duration::from_millis(100);
/// Louder than this (RMS, dB) is speaking.
const SPEAKING_DB: f64 = -45.0;
/// Speaking stays on this long after the last loud moment, so words don't make it flicker.
const HOLD: Duration = Duration::from_millis(300);
/// How often the gate looks at the microphone: quick, so first syllables aren't cut.
const GATE_INTERVAL: Duration = Duration::from_millis(20);
/// The gate stays open this long after the voice drops under the sensitivity (ends of words)…
const GATE_HOLD: Duration = Duration::from_millis(400);
/// …and after the push-to-talk key is let go (the last word).
const PTT_RELEASE: Duration = Duration::from_millis(200);

type OnSpeaking = Arc<dyn Fn(bool) + Send + Sync>;

pub struct Voice {
    pipeline: gst::Pipeline,
    outputs: Outputs,
    mute: gst::Element,
    gain: gst::Element,
    on_speaking: OnSpeaking,
}

/// What the microphone's sound goes through (the settings menu's audio part).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MicSettings {
    /// by name (`microphones`); empty or not found: the system's default
    pub device: String,
    pub noise_suppression: bool,
    pub auto_gain: bool,
    /// our own volume: 1.0 as the microphone gives it, up to 2.0
    pub volume: f64,
}

/// How loud the microphone is right now (0–1, for the settings menu's meter), as f32 bits; and
/// whether a microphone is open at all.
static LEVEL: AtomicU32 = AtomicU32::new(0);
static OPEN: AtomicBool = AtomicBool::new(false);

/// When the microphone is sent (the settings menu's Input part): push-to-talk, or voice activity
/// above a sensitivity (0–1 on the meter's scale, 0: always); and whether the key is held now.
static PUSH_TO_TALK: AtomicBool = AtomicBool::new(false);
static SENSITIVITY: AtomicU32 = AtomicU32::new(0);
static TALKING: AtomicBool = AtomicBool::new(false);

/// The settings: push-to-talk or voice activity, and the sensitivity (0–1, 0: always send).
pub fn set_gate(push_to_talk: bool, sensitivity: f32) {
    PUSH_TO_TALK.store(push_to_talk, Ordering::Relaxed);
    SENSITIVITY.store(sensitivity.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
}

/// The push-to-talk key went down or up (ptt.rs, the window, the terminal's /talk).
pub fn set_talking(down: bool) {
    TALKING.store(down, Ordering::Relaxed);
}

/// Whether the microphone is let through right now, from the gate's meter (0–1).
#[derive(Default)]
struct Gate {
    open: bool,
    until: Option<Instant>,
}

impl Gate {
    fn update(&mut self, level: f32) -> bool {
        let wants = if PUSH_TO_TALK.load(Ordering::Relaxed) {
            TALKING.load(Ordering::Relaxed)
        } else {
            let threshold = f32::from_bits(SENSITIVITY.load(Ordering::Relaxed));
            threshold <= 0.0 || level >= threshold
        };
        let hold = if PUSH_TO_TALK.load(Ordering::Relaxed) { PTT_RELEASE } else { GATE_HOLD };
        if wants {
            self.until = Some(Instant::now() + hold);
        }
        self.open = self.until.is_some_and(|t| Instant::now() < t);
        self.open
    }
}

/// The microphone's level for the settings menu: None when it isn't open (not in voice).
pub fn level() -> Option<f32> {
    OPEN.load(Ordering::Relaxed).then(|| f32::from_bits(LEVEL.load(Ordering::Relaxed)))
}

impl Voice {
    /// Open the microphone. `on_speaking` hears when we start and stop speaking.
    pub fn start(mic: &MicSettings, on_speaking: impl Fn(bool) + Send + Sync + 'static) -> Result<Voice> {
        Self::open(mic, Arc::new(on_speaking), Arc::default(), false)
    }

    /// The same voice with other settings (another microphone, processing on or off): the new
    /// microphone opens first, so a failure leaves this one running. Everyone keeps receiving.
    pub fn restart(&self, mic: &MicSettings) -> Result<Voice> {
        let muted = self.mute.property::<bool>("mute");
        Self::open(mic, self.on_speaking.clone(), self.outputs.clone(), muted)
    }

    fn open(mic: &MicSettings, on_speaking: OnSpeaking, outputs: Outputs, muted: bool) -> Result<Voice> {
        let processing = processing(mic);
        let desc = format!(
            "queue name=micq max-size-time=200000000 leaky=downstream ! audioconvert ! audioresample \
             ! audio/x-raw,rate=48000,channels=1 {processing}! volume name=gain \
             ! level name=gatemeter interval={} post-messages=true ! volume name=mute ! volume name=gate \
             ! level name=mymeter interval={} post-messages=true \
             ! opusenc name=enc bitrate=48000 frame-size=20 inband-fec=true \
             ! appsink name=out sync=false async=false",
            GATE_INTERVAL.as_nanos(),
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
        mute.set_property("mute", muted);
        let gain = pipeline.by_name("gain").context("volume missing")?;
        gain.set_property("volume", mic.volume.clamp(0.0, 2.0));
        let gate_element = pipeline.by_name("gate").context("gate missing")?;
        let source = mic_source(&mic.device)?;
        pipeline.add(&source)?;
        source.link(&pipeline.by_name("micq").context("queue missing")?).context("can't connect the microphone")?;
        fan_out(&pipeline, outputs.clone())?;

        let bus = pipeline.bus().context("no bus")?;
        pipeline.set_state(gst::State::Playing).context("can't open the microphone")?;
        // a microphone that can't open says so right away (no device, no permission)
        if let Some(msg) = bus.timed_pop_filtered(gst::ClockTime::from_mseconds(500), &[gst::MessageType::Error])
            && let gst::MessageView::Error(e) = msg.view() {
                let _ = pipeline.set_state(gst::State::Null);
                anyhow::bail!("{}", e.error());
            }
        let speaking = on_speaking.clone();
        std::thread::spawn(move || {
            let on_speaking = speaking;
            let mut meter = Meter::default();
            let mut gate = Gate::default();
            let mut gate_was = None;
            for msg in bus.iter_timed(gst::ClockTime::NONE) {
                if crate::util::is_bus_watch_done(&msg) {
                    break;
                }
                match msg.view() {
                    // before mute and gate: how loud the microphone is, and whether it goes out
                    gst::MessageView::Element(e) if e.src().is_some_and(|s| s.name() == "gatemeter") => {
                        if let Some(db) = e.structure().and_then(rms_db) {
                            // -60 dB (quiet room) to 0 dB (as loud as it gets)
                            let level = ((db + 60.0) / 60.0).clamp(0.0, 1.0) as f32;
                            LEVEL.store(level.to_bits(), Ordering::Relaxed);
                            OPEN.store(true, Ordering::Relaxed);
                            let open = gate.update(level);
                            if gate_was != Some(open) {
                                gate_was = Some(open);
                                gate_element.set_property("mute", !open);
                            }
                        }
                    }
                    // after them: what others hear, so speaking (the ring) is what goes out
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
            OPEN.store(false, Ordering::Relaxed);
            LEVEL.store(0, Ordering::Relaxed);
            on_speaking(false);
        });
        Ok(Voice { pipeline, outputs, mute, gain, on_speaking })
    }

    /// Our own volume (the settings menu), right away.
    pub fn set_volume(&self, volume: f64) {
        self.gain.set_property("volume", volume.clamp(0.0, 2.0));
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
        self.outputs.lock().unwrap().clear();
        self.close();
    }

    /// Stop this microphone only, keeping the connections (after `restart`).
    pub fn close(self) {
        let _ = self.pipeline.set_state(gst::State::Null);
        crate::util::release_bus_watch(&self.pipeline);
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// The microphone: the one named, or the system's default. HOTARU_FAKE_MIC: a steady tone
/// instead (tests).
fn mic_source(name: &str) -> Result<gst::Element> {
    if std::env::var_os("HOTARU_FAKE_MIC").is_some() {
        return Ok(gst::parse::launch("audiotestsrc is-live=true wave=sine freq=440 volume=0.4")?);
    }
    if !name.is_empty() {
        match microphone_devices().into_iter().find(|d| d.display_name() == name) {
            Some(device) => {
                let element = device.create_element(None).context("can't open that microphone")?;
                if element.has_property("low-latency") {
                    element.set_property("low-latency", true);
                }
                return Ok(element);
            }
            None => eprintln!("[voice] {name} isn't connected, using the default microphone"),
        }
    }
    Ok(gst::parse::launch(if cfg!(target_os = "windows") { "wasapi2src low-latency=true" } else { "autoaudiosrc" })?)
}

/// The microphones there are, by name (for the settings menu).
pub fn microphones() -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for device in microphone_devices() {
        let name = device.display_name().to_string();
        if !names.contains(&name) {
            names.push(name); // PulseAudio and PipeWire can both list the same one
        }
    }
    names
}

fn microphone_devices() -> Vec<gst::Device> {
    let monitor = gst::DeviceMonitor::new();
    monitor.add_filter(Some("Audio/Source"), None);
    if monitor.start().is_err() {
        return Vec::new();
    }
    let devices = monitor.devices().into_iter().filter(|d| !is_loopback(d)).collect();
    monitor.stop();
    devices
}

/// What a computer plays, offered as a "microphone" (PulseAudio's monitors, WASAPI loopback):
/// not a microphone.
fn is_loopback(device: &gst::Device) -> bool {
    let props = device.properties();
    let says = |key: &str| props.as_ref().and_then(|p| p.get::<String>(key).ok());
    says("device.class").as_deref() == Some("monitor")
        || props.as_ref().and_then(|p| p.get::<bool>("wasapi2.device.loopback").ok()).unwrap_or(false)
        || device.display_name().starts_with("Monitor of ")
}

/// Whether this GStreamer can clean up the microphone (the webrtcdsp element, gst-plugins-bad).
pub fn processing_available() -> bool {
    gst::ElementFactory::find("webrtcdsp").is_some()
}

/// The pipeline text between the format and the mute: webrtcdsp, when something's wanted (no
/// echo cancellation: that needs everything we play to go through one output, with a probe).
fn processing(mic: &MicSettings) -> String {
    if !(mic.noise_suppression || mic.auto_gain) || !processing_available() {
        return String::new();
    }
    format!(
        "! audioconvert ! webrtcdsp echo-cancel=false high-pass-filter=true noise-suppression={} gain-control={} ! audioconvert ",
        mic.noise_suppression, mic.auto_gain
    )
}

/// Every Opus packet to every connection, stamped with its running time (all pipelines share one
/// clock, see util::use_shared_clock), as share/ does for the screen's sound.
fn fan_out(pipeline: &gst::Pipeline, outputs: Outputs) -> Result<()> {
    fan_out_sink(&pipeline.by_name("out").context("output missing")?, outputs)
}

/// Everything this appsink gets goes to each connection's appsrc (the camera does the same).
pub(crate) fn fan_out_sink(appsink: &gst::Element, outputs: Outputs) -> Result<()> {
    let appsink = appsink.clone().downcast::<gst_app::AppSink>().map_err(|_| anyhow::anyhow!("not an appsink"))?;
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
    Ok(())
}

/// Speaking or not, from a level meter's messages (RMS of the first channel, in dB).
/// A "level" message's loudness (dB, the first channel).
fn rms_db(s: &gst::StructureRef) -> Option<f64> {
    if s.name() != "level" {
        return None;
    }
    s.get::<gst::glib::ValueArray>("rms").ok()?.first()?.get::<f64>().ok()
}

#[derive(Default)]
pub struct Meter {
    speaking: bool,
    loud_at: Option<Instant>,
}

impl Meter {
    /// A "level" message: returns the new state when it changed.
    pub fn update(&mut self, s: &gst::StructureRef) -> Option<bool> {
        rms_db(s).and_then(|db| self.level(db))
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
    fn gate_follows_sensitivity_and_key() {
        set_gate(false, 0.0);
        let mut g = Gate::default();
        assert!(g.update(0.0), "sensitivity 0: always open");
        set_gate(false, 0.5);
        let mut g = Gate::default();
        assert!(!g.update(0.2), "quieter than the sensitivity: closed");
        assert!(g.update(0.6), "louder: open");
        assert!(g.update(0.1), "and held open a moment after");
        set_gate(true, 0.5);
        set_talking(false);
        let mut g = Gate::default();
        assert!(!g.update(0.9), "push-to-talk: loud is not enough");
        set_talking(true);
        assert!(g.update(0.0), "the key opens it, quiet or not");
        set_talking(false);
        assert!(g.update(0.0), "held a moment after letting go");
        g.until = Some(Instant::now());
        assert!(!g.update(0.0), "then closed");
        set_gate(false, 0.0);
    }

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
