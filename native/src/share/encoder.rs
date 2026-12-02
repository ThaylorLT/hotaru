//! The H.264 encoder for sharing: the best one installed (the GPU's when there is one), set up
//! for live streaming.

use anyhow::{Result, anyhow};
use gstreamer as gst;

use crate::util::set_if_supported;

/// Encoders in order of preference. The first two use the NVIDIA GPU, the last one the CPU.
#[cfg(not(target_os = "windows"))]
const ENCODERS: &[&str] = &["nvautogpuh264enc", "nvh264enc", "x264enc"];
/// Windows: NVIDIA, Intel (Quick Sync), AMD, then whatever Media Foundation offers, then the CPU.
/// All but x264 take the captured D3D11 textures directly.
#[cfg(target_os = "windows")]
const ENCODERS: &[&str] = &["nvd3d11h264enc", "qsvh264enc", "amfh264enc", "mfh264enc", "x264enc"];

/// Whether this encoder takes frames straight from GPU memory (the capture's OpenGL textures on
/// Linux, D3D11 textures on Windows), so they never have to be copied to the CPU.
pub fn takes_gpu_frames(encoder_name: &str) -> bool {
    if cfg!(target_os = "windows") { encoder_name != "x264enc" } else { encoder_name.starts_with("nv") }
}

/// The H.264 profile every browser can decode (Firefox needs constrained baseline).
/// Media Foundation only names it "baseline".
pub fn webrtc_profile(encoder_name: &str) -> &'static str {
    if encoder_name == "mfh264enc" { "baseline" } else { "constrained-baseline" }
}

/// The given encoder, or the best one installed.
pub fn pick_encoder(explicit: Option<&str>) -> Result<String> {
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
pub fn configure_encoder(enc: &gst::Element, encoder_name: &str, bitrate_kbps: u32) {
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
