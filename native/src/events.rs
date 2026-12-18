//! What the room tells whoever shows it (the terminal or the window), and what they can ask of
//! it. The room code (room/, share/) never prints: it sends `Event`s to a `Frontend`.

use std::io::Write;
use std::sync::Mutex;

use tokio::sync::oneshot;

/// One chat message, as stored and shown.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatMsg {
    pub id: String,
    pub ts: i64, // ms since 1970
    pub name: String,
    pub text: String,
    /// a file someone shared (PROTOCOL.md: Files); `text` then just describes it
    pub file: Option<FileInfo>,
    /// the message this one answers (PROTOCOL.md: Chat, `reply`)
    pub reply: Option<Reply>,
}

/// Which message a reply answers: its id, who wrote it, and the start of its text (so the
/// quote shows even where the original isn't in the history anymore).
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub id: String,
    pub name: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileInfo {
    pub name: String,
    pub size: u64,
    /// the sharer's cid: whom to ask for it
    pub from: String,
    /// a picture: a small JPEG of it (`data:image/jpeg;base64,…`), and its size
    pub thumb: Option<String>,
    pub w: u32,
    pub h: u32,
}

/// Someone's voice (PROTOCOL.md: Voice): in it, mic off, hearing nobody; and whether they share a
/// screen or a camera (which go only to people in the call, so the others learn it from this).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VoiceState {
    pub on: bool,
    pub muted: bool,
    pub deaf: bool,
    pub sharing: bool,
    pub camera: bool,
}

/// The id `Event::VoiceState` and `Event::Speaking` use for ourselves.
pub const ME: &str = "me";

/// How a download of a shared file is going (by the file's message id).
#[derive(Clone, Debug, PartialEq)]
pub enum FileState {
    /// 0–100, and how fast it comes (bytes a second; 0 until known)
    Downloading { percent: u8, speed: u64 },
    /// saved here
    Done(std::path::PathBuf),
    Failed(String),
    /// stopped by us: can be downloaded again
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PeerChange {
    /// joined after us
    Joined,
    /// was already here when we joined
    Here,
    Connected,
    Failed,
    Left,
    /// an old connection to them (from before a server reconnect) was replaced by a new one
    Replaced,
    /// back on a new server id, on the same connection (nothing restarts)
    Kept,
    /// an old connection ended: removed without a word for now ("left" follows if they don't
    /// show up again on a new connection within a few seconds)
    Gone,
}

/// A decoded video frame, ready to show: RGBA, `width * height * 4` bytes.
pub type Frame = slint::SharedPixelBuffer<slint::Rgba8Pixel>;

/// `ShareStopped` reason when the picker was closed without picking anything.
pub const SHARE_CANCELLED: &str = "share cancelled";

/// The error from a share picker that was closed without picking anything.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("nothing was picked")
    }
}

impl std::error::Error for Cancelled {}

/// A screen or window that can be shared, as our own picker shows it (Windows: the system has
/// no share dialog of its own).
#[derive(Clone)]
pub struct Source {
    pub title: String,
    /// smaller text under the title: the app, the size
    pub detail: String,
    /// the app's icon, when it has one
    pub icon: Option<Frame>,
    pub screen: bool,
}

