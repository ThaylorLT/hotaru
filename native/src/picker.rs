//! Which audio goes with what you share (step 4c, part 3).
//!
//! The desktop's share dialog never tells the app *what* was picked: Hyprland's portal only
//! reports a size and whether it's a screen or a window. So `hotaru setup` puts a small wrapper
//! around Hyprland's normal picker (xdph's `custom_picker_binary` option): the same dialog, but
//! it also writes down the choice in $XDG_RUNTIME_DIR/hotaru/. After the dialog, we read that and
//! turn it into an audio `Target`:
//!   - a window    → that app's audio (its process, and processes it started)
//!   - a screen    → every app with a window visible on that screen, except voice chat
//!   - a workspace → every app with a window on that workspace, except voice chat
//! Without the wrapper (or on other desktops), you pick the app in the terminal instead.
//! (Hyprland is Linux only: on other systems, `setup` and the Hyprland queries just say so.)

// Windows has its own picker (wincapture.rs): the Hyprland parts go unused there
#![cfg_attr(target_os = "windows", allow(dead_code))]

#[cfg(target_os = "linux")]
use std::io::{Read, Write};
#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::SystemTime;
use std::collections::{HashMap, HashSet};

#[cfg(target_os = "linux")]
use anyhow::Context;
use anyhow::{Result, bail};
use serde_json::Value;

use crate::audio::AppStream;

/// What the picker wrapper wrote down.
#[derive(Debug, Clone, PartialEq)]
pub enum Pick {
    Screen(String),
    Window { class: String, title: String, address: u64 },
    Workspace(String),
}

/// Whose audio to send.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// a window's process (and its children: browsers and Electron apps play from a child)
    Window { pid: u32, name: String },
    /// windows visible on this monitor
    Screen { monitor: String },
    Workspace { name: String },
    /// chosen in the terminal: streams of this app
    App { name: String },
}

impl Target {
    pub fn describe(&self) -> String {
        match self {
            Target::Window { name, .. } => format!("the window you picked ({name})"),
            Target::Screen { monitor } => format!("apps on {monitor} (voice chat left out)"),
            Target::Workspace { name } => format!("apps on workspace {name} (voice chat left out)"),
            Target::App { name } => name.clone(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// `hotaru setup`

#[cfg(target_os = "linux")]
const WRAPPER: &str = r#"#!/bin/sh
# Hotaru's screen-share picker for Hyprland: shows the usual picker (hyprland-share-picker)
# and also writes down what you picked, so Hotaru can share the matching audio.
# Installed by `hotaru setup`. To stop using it, remove the custom_picker_binary line that
# setup added to ~/.config/hypr/xdph.conf and restart the portal.
dir="${XDG_RUNTIME_DIR:-/tmp}/hotaru"
mkdir -p "$dir" && chmod 700 "$dir"
picked=$(hyprland-share-picker "$@")
status=$?
printf '%s' "$XDPH_WINDOW_SHARING_LIST" > "$dir/windows"
printf '%s' "$XDPH_WORKSPACE_SHARING_LIST_V2" > "$dir/workspaces"
printf '%s\n' "$picked" > "$dir/picked"
printf '%s\n' "$picked"
exit $status
"#;

#[cfg(target_os = "linux")]
const CONFIG_KEY: &str = "custom_picker_binary";

#[cfg(not(target_os = "linux"))]
pub fn setup() -> Result<()> {
    bail!("`hotaru setup` is only for Hyprland (Linux)")
}

#[cfg(target_os = "linux")]
pub fn setup() -> Result<()> {
    let home = PathBuf::from(std::env::var("HOME").context("HOME is not set")?);
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        println!("note: this doesn't look like a Hyprland session; the wrapper only works with Hyprland's portal.");
    }
    if !in_path("hyprland-share-picker") {
        bail!("hyprland-share-picker not found (it comes with xdg-desktop-portal-hyprland)");
    }

    let wrapper = home.join(".local/share/hotaru/share-picker");
    std::fs::create_dir_all(wrapper.parent().unwrap())?;
    std::fs::write(&wrapper, WRAPPER).with_context(|| format!("could not write {}", wrapper.display()))?;
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))?;
    println!("✓ picker wrapper: {}", wrapper.display());

    let config = home.join(".config/hypr/xdph.conf");
    let current = std::fs::read_to_string(&config).unwrap_or_default();
    let line = format!("screencopy:{CONFIG_KEY} = {}", wrapper.display());
    // set up back when the app was called Telinha: point that line at the new wrapper
    let old_wrapper = home.join(".local/share/telinha/share-picker").display().to_string();
    if current.lines().any(|l| l.trim() == line) {
        println!("✓ {} already uses it", config.display());
    } else if current.lines().any(|l| l.contains(CONFIG_KEY) && l.contains(&old_wrapper)) {
        let updated: Vec<String> = current
            .lines()
            .map(|l| match l {
                l if l.contains(CONFIG_KEY) && l.contains(&old_wrapper) => line.clone(),
                l if l.starts_with("# Telinha:") => l.replacen("# Telinha:", "# Hotaru:", 1).replace("Telinha", "Hotaru"),
                l => l.to_string(),
            })
            .collect();
        std::fs::write(&config, updated.join("\n") + "\n")?;
        let _ = std::fs::remove_dir_all(home.join(".local/share/telinha"));
        println!("✓ updated {} (it pointed at the old Telinha picker):\n    {line}", config.display());
    } else if let Some(other) = current.lines().find(|l| l.contains(CONFIG_KEY) && !l.trim_start().starts_with('#')) {
        bail!(
            "{} already sets a custom picker:\n    {}\nReplace that line with:\n    {line}\nthen run: systemctl --user restart xdg-desktop-portal-hyprland",
            config.display(),
            other.trim()
        );
    } else {
        std::fs::create_dir_all(config.parent().unwrap())?;
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&config)?;
        let sep = if current.is_empty() || current.ends_with('\n') { "" } else { "\n" };
        write!(file, "{sep}\n# Hotaru: the same share picker, it also tells Hotaru what you picked (to share its audio).\n# Remove these lines to undo.\n{line}\n")?;
        println!("✓ added to {}:\n    {line}", config.display());
    }

