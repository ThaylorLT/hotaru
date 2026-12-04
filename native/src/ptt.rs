//! Global push-to-talk key state tracking (works when the Hotaru window is unfocused, e.g. in games).
//!
//! - **Windows:** queries live physical key state via `GetAsyncKeyState` (works across all windows
//!   including fullscreen games and elevated processes, without installing a global keyboard hook).
//! - **Linux:**
//!   1. `evdev` (`EVIOCGKEY` ioctl on `/dev/input/event*` keyboards): works globally on both Wayland
//!      (Hyprland, Sway, GNOME, KDE) and X11 when `/dev/input/event*` is readable (e.g. `input` group).
//!   2. X11 (`XQueryKeymap` via dynamically loaded `libX11.so.6`): automatic fallback on X11 sessions
//!      when `/dev/input/event*` is not readable.
//!   3. If neither is available, `is_available()` returns `false` and the UI falls back to window-focused
//!      Slint key events.

use slint::SharedString;
use slint::platform::Key;

/// Whether `raw` is a function key (F1–F12), which can safely trigger PTT even while typing in chat.
pub fn is_function_key(raw: &str) -> bool {
    const FKEYS: &[Key] = &[
        Key::F1, Key::F2, Key::F3, Key::F4, Key::F5, Key::F6,
        Key::F7, Key::F8, Key::F9, Key::F10, Key::F11, Key::F12,
    ];
    FKEYS.iter().any(|k| raw == SharedString::from(*k).as_str())
}

/// Map stored Slint key text to a Windows Virtual-Key code (`VK_*`).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub fn to_windows_vk(raw: &str) -> Option<i32> {
    if raw.is_empty() || raw == " " {
        return Some(0x20); // VK_SPACE
    }
    if raw.len() == 1 {
        let b = raw.as_bytes()[0];
        return match b {
            b'a'..=b'z' => Some((b - b'a' + b'A') as i32),
            b'A'..=b'Z' => Some(b as i32),
            b'0'..=b'9' => Some(b as i32),
            b'`' | b'~' => Some(0xC0), // VK_OEM_3
            b'-' | b'_' => Some(0xBD), // VK_OEM_MINUS
            b'=' | b'+' => Some(0xBB), // VK_OEM_PLUS
            b'[' | b'{' => Some(0xDB), // VK_OEM_4
            b']' | b'}' => Some(0xDD), // VK_OEM_6
            b'\\' | b'|' => Some(0xDC), // VK_OEM_5
            b';' | b':' => Some(0xBA), // VK_OEM_1
            b'\'' | b'"' => Some(0xDE), // VK_OEM_7
            b',' | b'<' => Some(0xBC), // VK_OEM_COMMA
            b'.' | b'>' => Some(0xBE), // VK_OEM_PERIOD
            b'/' | b'?' => Some(0xBF), // VK_OEM_2
            _ => None,
        };
    }
    let named: &[(Key, i32)] = &[
        (Key::Tab, 0x09),
        (Key::Backspace, 0x08),
        (Key::Return, 0x0D),
        (Key::CapsLock, 0x14),
        (Key::PageUp, 0x21),
        (Key::PageDown, 0x22),
        (Key::End, 0x23),
        (Key::Home, 0x24),
        (Key::LeftArrow, 0x25),
        (Key::UpArrow, 0x26),
        (Key::RightArrow, 0x27),
        (Key::DownArrow, 0x28),
        (Key::Insert, 0x2D),
        (Key::Delete, 0x2E),
        (Key::Shift, 0x10),
        (Key::Control, 0x11),
        (Key::Alt, 0x12),
        (Key::F1, 0x70),
        (Key::F2, 0x71),
        (Key::F3, 0x72),
        (Key::F4, 0x73),
        (Key::F5, 0x74),
        (Key::F6, 0x75),
        (Key::F7, 0x76),
        (Key::F8, 0x77),
        (Key::F9, 0x78),
        (Key::F10, 0x79),
        (Key::F11, 0x7A),
        (Key::F12, 0x7B),
    ];
    named.iter().find(|(k, _)| raw == SharedString::from(*k).as_str()).map(|(_, vk)| *vk)
}

