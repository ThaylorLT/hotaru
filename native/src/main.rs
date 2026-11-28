//! Telinha native client (work in progress).
//!
//!   cargo run --release -- capture-test …   screen capture + GPU encoding (step 4a)
//!   cargo run --release -- audio-test …     one app's audio, captured and encoded (step 4b)

mod audio;
mod pwcapture;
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
        _ => bail!("usage:\n  telinha {}\n  telinha {}", video::USAGE, audio::USAGE),
    }
}
