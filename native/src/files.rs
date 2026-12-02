//! Sharing files (PROTOCOL.md: Files): what we offer, what we're downloading, and where
//! downloads go. The sending and receiving over the chat channel is in room/transfer.rs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// One frame of file data: the transfer id, then this much of the file.
pub const CHUNK: usize = 16 * 1024;
/// Keep at most this much waiting in the channel, so chat stays quick during a big transfer.
pub const MAX_BUFFERED: u64 = 1024 * 1024;

pub type Tid = [u8; 16];

#[derive(Default)]
pub struct Files {
    /// what we shared in this run: message id → the file
    pub offered: Mutex<HashMap<String, PathBuf>>,
    /// downloads in progress
    pub incoming: Mutex<HashMap<Tid, Incoming>>,
    /// uploads in progress: set the flag to stop one
    pub sending: Mutex<HashMap<Tid, Arc<AtomicBool>>>,
}

pub struct Incoming {
    /// the chat message that offered it
    pub offer: String,
    /// the sharer's cid
    pub from: String,
    pub size: u64,
    pub got: u64,
    /// the last percentage shown, and when
    pub shown: u8,
    pub shown_at: Instant,
    /// how fast it comes: bytes a second (smoothed), measured from `rate_from` (when, how much)
    pub speed: u64,
    pub rate_from: (Instant, u64),
    /// when the last bytes arrived (a transfer that stops coming fails)
    pub last: Instant,
    /// a GIF fetched by itself to play in the chat: no progress shown, kept out of Downloads
    pub preview: bool,
    pub file: std::fs::File,
    /// written here while it arrives, then renamed to `dest`
    pub part: PathBuf,
    pub dest: PathBuf,
}

pub fn new_tid() -> Tid {
    let mut tid = [0u8; 16];
    getrandom::fill(&mut tid).expect("no randomness");
    tid
}

pub fn hex(tid: &Tid) -> String {
    tid.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn parse_tid(s: &str) -> Option<Tid> {
    if s.len() != 32 {
        return None;
    }
    let mut tid = [0u8; 16];
    for (i, byte) in tid.iter_mut().enumerate() {
        *byte = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(tid)
}

/// "4.2 MB"
/// "3.4 MB/s, 12 s left" (empty until the speed is known).
pub fn speed_and_eta(speed: u64, left: u64) -> String {
    if speed == 0 {
        return String::new();
    }
    let secs = left / speed;
    let eta = match secs {
        0..=59 => format!("{secs} s left"),
        60..=3599 => format!("{} min left", secs.div_ceil(60)),
        _ => format!("{} h {} min left", secs / 3600, secs % 3600 / 60),
    };
    format!("{}/s, {eta}", human_size(speed))
}

/// Measure a transfer's speed: once a second, smoothed with the last measurement. Returns
/// whether it changed.
pub fn measure(speed: &mut u64, rate_from: &mut (Instant, u64), got: u64) -> bool {
    let elapsed = rate_from.0.elapsed();
    if elapsed < std::time::Duration::from_secs(1) {
        return false;
    }
    let now = ((got - rate_from.1) as f64 / elapsed.as_secs_f64()) as u64;
    *speed = if *speed == 0 { now } else { (*speed + now) / 2 };
    *rate_from = (Instant::now(), got);
    true
}

pub fn human_size(bytes: u64) -> String {
    let b = bytes as f64;
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} KB", b / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", b / 1e6),
        _ => format!("{:.2} GB", b / 1e9),
    }
}

/// A file name someone sent, made safe to save: no folders, no characters Windows refuses,
/// not empty, not too long.
pub fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut clean: String = base
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect::<String>()
        .trim()
        .trim_matches('.')
        .to_string();
    // names Windows keeps for devices
    let stem = clean.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        clean.insert(0, '_');
    }
    if clean.is_empty() {
        clean = "file".into();
    }
    if clean.chars().count() > 200 {
        clean = clean.chars().take(200).collect();
    }
    clean
}