pub enum Event {
    /// general information ("[room] …" / "[media] …" lines in the terminal)
    Info(&'static str, String),
    /// something went wrong but the room goes on
    Problem(&'static str, String),
    Joined { label: String, name: String },
    Peer { id: String, name: String, change: PeerChange },
    Chat { msg: ChatMsg, mine: bool },
    /// someone is typing a message (sent every few seconds while they type)
    Typing { name: String },
    /// someone's profile picture (a JPEG data URL; "" = none), sent once when we connect
    Avatar { name: String, data: String },
    /// someone in the room told us their friend code
    PeerCode { name: String, code: String },
    /// a download of a shared file (`id`: its chat message) moved on
    File { id: String, state: FileState },
    /// someone's voice state changed (`id`: their key, or `ME`)
    VoiceState { id: String, name: String, state: VoiceState },
    /// someone started or stopped speaking (`id`: their key, or `ME`)
    Speaking { id: String, speaking: bool },
    /// someone's voice started arriving
    Hearing { name: String },
    /// someone's screen (or its audio) started arriving
    RemoteMedia { id: String, name: String, kind: String },
    RemoteStopped { id: String, name: String },
    /// they turned their camera off (`id`: their tile's, "<peer>/camera")
    RemoteCameraOff { id: String, name: String },
    /// our camera is on (its name), or went off (why)
    CameraOn { name: String },
    CameraOff { reason: String },
    /// a new picture from someone's screen (only when the frontend `wants_media`)
    Frame { id: String, frame: Frame },
    /// our own share: started (with a description) or stopped (with the reason)
    Sharing { description: String },
    ShareStopped { reason: String },
    /// what our share's audio is doing ("sending audio from: …")
    Audio(String),
    /// which app's sound goes with the share? (when the picker couldn't tell)
    #[cfg_attr(target_os = "windows", allow(dead_code))] // Windows knows what was picked
    AskAudioApp { apps: Vec<String>, reply: oneshot::Sender<Option<String>> },
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))] // only Windows has its own picker
    /// what to share? (our own picker; the answer is an index into `sources`, None = cancelled)
    PickSource { sources: Vec<Source>, reply: oneshot::Sender<Option<usize>> },
    /// the room is over: we left, or the server connection dropped
    Closed { reason: String },
    /// the end of a `Command::Resync`: everything as it is now has been told again
    Resynced,
    /// A GIF shared in chat, downloaded by itself to play there (not into Downloads).
    Preview { id: String, path: std::path::PathBuf },
    /// Phone microphone security code generated ("" = disabled)
    PhoneMicCode { code: String },
    /// A phone peer bound as our microphone ("" = unbound)
    PhoneMicBound { name: String },
    /// Hide/show a peer that is bound as someone's phone microphone
    PeerMicHidden { id: String, hidden: bool },
}

/// The window or the terminal.
pub trait Frontend: Send + Sync + 'static {
    fn event(&self, event: Event);
    /// Decode incoming screens into `Event::Frame`s and play their sound? (the terminal shows
    /// neither, so it doesn't)
    fn wants_media(&self) -> bool {
        false
    }
}

/// What the person asks the room to do.
#[derive(Debug)]
pub enum Command {
    /// send a message (answering another one, or not)
    Chat { text: String, reply: Option<Reply> },
    /// (the terminal's /reply, for tests) answer the last message someone else sent
    ReplyLast(String),
    /// turn our camera on (this one, by name; "" = the first) or off
    CameraOn(String),
    CameraOff,
    /// we're typing a message (the window sends this at most every few seconds)
    Typing,
    /// our profile picture changed (a JPEG data URL; "" = none): everyone gets it
    Avatar(String),
    /// share a file with the room (it's offered in the chat)
    SendFile(std::path::PathBuf),
    /// download the file in this chat message / stop downloading it
    GetFile(String),
    CancelFile(String),
    /// voice: talk with the room / stop; mic off; hear nobody
    JoinVoice,
    /// how loud someone's voice plays: a factor, 1 = as it comes, up to 3
    VoiceVolume { id: String, gain: f64 },
    LeaveVoice,
    Mute(bool),
    Deafen(bool),
    /// generate a 6-character security code so a phone in the room can pair as our mic
    EnablePhoneMic,
    /// cancel pairing or disconnect the bound phone microphone
    DisablePhoneMic,
    Share,
    /// share something else, without stopping
    Switch,
    Stop,
    Leave,
    /// someone's sound: volume 0.0–2.0 (1 is 100%), muted
    Volume { id: String, volume: f64, muted: bool },
    /// the microphone and stream settings changed (a running mic switches at once; the stream
    /// settings apply to the next share or switch)
    Settings(MediaSettings),
    /// tests (the terminal's /rebuild NAME): act as if our connection to them failed
    Rebuild(String),
    /// tell everything again as it is now: who's here, voices, pictures, screens, the chat (the
    /// window came back to this room after showing another one while it went on), then `Resynced`
    Resync,
}

/// The settings menu's audio and stream choices.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaSettings {
    /// the microphone, by its name; empty: the system's default
    pub mic: String,
    pub noise_suppression: bool,
    /// keep the microphone's volume even (quiet voices louder, loud ones softer)
    pub auto_gain: bool,
    /// our own voice's volume: percent, 0–200
    pub mic_volume: u32,
    /// send the microphone only while the push-to-talk key is held
    pub push_to_talk: bool,
    /// otherwise: only when louder than this (percent of the meter, 0: always)
    pub sensitivity: u32,
    /// the stream's height at most (scaled down, never up); 0: as captured
    pub max_height: u32,
    pub fps: u32,
}

