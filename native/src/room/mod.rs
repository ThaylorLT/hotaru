//! A Hotaru room, for the native app: connection, chat, screens (shown by the window or the
//! terminal through events.rs: nothing here prints).
//!
//! Speaks PROTOCOL.md, exactly like the website: encrypted signaling through the server's
//! WebSocket, one webrtcbin per person, the "chat" data channel, the newcomer makes the first
//! offer, and the peer with the higher id is "polite" when offers collide.
//!
//! Here: the room's state (`App`, `Peer`), joining, the server connection, rebuilding a broken
//! connection, and leaving. The rest, one file each: signaling.rs (offers and answers),
//! connection.rs (one person's webrtcbin), media.rs (sharing our screen), sdp.rs, chat.rs,
//! voice.rs, transfer.rs (files).
//!
//!   hotaru join "https://…onrender.com/#room.secret" --name Lucas
//! In the terminal: type a line + Enter to chat, /share to share your screen, /switch to share
//! something else, /stop to stop, /quit to leave. HOTARU_DEBUG=1 logs negotiation,
//! HOTARU_DEBUG=sdp also prints every SDP.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use gst::prelude::*;
use gst_webrtc::{
    WebRTCDataChannel, WebRTCPeerConnectionState, WebRTCRTPTransceiver, WebRTCRTPTransceiverDirection, WebRTCSDPType,
    WebRTCSessionDescription, WebRTCSignalingState,
};
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_sdp as gst_sdp;
use gstreamer_webrtc as gst_webrtc;
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::crypto::Room;
use crate::events::{ChatMsg, Command, Event, FileState, Frontend, MediaSettings, PeerChange, Terminal, VoiceState};
use crate::share::picker;
use crate::share::{Inputs, Share};
use crate::util::now_ms;

mod camera;
mod chat;
mod connection;
pub mod history;
mod media;
mod sdp;
mod signaling;
mod transfer;
mod voice;

use camera::*;
use chat::*;
use connection::*;
use history::{keep_saved, load as load_history, save as save_history};
use media::*;
use sdp::*;
use signaling::*;
use transfer::*;
use voice::*;

pub const USAGE: &str = "join <room link> [--name NAME] [--bitrate KBPS]";

/// Messages kept per room (in memory, on disk, and sent to newcomers).
const MAX_HISTORY: usize = 500;

pub struct Options {
    pub link: String,
    pub name: String,
    /// --bitrate; otherwise it follows the stream settings (MediaSettings::bitrate_kbps)
    pub bitrate_kbps: Option<u32>,
    pub media: MediaSettings,
    /// where rooms' chat history is saved (history.rs); None: not saved (the terminal, unless
    /// HOTARU_HISTORY says where)
    pub history: Option<std::path::PathBuf>,
    /// our friend code, told to the others in the room ("": none)
    pub friend_code: String,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Options> {
    let mut link = None;
    let mut name = crate::util::user_name().unwrap_or_else(|| "anon".into());
    let mut bitrate_kbps = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--name" => name = args.next().context("--name needs a value")?,
            "--bitrate" => bitrate_kbps = Some(args.next().context("--bitrate needs a value")?.parse().context("--bitrate is in kbps, e.g. 12000")?),
            other if link.is_none() && !other.starts_with("--") => link = Some(other.to_string()),
            other => bail!("unknown option {other}\nusage: hotaru {USAGE}"),
        }
    }
    let name = truncate(name.trim(), 32);
    let name = if name.is_empty() { "anon".into() } else { name };
    let history = std::env::var_os("HOTARU_HISTORY").map(std::path::PathBuf::from);
    Ok(Options { link: link.context(format!("usage: hotaru {USAGE}"))?, name, bitrate_kbps, media: MediaSettings::default(), history, friend_code: String::new() })
}

/// HOTARU_DEBUG=1 prints every negotiation step.
fn debug(msg: impl AsRef<str>) {
    static ON: OnceLock<bool> = OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("HOTARU_DEBUG").is_some()) {
        eprintln!("[debug] {}", msg.as_ref());
    }
}

/// HOTARU_DEBUG=sdp also prints every SDP in full.
fn debug_sdp() -> bool {
    std::env::var("HOTARU_DEBUG").is_ok_and(|v| v == "sdp")
}

/// A promise reply that carries an "error" field means the operation failed.
fn promise_error(reply: &Result<Option<&gst::StructureRef>, gst::PromiseError>) -> Option<String> {
    match reply {
        Ok(Some(s)) => s.get::<glib_error::Error>("error").ok().map(|e| e.to_string()),
        Ok(None) => None,
        Err(e) => Some(format!("{e:?}")),
    }
}
mod glib_error {
    pub use gstreamer::glib::Error;
}