/// Where downloads go: the system's Downloads folder (created if needed).
pub fn downloads_dir() -> PathBuf {
    let home = std::env::var_os(if cfg!(target_os = "windows") { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(target_os = "linux")]
    if let Some(dir) = xdg_download_dir(&home) {
        return dir;
    }
    home.join("Downloads")
}

/// XDG_DOWNLOAD_DIR from ~/.config/user-dirs.dirs (it's translated on some systems: "Transferências").
#[cfg(target_os = "linux")]
fn xdg_download_dir(home: &Path) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_DOWNLOAD_DIR") {
        return Some(PathBuf::from(dir));
    }
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
    let text = std::fs::read_to_string(config.join("user-dirs.dirs")).ok()?;
    let line = text.lines().find(|l| l.trim_start().starts_with("XDG_DOWNLOAD_DIR="))?;
    let value = line.split_once('=')?.1.trim().trim_matches('"');
    let path = value.replace("$HOME", &home.to_string_lossy());
    (path != home.to_string_lossy() && !path.is_empty()).then(|| PathBuf::from(path))
}

/// A name in `dir` that's free (also its ".part"): "song.mp3", "song (1).mp3", …
pub fn free_path(dir: &Path, name: &str) -> PathBuf {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
        _ => (name.to_string(), String::new()),
    };
    for n in 0.. {
        let candidate = if n == 0 { dir.join(name) } else { dir.join(format!("{stem} ({n}){ext}")) };
        if !candidate.exists() && !part_of(&candidate).exists() {
            return candidate;
        }
    }
    unreachable!()
}

pub fn part_of(dest: &Path) -> PathBuf {
    let mut part = dest.as_os_str().to_owned();
    part.push(".part");
    PathBuf::from(part)
}

/// Show a saved file in the file manager.
/// Where GIFs fetched for the chat go (temporary).
pub fn previews_dir() -> PathBuf {
    std::env::temp_dir().join(format!("hotaru-previews-{}", std::process::id()))
}

/// Open a downloaded picture in the system's viewer.
pub fn open(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer").arg(path).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

pub fn show(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        let mut arg = std::ffi::OsString::from("/select,");
        arg.push(path);
        let _ = std::process::Command::new("explorer").arg(arg).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let dir = path.parent().unwrap_or(path);
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_made_safe() {
        assert_eq!(safe_name("song.mp3"), "song.mp3");
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name(r"C:\Users\x\notes.txt"), "notes.txt");
        assert_eq!(safe_name("a:b?c*.txt"), "a_b_c_.txt");
        assert_eq!(safe_name("con.txt"), "_con.txt");
        assert_eq!(safe_name("COM1"), "_COM1");
        assert_eq!(safe_name("..."), "file");
        assert_eq!(safe_name(""), "file");
    }

    #[test]
    fn free_names_count_up() {
        let dir = std::env::temp_dir().join(format!("hotaru-test-{}", hex(&new_tid())));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(free_path(&dir, "a.txt"), dir.join("a.txt"));
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        assert_eq!(free_path(&dir, "a.txt"), dir.join("a (1).txt"));
        std::fs::write(dir.join("a (1).txt.part"), "x").unwrap();
        assert_eq!(free_path(&dir, "a.txt"), dir.join("a (2).txt"));
        assert_eq!(free_path(&dir, "README"), dir.join("README"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sizes_and_ids() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(speed_and_eta(0, 100), "");
        assert_eq!(speed_and_eta(2_000_000, 30_000_000), "2.0 MB/s, 15 s left");
        assert_eq!(speed_and_eta(1_000_000, 300_000_000), "1.0 MB/s, 5 min left");
        assert_eq!(human_size(4_404_019), "4.4 MB");
        assert_eq!(human_size(2_500_000_000), "2.50 GB");
        let tid = new_tid();
        assert_eq!(parse_tid(&hex(&tid)), Some(tid));
        assert_eq!(parse_tid("zz"), None);
    }
}