impl Default for MediaSettings {
    fn default() -> Self {
        MediaSettings {
            mic: String::new(),
            noise_suppression: true,
            auto_gain: true,
            mic_volume: 100,
            push_to_talk: false,
            sensitivity: 0,
            max_height: 0,
            fps: 60,
        }
    }
}

impl MediaSettings {
    pub fn voice_changed(&self, other: &MediaSettings) -> bool {
        (&self.mic, self.noise_suppression, self.auto_gain) != (&other.mic, other.noise_suppression, other.auto_gain)
    }

    /// The stream's bitrate for these settings: what the picture needs (screen content at 60 fps:
    /// 12 Mbps for 1440p and up, less for smaller pictures and fewer frames).
    pub fn bitrate_kbps(&self) -> u32 {
        let full = match self.max_height {
            1..=720 => 5_000,
            721..=1080 => 8_000,
            _ => 12_000,
        };
        if self.fps < 60 { full * 6 / 10 } else { full }
    }
}

pub fn hhmm(ts_ms: i64) -> String {
    gstreamer::DateTime::from_unix_epoch_local_time(ts_ms / 1000)
        .ok()
        .and_then(|d| Some(format!("{:02}:{:02}", d.hour()?, d.minute()?)))
        .unwrap_or_else(|| "--:--".into())
}

/// The terminal: one line per event, as `hotaru join` has always printed them.
#[derive(Default)]
pub struct Terminal {
    /// the question waiting for the next line typed (gets that line)
    pending_answer: Mutex<Option<Box<dyn FnOnce(&str) + Send>>>,
}

impl Terminal {
    /// If a question is waiting, this line answers it (returns true).
    pub fn answer(&self, line: &str) -> bool {
        let Some(answer) = self.pending_answer.lock().unwrap().take() else { return false };
        answer(line);
        true
    }

    /// List the choices, numbered from 1; the next line typed picks one (`answer(index)` is
    /// sent back), anything else sends None.
    fn ask<T: Send + 'static>(
        &self,
        question: &str,
        choices: &[String],
        none: &str,
        reply: oneshot::Sender<Option<T>>,
        answer: impl FnOnce(usize) -> Option<T> + Send + 'static,
    ) {
        println!("[media] {question}");
        for (i, c) in choices.iter().enumerate() {
            println!("  {}) {c}", i + 1);
        }
        println!("  Enter) {none}");
        let _ = std::io::stdout().flush();
        let count = choices.len();
        let none = none.to_string();
        *self.pending_answer.lock().unwrap() = Some(Box::new(move |line: &str| {
            let choice = line.trim().parse::<usize>().ok().and_then(|n| n.checked_sub(1)).filter(|&i| i < count).and_then(answer);
            if choice.is_none() {
                println!("[media] {none}");
            }
            let _ = reply.send(choice);
        }));
    }
}

