//! Small helpers shared by the video and audio code.

use std::sync::OnceLock;

use gst::prelude::*;
use gstreamer as gst;

/// The login name, to suggest as your name in rooms (USER on Linux, USERNAME on Windows).
pub fn user_name() -> Option<String> {
    ["USER", "USERNAME"].iter().find_map(|k| std::env::var(k).ok()).filter(|n| !n.is_empty())
}

/// The folder next to hotaru.exe that holds the GStreamer plugins we ship (Windows packages).
pub const BUNDLED_PLUGINS: &str = "gstreamer-plugins";

/// A portable copy (the installer's "Portable" choice) has this file next to hotaru.exe.
pub const PORTABLE_MARKER: &str = "portable.txt";

/// The folder of hotaru.exe, when it's a portable copy: it keeps its settings there too, so the
/// whole thing moves (a USB stick, another PC) and leaves nothing behind.
pub fn portable_dir() -> Option<std::path::PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    dir.join(PORTABLE_MARKER).is_file().then_some(dir)
}

/// In a package, use the GStreamer that ships next to hotaru.exe, never one installed on the PC
/// (its DLLs already win, being next to the exe; this does the same for the plugins). Without that
/// folder (`cargo run`), the installed GStreamer is used as before. Returns whether it's bundled.
///
/// Must run before gst::init and before any other thread starts (it sets environment variables).
pub fn use_bundled_gstreamer() -> bool {
    let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|d| d.to_path_buf())) else { return false };
    let plugins = dir.join(BUNDLED_PLUGINS);
    if !plugins.is_dir() {
        return false;
    }
    // where GStreamer keeps its list of plugins: ours, apart from any installed GStreamer's
    // (a portable copy keeps it in its own folder)
    let registry = portable_dir()
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("hotaru")))
        .unwrap_or_else(|| dir.clone());
    let _ = std::fs::create_dir_all(&registry);
    // SAFETY: called first thing in main, while this is the only thread.
    unsafe {
        std::env::set_var("GST_PLUGIN_SYSTEM_PATH_1_0", &plugins);
        std::env::set_var("GST_PLUGIN_SYSTEM_PATH", &plugins);
        std::env::remove_var("GST_PLUGIN_PATH_1_0");
        std::env::remove_var("GST_PLUGIN_PATH");
        std::env::set_var("GST_REGISTRY_1_0", registry.join("gstreamer-registry.bin"));
        // scan plugins in this process: no separate gst-plugin-scanner.exe to ship
        std::env::set_var("GST_REGISTRY_FORK", "no");
    }
    true
}

/// `hotaru selftest`: is every GStreamer element we use there? Packaging runs this on the
/// finished folder to prove it works without GStreamer installed.
pub fn selftest() -> anyhow::Result<()> {
    const NEEDED: &[&str] = &[
        // connections
        "webrtcbin", "nicesrc", "nicesink", "dtlssrtpenc", "dtlssrtpdec", "srtpenc", "srtpdec", "sctpenc", "sctpdec",
        "rtpbin", "rtpfunnel", "rtph264pay", "rtpopuspay", "rtph264depay", "rtpvp8depay", "rtpopusdepay",
        // sending
        "appsrc", "appsink", "queue", "capsfilter", "h264parse", "opusenc", "audiomixer", "audiotestsrc",
        "videotestsrc", "audioconvert", "audioresample", "videoconvert", "videoscale", "x264enc",
        // receiving
        "decodebin", "typefind", "opusdec", "vp8dec", "avdec_h264", "volume", "level", "autoaudiosink",
    ];
    #[cfg(target_os = "windows")]
    const PLATFORM: &[&str] = &["d3d11screencapturesrc", "d3d11convert", "d3d11download", "wasapi2src", "wasapi2sink"];
    #[cfg(not(target_os = "windows"))]
    const PLATFORM: &[&str] = &["pipewiresrc", "glupload", "glcolorconvert", "glcolorscale", "pulsesink"];
    // GPU encoders only show up when that GPU is there: listed, not required
    const GPU: &[&str] = &["nvd3d11h264enc", "nvautogpuh264enc", "nvh264enc", "qsvh264enc", "amfh264enc", "mfh264enc"];

    gst::init()?;
    let missing: Vec<&str> = NEEDED.iter().chain(PLATFORM).copied().filter(|e| gst::ElementFactory::find(e).is_none()).collect();
    let gpu: Vec<&str> = GPU.iter().copied().filter(|e| gst::ElementFactory::find(e).is_some()).collect();
    println!("{}", gst::version_string());
    println!("GPU encoders here: {}", if gpu.is_empty() { "none (x264 on the CPU)".to_string() } else { gpu.join(", ") });
    println!("noise suppression (webrtcdsp): {}", if crate::voice::processing_available() { "yes" } else { "no" });
    if missing.is_empty() {
        println!("selftest ok: all {} elements found", NEEDED.len() + PLATFORM.len());
        Ok(())
    } else {
        anyhow::bail!("missing GStreamer elements: {}", missing.join(", "))
    }
}

static BASE_TIME: OnceLock<gst::ClockTime> = OnceLock::new();

/// All our pipelines (one per peer, one for what we share) run on the same clock from the same
/// starting point, so a timestamp means the same moment in each of them: audio and video can be
/// handed from one pipeline to another untouched, and stay in sync.
pub fn use_shared_clock(pipeline: &gst::Pipeline) {
    let clock = gst::SystemClock::obtain();
    let base = *BASE_TIME.get_or_init(|| clock.time());
    pipeline.use_clock(Some(&clock));
    pipeline.set_start_time(gst::ClockTime::NONE);
    pipeline.set_base_time(base);
}

/// Set an element option only if this GStreamer version has it, so one build works across versions.
pub fn set_if_supported(element: &gst::Element, name: &str, value: &str) {
    let Some(pspec) = element.find_property(name) else {
        println!("  note: {} has no '{name}' option, skipped", element.name());
        return;
    };
    match gst::glib::Value::deserialize(value, pspec.value_type()) {
        Ok(v) => element.set_property_from_value(name, &v),
        Err(_) => println!("  note: {} rejected {name}={value}, skipped", element.name()),
    }
}

/// Ctrl+C sends end-of-stream, so files are finalized and the pipeline stops cleanly.
pub fn install_ctrl_c(pipeline: &gst::Pipeline) {
    let p = pipeline.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            p.send_event(gst::event::Eos::new());
        }
    });
}

/// Name of the message that ends a thread watching a pipeline's bus (see `release_bus_watch`).
pub const BUS_WATCH_DONE: &str = "hotaru-bus-watch-done";

/// Wake up and end the thread that waits on this pipeline's bus: stopping a pipeline doesn't
/// post anything by itself, so without this the thread would wait forever.
pub fn release_bus_watch(pipeline: &gst::Pipeline) {
    if let Some(bus) = pipeline.bus() {
        let _ = bus.post(gst::message::Application::new(gst::Structure::new_empty(BUS_WATCH_DONE)));
    }
}

/// Whether a bus message is the one from `release_bus_watch`.
pub fn is_bus_watch_done(msg: &gst::Message) -> bool {
    matches!(msg.view(), gst::MessageView::Application(a) if a.structure().is_some_and(|s| s.name() == BUS_WATCH_DONE))
}
