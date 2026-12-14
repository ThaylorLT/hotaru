//! Getting attention for new messages while the window isn't in front: a short chime (the
//! settings menu's "Message sound"), and on Windows a yellow dot on the taskbar button.

use std::sync::atomic::{AtomicBool, Ordering};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

const RATE: i32 = 48000;

/// Two soft notes going up (the website plays the same ones).
pub fn chime_samples() -> Vec<i16> {
    let notes = [(880.0, 0.0), (1320.0, 0.09)];
    let len = (RATE as f64 * 0.5) as usize;
    (0..len)
        .map(|i| {
            let t = i as f64 / RATE as f64;
            let v: f64 = notes
                .iter()
                .filter(|(_, at)| t >= *at)
                .map(|(f, at)| {
                    let dt = t - at;
                    let attack = (dt / 0.01).min(1.0); // no click at the start
                    let decay = (-dt * 14.0).exp();
                    (2.0 * std::f64::consts::PI * f * dt).sin() * attack * decay * 0.18
                })
                .sum();
            (v.clamp(-1.0, 1.0) * i16::MAX as f64) as i16
        })
        .collect()
}

/// A friend calling: two short double beeps (the website rings the same way).
pub fn ring_samples() -> Vec<i16> {
    let len = (RATE as f64 * 0.7) as usize;
    (0..len)
        .map(|i| {
            let t = i as f64 / RATE as f64;
            let v: f64 = [0.0, 0.25]
                .iter()
                .filter(|at| t >= **at)
                .map(|at| {
                    let dt = t - at;
                    let attack = (dt / 0.02).min(1.0);
                    let decay = if dt < 0.15 { 1.0 } else { (-(dt - 0.15) / 0.04).exp() };
                    [660.0, 880.0].iter().map(|f| (2.0 * std::f64::consts::PI * f * dt).sin()).sum::<f64>() * attack * decay * 0.08
                })
                .sum();
            (v.clamp(-1.0, 1.0) * i16::MAX as f64) as i16
        })
        .collect()
}

/// Ring once (off the window's thread).
pub fn ring() {
    std::thread::spawn(|| {
        let _ = play(ring_samples());
    });
}

static PLAYING: AtomicBool = AtomicBool::new(false);

/// Play the chime once (off the window's thread; a burst of messages plays it once).
pub fn chime() {
    if PLAYING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let _ = play(chime_samples());
        PLAYING.store(false, Ordering::SeqCst);
    });
}

fn play(samples: Vec<i16>) -> anyhow::Result<()> {
    let caps = gst::Caps::builder("audio/x-raw").field("format", "S16LE").field("rate", RATE).field("channels", 1).field("layout", "interleaved").build();
    let src = gst_app::AppSrc::builder().caps(&caps).format(gst::Format::Time).build();
    let convert = gst::ElementFactory::make("audioconvert").build()?;
    let resample = gst::ElementFactory::make("audioresample").build()?;
    let sink = crate::incoming::audio_output()?;
    let pipeline = gst::Pipeline::new();
    pipeline.add_many([src.upcast_ref(), &convert, &resample, &sink])?;
    gst::Element::link_many([src.upcast_ref(), &convert, &resample, &sink])?;
    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut buffer = gst::Buffer::from_mut_slice(bytes);
    buffer.get_mut().unwrap().set_pts(gst::ClockTime::ZERO);
    let _ = src.push_buffer(buffer);
    let _ = src.end_of_stream();
    pipeline.set_state(gst::State::Playing)?;
    if let Some(bus) = pipeline.bus() {
        let _ = bus.timed_pop_filtered(gst::ClockTime::from_seconds(3), &[gst::MessageType::Eos, gst::MessageType::Error]);
    }
    let _ = pipeline.set_state(gst::State::Null);
    Ok(())
}

/// The yellow dot on the taskbar button (Windows; elsewhere nothing).
#[cfg(target_os = "windows")]
pub fn set_unread_dot(window: &slint::Window, on: bool) {
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList};
    use windows::Win32::UI::WindowsAndMessaging::HICON;
    use windows::core::w;

    let Some(hwnd) = window.with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }).flatten() else {
        return;
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); // winit already did (drag and drop)
        let Ok(taskbar) = CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER) else { return };
        if taskbar.HrInit().is_err() {
            return;
        }
        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        if on {
            if let Some(icon) = dot_icon() {
                let _ = taskbar.SetOverlayIcon(hwnd, icon, w!("New messages"));
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(icon); // the taskbar keeps its own copy
            }
        } else {
            let _ = taskbar.SetOverlayIcon(hwnd, HICON::default(), w!(""));
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn set_unread_dot(_window: &slint::Window, _on: bool) {}

/// A 16×16 yellow dot with a dark rim, the size Windows draws overlays at.
#[cfg(target_os = "windows")]
fn dot_icon() -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
    const S: usize = 16;
    let mut color = vec![0u8; S * S * 4]; // BGRA, top row first
    for y in 0..S {
        for x in 0..S {
            let (dx, dy) = (x as f64 + 0.5 - 8.0, y as f64 + 0.5 - 8.0);
            let d = (dx * dx + dy * dy).sqrt();
            let cover = (7.5 - d).clamp(0.0, 1.0); // smooth edge
            let (r, g, b) = if d > 6.0 { (60.0, 45.0, 0.0) } else { (255.0, 201.0, 40.0) };
            let i = (y * S + x) * 4;
            color[i..i + 4].copy_from_slice(&[b as u8, g as u8, r as u8, (cover * 255.0) as u8]);
        }
    }
    let mask = vec![0u8; S * S / 8];
    unsafe { windows::Win32::UI::WindowsAndMessaging::CreateIcon(None, S as i32, S as i32, 1, 32, mask.as_ptr(), color.as_ptr()).ok() }
}

#[cfg(test)]
mod tests {
    #[test]
    fn chime_is_short_quiet_and_fades_out() {
        let s = super::chime_samples();
        assert_eq!(s.len(), 24000);
        let peak = s.iter().map(|v| v.unsigned_abs()).max().unwrap();
        assert!(peak > 3000 && peak < 12000, "peak {peak}");
        assert_eq!(s[0], 0);
        let tail = s[s.len() - 200..].iter().map(|v| v.unsigned_abs()).max().unwrap();
        assert!(tail < 100, "tail {tail}");
    }
}
