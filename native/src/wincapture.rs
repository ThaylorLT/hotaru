//! Sharing on Windows: our own screen/window picker, and capturing what was picked.
//!
//! Windows has no share dialog that apps can call (browsers draw their own), so we list the
//! screens and windows ourselves and ask the window to show them (`Event::PickSource`).
//! Unlike Linux, we know exactly which window was picked, and its process: that's what the
//! app-audio step will use.
//!
//! Capture is Windows Graphics Capture through GStreamer's d3d11screencapturesrc: frames stay on
//! the GPU (D3D11 textures) all the way into the hardware encoder.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::sync::Arc;

use anyhow::{Result, bail};
use slint::Rgba8Pixel;
use tokio::sync::oneshot;
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors,
    GetDIBits, GetMonitorInfoW, GetObjectW, HDC, HMONITOR, MONITORINFO,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GCLP_HICON, GCLP_HICONSM, GW_OWNER, GWL_EXSTYLE, GetClassLongPtrW, GetClassNameW, GetIconInfo, GetWindow,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HICON, ICON_BIG, ICON_SMALL2, ICONINFO,
    IsIconic, IsWindowVisible, MONITORINFOF_PRIMARY, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETICON, WS_EX_TOOLWINDOW,
};

use crate::events::{Cancelled, Event, Frame, Frontend, Source};

#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Screen { monitor: u64 },
    Window { hwnd: u64, pid: u32 },
}

/// What was picked in our picker.
pub struct Picked {
    pub kind: Kind,
    pub size: Option<(i32, i32)>,
    /// for a window: its program ("chrome"), or its title when that's unknown
    pub app: String,
}

impl Picked {
    /// Whose sound goes with it: a window's app, or for a whole screen everything but us.
    pub fn audio(&self) -> crate::wasapi::Loopback {
        match self.kind {
            Kind::Window { pid, .. } => crate::wasapi::Loopback::App { pid, name: self.app.clone() },
            Kind::Screen { .. } => crate::wasapi::Loopback::AllButUs,
        }
    }
}

impl Picked {
    /// The GStreamer source that captures it (frames in D3D11 memory).
    pub fn element(&self) -> String {
        let target = match self.kind {
            Kind::Screen { monitor } => format!("monitor-handle={monitor}"),
            Kind::Window { hwnd, .. } => format!("window-handle={hwnd}"),
        };
        format!("d3d11screencapturesrc name=src capture-api=wgc show-cursor=true {target}")
    }
}

struct Choice {
    kind: Kind,
    size: Option<(i32, i32)>,
    app: String,
    source: Source,
}

/// Show the picker in the window (or the terminal) and wait for the answer.
pub async fn pick(ui: &Arc<dyn Frontend>) -> Result<Picked> {
    let mut choices = tokio::task::spawn_blocking(list).await?;
    if choices.is_empty() {
        bail!("found no screen or window to share");
    }
    let (reply, answer) = oneshot::channel();
    ui.event(Event::PickSource { sources: choices.iter().map(|c| c.source.clone()).collect(), reply });
    let i = answer.await.ok().flatten().filter(|&i| i < choices.len()).ok_or(Cancelled)?;
    let c = choices.swap_remove(i);
    Ok(Picked { kind: c.kind, size: c.size, app: c.app })
}

/// Screens first (the main one on top), then windows from front to back.
fn list() -> Vec<Choice> {
    let mut choices = screens();
    choices.extend(windows());
    choices
}

// ---------------------------------------------------------------------------------------------
// screens