pub fn truncate(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// Shared by the WebSocket task, the keyboard task and GStreamer's callback threads.
struct App {
    room: Room,
    name: String,
    /// our id from the server; a new one after each reconnect
    my_id: Mutex<String>,
    /// counts server connections: peers are known to the window as "<session>-<id>", since ids
    /// start over when the server restarts
    session: AtomicU32,
    /// who we are across reconnects (PROTOCOL.md: hello.cid)
    cid: String,
    /// connections from before the server connection dropped: still working (video, sound,
    /// chat), but nothing can be renegotiated on them. Replaced when the same person shows up
    /// again (same cid), dropped when they close.
    orphans: Mutex<Vec<Arc<Peer>>>,
    /// old connections that ended in the last few seconds, by cid: (key, name). The other side
    /// may drop it first, when our hello reaches them, just before their own hello reaches us.
    gone: Mutex<HashMap<String, (String, String)>>,
    /// JSON text frames for the server, written in order by one task
    out: mpsc::UnboundedSender<String>,
    peers: Mutex<HashMap<String, Arc<Peer>>>,
    /// people the server told us about whose hello hasn't come yet: (we're the newcomer, they're
    /// new). Their connection is made once it does: it may be one we keep (see `adopt`).
    pending: Mutex<HashMap<String, (bool, bool)>>,
    /// connections rebuilt so far (their keys get the count)
    rebuilds: AtomicU64,
    chat: Mutex<Chat>,
    /// this room's saved chat history (history.rs)
    history: Option<std::path::PathBuf>,
    /// files we share and download (files.rs)
    files: crate::files::Files,
    /// our microphone while we're in voice, and our voice state (voice.rs, PROTOCOL.md: Voice)
    voice: Mutex<Option<crate::voice::Voice>>,
    voice_state: Mutex<VoiceState>,
    /// phone-as-microphone pairing: active 6-char security code, failed attempts, bound phone cid, and other peers' bound mics
    phone_mic_code: Mutex<Option<String>>,
    phone_mic_attempts: AtomicU32,
    phone_mic_cid: Mutex<Option<String>>,
    mic_owners: Mutex<HashMap<String, String>>,
    /// our profile picture (PROTOCOL.md: Avatar), a JPEG data URL; "" = none
    avatar: Mutex<String>,
    /// our friend code (friends.rs; PROTOCOL.md: Id), so others can add us; "" = none (terminal)
    friend_code: String,
    /// the stream our voice is in: "hotaru-voice-…", which tells others it's voice
    voice_msid: String,
    ice: Ice,
    /// our screen, while we're sharing it
    share: Mutex<Option<Share>>,
    /// our camera, while it's on (PROTOCOL.md: Camera), and its stream's id
    camera: Mutex<Option<crate::share::camera::Camera>>,
    camera_msid: String,
    bitrate_kbps: Option<u32>,
    /// the settings menu's microphone and stream choices
    media: Mutex<MediaSettings>,
    /// the "stream" our video belongs to (browsers group tracks by it: one tile)
    msid: String,
    runtime: tokio::runtime::Handle,
    /// the window or the terminal
    ui: Arc<dyn Frontend>,
}

impl App {
    fn say(&self, topic: &'static str, text: impl Into<String>) {
        self.ui.event(Event::Info(topic, text.into()));
    }
    fn problem(&self, topic: &'static str, text: impl Into<String>) {
        self.ui.event(Event::Problem(topic, text.into()));
    }

    fn my_id(&self) -> String {
        self.my_id.lock().unwrap().clone()
    }

    /// Encrypt a payload for one peer and queue it for the server.
    fn signal(&self, to: &Peer, payload: Value) {
        if to.orphan.load(Ordering::SeqCst) {
            return; // the server doesn't know that id any more (ids start over after a restart)
        }
        self.signal_id(&to.id(), payload);
    }

    fn signal_id(&self, to: &str, payload: Value) {
        let sealed = self.room.seal(payload.to_string().as_bytes(), &self.my_id(), to);
        let _ = self.out.send(json!({ "type": "signal", "to": to, "data": sealed }).to_string());
    }

    /// By server id, in the current server session.
    fn peer(&self, id: &str) -> Option<Arc<Peer>> {
        self.peers.lock().unwrap().get(id).cloned()
    }

    /// By the window's key, including connections from before a reconnect.
    fn peer_by_key(&self, key: &str) -> Option<Arc<Peer>> {
        let current = self.peers.lock().unwrap().values().find(|p| p.key == key).cloned();
        current.or_else(|| self.orphans.lock().unwrap().iter().find(|p| p.key == key).cloned())
    }

    fn all_peers(&self) -> Vec<Arc<Peer>> {
        let mut all: Vec<_> = self.peers.lock().unwrap().values().cloned().collect();
        all.extend(self.orphans.lock().unwrap().iter().cloned());
        all
    }
}

/// Our side of the offer/answer exchange with one peer. Decided under one lock, and not from
/// webrtcbin's signaling state: webrtcbin applies descriptions in the background, so its state
/// lags behind what we've already started or sent (we send our answer before it's applied, and
/// their next offer can arrive before that). Reading the state there made us drop offers for good,
/// or send an offer while taking theirs, so both sides got an answer they couldn't use.
#[derive(Default)]
struct Nego {
    /// our offer is being created
    creating: bool,
    /// our offer is out and its answer hasn't come yet
    outstanding: bool,
    /// +1 each time we take an offer of theirs: an offer of ours created before that is stale
    generation: u64,
    /// their offer, set aside because ours was on its way (impolite: they take ours instead).
    /// Taken after all if ours doesn't go out.
    set_aside: Option<Value>,
    /// something asked for an offer while we were busy: make it once the exchange is done
    /// (webrtcbin, like the spec, doesn't say "negotiation needed" again while it still is)
    wanted: bool,
}

/// One person in the room and our WebRTC connection to them.
struct Peer {
    /// the server's id for them (only meaningful in the session they were made in; a kept
    /// connection gets their new one, see `adopt`)
    id: Mutex<String>,
    /// "<session>-<id>": unique for the whole run, what the window and the share use
    key: String,
    /// from before a server reconnect (see `App::orphans`)
    orphan: AtomicBool,
    /// given up on (it failed): a fresh connection to them is on its way (`rebuild`)
    retired: AtomicBool,
    /// they rebuild a failed connection with us (their hello says "reconnect": true)
    can_rebuild: AtomicBool,
    /// when it was made: a second "reconnect" for the same trouble isn't acted on
    made: Instant,
    /// who they are across reconnects (their hello.cid)
    cid: Mutex<String>,
    /// perfect negotiation: on colliding offers, the polite side takes its own back. webrtcbin
    /// can't (it refuses every rollback, still in GStreamer main as of 2026-11), so we're never
    /// polite towards browsers: our hello says "rollback": false and they become the polite one.
    /// Between two native apps the website's rule applies (higher id is polite).
    polite: AtomicBool,
    pipeline: gst::Pipeline,
    webrtc: gst::Element,
    name: Mutex<String>,
    /// joined after us: announce "X joined" once their encrypted hello arrives
    is_new: AtomicBool,
    nego: Mutex<Nego>,
    /// PROTOCOL.md: the newcomer offers first (once its chat channel exists); everyone else only
    /// offers after answering that first offer. webrtcbin also fires "negotiation needed" as soon
    /// as it starts, with nothing to negotiate: those calls are ignored until this is set.
    can_offer: AtomicBool,
    /// we ended up as the DTLS server (they answered our first offer with a=setup:active).
    /// webrtcbin forgets this on renegotiation: its answers always say a=setup:active and its
    /// offers repeat the setup of the last SDP it generated, so either can flip the role of a
    /// connection that's already up. Browsers reject that ("Failed to set SSL role"), so
    /// `keep_dtls_role` corrects our SDP. Upstream bug, still in GStreamer main (2026-11).
    dtls_server: AtomicBool,
    dc: Mutex<Option<WebRTCDataChannel>>,
    /// our screen and its audio going to them (kept after /stop, so sharing again reuses it)
    media: Mutex<Option<MediaOut>>,
    /// our inputs waiting for their first data: offers wait for them, so webrtcbin can describe
    /// the stream properly (e.g. the H.264 details come with the first frame)
    media_waiting: AtomicU32,
    /// payload types seen in either side's SDP: number → "H264/90000 packetization-mode=1;…"
    payload_types: Mutex<HashMap<u32, String>>,
    /// what we show/play of theirs, by kind ("video", "audio")
    branches: Mutex<HashMap<String, crate::incoming::Branch>>,
    /// their sound: volume 0.0–2.0 (1 is 100%) and muted, set from the window; and where it applies
    volume: Mutex<(f64, bool)>,
    volume_element: Mutex<Option<gst::Element>>,
    /// our voice going to them (kept after leaving voice, like `media`)
    voice_out: Mutex<Option<(gst_app::AppSrc, WebRTCRTPTransceiver)>>,
    /// our camera going to them
    camera_out: Mutex<Option<(gst_app::AppSrc, WebRTCRTPTransceiver)>>,
    /// their voice: its volume element (muted while we're deafened), and their voice state
    voice_in: Mutex<Option<gst::Element>>,
    voice_state: Mutex<Option<VoiceState>>,
    /// their profile picture, as they last sent it
    avatar: Mutex<String>,
    /// their friend code, as they told us ("" until they do)
    code: Mutex<String>,
    /// how loud we play their voice (Command::VoiceVolume)
    voice_gain: Mutex<f64>,
}

struct MediaOut {
    inputs: Inputs,
    transceivers: [WebRTCRTPTransceiver; 2],
}

impl Peer {
    fn id(&self) -> String {
        self.id.lock().unwrap().clone()
    }

    fn name(&self) -> String {
        self.name.lock().unwrap().clone()
    }
    fn signaling_state(&self) -> WebRTCSignalingState {
        self.webrtc.property("signaling-state")
    }
}

/// WebRTC in GStreamer is spread over several plugins; say exactly what's missing up front.
fn check_plugins() -> Result<()> {
    let needed = [
        ("webrtcbin", "gst-plugins-bad"),
        ("nicesrc", "libnice"), // ICE: finding a route between the two computers
        ("dtlssrtpenc", "gst-plugins-bad"),
        ("srtpenc", "gst-plugins-bad"),
        ("sctpenc", "gst-plugins-bad"), // data channels (chat)
    ];
    let missing: Vec<_> = needed.iter().filter(|(e, _)| gst::ElementFactory::find(e).is_none()).collect();
    if !missing.is_empty() {
        let mut pkgs: Vec<_> = missing.iter().map(|(_, p)| *p).collect();
        pkgs.dedup();
        bail!(
            "missing GStreamer WebRTC pieces: {}\ninstall them with: sudo pacman -S --needed {}",
            missing.iter().map(|(e, _)| *e).collect::<Vec<_>>().join(", "),
            pkgs.join(" ")
        );
    }
    Ok(())
}

/// `hotaru join LINK`: the room in the terminal. Lines typed are chat, or /share, /stop, /quit.
pub async fn join(args: impl Iterator<Item = String>) -> Result<()> {
    let opts = parse_args(args)?;
    let terminal = Arc::new(Terminal::default());
    let (commands, rx) = mpsc::unbounded_channel();
    let keyboard = terminal.clone();
    let mut media = opts.media.clone();
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if keyboard.answer(&line) {
                continue; // that was the answer to "which app's sound?"
            }
            let command = match line.trim() {
                "/quit" => Command::Leave,
                "/share" => Command::Share,
                "/switch" => Command::Switch,
                "/stop" => Command::Stop,
                "/camera" => Command::CameraOn(String::new()),
                "/camera off" => Command::CameraOff,
                "" => continue,
                "/voice" => Command::JoinVoice,
                "/typing" => Command::Typing, // (for tests: the window sends it while you type)
                cmd if cmd.starts_with("/avatar") => Command::Avatar(cmd[7..].trim().into()), // (tests)
                "/leavevoice" => Command::LeaveVoice,
                "/resync" => Command::Resync,
                "/mute" => Command::Mute(true),
                "/unmute" => Command::Mute(false),
                "/deaf" => Command::Deafen(true),
                "/undeaf" => Command::Deafen(false),
                // push-to-talk's key, held and let go (the window: ptt.rs)
                "/talk" | "/talk on" => {
                    crate::voice::set_talking(true);
                    continue;
                }
                "/talk off" => {
                    crate::voice::set_talking(false);
                    continue;
                }
                cmd if cmd.starts_with("/send ") => Command::SendFile(cmd[6..].trim().into()),
                cmd if cmd.starts_with("/get ") => Command::GetFile(cmd[5..].trim().into()),
                cmd if cmd.starts_with("/rebuild ") => Command::Rebuild(cmd[9..].trim().into()),
                cmd if cmd.starts_with("/set ") => match set(&mut media, cmd[5..].trim()) {
                    Ok(()) => Command::Settings(media.clone()),
                    Err(e) => {
                        println!("[room] {e} (/set mic NAME|default, /set noise on|off, /set gain on|off, /set volume 0-200, /set ptt on|off, /set sensitivity 0-100, /set height N|0, /set fps N)");
                        continue;
                    }
                },
                cmd if cmd.starts_with('/') && !cmd.contains(' ') => {
                    println!("[room] commands: /share, /switch, /stop, /send FILE, /get ID, /voice, /mute, /unmute, /deaf, /undeaf, /talk [off], /leavevoice, /set, /quit");
                    continue;
                }
                // (tests) answer the last message someone else sent
                cmd if cmd.starts_with("/reply ") => Command::ReplyLast(cmd[7..].trim().into()),
                text => Command::Chat { text: text.to_string(), reply: None },
            };
            let leaving = matches!(command, Command::Leave);
            if commands.send(command).is_err() || leaving {
                break;
            }
        }
        let _ = commands.send(Command::Leave); // stdin closed
    });
    let result = run(opts, terminal, rx).await;
    // the keyboard task is still waiting on stdin: end the process instead of waiting for it
    if let Err(e) = result {
        eprintln!("Error: {e:#}");
        std::process::exit(1);
    }
    std::process::exit(0);
}

