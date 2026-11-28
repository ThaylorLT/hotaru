//! Telinha native client (work in progress).
//!
//!   cargo run --release -- capture-test …   screen capture + GPU encoding (step 4a)
//!   cargo run --release -- audio-test …     one app's audio, captured and encoded (step 4b)
//!   cargo run --release -- join LINK …      join a room: chat, receive screens, /share yours (step 4c)
//!   cargo run --release -- setup            once, on Hyprland: shared audio follows what you pick

mod audio;
mod crypto;
mod picker;
mod pwcapture;
mod room;
mod share;
mod util;
mod video;

use anyhow::{Result, bail};
use gstreamer as gst;

#[tokio::main]
async fn main() -> Result<()> {
    gst::init()?;
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("capture-test") => video::capture_test(args).await,
        Some("audio-test") => audio::audio_test(args).await,
        Some("join") => room::join(args).await,
        Some("setup") => picker::setup(),
        _ => bail!("usage:\n  telinha {}\n  telinha setup\n  telinha {}\n  telinha {}", room::USAGE, video::USAGE, audio::USAGE),
    }
}
