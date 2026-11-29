//! Screen capture test (step 4a).
//!
//! Opens the desktop's screen-share picker (xdg-desktop-portal), captures through PipeWire,
//! encodes H.264 on the GPU (NVENC) and prints frames per second at each stage.

#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
#[cfg(target_os = "linux")]
use ashpd::desktop::{
    PersistMode, Session,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};
use gst::prelude::*;
use gstreamer as gst;

use crate::util::{install_ctrl_c, set_if_supported};

/// Encoders in order of preference. The first two use the NVIDIA GPU, the last one the CPU.
#[cfg(not(target_os = "windows"))]
const ENCODERS: &[&str] = &["nvautogpuh264enc", "nvh264enc", "x264enc"];
/// Windows: NVIDIA, Intel (Quick Sync), AMD, then whatever Media Foundation offers, then the CPU.
/// All but x264 take the captured D3D11 textures directly.
#[cfg(target_os = "windows")]
const ENCODERS: &[&str] = &["nvd3d11h264enc", "qsvh264enc", "amfh264enc", "mfh264enc", "x264enc"];

/// Whether this encoder takes frames straight from GPU memory (the capture's OpenGL textures on
/// Linux, D3D11 textures on Windows), so they never have to be copied to the CPU.
pub(crate) fn takes_gpu_frames(encoder_name: &str) -> bool {
    if cfg!(target_os = "windows") { encoder_name != "x264enc" } else { encoder_name.starts_with("nv") }
}

/// The H.264 profile every browser can decode (Firefox needs constrained baseline).
/// Media Foundation only names it "baseline".
pub(crate) fn webrtc_profile(encoder_name: &str) -> &'static str {
    if encoder_name == "mfh264enc" { "baseline" } else { "constrained-baseline" }
}

/// The given encoder, or the best one installed.
pub(crate) fn pick_encoder(explicit: Option<&str>) -> Result<String> {
    match explicit {
        Some(name) => Ok(name.to_string()),
        None => ENCODERS
            .iter()
            .find(|name| gst::ElementFactory::find(name).is_some())
            .map(|name| name.to_string())
            .ok_or_else(|| anyhow!("no H.264 encoder found (install gst-plugins-bad or gst-plugins-ugly)")),
    }
}

/// Low-latency settings for live sharing: constant bitrate, no B-frames, a keyframe every 2 s.
pub(crate) fn configure_encoder(enc: &gst::Element, encoder_name: &str, bitrate_kbps: u32) {
    let kbps = bitrate_kbps.to_string();
    let settings: &[(&str, &str)] = match encoder_name {
        // new NVIDIA elements (GStreamer ≥ 1.22)
        "nvautogpuh264enc" | "nvcudah264enc" | "nvd3d11h264enc" => &[
            ("bitrate", &kbps), ("rc-mode", "cbr"), ("preset", "p4"), ("tune", "ultra-low-latency"),
            ("bframes", "0"), ("gop-size", "120"), ("zerolatency", "true"),
        ],
        "nvh264enc" => &[
            ("bitrate", &kbps), ("rc-mode", "cbr"), ("preset", "low-latency-hq"), ("zerolatency", "true"),
            ("bframes", "0"), ("gop-size", "120"),
        ],
        "x264enc" => &[("bitrate", &kbps), ("tune", "zerolatency"), ("speed-preset", "veryfast"), ("key-int-max", "120")],
        // Intel Quick Sync (Windows)
        "qsvh264enc" => &[("bitrate", &kbps), ("rate-control", "cbr"), ("gop-size", "120"), ("b-frames", "0")],
        // AMD (Windows)
        "amfh264enc" => &[("bitrate", &kbps), ("rate-control", "cbr"), ("usage", "low-latency"), ("gop-size", "120")],
        // Media Foundation: whatever GPU encoder Windows has
        "mfh264enc" => &[("bitrate", &kbps), ("rc-mode", "cbr"), ("low-latency", "true"), ("bframes", "0"), ("gop-size", "120")],
        _ => &[],
    };
    for (name, value) in settings {
        set_if_supported(enc, name, value);
    }
}