/// Be in the room until `Command::Leave` or the server goes away.
pub async fn run(opts: Options, ui: Arc<dyn Frontend>, mut commands: mpsc::UnboundedReceiver<Command>) -> Result<()> {
    check_plugins()?;
    let room = Room::from_link(&opts.link)?;
    let room_id = room.room_id.clone();
    let ice = fetch_ice(&room.origin, ui.as_ref()).await;

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let app = Arc::new(App {
        room,
        name: opts.name,
        my_id: Mutex::default(),
        session: AtomicU32::new(0),
        cid: uuid::Uuid::new_v4().simple().to_string(),
        orphans: Mutex::default(),
        pending: Mutex::default(),
        rebuilds: AtomicU64::new(0),
        gone: Mutex::default(),
        out: out_tx.clone(),
        peers: Mutex::default(),
        chat: Mutex::default(),
        history: opts.history.as_ref().map(|dir| history::file(dir, &room_id)),
        ice,
        share: Mutex::default(),
        camera: Mutex::default(),
        camera_msid: format!("hotaru-camera-{}", uuid::Uuid::new_v4()),
        bitrate_kbps: opts.bitrate_kbps,
        media: Mutex::new(opts.media.clone()),
        msid: format!("hotaru-{}", uuid::Uuid::new_v4()),
        files: Default::default(),
        voice: Mutex::new(None),
        voice_state: Mutex::default(),
        phone_mic_code: Mutex::new(None),
        phone_mic_attempts: AtomicU32::new(0),
        phone_mic_cid: Mutex::new(None),
        mic_owners: Mutex::default(),
        avatar: Mutex::default(),
        friend_code: opts.friend_code.clone(),
        voice_msid: format!("hotaru-voice-{}", uuid::Uuid::new_v4()),
        runtime: tokio::runtime::Handle::current(),
        ui,
    });

    // this room's chat from before (saved on our disk), and kept saved from now on
    load_history(&app);
    keep_saved(&app);

    // what the person asks for; sharing waits for the screen picker, so it gets its own task
    let (leave_tx, mut leave_rx) = mpsc::unbounded_channel::<()>();
    let worker = app.clone();
    let command_task = tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            match command {
                Command::Chat { text, reply } => send_chat(&worker, &text, reply),
                Command::ReplyLast(text) => {
                    let last = worker.chat.lock().unwrap().log.iter().rev().find(|m| m.name != worker.name).cloned();
                    let reply = last.map(|m| crate::events::Reply { id: m.id, name: m.name, text: m.text });
                    send_chat(&worker, &text, reply);
                }
                Command::Typing => broadcast(&worker, &json!({ "type": "typing" }).to_string()),
                Command::Avatar(data) => {
                    let data = if valid_avatar(&data) { data } else { String::new() };
                    *worker.avatar.lock().unwrap() = data.clone();
                    broadcast(&worker, &avatar_json(&data));
                }
                Command::SendFile(path) => send_file(&worker, &path),
                Command::GetFile(id) => get_file(&worker, &id, false),
                Command::CancelFile(id) => cancel_file(&worker, &id),
                Command::JoinVoice => join_voice(&worker),
                Command::VoiceVolume { id, gain } => {
                    if let Some(peer) = worker.peer_by_key(&id) {
                        let gain = gain.clamp(0.0, 10.0); // up to +20 dB
                        *peer.voice_gain.lock().unwrap() = gain;
                        if let Some(volume) = peer.voice_in.lock().unwrap().as_ref() {
                            volume.set_property("volume", gain);
                        }
                        let owner_cid = peer.cid.lock().unwrap().clone();
                        if !owner_cid.is_empty() {
                            let bound_cids: Vec<String> = worker
                                .mic_owners
                                .lock()
                                .unwrap()
                                .iter()
                                .filter(|(_, owner)| *owner == &owner_cid)
                                .map(|(mcid, _)| mcid.clone())
                                .collect();
                            for mcid in bound_cids {
                                for p in worker.all_peers() {
                                    if *p.cid.lock().unwrap() == mcid {
                                        *p.voice_gain.lock().unwrap() = gain;
                                        if let Some(volume) = p.voice_in.lock().unwrap().as_ref() {
                                            volume.set_property("volume", gain);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Command::LeaveVoice => leave_voice(&worker),
                Command::Mute(muted) => set_voice(&worker, |v| {
                    v.muted = muted;
                    if !muted {
                        v.deaf = false; // unmuting also undeafens (as in Discord)
                    }
                }),
                Command::Deafen(deaf) => set_voice(&worker, |v| v.deaf = deaf),
                Command::EnablePhoneMic => {
                    let code = format!("{:06X}", uuid::Uuid::new_v4().as_u128() as u32 & 0xFF_FFFF);
                    *worker.phone_mic_code.lock().unwrap() = Some(code.clone());
                    worker.phone_mic_attempts.store(0, Ordering::SeqCst);
                    worker.ui.event(Event::PhoneMicCode { code });
                }
                Command::DisablePhoneMic => {
                    *worker.phone_mic_code.lock().unwrap() = None;
                    worker.phone_mic_attempts.store(0, Ordering::SeqCst);
                    worker.ui.event(Event::PhoneMicCode { code: String::new() });
                    if let Some(mic_cid) = worker.phone_mic_cid.lock().unwrap().take() {
                        worker.mic_owners.lock().unwrap().remove(&mic_cid);
                        if let Some(voice) = worker.voice.lock().unwrap().as_ref() {
                            let vs = *worker.voice_state.lock().unwrap();
                            voice.set_muted(vs.muted || vs.deaf);
                        }
                        broadcast(&worker, &json!({ "type": "micUnbound" }).to_string());
                        let peer_key = worker
                            .peers
                            .lock()
                            .unwrap()
                            .values()
                            .find(|p| *p.cid.lock().unwrap() == mic_cid)
                            .map(|p| p.key.clone());
                        if let Some(id) = peer_key {
                            worker.ui.event(Event::PeerMicHidden { id, hidden: false });
                        }
                        worker.ui.event(Event::PhoneMicBound { name: String::new() });
                    }
                }
                Command::Share => start_share(&worker).await,
                Command::Switch => switch_share(&worker).await,
                Command::Stop => stop_share(&worker, "stopped sharing"),
                Command::CameraOn(name) => start_camera(&worker, &name),
                Command::CameraOff => stop_camera(&worker, "turned off"),
                Command::Leave => break,
                Command::Resync => resync(&worker),
                Command::Settings(media) => change_settings(&worker, media),
                Command::Rebuild(name) => {
                    if let Some(peer) = worker.all_peers().into_iter().find(|p| p.name() == name) {
                        let w = worker.clone();
                        worker.runtime.spawn_blocking(move || rebuild(&w, &peer));
                    }
                }
                Command::Volume { id, volume, muted } => {
                    let Some(peer) = worker.peer_by_key(&id) else {
                        debug(format!("volume {volume:.2} muted={muted}: nobody with key {id}"));
                        continue;
                    };
                    *peer.volume.lock().unwrap() = (volume, muted);
                    let applied = match peer.volume_element.lock().unwrap().as_ref() {
                        Some(level) => {
                            level.set_property("volume", crate::incoming::gain(volume));
                            level.set_property("mute", muted);
                            true
                        }
                        None => false,
                    };
                    debug(format!("volume {volume:.2} muted={muted} for {}: {}", peer.name(), if applied { "applied" } else { "no sound playing yet" }));
                }
            }
        }
        let _ = leave_tx.send(());
    });

    // The server only introduces people: once connected, video, sound and chat go directly
    // between computers. So if the server goes away (a free host restarting it, a network
    // blip), the room goes on, and we reconnect in the background for whoever comes next.
    let mut joined_announced = false;
    let mut retry = 0u32;
    let outcome: Result<()> = async {
        loop {
            let connected = tokio::select! {
                c = tokio::time::timeout(Duration::from_secs(90), tokio_tungstenite::connect_async(&app.room.ws_url)) => c,
                _ = leave_rx.recv() => return Ok(()),
            };
            let ws = match connected {
                Ok(Ok((ws, _))) => ws,
                Ok(Err(e)) if !joined_announced => return Err(anyhow::anyhow!("could not connect to {}: {e}", app.room.ws_url)),
                Err(_) if !joined_announced => bail!("could not connect to {}: no answer", app.room.ws_url),
                _ => {
                    // the room goes on meanwhile; try again a bit later
                    retry += 1;
                    let wait = Duration::from_secs([2, 4, 8, 15, 30][(retry as usize - 1).min(4)]);
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => continue,
                        _ = leave_rx.recv() => return Ok(()),
                    }
                }
            };
            let (mut ws_tx, mut ws_rx) = ws.split();
            while out_rx.try_recv().is_ok() {} // anything queued was for the old session
            *app.my_id.lock().unwrap() = String::new();
            app.session.fetch_add(1, Ordering::SeqCst);
            ws_tx.send(Message::text(json!({ "type": "join", "room": app.room.room_id }).to_string())).await?;
            if joined_announced {
                app.say("room", "reconnected to the server");
                retry = 0;
            }

            // keepalive, so free hosts don't treat an active room as idle (same as the website):
            // a WebSocket message and an HTTP request, since free hosts count both as activity
            let mut keepalive = tokio::time::interval(Duration::from_secs(240));
            keepalive.tick().await;
            let lost = loop {
                tokio::select! {
                    msg = ws_rx.next() => {
                        let text = match msg {
                            Some(Ok(Message::Text(text))) => text,
                            Some(Ok(_)) => continue,
                            Some(Err(e)) => break e.to_string(),
                            None => break "the server closed the connection".to_string(),
                        };
                        let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                        on_server_message(&app, v)?;
                        if !joined_announced && !app.my_id().is_empty() {
                            joined_announced = true;
                            app.ui.event(Event::Joined { label: app.room.label.clone(), name: app.name.clone() });
                        }
                    }
                    out = out_rx.recv() => {
                        let Some(text) = out else { return Ok(()) };
                        if let Err(e) = ws_tx.send(Message::text(text)).await {
                            break e.to_string();
                        }
                    }
                    _ = keepalive.tick() => {
                        let _ = ws_tx.send(Message::text(r#"{"type":"ping"}"#)).await;
                        let url = format!("{}/ice", app.room.origin);
                        tokio::task::spawn_blocking(move || ureq::get(&url).call().map(drop));
                    }
                    _ = leave_rx.recv() => {
                        let _ = ws_tx.close().await; // the server tells everyone we left
                        return Ok(());
                    }
                }
            };
            debug(format!("server connection lost: {lost}"));
            orphan_everyone(&app);
            app.say("room", "lost the server, reconnecting… (everyone already here stays connected)");
        }
    }
    .await;
    // whatever ended it: stop sharing, close every connection
    command_task.abort();
    save_history(&app);
    leave(&app);
    let ui = app.ui.clone();
    ui.event(Event::Closed { reason: "left".into() });
    outcome
}

/// The server connection dropped: keep every connection, but none of them can be renegotiated
/// any more (their ids are gone from the server). See `App::orphans`.
fn orphan_everyone(app: &Arc<App>) {
    let peers: Vec<_> = app.peers.lock().unwrap().drain().map(|(_, p)| p).collect();
    for peer in &peers {
        peer.orphan.store(true, Ordering::SeqCst);
    }
    app.orphans.lock().unwrap().extend(peers);
}

/// Our connection to someone failed (or stayed disconnected), while the server still reaches
/// them: make a fresh one, as if they'd left and come back, but quietly (PROTOCOL.md: Reconnect).
/// The old one becomes an orphan, which their fresh hello replaces: no "left", no "joined".
fn rebuild(app: &Arc<App>, peer: &Arc<Peer>) {
    if peer.orphan.load(Ordering::SeqCst) || peer.retired.swap(true, Ordering::SeqCst) {
        return; // already being rebuilt, or from before a server reconnect (handled there)
    }
    let id = peer.id();
    let current = {
        let mut peers = app.peers.lock().unwrap();
        match peers.get(&id) {
            Some(p) if Arc::ptr_eq(p, peer) => peers.remove(&id),
            _ => None,
        }
    };
    if current.is_none() {
        return;
    }
    debug(format!("peer {id}: connection failed, making a fresh one"));
    peer.orphan.store(true, Ordering::SeqCst);
    app.orphans.lock().unwrap().push(peer.clone());
    // the newer of us (higher id) offers, as when they joined
    let number = |s: &str| s.parse::<u64>().unwrap_or(0);
    app.pending.lock().unwrap().insert(id.clone(), (number(&app.my_id()) > number(&id), false));
    app.signal_id(&id, json!({ "reconnect": true }));
    app.signal_id(&id, hello(app));
}

/// An old connection ends: replaced by a new one to the same person, or they're gone.
fn drop_orphan(app: &Arc<App>, peer: &Arc<Peer>, change: PeerChange) {
    let cid = peer.cid.lock().unwrap().clone();
    // ended on its own: they left, unless they're back on a new connection in a moment
    let wait_for_them = change == PeerChange::Left && !cid.is_empty();
    {
        let mut orphans = app.orphans.lock().unwrap();
        let before = orphans.len();
        orphans.retain(|p| !Arc::ptr_eq(p, peer));
        if orphans.len() == before {
            return;
        }
        if wait_for_them {
            app.gone.lock().unwrap().insert(cid.clone(), (peer.key.clone(), peer.name()));
        }
    }
    if let Some(share) = app.share.lock().unwrap().as_ref() {
        share.remove_outputs(&peer.key);
    }
    if let Some(camera) = app.camera.lock().unwrap().as_ref() {
        camera.remove_output(&peer.key);
    }
    let _ = peer.pipeline.set_state(gst::State::Null);
    crate::util::release_bus_watch(&peer.pipeline);
    if !wait_for_them {
        app.ui.event(Event::Peer { id: peer.key.clone(), name: peer.name(), change });
        return;
    }
    app.ui.event(Event::Peer { id: peer.key.clone(), name: peer.name(), change: PeerChange::Gone });
    let app = app.clone();
    app.runtime.clone().spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if let Some((key, name)) = app.gone.lock().unwrap().remove(&cid) {
            app.ui.event(Event::Peer { id: key, name, change: PeerChange::Left });
        }
    });
}

/// Close a current connection (they left, or a newer connection of theirs replaced it).
fn close_peer(app: &Arc<App>, peer: &Arc<Peer>, change: PeerChange) {
    let name = peer.name();
    let peer_cid = peer.cid.lock().unwrap().clone();
    if !peer_cid.is_empty() {
        let was_ours = {
            let mut ours = app.phone_mic_cid.lock().unwrap();
            if ours.as_deref() == Some(peer_cid.as_str()) {
                *ours = None;
                true
            } else {
                false
            }
        };
        app.mic_owners.lock().unwrap().retain(|mcid, owner| mcid != &peer_cid && owner != &peer_cid);
        if was_ours {
            if let Some(voice) = app.voice.lock().unwrap().as_ref() {
                let vs = *app.voice_state.lock().unwrap();
                voice.set_muted(vs.muted || vs.deaf);
            }
            broadcast(app, &json!({ "type": "micUnbound" }).to_string());
            app.ui.event(Event::PhoneMicBound { name: String::new() });
        }
    }
    if name != "…" {
        app.ui.event(Event::Peer { id: peer.key.clone(), name, change });
    }
    if let Some(share) = app.share.lock().unwrap().as_ref() {
        share.remove_outputs(&peer.key);
    }
    if let Some(camera) = app.camera.lock().unwrap().as_ref() {
        camera.remove_output(&peer.key);
    }
    // stopping a connection waits for webrtcbin to finish what it's doing: not on the room's loop,
    // which has the rest of the room (and leaving it) to handle meanwhile
    let pipeline = peer.pipeline.clone();
    std::thread::spawn(move || {
        let _ = pipeline.set_state(gst::State::Null);
        crate::util::release_bus_watch(&pipeline);
    });
}

/// Stop sharing and close every connection.
fn leave(app: &Arc<App>) {
    if let Some(share) = app.share.lock().unwrap().take()
        && let Some(portal) = share.stop() {
            app.runtime.spawn(portal.close());
        }
    let orphans: Vec<_> = app.orphans.lock().unwrap().drain(..).collect();
    for peer in app.peers.lock().unwrap().drain().map(|(_, p)| p).chain(orphans) {
        let _ = peer.pipeline.set_state(gst::State::Null);
        crate::util::release_bus_watch(&peer.pipeline);
    }
}

/// STUN/TURN servers from the server's /ice (TURN credentials come from Cloudflare there).
struct Ice {
    stun: Option<String>,
    turn: Vec<String>,
}

async fn fetch_ice(origin: &str, ui: &dyn Frontend) -> Ice {
    let url = format!("{origin}/ice");
    let body = tokio::task::spawn_blocking(move || ureq::get(&url).call().ok()?.body_mut().read_to_string().ok())
        .await
        .ok()
        .flatten();
    let mut ice = Ice { stun: None, turn: Vec::new() };
    let enc = |s: &str| percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string();
    for server in body.and_then(|b| serde_json::from_str::<Vec<Value>>(&b).ok()).unwrap_or_default() {
        let urls: Vec<String> = match &server["urls"] {
            Value::String(s) => vec![s.clone()],
            Value::Array(a) => a.iter().filter_map(|u| u.as_str().map(String::from)).collect(),
            _ => vec![],
        };
        let (user, pass) = (server["username"].as_str().unwrap_or(""), server["credential"].as_str().unwrap_or(""));
        for url in urls {
            match url.split_once(':') {
                Some(("stun", rest)) if ice.stun.is_none() => {
                    ice.stun = Some(format!("stun://{}", rest.split('?').next().unwrap_or(rest)))
                }
                // webrtcbin wants turn(s)://user:pass@host:port?transport=…
                Some((scheme @ ("turn" | "turns"), rest)) => ice.turn.push(format!("{scheme}://{}:{}@{rest}", enc(user), enc(pass))),
                _ => {}
            }
        }
    }
    if ice.stun.is_none() {
        ice.stun = Some("stun://stun.l.google.com:19302".into());
    }
    ui.event(Event::Info("room", format!("relay (TURN) {}", if ice.turn.is_empty() { "not available" } else { "available" })));
    ice
}

/// `Command::Resync`: the room as it is now, told again (the window shows it again).
fn resync(app: &Arc<App>) {
    let ui = &app.ui;
    ui.event(Event::Joined { label: app.room.label.clone(), name: app.name.clone() });
    // ours first: their screens show only once the window knows we're in the call
    ui.event(Event::VoiceState { id: crate::events::ME.into(), name: app.name.clone(), state: *app.voice_state.lock().unwrap() });
    for m in app.chat.lock().unwrap().log.iter().cloned() {
        let mine = m.name == app.name;
        ui.event(Event::Chat { msg: m, mine });
    }
    for peer in app.all_peers() {
        let name = peer.name();
        if name.is_empty() || name == "…" {
            continue; // no hello yet: told when it comes
        }
        ui.event(Event::Peer { id: peer.key.clone(), name: name.clone(), change: PeerChange::Here });
        if peer.webrtc.property::<gst_webrtc::WebRTCPeerConnectionState>("connection-state") == gst_webrtc::WebRTCPeerConnectionState::Connected {
            ui.event(Event::Peer { id: peer.key.clone(), name: name.clone(), change: PeerChange::Connected });
        }
        if let Some(state) = *peer.voice_state.lock().unwrap() {
            ui.event(Event::VoiceState { id: peer.key.clone(), name: name.clone(), state });
        }
        let avatar = peer.avatar.lock().unwrap().clone();
        if !avatar.is_empty() {
            ui.event(Event::Avatar { name: name.clone(), data: avatar });
        }
        let code = peer.code.lock().unwrap().clone();
        if !code.is_empty() {
            ui.event(Event::PeerCode { name: name.clone(), code });
        }
        let kinds: Vec<String> = peer.branches.lock().unwrap().keys().cloned().collect();
        for kind in kinds {
            match kind.as_str() {
                "voice" => ui.event(Event::Hearing { name: name.clone() }),
                "camera" => ui.event(Event::RemoteMedia { id: format!("{}/camera", peer.key), name: name.clone(), kind }),
                _ => ui.event(Event::RemoteMedia { id: peer.key.clone(), name: name.clone(), kind }),
            }
        }
    }
    if let Some(share) = app.share.lock().unwrap().as_ref() {
        ui.event(Event::Sharing { description: share.description.clone() });
    }
    if let Some(camera) = app.camera.lock().unwrap().as_ref() {
        ui.event(Event::CameraOn { name: camera.name.clone() });
    }
    ui.event(Event::Resynced);
}
