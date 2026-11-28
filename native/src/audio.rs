//! App audio capture test (step 4b).
//!
//! Lists the apps that are playing audio (read from PipeWire), captures one app's stream only,
//! encodes it to Opus (the codec WebRTC uses) and shows a live level meter.
//! The app keeps playing to your speakers: the capture is an extra connection, not a redirect.

use std::io::Write;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use gst::prelude::*;
use gstreamer as gst;
use serde_json::Value;

use crate::util::{install_ctrl_c, set_if_supported};

pub const USAGE: &str = "audio-test [--app NAME] [--save FILE.ogg] [--bitrate KBPS] [--backend native|gst] [--fake]";

struct Options {
    app: Option<String>,
    save: Option<String>,
    bitrate_kbps: u32,
    fake: bool, // test tone instead of a real app (for testing without PipeWire)
    native: bool, // our own PipeWire stream (default) instead of GStreamer's pipewiresrc (--backend gst)
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Options> {
    let mut opts = Options { app: None, save: None, bitrate_kbps: 160, fake: false, native: true };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--app" => opts.app = Some(args.next().context("--app needs a name")?),
            "--save" => opts.save = Some(args.next().context("--save needs a file name")?),
            "--bitrate" => opts.bitrate_kbps = args.next().context("--bitrate needs a value")?.parse()?,
            "--fake" => opts.fake = true,
            "--backend" => match args.next().as_deref() {
                Some("native") => opts.native = true,
                Some("gst") => opts.native = false,
                _ => bail!("--backend must be native or gst"),
            },
            other => bail!("unknown option {other}\nusage: telinha {USAGE}"),
        }
    }
    Ok(opts)
}

/// An audio stream that an application is playing (a PipeWire "Stream/Output/Audio" node).
#[derive(Debug, Clone, PartialEq)]
pub struct AppStream {
    pub serial: u64,     // object.serial, what pipewiresrc's target-object expects
    pub app: String,     // application.name, e.g. "Firefox"
    pub binary: String,  // application.process.binary, e.g. "zen-bin"
    pub title: String,   // media.name, e.g. a video's title
    pub playing: bool,   // node state is "running"
    pub pid: Option<u32>, // the process playing it (from PipeWire's socket credentials when known)
}

impl AppStream {
    fn describe(&self) -> String {
        let mut s = self.app.clone();
        if !self.binary.is_empty() && !self.binary.eq_ignore_ascii_case(&self.app) {
            s += &format!(" ({})", self.binary);
        }
        if !self.title.is_empty() && self.title != self.app {
            s += &format!(" — \"{}\"", self.title);
        }
        s
    }
}

/// Turn `pw-dump` output into the list of app audio streams, playing ones first.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only its tests use it there
pub fn parse_pw_dump(json: &str) -> Result<Vec<AppStream>> {
    let objects: Vec<Value> = serde_json::from_str(json).context("unexpected pw-dump output")?;
    // The app's process: what the app reports (application.process.id) first. The client's
    // pipewire.sec.pid comes from the socket, but for apps that play through PulseAudio (most
    // games, browsers) that's pipewire-pulse's pid, not the app's: only a last resort.
    let number = |v: &Value| v.as_u64().or_else(|| v.as_str()?.parse().ok()).and_then(|n| u32::try_from(n).ok());
    let client_pids: HashMap<u64, u32> = objects
        .iter()
        .filter(|o| o["type"] == "PipeWire:Interface:Client")
        .filter_map(|o| {
            let props = &o["info"]["props"];
            Some((o["id"].as_u64()?, number(&props["application.process.id"]).or_else(|| number(&props["pipewire.sec.pid"]))?))
        })
        .collect();
    let mut streams = Vec::new();
    for obj in &objects {
        if obj["type"] != "PipeWire:Interface:Node" {
            continue;
        }
        let props = &obj["info"]["props"];
        if props["media.class"] != "Stream/Output/Audio" {
            continue;
        }
        let text = |key: &str| props[key].as_str().unwrap_or("").trim().to_string();
        let Some(serial) = props["object.serial"].as_u64() else { continue };
        let app = ["application.name", "node.description", "node.name"]
            .iter()
            .map(|k| text(k))
            .find(|v| !v.is_empty())
            .unwrap_or_else(|| "unknown app".into());
        streams.push(AppStream {
            serial,
            app,
            binary: text("application.process.binary"),
            title: text("media.name"),
            playing: obj["info"]["state"] == "running",
            pid: number(&props["application.process.id"])
                .or_else(|| number(&props["client.id"]).and_then(|c| client_pids.get(&(c as u64)).copied())),
        });
    }
    streams.sort_by(|a, b| b.playing.cmp(&a.playing).then_with(|| a.app.to_lowercase().cmp(&b.app.to_lowercase())));
    Ok(streams)
}