impl Frontend for Terminal {
    fn event(&self, event: Event) {
        match event {
            Event::Info(topic, text) => println!("[{topic}] {text}"),
            Event::Problem(topic, text) => eprintln!("[{topic}] {text}"),
            Event::Joined { label, name, .. } => {
                let label = if label.is_empty() { "room".to_string() } else { label };
                println!("[room] joined \"{label}\" as {name} (end-to-end encrypted)");
                println!("[room] type to chat · /share your screen · /switch to something else · /stop · /quit");
            }
            Event::Peer { name, change, .. } => match change {
                PeerChange::Joined => println!("[peer] {name} joined"),
                PeerChange::Here => println!("[peer] {name} is here"),
                PeerChange::Connected => println!("[peer] connected to {name}"),
                PeerChange::Failed => println!("[peer] connection to {name} failed"),
                PeerChange::Left => println!("[peer] {name} left"),
                PeerChange::Replaced => println!("[peer] {name}: reconnected"),
                PeerChange::Kept => println!("[peer] {name}: still connected"),
                PeerChange::Gone => {}
            },
            Event::Chat { msg, mine } => match &msg.file {
                Some(f) => println!(
                    "[file] {} {}: {} ({}) — /get {}",
                    hhmm(msg.ts),
                    msg.name,
                    f.name,
                    crate::files::human_size(f.size),
                    msg.id
                ),
                None if !mine => match &msg.reply {
                    Some(r) => println!("[chat] {} {} ↪ {} \"{}\": {}", hhmm(msg.ts), msg.name, r.name, r.text, msg.text),
                    None => println!("[chat] {} {}: {}", hhmm(msg.ts), msg.name, msg.text),
                },
                None => {}
            },
            Event::Typing { name } => println!("[chat] {name} is typing"),
            Event::Avatar { name, data } => println!("[peer] {name}'s picture: {} bytes", data.len()),
            Event::PeerCode { name, code } => println!("[peer] {name}'s friend code: {code}"),
            Event::VoiceState { id, name, state } => {
                let who = if id == ME { "you".to_string() } else { name };
                let how = match (state.on, state.deaf, state.muted) {
                    (false, _, _) => "not in voice",
                    (true, true, _) => "in voice, deafened",
                    (true, false, true) => "in voice, muted",
                    (true, false, false) => "in voice",
                };
                println!("[voice] {who}: {how}");
            }
            Event::Speaking { id, speaking } => {
                if std::env::var_os("HOTARU_DEBUG").is_some() || std::env::var_os("HOTARU_SHOW_SPEAKING").is_some() {
                    println!("[voice] {id} {}", if speaking { "speaking" } else { "quiet" });
                }
            }
            Event::Hearing { name } => println!("[voice] hearing {name}"),
            Event::File { id, state } => match state {
                FileState::Downloading { .. } => {}
                FileState::Done(path) => println!("[file] {id}: saved to {}", path.display()),
                FileState::Failed(why) => println!("[file] {id}: failed: {why}"),
                FileState::Cancelled => println!("[file] {id}: cancelled"),
            },
            Event::Preview { id, path } => println!("[file] {id}: preview at {}", path.display()),
            Event::RemoteMedia { name, kind, .. } => println!("[media] receiving {kind} from {name}"),
            Event::RemoteStopped { name, .. } => println!("[media] {name} stopped sharing"),
            Event::RemoteCameraOff { name, .. } => println!("[media] {name} turned their camera off"),
            Event::CameraOn { name } => println!("[media] camera on: {name}"),
            Event::CameraOff { reason } => println!("[media] camera off: {reason}"),
            Event::Frame { .. } => {}
            Event::Sharing { description } => println!("[media] sharing your screen ({description})"),
            Event::ShareStopped { reason } => println!("[media] {reason}"),
            Event::Audio(text) => println!("[media] {text}"),
            Event::AskAudioApp { apps, reply } => {
                self.ask("which app's sound goes with it?", &apps.clone(), "no audio", reply, move |i| apps.get(i).cloned());
            }
            Event::PickSource { sources, reply } => {
                let choices: Vec<String> = sources
                    .iter()
                    .map(|s| if s.detail.is_empty() { s.title.clone() } else { format!("{}  ({})", s.title, s.detail) })
                    .collect();
                self.ask("share what?", &choices, "cancelled", reply, Some);
            }
            Event::Closed { reason } => println!("[room] {reason}"),
            Event::Resynced => println!("[room] told again"),
            Event::PhoneMicCode { .. } | Event::PhoneMicBound { .. } | Event::PeerMicHidden { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_questions_take_the_next_line() {
        let t = Terminal::default();
        let (reply, answer) = oneshot::channel();
        t.event(Event::AskAudioApp { apps: vec!["Firefox".into(), "Steam".into()], reply });
        assert!(t.answer("2"));
        assert_eq!(answer.blocking_recv().unwrap(), Some("Steam".into()));
        assert!(!t.answer("chat again")); // nothing waiting anymore

        let (reply, answer) = oneshot::channel();
        let source = |title: &str| Source { title: title.into(), detail: String::new(), icon: None, screen: false };
        t.event(Event::PickSource { sources: vec![source("Screen 1"), source("Notepad")], reply });
        assert!(t.answer("3")); // not in the list
        assert_eq!(answer.blocking_recv().unwrap(), None);
    }
}