struct Options {
    encoder: Option<String>,
    bitrate_kbps: u32,
    fake: bool, // synthetic test picture instead of the portal (for testing without a desktop)
    gpu: bool,  // keep frames on the GPU: DMA-BUF from PipeWire → OpenGL → NVENC (default; 120 fps on Hyprland+NVIDIA)
    raw: bool,  // capture only, frames are discarded: measures what the compositor delivers
    preview: bool, // decode the encoded video again and show it in a window (off by default: on NVIDIA the
                   // extra window competes with the compositor and drops capture from 120 to ~10 fps)
}

pub const USAGE: &str = "capture-test [--no-gpu] [--raw] [--preview] [--encoder NAME] [--bitrate KBPS] [--fake]";

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Options> {
    let mut opts = Options { encoder: None, bitrate_kbps: 12_000, fake: false, gpu: true, raw: false, preview: false };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--encoder" => opts.encoder = Some(args.next().context("--encoder needs a value")?),
            "--bitrate" => opts.bitrate_kbps = args.next().context("--bitrate needs a value")?.parse()?,
            "--fake" => opts.fake = true,
            "--no-gpu" => opts.gpu = false,
            "--raw" => opts.raw = true,
            "--preview" => opts.preview = true,
            other => bail!("unknown option {other}"),
        }
    }
    Ok(opts)
}

pub async fn capture_test(args: impl Iterator<Item = String>) -> Result<()> {
    let opts = parse_args(args)?;
    if cfg!(target_os = "windows") && !opts.fake {
        bail!("capture-test uses the Linux screen-share portal; on Windows, use Share in the app (or --fake)");
    }

    // Keep the portal proxy, session and PipeWire fd alive for as long as we capture:
    // dropping them ends the screen-share session.
    let mut portal: Option<Portal> = None;
    let source = if opts.fake {
        "videotestsrc name=src is-live=true pattern=ball ! video/x-raw,width=1920,height=1080,framerate=60/1".to_string()
    } else {
        println!("Pick a screen or window in the dialog…");
        let p = portal.insert(open_portal().await.context("screen-share portal failed")?);
        println!("Portal OK: PipeWire node {} (size {:?})", p.node_id, p.size);
        // without --gpu, the bare `video/x-raw` asks for frames in normal memory instead of DMA-BUF
        format!("{}{}", p.source(), if opts.gpu { "" } else { " ! video/x-raw" })
    };

    let (pipeline, stats) = build_pipeline(&source, &opts)?;

    install_ctrl_c(&pipeline);

    let result = tokio::task::spawn_blocking(move || run(&pipeline, &stats)).await?;
    drop(portal); // ends the screen-share session
    result
}

/// A screen-share session from the desktop portal. Keep it alive while capturing: dropping it
/// (or `close`) ends the session.
#[cfg(target_os = "linux")]
pub(crate) struct Portal {
    pub node_id: u32,
    pub size: Option<(i32, i32)>,
    pub fd: OwnedFd,
    _proxy: Screencast,
    session: Session<Screencast>,
}

#[cfg(target_os = "linux")]
impl Portal {
    /// The GStreamer source that captures what was picked.
    pub fn source(&self) -> String {
        format!(
            "pipewiresrc name=src fd={} path={} do-timestamp=true keepalive-time=1000 resend-last=true",
            self.fd.as_raw_fd(),
            self.node_id
        )
    }

    /// Tell the desktop we're done (removes its "sharing" indicator right away).
    pub async fn close(self) {
        let _ = self.session.close().await;
    }
}

/// Opens the desktop's "what do you want to share?" picker.
#[cfg(target_os = "linux")]
pub(crate) async fn open_portal() -> Result<Portal> {
    let proxy = Screencast::new().await?;
    let session = proxy.create_session(Default::default()).await?;
    proxy
        .select_sources(
            &session,
            SelectSourcesOptions::default()
                .set_cursor_mode(CursorMode::EMBEDDED)
                .set_sources(SourceType::MONITOR | SourceType::WINDOW)
                .set_multiple(false)
                .set_persist_mode(PersistMode::DoNot),
        )
        .await?;
    let response = proxy.start(&session, None, Default::default()).await?.response()?;
    let stream = response.streams().first().ok_or_else(|| anyhow!("nothing was selected"))?.to_owned();
    let fd = proxy.open_pipe_wire_remote(&session, Default::default()).await?;
    Ok(Portal {
        node_id: stream.pipe_wire_node_id(),
        size: stream.size(),
        fd,
        _proxy: proxy,
        session,
    })
}

