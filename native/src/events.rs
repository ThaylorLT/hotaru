//! What the room tells whoever shows it (the terminal or the window), and what they can ask of
//! it. The room code (room.rs, share.rs) never prints: it sends `Event`s to a `Frontend`.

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
    /// an old connection ended: removed without a word for now ("left" follows if they don't
    /// show up again on a new connection within a few seconds)
    Gone,
}

/// A decoded video frame, ready to show: RGBA, `width * height * 4` bytes.
pub type Frame = slint::SharedPixelBuffer<slint::Rgba8Pixel>;

pub enum Event {
    /// general information ("[room] …" / "[media] …" lines in the terminal)
    Info(&'static str, String),
    /// something went wrong but the room goes on
    Problem(&'static str, String),
    Joined { label: String, name: String },
    Peer { id: String, name: String, change: PeerChange },
    Chat { msg: ChatMsg, mine: bool },
    /// someone's screen (or its audio) started arriving
    RemoteMedia { id: String, name: String, kind: String },
    RemoteStopped { id: String, name: String },
    /// a new picture from someone's screen (only when the frontend `wants_media`)
    Frame { id: String, frame: Frame },
    /// our own share: started (with a description) or stopped (with the reason)
    Sharing { description: String },
    ShareStopped { reason: String },
    /// what our share's audio is doing ("sending audio from: …")
    Audio(String),
    /// which app's sound goes with the share? (when the picker couldn't tell)
    AskAudioApp { apps: Vec<String>, reply: oneshot::Sender<Option<String>> },
    /// the room is over: we left, or the server connection dropped
    Closed { reason: String },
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
    Chat(String),
    Share,
    Stop,
    Leave,
    /// someone's sound: volume 0.0–1.0, muted
    Volume { id: String, volume: f64, muted: bool },
}

pub fn hhmm(ts_ms: i64) -> String {
    gstreamer::DateTime::from_unix_epoch_local_time(ts_ms / 1000)
        .ok()
        .and_then(|d| Some(format!("{:02}:{:02}", d.hour()?, d.minute()?)))
        .unwrap_or_else(|| "--:--".into())
}

/// The terminal: one line per event, as `telinha join` has always printed them.
#[derive(Default)]
pub struct Terminal {
    /// the audio question waiting for the next line typed
    pending_answer: Mutex<Option<(Vec<String>, oneshot::Sender<Option<String>>)>>,
}

impl Terminal {
    /// If a question is waiting, this line answers it (returns true).
    pub fn answer(&self, line: &str) -> bool {
        let Some((apps, reply)) = self.pending_answer.lock().unwrap().take() else { return false };
        let choice = line.trim().parse::<usize>().ok().and_then(|n| apps.get(n.checked_sub(1)?).cloned());
        if choice.is_none() {
            println!("[media] no audio");
        }
        let _ = reply.send(choice);
        true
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
                println!("[room] type to chat · /share your screen · /stop · /quit");
            }
            Event::Peer { name, change, .. } => match change {
                PeerChange::Joined => println!("[peer] {name} joined"),
                PeerChange::Here => println!("[peer] {name} is here"),
                PeerChange::Connected => println!("[peer] connected to {name}"),
                PeerChange::Failed => println!("[peer] connection to {name} failed"),
                PeerChange::Left => println!("[peer] {name} left"),
                PeerChange::Replaced => println!("[peer] {name}: reconnected"),
                PeerChange::Gone => {}
            },
            Event::Chat { msg, mine } => {
                if !mine {
                    println!("[chat] {} {}: {}", hhmm(msg.ts), msg.name, msg.text);
                }
            }
            Event::RemoteMedia { name, kind, .. } => println!("[media] receiving {kind} from {name}"),
            Event::RemoteStopped { name, .. } => println!("[media] {name} stopped sharing"),
            Event::Frame { .. } => {}
            Event::Sharing { description } => println!("[media] sharing your screen ({description})"),
            Event::ShareStopped { reason } => println!("[media] {reason}"),
            Event::Audio(text) => println!("[media] {text}"),
            Event::AskAudioApp { apps, reply } => {
                println!("[media] which app's sound goes with it?");
                for (i, a) in apps.iter().enumerate() {
                    println!("  {}) {a}", i + 1);
                }
                println!("  Enter) none");
                let _ = std::io::stdout().flush();
                *self.pending_answer.lock().unwrap() = Some((apps, reply));
            }
            Event::Closed { reason } => println!("[room] {reason}"),
        }
    }
}
