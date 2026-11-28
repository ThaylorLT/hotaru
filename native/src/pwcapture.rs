//! Direct PipeWire capture of one app's audio stream.
//!
//! GStreamer's pipewiresrc loses ~70% of app audio on PipeWire 1.6 (it runs out of buffers inside
//! the element). Instead we open our own PipeWire capture stream, like OBS and Vesktop do: every
//! block is copied out and handed straight back to PipeWire, and the copy is pushed into GStreamer
//! through an appsrc. We ask PipeWire for 48 kHz stereo float, so it converts/downmixes for us
//! (games often play 5.1; the centre channel with dialogue is mixed in instead of lost).
//!
//! Linux only for now: on other systems `spawn` says app audio isn't supported yet.

use gstreamer as gst;

#[cfg(target_os = "linux")]
pub use pipewire_capture::{Capture, spawn};
#[cfg(not(target_os = "linux"))]
pub use unsupported::{Capture, spawn};

pub const RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;

/// Caps of what this capture pushes into the appsrc.
pub fn caps() -> gst::Caps {
    gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("rate", RATE as i32)
        .field("channels", CHANNELS as i32)
        .field("layout", "interleaved")
        .build()
}

#[cfg(target_os = "linux")]
mod pipewire_capture {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use anyhow::{Result, anyhow};
    use gstreamer as gst;
    use gstreamer_app as gst_app;
    use pipewire as pw;
    use pw::{properties::properties, spa};
    use spa::pod::Pod;

    use super::{CHANNELS, RATE};

    /// A running capture. Dropping it (or `stop`) disconnects from the app and ends the thread.
    pub struct Capture {
        quit: pw::channel::Sender<()>,
        failed: Arc<AtomicBool>,
    }

    impl Capture {
        /// PipeWire gave up on this stream (e.g. "defined target not found": the app replaced its
        /// audio stream with a new one, as browsers do when a video goes fullscreen). A new capture
        /// of the new stream is the fix; that's the follower's job (share.rs).
        pub fn failed(&self) -> bool {
            self.failed.load(Ordering::SeqCst)
        }
    }

    impl Drop for Capture {
        fn drop(&mut self) {
            let _ = self.quit.send(());
        }
    }

    /// Start capturing the PipeWire node with this object.serial into `appsrc`.
    /// PipeWire runs its own loop, so this lives on a dedicated thread until the capture is dropped.
    pub fn spawn(target_serial: u64, appsrc: gst_app::AppSrc) -> Result<Capture> {
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let (quit_tx, quit_rx) = pw::channel::channel::<()>();
        let failed = Arc::new(AtomicBool::new(false));
        let failed2 = failed.clone();
        std::thread::Builder::new().name("pipewire-audio".into()).spawn(move || {
            if let Err(e) = run(target_serial, appsrc, &ready_tx, quit_rx, failed2) {
                let _ = ready_tx.send(Err(e.to_string()));
            }
        })?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Capture { quit: quit_tx, failed }),
            Ok(Err(e)) => Err(anyhow!("PipeWire capture failed: {e}")),
            Err(_) => Err(anyhow!("PipeWire capture didn't start (no answer in 5 s)")),
        }
    }

    fn run(
        target_serial: u64,
        appsrc: gst_app::AppSrc,
        ready: &mpsc::Sender<Result<(), String>>,
        quit: pw::channel::Receiver<()>,
        failed: Arc<AtomicBool>,
    ) -> Result<(), pw::Error> {
        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None)?;
        let ml = mainloop.clone();
        let _quit = quit.attach(mainloop.loop_(), move |()| ml.quit());
        let context = pw::context::ContextRc::new(&mainloop, None)?;
        let core = context.connect_rc(None)?;

        let props = properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Game",
            *pw::keys::NODE_NAME => "telinha",
            *pw::keys::APP_NAME => "Telinha",
            // link to that one app's output stream (the app also stays connected to your speakers)
            "target.object" => target_serial.to_string(),
            // if that stream goes away, don't fall back to recording the default microphone
            "node.dont-fallback" => "true",
        };
        let stream = pw::stream::StreamBox::new(&core, "telinha-app-audio", props)?;

        let _listener = stream
            .add_local_listener_with_user_data(appsrc)
            .state_changed(move |_, _, _old, new| {
                if let pw::stream::StreamState::Error(e) = new {
                    if std::env::var_os("TELINHA_DEBUG").is_some() {
                        eprintln!("[debug] PipeWire audio capture of node {target_serial}: {e}");
                    }
                    failed.store(true, Ordering::SeqCst);
                }
            })
            .process(|stream, appsrc| {
                let Some(mut buffer) = stream.dequeue_buffer() else { return };
                let Some(data) = buffer.datas_mut().first_mut() else { return };
                let (offset, size) = (data.chunk().offset() as usize, data.chunk().size() as usize);
                if let Some(bytes) = data.data() {
                    let end = (offset + size).min(bytes.len());
                    if end > offset {
                        // copy out; `buffer` is returned to PipeWire as soon as this closure ends
                        let _ = appsrc.push_buffer(gst::Buffer::from_slice(bytes[offset..end].to_vec()));
                    }
                }
            })
            .register()?;

        // ask for 48 kHz stereo float; PipeWire converts whatever the app plays into that
        let mut info = spa::param::audio::AudioInfoRaw::new();
        info.set_format(spa::param::audio::AudioFormat::F32LE);
        info.set_rate(RATE);
        info.set_channels(CHANNELS);
        let mut position = [0u32; spa::param::audio::MAX_CHANNELS];
        position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
        position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
        info.set_position(position);
        let format = spa::pod::serialize::PodSerializer::serialize(
            std::io::Cursor::new(Vec::new()),
            &spa::pod::Value::Object(spa::pod::Object {
                type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
                id: spa::param::ParamType::EnumFormat.as_raw(),
                properties: info.into(),
            }),
        )
        .map_err(|_| pw::Error::CreationFailed)?
        .0
        .into_inner();
        let mut params = [Pod::from_bytes(&format).ok_or(pw::Error::CreationFailed)?];

        stream.connect(
            spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )?;
        let _ = ready.send(Ok(()));
        mainloop.run();
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
mod unsupported {
    use anyhow::{Result, bail};
    use gstreamer_app as gst_app;

    /// Never created: there's no app audio capture on this system yet.
    pub struct Capture;

    impl Capture {
        pub fn failed(&self) -> bool {
            true
        }
    }

    pub fn spawn(_target_serial: u64, _appsrc: gst_app::AppSrc) -> Result<Capture> {
        bail!("capturing an app's audio isn't supported on this system yet")
    }
}