// Not on Linux: no screen capture yet (Windows gets its own capture and picker next).
#[cfg(not(target_os = "linux"))]
pub(crate) struct Portal {
    pub node_id: u32,
    pub size: Option<(i32, i32)>,
}

#[cfg(not(target_os = "linux"))]
impl Portal {
    pub fn source(&self) -> String {
        unreachable!("open_portal never returns a Portal on this system")
    }

    pub async fn close(self) {}
}

#[cfg(not(target_os = "linux"))]
pub(crate) async fn open_portal() -> Result<Portal> {
    bail!("sharing your screen isn't supported on this system yet (TELINHA_FAKE_SCREEN=1 shares a test picture)")
}

/// Frame counters along the chain: capture → encoder output → window.
#[derive(Clone, Default)]
struct Stats {
    captured: Arc<AtomicU64>,
    encoded: Arc<AtomicU64>,
    shown_fps_bits: Arc<AtomicU64>,
}

fn build_pipeline(source: &str, opts: &Options) -> Result<(gst::Pipeline, Stats)> {
    if opts.raw {
        println!("Raw capture: frames are counted and discarded (no encoding, no window)");
        let pipeline = gst::parse::launch(&format!("{source} ! fakesink sync=false"))
            .context("could not build the pipeline")?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("not a pipeline"))?;
        let stats = Stats::default();
        count_frames(&pipeline, &stats)?;
        return Ok((pipeline, stats));
    }
    let encoder_name = pick_encoder(opts.encoder.as_deref())?;
    println!("Encoder: {encoder_name}{}", if encoder_name.starts_with("nv") { " (GPU)" } else { " (CPU)" });

    // capture → convert only if the encoder needs it → encode → decode → window.
    // Formats are pinned to 8-bit 4:2:0-compatible input and H.264 "high" output: that's what
    // browsers can decode. NVENC takes the screen's BGRx directly (no CPU conversion).
    // (TELINHA_PREVIEW_SINK overrides the window output, e.g. ximagesink or fakesink)
    let preview_sink = std::env::var("TELINHA_PREVIEW_SINK").unwrap_or_else(|_| "autovideosink".into());
    // Two ways to get frames into the encoder:
    //  normal memory: the compositor copies every frame GPU → RAM (simple, but slow on NVIDIA)
    //  --gpu:         PipeWire hands over GPU buffers (DMA-BUF), imported into OpenGL and given to
    //                 NVENC without touching the CPU. If the compositor can't do DMA-BUF, glupload
    //                 falls back to uploading normal memory, so this still works, just not faster.
    // PipeWire only has a few buffers in rotation. Anything that holds on to them (a queue, the
    // encoder working on several frames) leaves the compositor with nowhere to draw the next frame,
    // so it skips frames. Both paths therefore make their own copy first and hand the buffer back:
    //  normal memory: pipewiresrc copies each frame (always-copy) and returns the buffer at once
    //  GPU:           the DMA-BUF is imported into OpenGL and converted to NV12 on the GPU; that
    //                 conversion writes into our own textures, releasing the compositor's buffer
    // The leaky queue comes after that point, so it only ever holds our copies.
    let to_queue = if opts.gpu {
        "glupload ! glcolorconvert ! video/x-raw(memory:GLMemory),format=(string)NV12"
    } else {
        "videoconvert ! video/x-raw,format=(string){BGRx,BGRA,NV12,I420}"
    };
    // CPU encoders can't read GPU memory: download again (only useful for testing)
    let to_encoder = if opts.gpu && !encoder_name.starts_with("nv") { "gldownload ! videoconvert ! " } else { "" };
    println!("Path: {}", if opts.gpu { "GPU buffers (DMA-BUF → OpenGL NV12 → encoder)" } else { "normal memory (copied)" });
    let tail = if opts.preview {
        format!("queue ! decodebin ! videoconvert ! fpsdisplaysink name=fps text-overlay=false sync=false \
                 signal-fps-measurements=true video-sink={preview_sink}")
    } else {
        "fakesink sync=false".to_string() // what the real app does, minus sending it over the network
    };
    let description = format!(
        "{source} ! {to_queue} ! queue name=capq max-size-buffers=2 leaky=downstream ! {to_encoder}\
         {encoder_name} name=enc ! video/x-h264,profile=(string)high ! h264parse ! {tail}"
    );
    let pipeline = gst::parse::launch(&description)
        .context("could not build the pipeline")?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("not a pipeline"))?;

    let src = pipeline.by_name("src").context("capture source missing")?;
    if !opts.gpu && src.find_property("always-copy").is_some() {
        set_if_supported(&src, "always-copy", "true");
    }
    let enc = pipeline.by_name("enc").context("encoder missing")?;
    configure_encoder(&enc, &encoder_name, opts.bitrate_kbps);

    let stats = Stats::default();
    count_frames(&pipeline, &stats)?;
    let encoded = stats.encoded.clone();
    enc.static_pad("src").context("encoder has no output")?.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        encoded.fetch_add(1, Ordering::Relaxed);
        gst::PadProbeReturn::Ok
    });
    if let Some(fps) = pipeline.by_name("fps") {
        let shown = stats.shown_fps_bits.clone();
        fps.connect("fps-measurements", false, move |values| {
            shown.store(values[1].get::<f64>().unwrap_or(0.0).to_bits(), Ordering::Relaxed);
            None
        });
    }
    Ok((pipeline, stats))
}