#[cfg(not(target_os = "linux"))]
pub fn list_app_streams() -> Result<Vec<AppStream>> {
    bail!("listing the apps that play sound isn't supported on this system yet")
}

#[cfg(target_os = "linux")]
pub fn list_app_streams() -> Result<Vec<AppStream>> {
    let out = std::process::Command::new("pw-dump")
        .output()
        .context("could not run pw-dump (it comes with PipeWire: sudo pacman -S pipewire)")?;
    if !out.status.success() {
        bail!("pw-dump failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    parse_pw_dump(&String::from_utf8_lossy(&out.stdout))
}

/// Pick the stream to capture: by --app name, or by asking.
fn choose_stream(streams: &[AppStream], wanted: Option<&str>) -> Result<AppStream> {
    if streams.is_empty() {
        bail!("no app is playing audio right now. Start something (a video, a game, music) and run this again.");
    }
    if let Some(name) = wanted {
        let name = name.to_lowercase();
        return streams
            .iter()
            .find(|s| [&s.app, &s.binary, &s.title].iter().any(|f| f.to_lowercase().contains(&name)))
            .cloned()
            .ok_or_else(|| anyhow!("no audio stream matches \"{name}\". Run without --app to see the list."));
    }
    println!("Apps with audio streams (▶ = playing now):");
    for (i, s) in streams.iter().enumerate() {
        println!("  {:>2}) {} {}", i + 1, if s.playing { "▶" } else { " " }, s.describe());
    }
    print!("Capture which one? [1-{}]: ", streams.len());
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let n: usize = line.trim().parse().context("please type the number from the list")?;
    streams.get(n.wrapping_sub(1)).cloned().ok_or_else(|| anyhow!("{n} is not in the list"))
}

pub async fn audio_test(args: impl Iterator<Item = String>) -> Result<()> {
    let opts = parse_args(args)?;

    let mut target = None;
    let source = if opts.fake {
        println!("Capturing: test tone (440 Hz)");
        "audiotestsrc name=src is-live=true wave=sine freq=440 volume=0.3".to_string()
    } else {
        let stream = choose_stream(&list_app_streams()?, opts.app.as_deref())?;
        println!("Capturing: {} (PipeWire stream {})", stream.describe(), stream.serial);
        let serial = stream.serial;
        target = Some(serial);
        if opts.native {
            // fed by our own PipeWire stream (pwcapture.rs), started once the pipeline is running
            println!("Backend: direct PipeWire stream");
            "appsrc name=src is-live=true format=time do-timestamp=true".to_string()
        } else {
            // target-object links our capture to that app's output only. The app stays connected
            // to your speakers as well, so you keep hearing it normally.
            println!("Backend: GStreamer pipewiresrc");
            format!("pipewiresrc name=src target-object={serial} client-name=telinha")
        }
    };

    // capture → 48 kHz stereo 16-bit (what opusenc takes) → Opus → discard, or save to an .ogg file
    let tail = if opts.save.is_some() { "oggmux ! filesink name=file" } else { "fakesink sync=false" };
    let description = format!(
        "{source} ! queue max-size-time=1000000000 max-size-buffers=0 max-size-bytes=0 ! audioconvert ! audioresample \
         ! capsfilter name=pcm caps=audio/x-raw,format=S16LE,rate=48000,channels=2 \
         ! opusenc name=enc ! {tail}"
    );
    let pipeline = gst::parse::launch(&description)
        .context("could not build the audio pipeline")?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("not a pipeline"))?;

    let src = pipeline.by_name("src").context("source missing")?;
    if src.find_property("always-copy").is_some() {
        // like video: never keep PipeWire's own buffers, or it runs out and drops the next block
        src.set_property("always-copy", true);
    }
    if src.find_property("stream-properties").is_some() {
        // if the app's stream disappears, don't silently fall back to the default microphone
        src.set_property("stream-properties", gst::Structure::builder("props").field("node.dont-fallback", true).build());
    }
    let enc = pipeline.by_name("enc").context("encoder missing")?;
    let kbps = (opts.bitrate_kbps * 1000).to_string();
    for (name, value) in [("bitrate", kbps.as_str()), ("audio-type", "generic"), ("bitrate-type", "vbr")] {
        set_if_supported(&enc, name, value);
    }
    if let (Some(path), Some(file)) = (&opts.save, pipeline.by_name("file")) {
        file.set_property("location", path);
    }

    let meter = Meter::default();
    meter.attach(&pipeline)?;
    let mut _capture = None; // keeps the PipeWire capture running until the test ends
    if let (Some(serial), true) = (target, opts.native) {
        let appsrc = src.downcast::<gstreamer_app::AppSrc>().map_err(|_| anyhow!("source is not an appsrc"))?;
        appsrc.set_caps(Some(&crate::pwcapture::caps()));
        pipeline.set_state(gst::State::Playing).context("could not start the audio pipeline")?;
        _capture = Some(crate::pwcapture::spawn(serial, appsrc)?);
    }
    install_ctrl_c(&pipeline);
    let save = opts.save.clone();
    tokio::task::spawn_blocking(move || run(&pipeline, &meter, save.as_deref())).await?
}

/// Live numbers: loudest sample since the last update, and Opus packets produced.
#[derive(Clone, Default)]
struct Meter {
    peak: Arc<AtomicU32>,
    packets: Arc<AtomicU64>,
    samples: Arc<AtomicU64>, // stereo sample frames after conversion (48 000 per second when complete)
}

impl Meter {
    fn attach(&self, pipeline: &gst::Pipeline) -> Result<()> {
        let peak = self.peak.clone();
        let samples = self.samples.clone();
        pipeline
            .by_name("pcm")
            .and_then(|e| e.static_pad("src"))
            .context("pcm stage missing")?
            .add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if let Some(map) = info.buffer().and_then(|b| b.map_readable().ok()) {
                    let loudest = map
                        .chunks_exact(2)
                        .map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs() as u32)
                        .max()
                        .unwrap_or(0);
                    peak.fetch_max(loudest, Ordering::Relaxed);
                    samples.fetch_add(map.len() as u64 / 4, Ordering::Relaxed); // 2 channels × 2 bytes
                }
                gst::PadProbeReturn::Ok
            });
        let packets = self.packets.clone();
        pipeline
            .by_name("enc")
            .and_then(|e| e.static_pad("src"))
            .context("encoder missing")?
            .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                packets.fetch_add(1, Ordering::Relaxed);
                gst::PadProbeReturn::Ok
            });
        Ok(())
    }
}