/// Map stored Slint key text to Linux `evdev` key code(s) (`<linux/input-event-codes.h>`).
/// Modifier keys can match either left or right physical key.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub fn to_evdev_codes(raw: &str) -> &'static [u16] {
    if raw.is_empty() || raw == " " {
        return &[57]; // KEY_SPACE
    }
    if raw.len() == 1 {
        return match raw.as_bytes()[0].to_ascii_lowercase() {
            b'1' => &[2], b'2' => &[3], b'3' => &[4], b'4' => &[5], b'5' => &[6],
            b'6' => &[7], b'7' => &[8], b'8' => &[9], b'9' => &[10], b'0' => &[11],
            b'-' | b'_' => &[12],
            b'=' | b'+' => &[13],
            b'q' => &[16], b'w' => &[17], b'e' => &[18], b'r' => &[19], b't' => &[20],
            b'y' => &[21], b'u' => &[22], b'i' => &[23], b'o' => &[24], b'p' => &[25],
            b'[' | b'{' => &[26],
            b']' | b'}' => &[27],
            b'a' => &[30], b's' => &[31], b'd' => &[32], b'f' => &[33], b'g' => &[34],
            b'h' => &[35], b'j' => &[36], b'k' => &[37], b'l' => &[38],
            b';' | b':' => &[39],
            b'\'' | b'"' => &[40],
            b'`' | b'~' => &[41],
            b'\\' | b'|' => &[43],
            b'z' => &[44], b'x' => &[45], b'c' => &[46], b'v' => &[47], b'b' => &[48],
            b'n' => &[49], b'm' => &[50],
            b',' | b'<' => &[51],
            b'.' | b'>' => &[52],
            b'/' | b'?' => &[53],
            _ => &[],
        };
    }
    let named: &[(Key, &[u16])] = &[
        (Key::Backspace, &[14]),
        (Key::Tab, &[15]),
        (Key::Return, &[28, 96]),
        (Key::Control, &[29, 97]),
        (Key::Shift, &[42, 54]),
        (Key::Alt, &[56, 100]),
        (Key::CapsLock, &[58]),
        (Key::F1, &[59]),
        (Key::F2, &[60]),
        (Key::F3, &[61]),
        (Key::F4, &[62]),
        (Key::F5, &[63]),
        (Key::F6, &[64]),
        (Key::F7, &[65]),
        (Key::F8, &[66]),
        (Key::F9, &[67]),
        (Key::F10, &[68]),
        (Key::F11, &[87]),
        (Key::F12, &[88]),
        (Key::Home, &[102]),
        (Key::UpArrow, &[103]),
        (Key::PageUp, &[104]),
        (Key::LeftArrow, &[105]),
        (Key::RightArrow, &[106]),
        (Key::End, &[107]),
        (Key::DownArrow, &[108]),
        (Key::PageDown, &[109]),
        (Key::Insert, &[110]),
        (Key::Delete, &[111]),
    ];
    named.iter().find(|(k, _)| raw == SharedString::from(*k).as_str()).map(|(_, codes)| *codes).unwrap_or(&[])
}

/// Map stored Slint key text to X11 keysym(s) (`<X11/keysymdef.h>`).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub fn to_x11_keysyms(raw: &str) -> &'static [u64] {
    if raw.is_empty() || raw == " " {
        return &[0x0020]; // XK_space
    }
    if raw.len() == 1 {
        return match raw.as_bytes()[0].to_ascii_lowercase() {
            b'0' => &[0x0030], b'1' => &[0x0031], b'2' => &[0x0032], b'3' => &[0x0033], b'4' => &[0x0034],
            b'5' => &[0x0035], b'6' => &[0x0036], b'7' => &[0x0037], b'8' => &[0x0038], b'9' => &[0x0039],
            b'a' => &[0x0061], b'b' => &[0x0062], b'c' => &[0x0063], b'd' => &[0x0064], b'e' => &[0x0065],
            b'f' => &[0x0066], b'g' => &[0x0067], b'h' => &[0x0068], b'i' => &[0x0069], b'j' => &[0x006a],
            b'k' => &[0x006b], b'l' => &[0x006c], b'm' => &[0x006d], b'n' => &[0x006e], b'o' => &[0x006f],
            b'p' => &[0x0070], b'q' => &[0x0071], b'r' => &[0x0072], b's' => &[0x0073], b't' => &[0x0074],
            b'u' => &[0x0075], b'v' => &[0x0076], b'w' => &[0x0077], b'x' => &[0x0078], b'y' => &[0x0079],
            b'z' => &[0x007a],
            b'`' | b'~' => &[0x0060],
            b'-' | b'_' => &[0x002d],
            b'=' | b'+' => &[0x003d],
            b'[' | b'{' => &[0x005b],
            b']' | b'}' => &[0x005d],
            b'\\' | b'|' => &[0x005c],
            b';' | b':' => &[0x003b],
            b'\'' | b'"' => &[0x0027],
            b',' | b'<' => &[0x002c],
            b'.' | b'>' => &[0x002e],
            b'/' | b'?' => &[0x002f],
            _ => &[],
        };
    }
    let named: &[(Key, &[u64])] = &[
        (Key::Backspace, &[0xff08]),
        (Key::Tab, &[0xff09]),
        (Key::Return, &[0xff0d]),
        (Key::Home, &[0xff50]),
        (Key::LeftArrow, &[0xff51]),
        (Key::UpArrow, &[0xff52]),
        (Key::RightArrow, &[0xff53]),
        (Key::DownArrow, &[0xff54]),
        (Key::PageUp, &[0xff55]),
        (Key::PageDown, &[0xff56]),
        (Key::End, &[0xff57]),
        (Key::Insert, &[0xff63]),
        (Key::Delete, &[0xffff]),
        (Key::F1, &[0xffbe]),
        (Key::F2, &[0xffbf]),
        (Key::F3, &[0xffc0]),
        (Key::F4, &[0xffc1]),
        (Key::F5, &[0xffc2]),
        (Key::F6, &[0xffc3]),
        (Key::F7, &[0xffc4]),
        (Key::F8, &[0xffc5]),
        (Key::F9, &[0xffc6]),
        (Key::F10, &[0xffc7]),
        (Key::F11, &[0xffc8]),
        (Key::F12, &[0xffc9]),
        (Key::Shift, &[0xffe1, 0xffe2]),
        (Key::Control, &[0xffe3, 0xffe4]),
        (Key::CapsLock, &[0xffe5]),
        (Key::Alt, &[0xffe9, 0xffea]),
    ];
    named.iter().find(|(k, _)| raw == SharedString::from(*k).as_str()).map(|(_, syms)| *syms).unwrap_or(&[])
}