/// Count every frame leaving the capture source (= what the compositor delivers).
fn count_frames(pipeline: &gst::Pipeline, stats: &Stats) -> Result<()> {
    let captured = stats.captured.clone();
    pipeline
        .by_name("src")
        .and_then(|src| src.static_pad("src"))
        .context("capture source missing")?
        .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            captured.fetch_add(1, Ordering::Relaxed);
            gst::PadProbeReturn::Ok
        });
    Ok(())
}

fn run(pipeline: &gst::Pipeline, stats: &Stats) -> Result<()> {
    pipeline.set_state(gst::State::Playing).context("could not start the pipeline")?;
    let bus = pipeline.bus().context("no bus")?;
    let mut printed_caps = false;
    let mut outcome = Ok(());
    let (mut last_tick, mut last_captured, mut last_encoded) = (Instant::now(), 0u64, 0u64);
    loop {
        // every second: frames per second at each point of the chain
        if last_tick.elapsed() >= Duration::from_secs(1) {
            let secs = last_tick.elapsed().as_secs_f64();
            let (captured, encoded) = (stats.captured.load(Ordering::Relaxed), stats.encoded.load(Ordering::Relaxed));
            let mut line = format!("capture {:5.1} fps", (captured - last_captured) as f64 / secs);
            if pipeline.by_name("enc").is_some() {
                line += &format!("  ->  encoded {:5.1} fps", (encoded - last_encoded) as f64 / secs);
            }
            if pipeline.by_name("fps").is_some() {
                line += &format!("  ->  shown {:5.1} fps", f64::from_bits(stats.shown_fps_bits.load(Ordering::Relaxed)));
            }
            print!("\r{line}   ");
            use std::io::Write;
            let _ = std::io::stdout().flush();
            (last_tick, last_captured, last_encoded) = (Instant::now(), captured, encoded);
        }
        let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(200)) else { continue };
        use gst::MessageView;
        match msg.view() {
            MessageView::Eos(..) => {
                println!("\nStopped.");
                break;
            }
            MessageView::Error(err) => {
                let from = msg.src().map(|s| s.path_string().to_string()).unwrap_or_default();
                outcome = Err(anyhow!(
                    "{} (from {from})\n{}\n\nIf this persists, run again with GST_DEBUG=3 and send me the output.",
                    err.error(),
                    err.debug().unwrap_or_default()
                ));
                break;
            }
            MessageView::StateChanged(s) if !printed_caps && s.current() == gst::State::Playing => {
                let pad_caps = |element: &str, pad: &str| {
                    pipeline.by_name(element).and_then(|e| e.static_pad(pad)).and_then(|p| p.current_caps())
                };
                if let Some(cap) = pad_caps("src", "src") {
                    printed_caps = true;
                    let memory = if cap.features(0).is_some_and(|f| f.contains("memory:DMABuf")) { "GPU (DMA-BUF)" } else { "normal memory" };
                    println!("Capture: {memory}: {cap}");
                    if let Some(caps) = pad_caps("enc", "sink") {
                        println!("Encoding: {caps}");
                    }
                    println!("Press Ctrl+C to stop.");
                }
            }
            _ => {}
        }
    }
    pipeline.set_state(gst::State::Null)?;
    outcome
}