/// "███████████░░░░░░░  -12 dB" for a peak in 0..=32768
fn level_bar(peak: u32) -> String {
    if peak == 0 {
        return format!("{}  silence", "░".repeat(30));
    }
    let db = 20.0 * (peak as f64 / 32768.0).log10();
    let filled = (((db + 60.0) / 60.0).clamp(0.0, 1.0) * 30.0).round() as usize;
    format!("{}{}  {db:5.1} dB", "█".repeat(filled), "░".repeat(30 - filled))
}

fn run(pipeline: &gst::Pipeline, meter: &Meter, save: Option<&str>) -> Result<()> {
    pipeline.set_state(gst::State::Playing).context("could not start the audio pipeline")?;
    let bus = pipeline.bus().context("no bus")?;
    let started = Instant::now();
    let (mut last_tick, mut last_packets, mut warned) = (Instant::now(), 0u64, false);
    // "received" = audio that arrived vs. time that passed, over the last 2 seconds
    let mut history: std::collections::VecDeque<(Instant, u64)> = Default::default();
    let mut warned_incomplete = false;
    let mut printed_caps = false;
    loop {
        if last_tick.elapsed() >= Duration::from_millis(250) {
            let packets = meter.packets.load(Ordering::Relaxed);
            let rate = (packets - last_packets) as f64 / last_tick.elapsed().as_secs_f64();
            let now = Instant::now();
            history.push_back((now, meter.samples.load(Ordering::Relaxed)));
            while history.len() > 9 { history.pop_front(); }
            let received = match (history.front(), history.back()) {
                (Some(&(t0, s0)), Some(&(t1, s1))) if t1 > t0 => (s1 - s0) as f64 / (t1 - t0).as_secs_f64() / 480.0,
                _ => 0.0,
            };
            print!(
                "\r{}   received {received:3.0}%   opus {rate:3.0} packets/s   ",
                level_bar(meter.peak.swap(0, Ordering::Relaxed))
            );
            if !warned_incomplete && started.elapsed() > Duration::from_secs(4) && packets > 0 && received < 90.0 {
                warned_incomplete = true;
                println!("\nAudio is arriving incomplete (~{received:.0}%), so it will sound choppy. Tell me the number you see.");
            }
            std::io::stdout().flush()?;
            if !warned && started.elapsed() > Duration::from_secs(4) && packets == 0 {
                warned = true;
                println!(
                    "\nNo audio data is arriving. If the app is playing, PipeWire didn't link the capture to it.\n\
                     While this runs, open another terminal, run `pw-link -l | grep -i -A2 telinha` and send me the output."
                );
            }
            (last_tick, last_packets) = (Instant::now(), packets);
        }
        let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(50)) else { continue };
        use gst::MessageView;
        match msg.view() {
            MessageView::Eos(..) => {
                println!();
                if let Some(path) = save {
                    println!("Saved to {path}. Listen to it: only the chosen app should be there.");
                }
                break;
            }
            MessageView::Error(err) => {
                pipeline.set_state(gst::State::Null)?;
                bail!(
                    "{} (from {})\n{}",
                    err.error(),
                    msg.src().map(|s| s.path_string().to_string()).unwrap_or_default(),
                    err.debug().unwrap_or_default()
                );
            }
            MessageView::StateChanged(s) if !printed_caps && s.current() == gst::State::Playing => {
                if let Some(caps) = pipeline.by_name("src").and_then(|e| e.static_pad("src")).and_then(|p| p.current_caps()) {
                    printed_caps = true;
                    println!("Source format: {caps}");
                    println!("Press Ctrl+C to stop.");
                }
            }
            _ => {}
        }
    }
    pipeline.set_state(gst::State::Null)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_pid_not_pipewire_pulse() {
        // what pw-dump shows for a game playing through PulseAudio (pid 6152, pipewire-pulse 6143)
        let dump = r#"[
            {"id": 40, "type": "PipeWire:Interface:Client", "info": {"props": {"pipewire.sec.pid": 6143, "application.process.id": "6152"}}},
            {"id": 41, "type": "PipeWire:Interface:Client", "info": {"props": {"pipewire.sec.pid": 7000}}},
            {"id": 50, "type": "PipeWire:Interface:Node", "info": {"state": "running", "props": {
                "media.class": "Stream/Output/Audio", "object.serial": 90, "application.name": "PulseGame", "application.process.id": "6152", "client.id": 40}}},
            {"id": 51, "type": "PipeWire:Interface:Node", "info": {"state": "running", "props": {
                "media.class": "Stream/Output/Audio", "object.serial": 91, "application.name": "Native", "client.id": 41}}}
        ]"#;
        let streams = parse_pw_dump(dump).unwrap();
        assert_eq!(streams.iter().find(|s| s.serial == 90).unwrap().pid, Some(6152));
        assert_eq!(streams.iter().find(|s| s.serial == 91).unwrap().pid, Some(7000), "no app pid: the socket's");
    }

    // trimmed real-world shape of `pw-dump` output
    const SAMPLE: &str = r#"[
      { "id": 31, "type": "PipeWire:Interface:Node",
        "info": { "state": "suspended", "props": { "media.class": "Audio/Sink", "node.name": "alsa_output.pci", "object.serial": 31 } } },
      { "id": 88, "type": "PipeWire:Interface:Node",
        "info": { "state": "running", "props": { "media.class": "Stream/Output/Audio", "application.name": "Firefox",
          "application.process.binary": "zen-bin", "media.name": "It's All About You!", "node.name": "Firefox", "object.serial": 412 } } },
      { "id": 90, "type": "PipeWire:Interface:Node",
        "info": { "state": "idle", "props": { "media.class": "Stream/Output/Audio", "application.name": "WEBRTC VoiceEngine",
          "application.process.binary": "Discord", "media.name": "playStream", "object.serial": 415 } } },
      { "id": 95, "type": "PipeWire:Interface:Node",
        "info": { "state": "running", "props": { "media.class": "Stream/Input/Audio", "application.name": "OBS", "object.serial": 420 } } },
      { "id": 99, "type": "PipeWire:Interface:Link", "info": { "props": {} } }
    ]"#;

    #[test]
    fn lists_only_app_playback_streams_playing_first() {
        let streams = parse_pw_dump(SAMPLE).unwrap();
        assert_eq!(streams.len(), 2, "sinks, capture streams and links are ignored");
        assert_eq!(streams[0].serial, 412);
        assert!(streams[0].playing);
        assert_eq!(streams[0].describe(), "Firefox (zen-bin) — \"It's All About You!\"");
        assert_eq!(streams[1].binary, "Discord");
        assert!(!streams[1].playing);
    }

    #[test]
    fn choose_by_name_matches_app_binary_or_title() {
        let streams = parse_pw_dump(SAMPLE).unwrap();
        assert_eq!(choose_stream(&streams, Some("zen")).unwrap().serial, 412);
        assert_eq!(choose_stream(&streams, Some("discord")).unwrap().serial, 415);
        assert!(choose_stream(&streams, Some("spotify")).is_err());
        assert!(choose_stream(&[], None).is_err());
    }

    #[test]
    fn level_bar_scales_from_silence_to_full() {
        assert!(level_bar(0).contains("silence"));
        assert!(level_bar(32768).starts_with(&"█".repeat(30)));
        assert!(level_bar(328).contains("-40.0 dB"));
    }
}