// ---------- Windows implementation ----------

#[cfg(target_os = "windows")]
pub struct GlobalPtt;

#[cfg(target_os = "windows")]
impl GlobalPtt {
    pub fn new() -> Self {
        Self
    }

    pub fn is_available(&self) -> bool {
        true
    }

    pub fn is_pressed(&mut self, key: &str) -> Option<bool> {
        let vk = to_windows_vk(key)?;
        let state = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk) };
        Some((state as u16 & 0x8000) != 0)
    }
}

// ---------- Linux implementation (evdev + X11 fallback) ----------

#[cfg(target_os = "linux")]
pub struct GlobalPtt {
    evdev: Vec<std::fs::File>,
    x11: Option<X11Display>,
}

#[cfg(target_os = "linux")]
impl GlobalPtt {
    pub fn new() -> Self {
        let evdev = open_evdev_keyboards();
        let x11 = if evdev.is_empty() { X11Display::open() } else { None };
        Self { evdev, x11 }
    }

    pub fn is_available(&self) -> bool {
        !self.evdev.is_empty() || self.x11.is_some()
    }

    pub fn is_pressed(&mut self, key: &str) -> Option<bool> {
        if !self.evdev.is_empty() {
            let codes = to_evdev_codes(key);
            if codes.is_empty() {
                return None;
            }
            let mut any_ok = false;
            let mut pressed = false;
            for file in &self.evdev {
                if let Some(down) = evdev_any_pressed(file, codes) {
                    any_ok = true;
                    if down {
                        pressed = true;
                        break;
                    }
                }
            }
            if !any_ok {
                // Keyboard was unplugged or reset; rescan once
                self.evdev = open_evdev_keyboards();
            }
            return Some(pressed);
        }
        if let Some(x11) = &self.x11 {
            let syms = to_x11_keysyms(key);
            if syms.is_empty() {
                return None;
            }
            return Some(x11.any_pressed(syms));
        }
        None
    }
}

#[cfg(target_os = "linux")]
const EV_KEY: u32 = 0x01;
#[cfg(target_os = "linux")]
const KEY_SPACE: usize = 57;
#[cfg(target_os = "linux")]
const KEY_A: usize = 30;
#[cfg(target_os = "linux")]
const KEY_BYTES: usize = 96; // (KEY_MAX=0x2ff)/8 + 1

#[cfg(target_os = "linux")]
const fn ioc_read(ty: u32, nr: u32, size: usize) -> libc::c_ulong {
    ((2u32 << 30) | ((size as u32) << 16) | (ty << 8) | nr) as libc::c_ulong
}

#[cfg(target_os = "linux")]
fn open_evdev_keyboards() -> Vec<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    let Ok(entries) = std::fs::read_dir("/dev/input") else { return Vec::new() };
    let mut keyboards = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if !s.starts_with("event") {
            continue;
        }
        let Ok(file) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(entry.path()) else {
            continue;
        };
        let fd = file.as_raw_fd();
        let mut ev_bits = [0u8; 4];
        let rc = unsafe { libc::ioctl(fd, ioc_read(b'E' as u32, 0x20, ev_bits.len()) as _, ev_bits.as_mut_ptr()) };
        if rc < 0 || (ev_bits[0] & (1 << EV_KEY)) == 0 {
            continue;
        }
        let mut key_bits = [0u8; KEY_BYTES];
        let rc = unsafe { libc::ioctl(fd, ioc_read(b'E' as u32, 0x20 + EV_KEY, key_bits.len()) as _, key_bits.as_mut_ptr()) };
        if rc < 0 {
            continue;
        }
        let has = |code: usize| (key_bits[code / 8] & (1 << (code % 8))) != 0;
        if has(KEY_SPACE) && has(KEY_A) {
            keyboards.push(file);
        }
    }
    keyboards
}

