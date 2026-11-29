//! Telinha native client.
//!
//!   cargo run --release                     the app window (step 4d)
//!   cargo run --release -- capture-test …   screen capture + GPU encoding (step 4a)
//!   cargo run --release -- audio-test …     one app's audio, captured and encoded (step 4b)
//!   cargo run --release -- join LINK …      join a room: chat, receive screens, /share yours (step 4c)
//!   cargo run --release -- setup            once, on Hyprland: shared audio follows what you pick
//!
//! Runs on Linux (Hyprland: PipeWire portal, per-app audio via PipeWire) and Windows (own picker,
//! Windows Graphics Capture, per-app audio via WASAPI process loopback).

mod audio;
mod crypto;
mod events;
mod incoming;
mod picker;
mod pwcapture;
mod room;
mod share;
mod ui;
mod util;
mod video;
#[cfg(target_os = "windows")]
mod wasapi;
#[cfg(target_os = "windows")]
mod wincapture;

use anyhow::{Result, bail};
use gstreamer as gst;

fn main() -> Result<()> {
    gst::init()?;
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().is_none() {
        return ui::run_window(); // the window runs on this (main) thread, the room next to it
    }
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    runtime.block_on(async move {
        match args.next().as_deref() {
            Some("capture-test") => video::capture_test(args).await,
            Some("audio-test") => audio::audio_test(args).await,
            Some("join") => room::join(args).await,
            Some("setup") => picker::setup(),
            _ => bail!(
                "usage:\n  telinha               (the app window)\n  telinha {}\n  telinha setup\n  telinha {}\n  telinha {}",
                room::USAGE,
                video::USAGE,
                audio::USAGE
            ),
        }
    })
}
