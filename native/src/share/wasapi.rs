//! App audio on Windows: WASAPI process loopback through GStreamer's wasapi2src.
//!
//! Windows can record what one process (and its children) plays: browsers and Electron apps play
//! from a child process, so the window's process tree is the right unit. For a whole screen we
//! record each app that's playing sound on its own, leaving out voice chat and hotaru itself, so
//! nobody hears their own voice or screen echoed back (`audio_apps`, followed by share/mod.rs).
//! (Process loopback needs Windows 10 2004 or newer.)
//!
//! Like pwcapture.rs on Linux: each capture runs in its own small pipeline and hands its audio to
//! an appsrc in the share's mixer, so a capture failing never ends the share.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

/// Whose sound goes with the share.
#[derive(Clone, Debug)]
pub enum Loopback {
    /// a window's app: its process and the processes it started
    App { pid: u32, name: String },
    /// a whole screen: every app playing sound, except voice chat and hotaru (`audio_apps`)
    Screen,
    /// everything playing, except hotaru: for a whole screen when the apps can't be listed
    AllButUs,
}

impl Loopback {
    pub fn describe(&self) -> String {
        match self {
            Loopback::App { name, .. } => name.clone(),
            Loopback::Screen => "apps playing sound (voice chat left out)".into(),
            Loopback::AllButUs => "everything except hotaru".into(),
        }
    }
}

/// A running capture; stops when dropped.
pub struct Capture {
    pipeline: gst::Pipeline,
    failed: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    buffers: Arc<AtomicU64>,
}

impl Capture {
    /// buffers captured so far
    pub fn buffers(&self) -> u64 {
        self.buffers.load(Ordering::Relaxed)
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }

    /// Why it failed, if it did.
    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
        if let Some(bus) = self.pipeline.bus() {
            bus.unset_sync_handler();
        }
    }
}

pub fn spawn(source: &Loopback, appsrc: gst_app::AppSrc) -> Result<Capture> {
    let (mode, pid) = match source {
        Loopback::App { pid, .. } => ("include-process-tree", *pid),
        Loopback::AllButUs => ("exclude-process-tree", std::process::id()),
        Loopback::Screen => anyhow::bail!("a whole screen is captured app by app"),
    };
    let caps = super::pwcapture::caps();
    let description = format!(
        "wasapi2src name=src loopback=true loopback-mode={mode} loopback-target-pid={pid} low-latency=true provide-clock=false \
         ! audioconvert ! audioresample ! {caps} ! appsink name=sink sync=false max-buffers=10 drop=true"
    );
    let pipeline = gst::parse::launch(&description)
        .context("could not build the audio capture (is GStreamer's wasapi2src installed?)")?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("not a pipeline"))?;

    let sink = pipeline.by_name("sink").context("appsink missing")?.downcast::<gst_app::AppSink>().map_err(|_| anyhow!("not an appsink"))?;
    let buffers = Arc::new(AtomicU64::new(0));
    let counted = buffers.clone();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                counted.fetch_add(1, Ordering::Relaxed);
                if let Some(buffer) = sample.buffer_owned() {
                    // the share's appsrc stamps it on arrival (and drops the oldest past 100 ms)
                    let _ = appsrc.push_buffer(crate::share::for_mixer(buffer));
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );

    let (failed, error) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(None)));
    let bus = pipeline.bus().context("pipeline has no bus")?;
    bus.set_sync_handler({
        let (failed, error) = (failed.clone(), error.clone());
        move |_, msg| {
            if let gst::MessageView::Error(e) = msg.view() {
                *error.lock().unwrap() = Some(e.error().to_string());
                failed.store(true, Ordering::SeqCst);
            }
            gst::BusSyncReply::Drop
        }
    });
    let capture = Capture { pipeline, failed, error, buffers };
    capture.pipeline.set_state(gst::State::Playing).context("could not start capturing the audio")?;
    Ok(capture)
}

/// The apps to capture for a whole screen right now: the processes with a sound session on the
/// speakers, minus voice chat and hotaru (see picker::screen_audio_apps). (pid, name)
pub fn audio_apps() -> Result<Vec<(u32, String)>> {
    use windows::Win32::Media::Audio::{
        AudioSessionStateExpired, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
        eConsole, eRender,
    };
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    use windows::core::Interface;

    let mut with_sound = Vec::new();
    unsafe {
        // this thread's COM (fine to repeat: later calls just say it's already set up)
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let devices: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).context("no audio devices")?;
        let speakers = devices.GetDefaultAudioEndpoint(eRender, eConsole).context("no speakers")?;
        let manager: IAudioSessionManager2 = speakers.Activate(CLSCTX_ALL, None).context("no audio sessions")?;
        let sessions = manager.GetSessionEnumerator()?;
        for i in 0..sessions.GetCount()? {
            let Ok(session) = sessions.GetSession(i) else { continue };
            if session.GetState().is_ok_and(|s| s == AudioSessionStateExpired) {
                continue; // the app closed its sound for good
            }
            if let Ok(pid) = session.cast::<IAudioSessionControl2>().and_then(|s| s.GetProcessId()) {
                with_sound.push(pid);
            }
        }
    }
    Ok(super::picker::screen_audio_apps(&with_sound, &processes()?, std::process::id()))
}

/// Every process: pid → (parent pid, program file name).
fn processes() -> Result<std::collections::HashMap<u32, (u32, String)>> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    let mut all = std::collections::HashMap::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).context("could not list processes")?;
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            all.insert(entry.th32ProcessID, (entry.th32ParentProcessID, name));
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    Ok(all)
}