#[cfg(target_os = "linux")]
fn evdev_any_pressed(file: &std::fs::File, codes: &[u16]) -> Option<bool> {
    use std::os::unix::io::AsRawFd;

    let mut bits = [0u8; KEY_BYTES];
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), ioc_read(b'E' as u32, 0x18, bits.len()) as _, bits.as_mut_ptr()) };
    if rc < 0 {
        return None;
    }
    Some(codes.iter().any(|&code| {
        let idx = (code / 8) as usize;
        idx < bits.len() && (bits[idx] & (1 << (code % 8))) != 0
    }))
}

#[cfg(target_os = "linux")]
struct X11Display {
    lib: *mut libc::c_void,
    dpy: *mut libc::c_void,
    keysym_to_keycode: unsafe extern "C" fn(*mut libc::c_void, libc::c_ulong) -> u8,
    query_keymap: unsafe extern "C" fn(*mut libc::c_void, *mut u8) -> libc::c_int,
    close_display: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
}

#[cfg(target_os = "linux")]
impl X11Display {
    fn open() -> Option<Self> {
        use std::ffi::CStr;
        unsafe {
            let lib = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            let sym = |name: &CStr| libc::dlsym(lib, name.as_ptr());
            let open_ptr = sym(c"XOpenDisplay");
            let kc_ptr = sym(c"XKeysymToKeycode");
            let qk_ptr = sym(c"XQueryKeymap");
            let close_ptr = sym(c"XCloseDisplay");
            if open_ptr.is_null() || kc_ptr.is_null() || qk_ptr.is_null() || close_ptr.is_null() {
                libc::dlclose(lib);
                return None;
            }
            let open_display: unsafe extern "C" fn(*const libc::c_char) -> *mut libc::c_void = std::mem::transmute(open_ptr);
            let dpy = open_display(std::ptr::null());
            if dpy.is_null() {
                libc::dlclose(lib);
                return None;
            }
            Some(Self {
                lib,
                dpy,
                keysym_to_keycode: std::mem::transmute(kc_ptr),
                query_keymap: std::mem::transmute(qk_ptr),
                close_display: std::mem::transmute(close_ptr),
            })
        }
    }

    fn any_pressed(&self, syms: &[u64]) -> bool {
        let mut keys = [0u8; 32];
        unsafe {
            (self.query_keymap)(self.dpy, keys.as_mut_ptr());
        }
        syms.iter().any(|&sym| {
            let kc = unsafe { (self.keysym_to_keycode)(self.dpy, sym as libc::c_ulong) };
            kc != 0 && (keys[(kc / 8) as usize] & (1 << (kc % 8))) != 0
        })
    }
}

#[cfg(target_os = "linux")]
impl Drop for X11Display {
    fn drop(&mut self) {
        unsafe {
            (self.close_display)(self.dpy);
            libc::dlclose(self.lib);
        }
    }
}

// ---------- Fallback for any other OS ----------

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub struct GlobalPtt;

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
impl GlobalPtt {
    pub fn new() -> Self {
        Self
    }
    pub fn is_available(&self) -> bool {
        false
    }
    pub fn is_pressed(&mut self, _key: &str) -> Option<bool> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_ptt_keys_for_windows_evdev_and_x11() {
        assert_eq!(to_windows_vk(" "), Some(0x20));
        assert_eq!(to_windows_vk("v"), Some(b'V' as i32));
        assert_eq!(to_windows_vk("`"), Some(0xC0));
        assert_eq!(to_windows_vk(SharedString::from(Key::F4).as_str()), Some(0x73));

        assert_eq!(to_evdev_codes(" "), &[57]);
        assert_eq!(to_evdev_codes("v"), &[47]);
        assert_eq!(to_evdev_codes("`"), &[41]);
        assert_eq!(to_evdev_codes(SharedString::from(Key::F4).as_str()), &[62]);

        assert_eq!(to_x11_keysyms(" "), &[0x0020]);
        assert_eq!(to_x11_keysyms("v"), &[0x0076]);
        assert_eq!(to_x11_keysyms("`"), &[0x0060]);
        assert_eq!(to_x11_keysyms(SharedString::from(Key::F4).as_str()), &[0xffc1]);

        assert!(is_function_key(SharedString::from(Key::F2).as_str()));
        assert!(!is_function_key(" "));
        assert!(!is_function_key("v"));
    }
}