fn screens() -> Vec<Choice> {
    unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> i32 {
        unsafe { (*(list as *mut Vec<HMONITOR>)).push(monitor) };
        1
    }
    let mut monitors: Vec<HMONITOR> = Vec::new();
    unsafe { EnumDisplayMonitors(null_mut(), null_mut(), Some(each), &mut monitors as *mut _ as LPARAM) };

    let mut found: Vec<(bool, (i32, i32), u64)> = monitors
        .into_iter()
        .filter_map(|m| {
            let mut info: MONITORINFO = unsafe { zeroed() };
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if unsafe { GetMonitorInfoW(m, &mut info) } == 0 {
                return None;
            }
            let r = info.rcMonitor;
            Some((info.dwFlags & MONITORINFOF_PRIMARY != 0, (r.right - r.left, r.bottom - r.top), m as usize as u64))
        })
        .collect();
    found.sort_by_key(|(primary, ..)| !primary);
    let several = found.len() > 1;
    found
        .into_iter()
        .enumerate()
        .map(|(i, (primary, (w, h), monitor))| Choice {
            kind: Kind::Screen { monitor },
            size: Some((w, h)),
            app: String::new(),
            source: Source {
                title: if several { format!("Screen {}", i + 1) } else { "Your screen".into() },
                detail: format!("{w}×{h}{}", if primary && several { " · main" } else { "" }),
                icon: None,
                screen: true,
            },
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// windows

fn windows() -> Vec<Choice> {
    unsafe extern "system" fn each(hwnd: HWND, list: LPARAM) -> i32 {
        unsafe { (*(list as *mut Vec<HWND>)).push(hwnd) };
        1
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(each), &mut all as *mut _ as LPARAM) };
    let me = std::process::id();
    all.into_iter()
        .filter(|&hwnd| shareable(hwnd))
        .filter_map(|hwnd| {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            if pid == me {
                return None; // our own window
            }
            let title = window_title(hwnd)?;
            let app = process_name(pid).unwrap_or_default();
            let minimized = unsafe { IsIconic(hwnd) } != 0;
            let detail = match (app.is_empty(), minimized) {
                (false, true) => format!("{app} · minimized"),
                (false, false) => app.clone(),
                (true, true) => "minimized".into(),
                (true, false) => String::new(),
            };
            Some(Choice {
                kind: Kind::Window { hwnd: hwnd as usize as u64, pid },
                size: None,
                app: if app.is_empty() { title.clone() } else { app },
                source: Source { title, detail, icon: window_icon(hwnd), screen: false },
            })
        })
        .collect()
}

/// A normal app window someone could want to share: visible, not hidden by the system
/// ("cloaked": other virtual desktops, suspended store apps), not a tool palette or a popup
/// owned by another window, and not the desktop itself.
fn shareable(hwnd: HWND) -> bool {
    unsafe {
        if IsWindowVisible(hwnd) == 0 || GetWindowTextLengthW(hwnd) == 0 {
            return false;
        }
        if !GetWindow(hwnd, GW_OWNER).is_null() {
            return false;
        }
        if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0 {
            return false;
        }
        let mut cloaked = 0u32;
        let ok = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, &mut cloaked as *mut u32 as *mut c_void, size_of::<u32>() as u32);
        if ok == 0 && cloaked != 0 {
            return false;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32).max(0) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        !matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd")
    }
}

fn window_title(hwnd: HWND) -> Option<String> {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize + 1];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) }.max(0) as usize;
    let title = String::from_utf16_lossy(&buf[..n]).trim().to_string();
    (!title.is_empty()).then_some(title)
}

/// "notepad", "chrome", "Discord": the program's file name without ".exe".
fn process_name(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
        CloseHandle(process);
        if ok == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        std::path::Path::new(&path).file_stem().map(|s| s.to_string_lossy().into_owned())
    }
}

/// The window's icon: what it shows in its title bar / the taskbar.
fn window_icon(hwnd: HWND) -> Option<Frame> {
    unsafe {
        let mut icon: usize = 0;
        for kind in [ICON_BIG, ICON_SMALL2] {
            // a hung app doesn't answer: don't wait for it
            let sent = SendMessageTimeoutW(hwnd, WM_GETICON, kind as usize, 0, SMTO_ABORTIFHUNG, 50, &mut icon);
            if sent != 0 && icon != 0 {
                break;
            }
            icon = 0;
        }
        if icon == 0 {
            icon = GetClassLongPtrW(hwnd, GCLP_HICON);
        }
        if icon == 0 {
            icon = GetClassLongPtrW(hwnd, GCLP_HICONSM);
        }
        if icon == 0 {
            return None;
        }
        icon_pixels(icon as HICON)
    }
}

/// An icon's colors as RGBA. Old icons without transparency come out opaque.
unsafe fn icon_pixels(icon: HICON) -> Option<Frame> {
    unsafe {
        let mut info: ICONINFO = zeroed();
        if GetIconInfo(icon, &mut info) == 0 {
            return None;
        }
        let pixels = (|| {
            if info.hbmColor.is_null() {
                return None; // black-and-white icon: not worth it
            }
            let mut bm: BITMAP = zeroed();
            if GetObjectW(info.hbmColor, size_of::<BITMAP>() as i32, &mut bm as *mut BITMAP as *mut c_void) == 0 {
                return None;
            }
            let (w, h) = (bm.bmWidth, bm.bmHeight);
            if !(1..=256).contains(&w) || !(1..=256).contains(&h) {
                return None;
            }
            let mut bmi: BITMAPINFO = zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top row first
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..zeroed()
            };
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            let dc = CreateCompatibleDC(null_mut());
            let rows = GetDIBits(dc, info.hbmColor, 0, h as u32, bgra.as_mut_ptr() as *mut c_void, &mut bmi, DIB_RGB_COLORS);
            DeleteDC(dc);
            if rows == 0 {
                return None;
            }
            let no_alpha = bgra.chunks_exact(4).all(|p| p[3] == 0);
            let mut frame = Frame::new(w as u32, h as u32);
            for (dst, p) in frame.make_mut_slice().iter_mut().zip(bgra.chunks_exact(4)) {
                *dst = Rgba8Pixel { r: p[2], g: p[1], b: p[0], a: if no_alpha { 255 } else { p[3] } };
            }
            Some(frame)
        })();
        if !info.hbmColor.is_null() {
            DeleteObject(info.hbmColor);
        }
        if !info.hbmMask.is_null() {
            DeleteObject(info.hbmMask);
        }
        pixels
    }
}
