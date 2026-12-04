//! Hotaru native client.
//!
//!   hotaru                  the app window
//!   hotaru join LINK …      join a room in the terminal: chat, receive screens, /share yours (tests)
//!   hotaru setup            once, on Hyprland: shared audio follows what you pick
//!   hotaru update           update this copy (packaged builds)
//!   hotaru selftest         check that GStreamer and its plugins load
//!
//! Runs on Linux (Hyprland: PipeWire portal, per-app audio via PipeWire) and Windows (own picker,
//! Windows Graphics Capture, per-app audio via WASAPI process loopback).

// Packaged Windows builds open no console window (see attach_to_terminal)
#![cfg_attr(all(target_os = "windows", feature = "packaged"), windows_subsystem = "windows")]

mod attention;
mod crypto;
mod emoji;
mod events;
mod files;
mod incoming;
mod preview;
mod ptt;
mod room;
mod share;
mod themes;
mod titlebar;
mod ui;
mod update;
mod util;
mod voice;

use anyhow::{Result, bail};
use gstreamer as gst;

fn main() -> Result<()> {
    util::use_bundled_gstreamer();
    // Windows: right-click menus (chat) drawn by Slint in the app's colors, not the system's
    // own white menu. Set first thing, before any other thread exists.
    #[cfg(target_os = "windows")]
    unsafe {
        std::env::set_var("SLINT_NO_MUDA", "1");
    }
    #[cfg(all(target_os = "windows", feature = "packaged"))]
    attach_to_terminal();
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().is_none() {
        // the window runs on this (main) thread, the room next to it
        let result = gst::init().map_err(Into::into).and_then(|_| ui::run_window());
        #[cfg(all(target_os = "windows", feature = "packaged"))]
        if let Err(e) = &result {
            error_box(&format!("hotaru couldn't start:\n\n{e:#}"));
        }
        return result;
    }
    if args.peek().map(String::as_str) == Some("selftest") {
        return util::selftest();
    }
    gst::init()?;
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    runtime.block_on(async move {
        match args.next().as_deref() {
            Some("join") => room::join(args).await,
            Some("setup") => share::picker::setup(),
            Some("update") => update::update_command(),
            _ => bail!(
                "usage:\n  hotaru               (the app window)\n  hotaru {}\n  hotaru setup\n  hotaru update\n  hotaru selftest",
                room::USAGE
            ),
        }
    })
}

/// Packaged Windows builds have no console window of their own (started from the Start menu, a
/// console would pop up next to the app). Started from a terminal, print there instead.
/// (Typing into `hotaru join` works best from `cargo run`, which has its own console.)
#[cfg(all(target_os = "windows", feature = "packaged"))]
fn attach_to_terminal() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE};
    // already printing somewhere (output redirected to a file or a pipe): keep that
    if !unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.is_null() {
        return;
    }
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Without a console, a failed start would go unseen: say it in a message box.
#[cfg(all(target_os = "windows", feature = "packaged"))]
fn error_box(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (text, title) = (wide(text), wide("hotaru"));
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
}