    let restarted = std::process::Command::new("systemctl")
        .args(["--user", "restart", "xdg-desktop-portal-hyprland.service"])
        .status()
        .is_ok_and(|s| s.success());
    if restarted {
        println!("✓ restarted the screen-share portal");
    } else {
        println!("! couldn't restart the portal: run  systemctl --user restart xdg-desktop-portal-hyprland  or log out and in");
    }
    println!("\nDone. /share now sends the audio that goes with what you pick.");
    Ok(())
}

#[cfg(target_os = "linux")]
fn in_path(binary: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|d| d.join(binary).is_file()))
}

// ---------------------------------------------------------------------------------------------
// reading the pick

fn pick_dir() -> PathBuf {
    PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into())).join("hotaru")
}

/// What was picked in the dialog that closed after `since`, if the wrapper is installed.
pub fn last_pick(since: SystemTime) -> Option<Pick> {
    let dir = pick_dir();
    let picked = dir.join("picked");
    let modified = std::fs::metadata(&picked).ok()?.modified().ok()?;
    if modified < since {
        return None; // from an earlier share (or another app's)
    }
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    parse_pick(&read("picked"), &read("windows"), &read("workspaces"))
}

/// The picker prints e.g. "[SELECTION]r/window:12345"; the window list comes from xdph:
/// "handle[HC>]class[HT>]title[HE>]hyprland-window-address[HA>]…".
pub fn parse_pick(picked: &str, windows: &str, workspaces: &str) -> Option<Pick> {
    let line = picked.lines().find_map(|l| l.split_once("[SELECTION]").map(|(_, s)| s))?;
    let (_flags, selection) = line.trim().split_once('/')?;
    if let Some(output) = selection.strip_prefix("screen:") {
        return Some(Pick::Screen(output.to_string()));
    }
    if let Some(region) = selection.strip_prefix("region:") {
        return Some(Pick::Screen(region.split('@').next()?.to_string()));
    }
    if let Some(handle) = selection.strip_prefix("window:") {
        for entry in windows.split("[HA>]") {
            let Some((h, rest)) = entry.split_once("[HC>]") else { continue };
            let Some((class, rest)) = rest.split_once("[HT>]") else { continue };
            let Some((title, address)) = rest.split_once("[HE>]") else { continue };
            if h.trim() == handle.trim() {
                return Some(Pick::Window {
                    class: class.to_string(),
                    title: title.to_string(),
                    address: address.trim().parse().unwrap_or(0),
                });
            }
        }
        return None;
    }
    if let Some(name) = selection.strip_prefix("workspace:") {
        return Some(Pick::Workspace(name.to_string()));
    }
    if let Some(id) = selection.strip_prefix("workspace-id:") {
        // "len:name:id;" entries, lengths in bytes because names may contain ':' or ';'
        let mut rest = workspaces;
        while let Some((len, after)) = rest.split_once(':') {
            let len: usize = len.parse().ok()?;
            let name = after.get(..len)?;
            let (ws_id, next) = after.get(len + 1..)?.split_once(';')?;
            if ws_id == id {
                return Some(Pick::Workspace(name.to_string()));
            }
            rest = next;
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Hyprland

#[derive(Debug, Clone, Default)]
pub struct Hypr {
    pub clients: Vec<Value>,
    pub monitors: Vec<Value>,
}

impl Hypr {
    pub fn query() -> Result<Hypr> {
        Ok(Hypr { clients: json_array(&ipc("j/clients")?)?, monitors: json_array(&ipc("j/monitors")?)? })
    }
}

fn json_array(text: &str) -> Result<Vec<Value>> {
    Ok(serde_json::from_str::<Value>(text)?.as_array().cloned().unwrap_or_default())
}

#[cfg(not(target_os = "linux"))]
fn ipc(_request: &str) -> Result<String> {
    bail!("not in a Hyprland session")
}

/// One request to Hyprland's control socket (what `hyprctl` does).
#[cfg(target_os = "linux")]
fn ipc(request: &str) -> Result<String> {
    let signature = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").context("not in a Hyprland session")?;
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let path = PathBuf::from(runtime).join("hypr").join(&signature).join(".socket.sock");
    let mut socket = std::os::unix::net::UnixStream::connect(&path).with_context(|| format!("can't reach Hyprland at {}", path.display()))?;
    socket.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
    socket.write_all(request.as_bytes())?;
    let mut reply = String::new();
    socket.read_to_string(&mut reply)?;
    Ok(reply)
}

/// Turn the pick into an audio target (needs Hyprland only for windows: address → pid).
pub fn target_for(pick: &Pick, hypr: &Hypr) -> Option<Target> {
    match pick {
        Pick::Screen(monitor) => Some(Target::Screen { monitor: monitor.clone() }),
        Pick::Workspace(name) => Some(Target::Workspace { name: name.clone() }),
        Pick::Window { class, title, address } => {
            let wanted = format!("0x{address:x}");
            let client = hypr
                .clients
                .iter()
                .find(|c| *address != 0 && c["address"].as_str() == Some(wanted.as_str()))
                .or_else(|| hypr.clients.iter().find(|c| c["class"] == class.as_str() && c["title"] == title.as_str()))?;
            let pid = u32::try_from(client["pid"].as_u64()?).ok()?;
            let name = if class.is_empty() { title.clone() } else { class.clone() };
            Some(Target::Window { pid, name })
        }
    }
}

// ---------------------------------------------------------------------------------------------
// which streams belong to the target

/// Voice chat never goes out with a whole screen: your friends would hear themselves.
const VOICE_CHAT: [&str; 12] = [
    "discord", "vesktop", "webcord", "equibop", "legcord", "armcord", "mumble", "teamspeak", "webrtc voiceengine", "hotaru",
    "ms-teams", "zoom",
];

pub fn is_voice_chat(name: &str) -> bool {
    let name = name.to_lowercase();
    VOICE_CHAT.iter().any(|v| name.contains(v))
}

/// Windows, a whole screen: which processes with sound to capture. Windows records a process
/// together with every process it started, so a process is left out when it, or anything it
/// started, is voice chat or hotaru itself: capturing it would bring them back in.
/// `processes`: pid → (parent pid, program name). Returns (pid, name without ".exe").
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn screen_audio_apps(
    with_sound: &[u32],
    processes: &HashMap<u32, (u32, String)>,
    me: u32,
) -> Vec<(u32, String)> {
    let name = |pid: u32| processes.get(&pid).map(|(_, n)| n.trim_end_matches(".exe").trim_end_matches(".EXE").to_string());
    // a voice chat app or us, and every process above it
    let mut tainted = HashSet::new();
    for (&pid, (_, exe)) in processes {
        if pid == me || is_voice_chat(exe) {
            let mut p = pid;
            for _ in 0..64 {
                if p == 0 || !tainted.insert(p) {
                    break;
                }
                p = processes.get(&p).map_or(0, |(parent, _)| *parent);
            }
        }
    }
    let mut out: Vec<(u32, String)> = with_sound
        .iter()
        .copied()
        .filter(|&pid| pid != 0 && !tainted.contains(&pid))
        .filter_map(|pid| name(pid).map(|n| (pid, n)))
        .collect();
    out.sort();
    out.dedup();
    out
}

fn stream_is_voice_chat(s: &AppStream) -> bool {
    is_voice_chat(&s.app) || is_voice_chat(&s.binary)
}

/// Window pids visible on a monitor (its current workspace, plus an open special workspace).
fn pids_on_monitor(hypr: &Hypr, monitor: &str) -> Vec<u32> {
    let Some(m) = hypr.monitors.iter().find(|m| m["name"] == monitor) else { return vec![] };
    let visible = [m["activeWorkspace"]["id"].as_i64(), m["specialWorkspace"]["id"].as_i64().filter(|id| *id != 0)];
    hypr.clients
        .iter()
        .filter(|c| c["mapped"] != false && c["hidden"] != true)
        .filter(|c| visible.contains(&c["workspace"]["id"].as_i64()))
        .filter(|c| !is_voice_chat(c["class"].as_str().unwrap_or("")))
        .filter_map(|c| u32::try_from(c["pid"].as_u64()?).ok())
        .collect()
}

fn pids_on_workspace(hypr: &Hypr, name: &str) -> Vec<u32> {
    hypr.clients
        .iter()
        .filter(|c| c["workspace"]["name"] == name)
        .filter(|c| !is_voice_chat(c["class"].as_str().unwrap_or("")))
        .filter_map(|c| u32::try_from(c["pid"].as_u64()?).ok())
        .collect()
}

/// The streams to capture now. `parent_of` gives a process's parent (from /proc).
pub fn wanted<'a>(target: &Target, streams: &'a [AppStream], hypr: &Hypr, parent_of: &dyn Fn(u32) -> Option<u32>) -> Vec<&'a AppStream> {
    let belongs = |s: &AppStream, pids: &[u32]| s.pid.is_some_and(|pid| ancestry(pid, parent_of).iter().any(|p| pids.contains(p)));
    match target {
        Target::Window { pid, .. } => streams.iter().filter(|s| belongs(s, &[*pid])).collect(),
        Target::Screen { monitor } => {
            let pids = pids_on_monitor(hypr, monitor);
            streams.iter().filter(|s| !stream_is_voice_chat(s) && belongs(s, &pids)).collect()
        }
        Target::Workspace { name } => {
            let pids = pids_on_workspace(hypr, name);
            streams.iter().filter(|s| !stream_is_voice_chat(s) && belongs(s, &pids)).collect()
        }
        Target::App { name } => streams.iter().filter(|s| s.app == *name || (!s.binary.is_empty() && s.binary == *name)).collect(),
    }
}

/// pid, its parent, grandparent… (stops at init; at most 32 steps)
fn ancestry(pid: u32, parent_of: &dyn Fn(u32) -> Option<u32>) -> Vec<u32> {
    let mut chain = vec![pid];
    let mut current = pid;
    while chain.len() < 32 {
        match parent_of(current) {
            Some(parent) if parent > 1 && !chain.contains(&parent) => {
                chain.push(parent);
                current = parent;
            }
            _ => break,
        }
    }
    chain
}

/// The parent of a process, from /proc/<pid>/stat ("pid (name) state ppid …").
pub fn parent_from_proc(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn windows_screen_audio_leaves_out_voice_chat_and_us() {
        // explorer started Discord, hotaru, Steam (which started the game) and Chrome (whose
        // sound plays from a child process); Discord's sound also plays from a child
        let procs: HashMap<u32, (u32, String)> = [
            (4, (0, "explorer.exe")),
            (10, (4, "Discord.exe")),
            (11, (10, "Discord.exe")),
            (20, (4, "hotaru.exe")),
            (30, (4, "steam.exe")),
            (31, (30, "eldenring.exe")),
            (40, (4, "chrome.exe")),
            (41, (40, "chrome.exe")),
            (50, (4, "Spotify.exe")),
        ]
        .into_iter()
        .map(|(pid, (parent, name))| (pid, (parent, name.to_string())))
        .collect();
        // with sound: explorer (a notification), Discord's child, us, the game, Chrome's child,
        // Spotify, and a process that's gone (99)
        let got = screen_audio_apps(&[4, 11, 20, 31, 41, 50, 99, 0], &procs, 20);
        let names: Vec<&str> = got.iter().map(|(_, n)| n.as_str()).collect();
        assert_eq!(names, ["eldenring", "chrome", "Spotify"]);
    }

    fn stream(serial: u64, app: &str, pid: u32) -> AppStream {
        AppStream { serial, app: app.into(), binary: String::new(), title: String::new(), playing: true, pid: Some(pid) }
    }

    #[test]
    fn parses_what_the_picker_wrote() {
        let windows = "11[HC>]steam_app_1091500[HT>]Cyberpunk 2077[HE>]94558034915904[HA>]22[HC>]zen[HT>]YouTube[HE>]0[HA>]";
        assert_eq!(
            parse_pick("[SELECTION]r/window:11\n", windows, ""),
            Some(Pick::Window { class: "steam_app_1091500".into(), title: "Cyberpunk 2077".into(), address: 94558034915904 })
        );
        assert_eq!(parse_pick("[SELECTION]/screen:HDMI-A-1", windows, ""), Some(Pick::Screen("HDMI-A-1".into())));
        assert_eq!(parse_pick("[SELECTION]/region:DP-3@10,10,500,400", "", ""), Some(Pick::Screen("DP-3".into())));
        assert_eq!(parse_pick("[SELECTION]/workspace-id:7", "", "1:1:3;5:games:7;"), Some(Pick::Workspace("games".into())));
        assert_eq!(parse_pick("[SELECTION]/workspace:2", "", ""), Some(Pick::Workspace("2".into())));
        assert_eq!(parse_pick("nothing picked", windows, ""), None);
    }

    fn desktop() -> Hypr {
        Hypr {
            monitors: vec![
                json!({"name": "HDMI-A-1", "activeWorkspace": {"id": 1}, "specialWorkspace": {"id": 0}}),
                json!({"name": "DP-3", "activeWorkspace": {"id": 2}, "specialWorkspace": {"id": 0}}),
            ],
            clients: vec![
                json!({"address": "0x5600000000a0", "class": "steam_app_1091500", "title": "Cyberpunk 2077", "pid": 100, "workspace": {"id": 1, "name": "1"}, "mapped": true, "hidden": false}),
                json!({"address": "0x5600000000b0", "class": "discord", "title": "Discord", "pid": 200, "workspace": {"id": 1, "name": "1"}, "mapped": true, "hidden": false}),
                json!({"address": "0x5600000000c0", "class": "zen", "title": "YouTube", "pid": 300, "workspace": {"id": 2, "name": "2"}, "mapped": true, "hidden": false}),
                json!({"address": "0x5600000000d0", "class": "spotify", "title": "Spotify", "pid": 400, "workspace": {"id": 3, "name": "3"}, "mapped": true, "hidden": false}),
            ],
        }
    }

    #[test]
    fn audio_matches_the_pick() {
        let hypr = desktop();
        // Discord and browsers play from a child process; Discord's voice says "WEBRTC VoiceEngine"
        let parents = |pid: u32| match pid {
            201 => Some(200),
            301 => Some(300),
            _ => Some(1),
        };
        let streams = vec![
            stream(1, "Cyberpunk2077.exe", 100),
            stream(2, "WEBRTC VoiceEngine", 201),
            stream(3, "Zen", 301),
            stream(4, "spotify", 400),
        ];
        let serials = |t: &Target| wanted(t, &streams, &hypr, &parents).iter().map(|s| s.serial).collect::<Vec<_>>();

        // the game's window: only the game
        let window = target_for(&Pick::Window { class: "steam_app_1091500".into(), title: "x".into(), address: 0x5600000000a0 }, &hypr).unwrap();
        assert_eq!(window, Target::Window { pid: 100, name: "steam_app_1091500".into() });
        assert_eq!(serials(&window), vec![1]);
        // the browser's window: its child process plays the sound
        let zen = target_for(&Pick::Window { class: "zen".into(), title: "YouTube".into(), address: 0 }, &hypr).unwrap();
        assert_eq!(serials(&zen), vec![3]);
        // the screen with the game and Discord: the game, not Discord, not Spotify (other workspace)
        assert_eq!(serials(&Target::Screen { monitor: "HDMI-A-1".into() }), vec![1]);
        assert_eq!(serials(&Target::Screen { monitor: "DP-3".into() }), vec![3]);
        assert_eq!(serials(&Target::Workspace { name: "3".into() }), vec![4]);
        assert_eq!(serials(&Target::App { name: "spotify".into() }), vec![4]);
    }

    #[test]
    fn reads_parent_pids() {
        let me = std::process::id();
        let parent = parent_from_proc(me).unwrap();
        assert!(parent > 0 && parent != me);
    }
}
