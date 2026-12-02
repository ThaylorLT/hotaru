//! A Hotaru room, for the native app: connection, chat, screens (shown by the window or the
//! terminal through events.rs: nothing here prints).
//!
//! Speaks PROTOCOL.md, exactly like the website: encrypted signaling through the server's
//! WebSocket, one webrtcbin per person, the "chat" data channel, the newcomer makes the first
//! offer, and the peer with the higher id is "polite" when offers collide.
//!
//!   cargo run --release -- join "https://…onrender.com/#room.secret" --name Lucas
//! In the terminal: type a line + Enter to chat, /share to share your screen, /switch to share
//! something else, /stop to stop,
//! /quit to leave. HOTARU_DEBUG=1 logs negotiation, HOTARU_DEBUG=sdp also prints every SDP.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
use crate::picker;
use crate::share::{Inputs, Share};

pub const USAGE: &str = "join <room link> [--name NAME] [--bitrate KBPS]";

const MAX_HISTORY: usize = 200;

pub struct Options {
    pub link: String,
    pub name: String,
    /// --bitrate; otherwise it follows the stream settings (MediaSettings::bitrate_kbps)
    pub bitrate_kbps: Option<u32>,
    pub media: MediaSettings,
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
    Ok(Options { link: link.context(format!("usage: hotaru {USAGE}"))?, name, bitrate_kbps, media: MediaSettings::default() })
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
    /// files we share and download (files.rs)
    files: crate::files::Files,
    /// our microphone while we're in voice, and our voice state (voice.rs, PROTOCOL.md: Voice)
    voice: Mutex<Option<crate::voice::Voice>>,
    voice_state: Mutex<VoiceState>,
    /// the stream our voice is in: "hotaru-voice-…", which tells others it's voice
    voice_msid: String,
    ice: Ice,
    /// our screen, while we're sharing it
    share: Mutex<Option<Share>>,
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
    /// their sound: volume 0.0–1.0 and muted, set from the window; and where it applies
    volume: Mutex<(f64, bool)>,
    volume_element: Mutex<Option<gst::Element>>,
    /// our voice going to them (kept after leaving voice, like `media`)
    voice_out: Mutex<Option<(gst_app::AppSrc, WebRTCRTPTransceiver)>>,
    /// their voice: its volume element (muted while we're deafened), and their voice state
    voice_in: Mutex<Option<gst::Element>>,
    voice_state: Mutex<Option<VoiceState>>,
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

// ---------------------------------------------------------------------------------------------
// entry point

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
                "" => continue,
                "/voice" => Command::JoinVoice,
                "/typing" => Command::Typing, // (for tests: the window sends it while you type)
                "/leavevoice" => Command::LeaveVoice,
                "/mute" => Command::Mute(true),
                "/unmute" => Command::Mute(false),
                "/deaf" => Command::Deafen(true),
                "/undeaf" => Command::Deafen(false),
                cmd if cmd.starts_with("/send ") => Command::SendFile(cmd[6..].trim().into()),
                cmd if cmd.starts_with("/get ") => Command::GetFile(cmd[5..].trim().into()),
                cmd if cmd.starts_with("/rebuild ") => Command::Rebuild(cmd[9..].trim().into()),
                cmd if cmd.starts_with("/set ") => match set(&mut media, cmd[5..].trim()) {
                    Ok(()) => Command::Settings(media.clone()),
                    Err(e) => {
                        println!("[room] {e} (/set mic NAME|default, /set noise on|off, /set gain on|off, /set volume 0-200, /set height N|0, /set fps N)");
                        continue;
                    }
                },
                cmd if cmd.starts_with('/') && !cmd.contains(' ') => {
                    println!("[room] commands: /share, /switch, /stop, /send FILE, /get ID, /voice, /mute, /unmute, /deaf, /undeaf, /leavevoice, /set, /quit");
                    continue;
                }
                text => Command::Chat(text.to_string()),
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
        ice,
        share: Mutex::default(),
        bitrate_kbps: opts.bitrate_kbps,
        media: Mutex::new(opts.media.clone()),
        msid: format!("hotaru-{}", uuid::Uuid::new_v4()),
        files: Default::default(),
        voice: Mutex::new(None),
        voice_state: Mutex::default(),
        voice_msid: format!("hotaru-voice-{}", uuid::Uuid::new_v4()),
        runtime: tokio::runtime::Handle::current(),
        ui,
    });

    // what the person asks for; sharing waits for the screen picker, so it gets its own task
    let (leave_tx, mut leave_rx) = mpsc::unbounded_channel::<()>();
    let worker = app.clone();
    let command_task = tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            match command {
                Command::Chat(text) => send_chat(&worker, &text),
                Command::Typing => broadcast(&worker, &json!({ "type": "typing" }).to_string()),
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
                Command::Share => start_share(&worker).await,
                Command::Switch => switch_share(&worker).await,
                Command::Stop => stop_share(&worker, "stopped sharing"),
                Command::Leave => break,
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
    if name != "…" {
        app.ui.event(Event::Peer { id: peer.key.clone(), name, change });
    }
    if let Some(share) = app.share.lock().unwrap().as_ref() {
        share.remove_outputs(&peer.key);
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
    if let Some(share) = app.share.lock().unwrap().take() {
        if let Some(portal) = share.stop() {
            app.runtime.spawn(portal.close());
        }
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

// ---------------------------------------------------------------------------------------------
// signaling

fn on_server_message(app: &Arc<App>, v: Value) -> Result<()> {
    let id = |key: &str| v[key].as_str().unwrap_or("").to_string();
    match v["type"].as_str() {
        Some("welcome") => {
            *app.my_id.lock().unwrap() = id("id"); // run() announces it once this returns
            app.pending.lock().unwrap().clear(); // ids from an earlier server session
            for peer_id in v["peers"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                app.pending.lock().unwrap().insert(peer_id.to_string(), (true, false));
                app.signal_id(peer_id, hello(app));
            }
        }
        Some("peer-joined") => {
            app.pending.lock().unwrap().insert(id("id"), (false, true));
            app.signal_id(&id("id"), hello(app));
        }
        Some("peer-left") => {
            app.pending.lock().unwrap().remove(&id("id"));
            let peer = app.peers.lock().unwrap().remove(&id("id"));
            if let Some(peer) = peer {
                close_peer(app, &peer, PeerChange::Left);
            }
        }
        Some("full") => bail!("this room is full (8 people)"),
        Some("signal") => {
            let from = id("from");
            match app.room.unseal(v["data"].as_str().unwrap_or(""), &from, &app.my_id()) {
                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(payload) => on_signal(app, &from, payload),
                    Err(_) => app.problem("room", "dropped a malformed message"),
                },
                Err(_) => app.problem("room", "dropped a message that failed decryption"),
            }
        }
        _ => {}
    }
    Ok(())
}

/// "keep": everyone we still have a working connection to (PROTOCOL.md: Server restarts)
fn hello(app: &App) -> Value {
    let keep: Vec<String> = app
        .all_peers()
        .iter()
        .filter(|p| !p.retired.load(Ordering::SeqCst))
        .map(|p| p.cid.lock().unwrap().clone())
        .filter(|c| !c.is_empty())
        .collect();
    json!({ "hello": { "name": app.name, "rollback": false, "cid": app.cid, "keep": keep, "reconnect": true } })
}

/// Their hello, on a server id we have no connection for yet: keep the connection we already have
/// to them, if both sides still have it (each side's hello lists who it keeps), or make a new one.
fn connection_for(app: &Arc<App>, from: &str, hello: &Value) -> Option<Arc<Peer>> {
    let (initiator, is_new) = app.pending.lock().unwrap().remove(from)?;
    let cid = hello["cid"].as_str().unwrap_or("");
    let they_keep = hello["keep"].as_array().is_some_and(|k| k.iter().any(|c| c.as_str() == Some(app.cid.as_str())));
    if !cid.is_empty() && they_keep {
        if let Some(peer) = adopt(app, from, cid) {
            return Some(peer);
        }
    }
    match create_peer(app, from, initiator) {
        Ok(peer) => {
            peer.is_new.store(is_new, Ordering::SeqCst);
            Some(peer)
        }
        Err(e) => {
            app.problem("webrtc", format!("{e:#}"));
            None
        }
    }
}

/// Keep a working connection to this person (from before a server reconnect, ours or theirs) on
/// their new server id: nothing is torn down, their screen and voice play on.
fn adopt(app: &Arc<App>, id: &str, cid: &str) -> Option<Arc<Peer>> {
    let same = |p: &Arc<Peer>| *p.cid.lock().unwrap() == cid && !peer_dead(p) && !p.retired.load(Ordering::SeqCst);
    let peer = {
        let mut orphans = app.orphans.lock().unwrap();
        match orphans.iter().position(same) {
            Some(i) => Some(orphans.remove(i)),
            None => {
                let mut peers = app.peers.lock().unwrap();
                let old = peers.iter().find(|(_, p)| same(p)).map(|(k, _)| k.clone());
                old.and_then(|k| peers.remove(&k))
            }
        }
    }?;
    debug(format!("peer {}: kept as peer {id} (same connection, new server id)", peer.id()));
    *peer.id.lock().unwrap() = id.to_string();
    let number = |s: &str| s.parse::<u64>().unwrap_or(0);
    peer.polite.store(number(&app.my_id()) > number(id), Ordering::SeqCst); // a browser: see on_signal
    peer.is_new.store(false, Ordering::SeqCst);
    app.peers.lock().unwrap().insert(id.to_string(), peer.clone());
    peer.orphan.store(false, Ordering::SeqCst);
    app.ui.event(Event::Peer { id: peer.key.clone(), name: peer.name(), change: PeerChange::Kept });
    // whatever changed while it couldn't be renegotiated (voice started, an offer that waited)
    let app2 = app.clone();
    let peer2 = peer.clone();
    app.runtime.spawn_blocking(move || {
        attach_voice(&app2, &peer2);
        negotiate_if_wanted(&app2, &peer2);
    });
    Some(peer)
}

fn peer_dead(peer: &Peer) -> bool {
    matches!(
        peer.webrtc.property::<WebRTCPeerConnectionState>("connection-state"),
        WebRTCPeerConnectionState::Failed | WebRTCPeerConnectionState::Closed
    )
}

fn on_signal(app: &Arc<App>, from: &str, data: Value) {
    let peer = match (app.peer(from), data.get("hello")) {
        (Some(peer), _) => peer,
        (None, Some(hello)) => match connection_for(app, from, hello) {
            Some(peer) => peer,
            None => return,
        },
        (None, None) => return,
    };
    if data.get("reconnect").is_some() {
        // their connection to us failed: they're making a fresh one; so do we (once: a second
        // request for the same trouble comes while the fresh one is young)
        if peer.made.elapsed() > Duration::from_secs(5) {
            rebuild(app, &peer);
        }
        return;
    }
    if let Some(hello) = data.get("hello") {
        let name = truncate(hello["name"].as_str().unwrap_or("anon"), 32);
        peer.can_rebuild.store(hello["reconnect"] == true, Ordering::SeqCst);
        *peer.name.lock().unwrap() = name.clone();
        if hello["rollback"] != false {
            peer.polite.store(false, Ordering::SeqCst); // a browser: it rolls back, we don't
        }
        // the same person as an old connection from before a reconnect: this one replaces it
        let cid = truncate(hello["cid"].as_str().unwrap_or(""), 64);
        // (or one whose old connection just ended: they dropped it first). Both lists are looked at
        // under the orphans lock, which drop_orphan holds while moving one from the first to the second.
        let (replaces, was_gone) = if cid.is_empty() {
            (None, None)
        } else {
            let orphans = app.orphans.lock().unwrap();
            match orphans.iter().find(|o| *o.cid.lock().unwrap() == cid) {
                Some(old) => (Some(old.clone()), None),
                None => (None, app.gone.lock().unwrap().remove(&cid)),
            }
        };
        // or the same person on another current connection: the old one died without the server
        // noticing yet (it says peer-left for it later). One connection per person, the newest.
        let stale = if cid.is_empty() {
            None
        } else {
            let mut peers = app.peers.lock().unwrap();
            let old = peers.iter().find(|(_, p)| !Arc::ptr_eq(p, &peer) && *p.cid.lock().unwrap() == cid).map(|(k, _)| k.clone());
            old.and_then(|k| peers.remove(&k))
        };
        if let Some(old) = &stale {
            close_peer(app, old, PeerChange::Replaced);
        }
        *peer.cid.lock().unwrap() = cid;
        if let Some(old) = &replaces {
            drop_orphan(app, old, PeerChange::Replaced);
        } else if let Some((old_key, old_name)) = &was_gone {
            app.ui.event(Event::Peer { id: old_key.clone(), name: old_name.clone(), change: PeerChange::Replaced });
        }
        let change = match (replaces.is_some() || was_gone.is_some() || stale.is_some(), peer.is_new.swap(false, Ordering::SeqCst)) {
            (true, _) => PeerChange::Here, // no "joined" for someone who never left
            (false, true) => PeerChange::Joined,
            (false, false) => PeerChange::Here,
        };
        app.ui.event(Event::Peer { id: peer.key.clone(), name, change });
    } else if data.get("stopped").is_some() {
        app.ui.event(Event::RemoteStopped { id: peer.key.clone(), name: peer.name() });
    } else if let Some(desc) = data.get("description") {
        on_description(app, &peer, desc);
    } else if let Some(c) = data.get("candidate") {
        let candidate = c["candidate"].as_str().unwrap_or("");
        if !candidate.is_empty() {
            let mline = c["sdpMLineIndex"].as_u64().unwrap_or(0) as u32;
            peer.webrtc.emit_by_name::<()>("add-ice-candidate", &[&mline, &candidate]);
        }
    }
}

fn send_description(app: &App, peer: &Peer, desc: &WebRTCSessionDescription) {
    let kind = if desc.type_() == WebRTCSDPType::Offer { "offer" } else { "answer" };
    match desc.sdp().as_text() {
        Ok(sdp) => {
            record_payload_types(peer, &sdp);
            let sdp = for_browsers(&sdp);
            let summary: Vec<&str> = sdp.lines().filter(|l| l.starts_with("m=") || matches!(*l, "a=sendrecv" | "a=sendonly" | "a=recvonly" | "a=inactive") || l.starts_with("a=rtpmap")).collect();
            if debug_sdp() {
                debug(format!("peer {}: our {kind}:\n{sdp}", peer.id()));
            } else {
                debug(format!("peer {}: our {kind}:\n    {}", peer.id(), summary.join("\n    ")));
            }
            app.signal(peer, json!({ "description": { "type": kind, "sdp": sdp } }))
        }
        Err(e) => app.problem("webrtc", format!("could not serialize {kind}: {e}")),
    }
}

/// Perfect negotiation, same rules as the website.
fn on_description(app: &Arc<App>, peer: &Arc<Peer>, desc: &Value) {
    let sdp_type = match desc["type"].as_str() {
        Some("offer") => WebRTCSDPType::Offer,
        Some("answer") => WebRTCSDPType::Answer,
        _ => return,
    };
    let Ok(sdp) = gst_sdp::SDPMessage::parse_buffer(desc["sdp"].as_str().unwrap_or("").as_bytes()) else {
        app.problem("webrtc", "could not parse the remote description");
        return;
    };
    if debug_sdp() {
        debug(format!("peer {}: their {}:\n{}", peer.id(), desc["type"].as_str().unwrap_or("?"), desc["sdp"].as_str().unwrap_or("")));
    }
    record_payload_types(peer, desc["sdp"].as_str().unwrap_or(""));
    let description = WebRTCSessionDescription::new(sdp_type, sdp);

    if sdp_type == WebRTCSDPType::Answer {
        debug(format!("peer {}: got answer", peer.id()));
        note_dtls_role(peer, desc["sdp"].as_str().unwrap_or(""));
        {
            // Our offer is answered. An offer of theirs that came before this answer was taken
            // back on their side; one that comes after it is new, and webrtcbin applies it after
            // this answer (in order), even though that hasn't happened yet.
            let mut nego = peer.nego.lock().unwrap();
            nego.outstanding = false;
            nego.set_aside = None;
        }
        let (peer2, ui, app2) = (peer.clone(), app.ui.clone(), app.clone());
        let applied = gst::Promise::with_change_func(move |reply| {
            if let Some(e) = promise_error(&reply) {
                ui.event(Event::Problem("webrtc", format!("could not apply {}'s answer: {e}", peer2.name())));
            }
            negotiate_if_wanted(&app2, &peer2);
        });
        peer.webrtc.emit_by_name::<()>("set-remote-description", &[&description, &applied]);
        return;
    }

    let polite = peer.polite.load(Ordering::SeqCst);
    let collision = {
        let mut nego = peer.nego.lock().unwrap();
        let collision = nego.creating || nego.outstanding;
        if collision && !polite {
            // we're impolite: the other side drops its offer and answers ours
            nego.set_aside = Some(desc.clone());
            debug(format!("peer {}: their offer set aside, ours is on its way", peer.id()));
            return;
        }
        nego.generation += 1; // an offer of ours still being created won't go out
        nego.outstanding = false;
        collision
    };
    if collision {
        // we're polite: drop our own pending offer, then take theirs
        let rollback = WebRTCSessionDescription::new(WebRTCSDPType::Rollback, gst_sdp::SDPMessage::new());
        let (peer2, ui) = (peer.clone(), app.ui.clone());
        let rolled_back = gst::Promise::with_change_func(move |reply| {
            if let Some(e) = promise_error(&reply) {
                ui.event(Event::Problem("webrtc", format!("could not take back our offer to {}: {e}", peer2.name())));
            }
        });
        peer.webrtc.emit_by_name::<()>("set-local-description", &[&rollback, &rolled_back]);
    }
    note_dtls_role(peer, desc["sdp"].as_str().unwrap_or(""));
    debug(format!("peer {}: got offer (polite={polite}, collision={collision})", peer.id()));
    let (app, peer2) = (app.clone(), peer.clone());
    let after_remote = gst::Promise::with_change_func(move |reply| {
        if let Some(e) = promise_error(&reply) {
            app.problem("webrtc", format!("could not apply {}'s offer: {e}", peer2.name()));
            return;
        }
        receive_only(&peer2);
        debug(format!("peer {}: offer applied, creating answer", peer2.id()));
        let (app, peer3) = (app.clone(), peer2.clone());
        let answered = gst::Promise::with_change_func(move |reply| match reply {
            Ok(Some(s)) => match s.get::<WebRTCSessionDescription>("answer") {
                Ok(answer) => {
                    let answer = keep_dtls_role(&peer3, answer);
                    // queue it in webrtcbin before sending it: their next offer could otherwise
                    // get queued ahead of it. Our ICE candidates still come after the answer: this
                    // runs on webrtcbin's own thread, which only applies it once we return.
                    let (app4, peer4) = (app.clone(), peer3.clone());
                    let applied = gst::Promise::with_change_func(move |_| negotiate_if_wanted(&app4, &peer4));
                    peer3.webrtc.emit_by_name::<()>("set-local-description", &[&answer, &applied]);
                    send_description(&app, &peer3, &answer);
                    debug(format!("peer {}: answer sent", peer3.id()));
                    // first offer answered: from now on we may offer too, e.g. our screen
                    if !peer3.can_offer.swap(true, Ordering::SeqCst) {
                        attach_media(&app, &peer3);
                        attach_voice(&app, &peer3);
                    }
                }
                Err(_) => app.problem("webrtc", format!("could not create an answer: {s}")),
            },
            _ => app.problem("webrtc", "could not create an answer"),
        });
        peer2.webrtc.emit_by_name::<()>("create-answer", &[&None::<gst::Structure>, &answered]);
    });
    peer.webrtc.emit_by_name::<()>("set-remote-description", &[&description, &after_remote]);
}

/// Their a=setup tells us our DTLS role (actpass decides nothing). See `Peer::dtls_server`.
fn note_dtls_role(peer: &Peer, remote_sdp: &str) {
    if remote_sdp.contains("a=setup:active") {
        peer.dtls_server.store(true, Ordering::SeqCst);
    } else if remote_sdp.contains("a=setup:passive") {
        peer.dtls_server.store(false, Ordering::SeqCst);
    }
}

/// While we're the DTLS server, our answers must say passive and our offers actpass (never active).
fn keep_dtls_role(peer: &Peer, desc: WebRTCSessionDescription) -> WebRTCSessionDescription {
    if !peer.dtls_server.load(Ordering::SeqCst) {
        return desc;
    }
    let Ok(text) = desc.sdp().as_text() else { return desc };
    if !text.contains("a=setup:active") {
        return desc;
    }
    let kind = desc.type_();
    let keep = if kind == WebRTCSDPType::Answer { "a=setup:passive" } else { "a=setup:actpass" };
    match gst_sdp::SDPMessage::parse_buffer(text.replace("a=setup:active", keep).as_bytes()) {
        Ok(sdp) => {
            debug(format!("peer {}: {keep} kept in our SDP (we're the DTLS server)", peer.id()));
            WebRTCSessionDescription::new(kind, sdp)
        }
        Err(_) => desc,
    }
}

fn negotiate(app: &Arc<App>, peer: &Arc<Peer>) {
    if peer.orphan.load(Ordering::SeqCst) {
        // no server to send it through: once the connection is kept on a new id (adopt)
        peer.nego.lock().unwrap().wanted = true;
        return;
    }
    if !peer.can_offer.load(Ordering::SeqCst) {
        debug(format!("peer {}: negotiation-needed ignored (not our turn to offer yet)", peer.id()));
        return;
    }
    if peer.dc.lock().unwrap().is_none() {
        // webrtcbin leaves the chat out of offers until its channel is open on our side, and
        // browsers reject an offer that drops it: wait (setup_chat_channel calls us again)
        debug(format!("peer {}: offer waits for the chat channel", peer.id()));
        return;
    }
    if peer.media_waiting.load(Ordering::SeqCst) > 0 {
        debug(format!("peer {}: offer waits for our first audio/video data", peer.id()));
        return; // the caps probes in add_input call us again
    }
    let generation = {
        let mut nego = peer.nego.lock().unwrap();
        if nego.creating || nego.outstanding || peer.signaling_state() != WebRTCSignalingState::Stable {
            nego.wanted = true; // mid-negotiation: again once it's done
            return;
        }
        nego.creating = true;
        nego.wanted = false;
        nego.generation
    };
    let (app, peer2) = (app.clone(), peer.clone());
    let created = gst::Promise::with_change_func(move |reply| {
        let offer = match reply {
            Ok(Some(s)) => s.get::<WebRTCSessionDescription>("offer").ok(),
            _ => None,
        };
        let mut nego = peer2.nego.lock().unwrap();
        nego.creating = false;
        if let Some(offer) = offer {
            // media added while the offer was being made: its stream id (msid) isn't in it yet, and
            // browsers would show it as a separate, empty tile. Its first data asks again.
            let media_ready = peer2.media_waiting.load(Ordering::SeqCst) == 0;
            if nego.generation == generation && media_ready && peer2.signaling_state() == WebRTCSignalingState::Stable {
                nego.outstanding = true;
                // let go before webrtcbin sees it: on a connection that's closing, it refuses the
                // offer right away, on this thread, and `applied` below needs this lock (holding it
                // here deadlocked webrtcbin's thread, and with it closing the connection)
                drop(nego);
                let offer = keep_dtls_role(&peer2, offer);
                debug(format!("peer {}: sending offer", peer2.id()));
                let (peer3, app3) = (peer2.clone(), app.clone());
                let applied = gst::Promise::with_change_func(move |reply| {
                    if let Some(e) = promise_error(&reply) {
                        // a connection that's closing (they left meanwhile) refuses it: nothing to say
                        if app3.peer_by_key(&peer3.key).is_some() {
                            app3.ui.event(Event::Problem("webrtc", format!("could not apply our offer to {}: {e}", peer3.name())));
                        }
                        let set_aside = {
                            let mut nego = peer3.nego.lock().unwrap();
                            nego.outstanding = false;
                            nego.set_aside.take()
                        };
                        if let Some(desc) = set_aside {
                            on_description(&app3, &peer3, &desc);
                        }
                    }
                });
                // queued before it's sent, or a quick answer could get queued ahead of it (same as
                // for answers: this runs on webrtcbin's thread, so candidates still come after)
                peer2.webrtc.emit_by_name::<()>("set-local-description", &[&offer, &applied]);
                send_description(&app, &peer2, &offer);
                return;
            }
        }
        // ours isn't going out after all: take theirs if we set one aside for it, and offer again
        // once that's done
        nego.wanted = true;
        let set_aside = nego.set_aside.take();
        drop(nego);
        if let Some(desc) = set_aside {
            on_description(&app, &peer2, &desc);
        }
    });
    peer.webrtc.emit_by_name::<()>("create-offer", &[&None::<gst::Structure>, &created]);
}

/// Transceivers webrtcbin made for their media copy their offer's "sendonly", which would let it
/// hand one of them to our own video later: they only ever receive. Done once their offer is applied:
/// changing a direction from on-new-transceiver (while it's being applied) runs webrtcbin's
/// negotiation check mid-update, which aborts on an assertion (seen with GStreamer 1.28).
fn receive_only(peer: &Peer) {
    let mut ours: Vec<WebRTCRTPTransceiver> = peer.media.lock().unwrap().as_ref().map(|m| m.transceivers.to_vec()).unwrap_or_default();
    ours.extend(peer.voice_out.lock().unwrap().as_ref().map(|(_, t)| t.clone())); // our voice sends too
    for i in 0.. {
        let Some(t) = peer.webrtc.emit_by_name::<Option<WebRTCRTPTransceiver>>("get-transceiver", &[&i]) else { break };
        if !ours.contains(&t) && t.property::<WebRTCRTPTransceiverDirection>("direction") == WebRTCRTPTransceiverDirection::Sendonly {
            t.set_property("direction", WebRTCRTPTransceiverDirection::Recvonly);
        }
    }
}

/// An offer was asked for while we were busy (see `Nego::wanted`): make it now.
fn negotiate_if_wanted(app: &Arc<App>, peer: &Arc<Peer>) {
    let wanted = std::mem::take(&mut peer.nego.lock().unwrap().wanted);
    if wanted {
        negotiate(app, peer);
    }
}

// ---------------------------------------------------------------------------------------------
// peers

fn create_peer(app: &Arc<App>, id: &str, initiator: bool) -> Result<Arc<Peer>> {
    // "<session>-<id>", unless that's the failed connection this one replaces (`rebuild`)
    let mut key = format!("{}-{id}", app.session.load(Ordering::SeqCst));
    if app.all_peers().iter().any(|p| p.key == key) || app.orphans.lock().unwrap().iter().any(|p| p.key == key) {
        key = format!("{key}-{}", app.rebuilds.fetch_add(1, Ordering::SeqCst) + 1);
    }
    let pipeline = gst::Pipeline::with_name(&format!("peer-{id}"));
    crate::util::use_shared_clock(&pipeline);
    let webrtc = gst::ElementFactory::make("webrtcbin")
        .name("webrtc")
        .property_from_str("bundle-policy", "max-bundle") // what browsers use
        .property("latency", 100u32) // ms of jitter buffer for what we receive (default 200)
        .build()
        .context("webrtcbin missing (gst-plugins-bad)")?;
    if let Some(stun) = &app.ice.stun {
        webrtc.set_property("stun-server", stun);
    }
    for turn in &app.ice.turn {
        webrtc.emit_by_name::<bool>("add-turn-server", &[turn]);
    }
    pipeline.add(&webrtc)?;

    let number = |s: &str| s.parse::<u64>().unwrap_or(0);
    let peer = Arc::new(Peer {
        id: Mutex::new(id.to_string()),
        key,
        orphan: AtomicBool::new(false),
        retired: AtomicBool::new(false),
        can_rebuild: AtomicBool::new(false),
        made: Instant::now(),
        cid: Mutex::default(),
        polite: AtomicBool::new(number(&app.my_id()) > number(id)),
        pipeline: pipeline.clone(),
        webrtc: webrtc.clone(),
        name: Mutex::new("…".into()),
        is_new: AtomicBool::new(false),
        nego: Mutex::default(),
        can_offer: AtomicBool::new(false),
        dtls_server: AtomicBool::new(false),
        dc: Mutex::new(None),
        media: Mutex::new(None),
        media_waiting: AtomicU32::new(0),
        payload_types: Mutex::default(),
        branches: Mutex::default(),
        volume: Mutex::new((1.0, false)),
        volume_element: Mutex::new(None),
        voice_out: Mutex::new(None),
        voice_in: Mutex::new(None),
        voice_state: Mutex::new(None),
        voice_gain: Mutex::new(1.0),
    });

    // callbacks hold weak references: when someone leaves, their connection can be freed
    let (weak_app, weak_peer) = (Arc::downgrade(app), Arc::downgrade(&peer));
    let both = move || Some((weak_app.upgrade()?, weak_peer.upgrade()?));

    let get = both.clone();
    webrtc.connect("on-negotiation-needed", false, move |_| {
        if let Some((app, peer)) = get() {
            negotiate(&app, &peer);
        }
        None
    });
    let get = both.clone();
    webrtc.connect("on-ice-candidate", false, move |values| {
        if let (Some((app, peer)), Ok(mline), Ok(candidate)) = (get(), values[1].get::<u32>(), values[2].get::<String>()) {
            app.signal(&peer, json!({ "candidate": { "candidate": candidate, "sdpMLineIndex": mline } }));
        }
        None
    });
    let get = both.clone();
    webrtc.connect("on-data-channel", false, move |values| {
        if let (Some((app, peer)), Ok(dc)) = (get(), values[1].get::<WebRTCDataChannel>()) {
            if dc.label().as_deref() == Some("chat") {
                setup_chat_channel(&app, &peer, dc);
            }
        }
        None
    });
    let get = both.clone();
    webrtc.connect_notify(Some("connection-state"), move |w, _| {
        let Some((app, peer)) = get() else { return };
        let state = w.property::<WebRTCPeerConnectionState>("connection-state");
        if peer.orphan.load(Ordering::SeqCst) {
            // an old connection (from before a reconnect) that ends: they're gone
            if matches!(state, WebRTCPeerConnectionState::Failed | WebRTCPeerConnectionState::Closed) {
                let app2 = app.clone();
                app.runtime.spawn_blocking(move || drop_orphan(&app2, &peer, PeerChange::Left));
            }
            return;
        }
        if peer.retired.load(Ordering::SeqCst) {
            return;
        }
        let change = match state {
            WebRTCPeerConnectionState::Connected => PeerChange::Connected,
            WebRTCPeerConnectionState::Failed => PeerChange::Failed,
            WebRTCPeerConnectionState::Disconnected => {
                // a dropped network often comes back by itself; if it hasn't in 10 s, start over
                let (app2, peer2) = (app.clone(), peer.clone());
                app.runtime.spawn(async move {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    let still = peer2.webrtc.property::<WebRTCPeerConnectionState>("connection-state") == WebRTCPeerConnectionState::Disconnected;
                    if still && peer2.can_rebuild.load(Ordering::SeqCst) {
                        let app3 = app2.clone();
                        app2.runtime.spawn_blocking(move || rebuild(&app3, &peer2));
                    }
                });
                return;
            }
            _ => return,
        };
        app.ui.event(Event::Peer { id: peer.key.clone(), name: peer.name(), change });
        if change == PeerChange::Failed && peer.can_rebuild.load(Ordering::SeqCst) {
            let app2 = app.clone();
            app.runtime.spawn_blocking(move || rebuild(&app2, &peer));
        }
    });
    // incoming media (someone shares their screen): the window shows the picture and plays the
    // sound (see incoming.rs); the terminal sends both to a sink that drops them
    let get = both.clone();
    let weak_pipeline = pipeline.downgrade();
    webrtc.connect_pad_added(move |_, pad| {
        if pad.direction() != gst::PadDirection::Src {
            return; // that's our own video going in
        }
        let (Some(pipeline), Some((app, peer))) = (weak_pipeline.upgrade(), get()) else { return };
        let kind = pad
            .current_caps()
            .and_then(|c| c.structure(0).and_then(|s| s.get::<String>("media").ok()))
            .unwrap_or_else(|| "media".into());
        // their voice (PROTOCOL.md: Voice): played (and metered), never a tile or the screen's sound
        let stream = incoming_stream(&peer.webrtc, pad).unwrap_or_default();
        if kind == "audio" && stream.starts_with("hotaru-voice-") {
            // heard only once we're in voice (and not deafened); who's speaking shows either way
            let silent = { let v = app.voice_state.lock().unwrap(); v.deaf || !v.on };
            let voice_gain = *peer.voice_gain.lock().unwrap();
            match crate::incoming::play_voice(&pipeline, pad, app.ui.wants_media(), silent, voice_gain) {
                Ok((branch, volume)) => {
                    *peer.voice_in.lock().unwrap() = Some(volume);
                    if let Some(old) = peer.branches.lock().unwrap().insert("voice".into(), branch) {
                        if old.pad != *pad {
                            old.remove(&pipeline);
                        }
                    }
                }
                Err(e) => {
                    app.problem("voice", format!("can't play {}'s voice: {e:#}", peer.name()));
                    if let Ok(sink) = gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build() {
                        if pipeline.add(&sink).is_ok() && sink.sync_state_with_parent().is_ok() {
                            let _ = pad.link(&sink.static_pad("sink").expect("fakesink has a sink pad"));
                        }
                    }
                }
            }
            app.ui.event(Event::Hearing { name: peer.name() });
            return;
        }
        let branch = match kind.as_str() {
            "video" if app.ui.wants_media() => {
                let (ui, id) = (app.ui.clone(), peer.key.clone());
                crate::incoming::show_video(&pipeline, pad, move |frame| ui.event(Event::Frame { id: id.clone(), frame }))
            }
            "audio" if app.ui.wants_media() => {
                let (volume, muted) = *peer.volume.lock().unwrap();
                crate::incoming::play_audio(&pipeline, pad, volume, muted).map(|(branch, level)| {
                    *peer.volume_element.lock().unwrap() = Some(level);
                    branch
                })
            }
            _ => Err(anyhow::anyhow!("not shown")),
        };
        match branch {
            // one stream of each kind per person: a new one (they shared again) replaces the old
            Ok(branch) => {
                if let Some(old) = peer.branches.lock().unwrap().insert(kind.clone(), branch) {
                    if old.pad != *pad {
                        old.remove(&pipeline);
                    }
                }
            }
            Err(e) => {
                if app.ui.wants_media() && (kind == "video" || kind == "audio") {
                    app.problem("media", format!("can't play {}'s {kind}: {e:#}", peer.name()));
                }
                let Ok(sink) = gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build() else { return };
                if pipeline.add(&sink).is_ok() && sink.sync_state_with_parent().is_ok() {
                    let _ = pad.link(&sink.static_pad("sink").expect("fakesink has a sink pad"));
                }
            }
        }
        app.ui.event(Event::RemoteMedia { id: peer.key.clone(), name: peer.name(), kind });
    });

    // errors inside webrtcbin are posted on the bus, not returned: print them
    let bus = pipeline.bus().expect("pipelines have a bus");
    let (peer_id, ui, get) = (id.to_string(), app.ui.clone(), both.clone());
    std::thread::spawn(move || {
        let mut meter = crate::voice::Meter::default();
        for msg in bus.iter_timed(gst::ClockTime::NONE) {
            if crate::util::is_bus_watch_done(&msg) {
                break;
            }
            match msg.view() {
                // their voice's level: speaking or not
                gst::MessageView::Element(e) if msg.src().is_some_and(|s| s.name().starts_with("voicemeter")) => {
                    if let (Some(change), Some((_, peer))) = (e.structure().and_then(|s| meter.update(s)), get()) {
                        ui.event(Event::Speaking { id: peer.key.clone(), speaking: change });
                    }
                }
                // the chat transport errors out whenever someone leaves abruptly: that's
                // "X left", not a problem. For an old connection (from before a server
                // reconnect) it's the only sign they left: no server tells us any more.
                gst::MessageView::Error(e) if msg.src().is_some_and(|s| s.name().starts_with("sctp")) => {
                    debug(format!("peer {peer_id}: chat transport closed: {}", e.error()));
                    if let Some((app, peer)) = get() {
                        if peer.orphan.load(Ordering::SeqCst) {
                            drop_orphan(&app, &peer, PeerChange::Left);
                            break;
                        }
                    }
                }
                gst::MessageView::Error(e) => ui.event(Event::Problem("webrtc", format!("peer {peer_id}: {} ({:?})", e.error(), e.debug()))),
                gst::MessageView::Warning(w) => debug(format!("peer {peer_id} warning: {} ({:?})", w.error(), w.debug())),
                gst::MessageView::Eos(_) => break,
                _ => {}
            }
        }
    });
    let get = both.clone();
    webrtc.connect_notify(Some("signaling-state"), move |w, _| {
        if let Some((_, peer)) = get() {
            debug(format!("peer {}: signaling {:?}", peer.id(), w.property::<WebRTCSignalingState>("signaling-state")));
        }
    });

    app.peers.lock().unwrap().insert(id.to_string(), peer.clone());
    pipeline.set_state(gst::State::Playing).context("could not start WebRTC")?;

    if initiator {
        // the newcomer opens the chat channel, which also makes it send the first offer
        let dc = webrtc.emit_by_name::<WebRTCDataChannel>("create-data-channel", &[&"chat", &None::<gst::Structure>]);
        setup_chat_channel(app, &peer, dc);
        peer.can_offer.store(true, Ordering::SeqCst);
        attach_media(app, &peer); // if we're already sharing, the first offer carries it too
        attach_voice(app, &peer); // the same for our voice
        negotiate(app, &peer); // in case webrtcbin's request came before we were ready
    }
    Ok(peer)
}

// ---------------------------------------------------------------------------------------------
// sharing our screen

async fn start_share(app: &Arc<App>) {
    if app.share.lock().unwrap().is_some() {
        app.say("media", "already sharing (/switch to pick something else)");
        return;
    }
    app.say("media", "pick a screen or window in the dialog…");
    let since = SystemTime::now();
    let media = app.media.lock().unwrap().clone();
    let bitrate = app.bitrate_kbps.unwrap_or_else(|| media.bitrate_kbps());
    let share = match Share::start(bitrate, quality(&media), app.ui.clone()).await {
        Ok(share) => share,
        Err(e) if e.is::<crate::events::Cancelled>() => {
            app.ui.event(Event::ShareStopped { reason: crate::events::SHARE_CANCELLED.into() });
            return;
        }
        Err(e) => {
            app.ui.event(Event::ShareStopped { reason: format!("could not share: {e:#}") });
            return;
        }
    };
    app.ui.event(Event::Sharing { description: share.description.clone() });
    // the capture can also end on its own (closed window, compositor's "stop" button, an error)
    let (bus, weak_app) = (share.bus(), Arc::downgrade(app));
    std::thread::spawn(move || {
        for msg in bus.iter_timed(gst::ClockTime::NONE) {
            if crate::util::is_bus_watch_done(&msg) {
                break; // stopped with /stop
            }
            let reason = match msg.view() {
                gst::MessageView::Eos(_) => "the shared screen or window went away".to_string(),
                gst::MessageView::Error(e) => format!("screen capture failed: {} ({:?})", e.error(), e.debug()),
                gst::MessageView::Warning(w) => {
                    let from = msg.src().map(|s| s.name().to_string()).unwrap_or_default();
                    debug(format!("share warning from {from}: {} ({:?})", w.error(), w.debug()));
                    continue;
                }
                _ => continue,
            };
            if let Some(app) = weak_app.upgrade() {
                stop_share(&app, &reason);
            }
            break;
        }
    });
    // Windows: we know exactly what was picked, so its sound needs no questions
    #[cfg(target_os = "windows")]
    {
        let _ = since;
        share.start_audio();
    }
    #[cfg(not(target_os = "windows"))]
    if let Some(target) = audio_target(app, since).await {
        share.set_audio_target(target);
    }
    *app.share.lock().unwrap() = Some(share);
    let peers: Vec<_> = app.peers.lock().unwrap().values().cloned().collect();
    for peer in peers {
        attach_media(app, &peer);
    }
}

/// Whose audio goes with this share: what the picker wrapper saw (see picker.rs), or ask.
#[cfg_attr(target_os = "windows", allow(dead_code))] // Linux only (Windows: start_audio)
async fn audio_target(app: &Arc<App>, since: SystemTime) -> Option<picker::Target> {
    if !cfg!(target_os = "linux") {
        app.ui.event(Event::Audio("no audio: sharing an app's sound isn't supported on this system yet".into()));
        return None;
    }
    if let Ok(pid) = std::env::var("HOTARU_FAKE_AUDIO_PID") {
        // tests: like picking the window of this process
        return Some(picker::Target::Window { pid: pid.parse().ok()?, name: "test app".into() });
    }
    if let Some(pick) = picker::last_pick(since) {
        let hypr = picker::Hypr::query().unwrap_or_default();
        match picker::target_for(&pick, &hypr) {
            Some(target) => return Some(target),
            None => app.ui.event(Event::Audio("couldn't tell which app that window belongs to".into())),
        }
    } else if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        app.ui.event(Event::Audio("tip: run `hotaru setup` once, and the audio will match what you pick".into()));
    }
    // ask: the apps playing sound right now
    let streams = match crate::audio::list_app_streams() {
        Ok(s) => s,
        Err(e) => {
            debug(format!("can't list apps' audio: {e:#}"));
            app.ui.event(Event::Audio("no audio (couldn't list the apps playing sound)".into()));
            return None;
        }
    };
    let mut apps: Vec<String> = Vec::new();
    for s in streams.iter().filter(|s| !picker::is_voice_chat(&s.app) && !picker::is_voice_chat(&s.binary)) {
        if !apps.contains(&s.app) {
            apps.push(s.app.clone());
        }
    }
    if apps.is_empty() {
        app.ui.event(Event::Audio("no app is playing sound, so the share has no audio".into()));
        return None;
    }
    let (reply, answer) = tokio::sync::oneshot::channel();
    app.ui.event(Event::AskAudioApp { apps, reply });
    answer.await.ok().flatten().map(|name| picker::Target::App { name })
}

/// Share something else without stopping: viewers keep their connection and just see the new
/// picture (and hear its sound). Cancelling the picker keeps sharing what was shared.
async fn switch_share(app: &Arc<App>) {
    let Some(gpu_frames) = app.share.lock().unwrap().as_ref().map(|s| s.gpu_frames()) else {
        app.say("media", "not sharing (/share first)");
        return;
    };
    app.say("media", "pick what to share instead…");
    let since = SystemTime::now();
    let quality = quality(&app.media.lock().unwrap());
    let source = match crate::share::Source::open(&app.ui, gpu_frames, quality).await {
        Ok(source) => source,
        Err(e) if e.is::<crate::events::Cancelled>() => {
            app.say("media", "still sharing the same thing");
            return;
        }
        Err(e) => {
            app.say("media", &format!("could not switch: {e:#}"));
            return;
        }
    };
    let switched = {
        let mut guard = app.share.lock().unwrap();
        let Some(share) = guard.as_mut() else { return }; // stopped meanwhile
        share.switch_to(source).map(|old_portal| {
            #[cfg(target_os = "windows")]
            share.start_audio(); // the new window's app, or everything for a screen
            (old_portal, share.description.clone())
        })
    };
    match switched {
        Ok((old_portal, description)) => {
            if let Some(portal) = old_portal {
                app.runtime.spawn(portal.close());
            }
            app.say("media", &format!("now sharing: {description}"));
            app.ui.event(Event::Sharing { description });
            #[cfg(not(target_os = "windows"))]
            if let Some(target) = audio_target(app, since).await {
                if let Some(share) = app.share.lock().unwrap().as_ref() {
                    share.set_audio_target(target);
                }
            }
            #[cfg(target_os = "windows")]
            let _ = since;
        }
        Err(e) => stop_share(app, &format!("could not switch: {e:#}")),
    }
}

fn stop_share(app: &Arc<App>, reason: &str) {
    let Some(share) = app.share.lock().unwrap().take() else { return };
    if let Some(portal) = share.stop() {
        app.runtime.spawn(portal.close());
    }
    let peers: Vec<_> = app.peers.lock().unwrap().values().cloned().collect();
    for peer in peers {
        let had_media = match peer.media.lock().unwrap().as_ref() {
            Some(m) => {
                for t in &m.transceivers {
                    t.set_property("direction", WebRTCRTPTransceiverDirection::Inactive);
                }
                true
            }
            None => false,
        };
        if had_media {
            app.signal(&peer, json!({ "stopped": true })); // their tile goes away right now
            negotiate(app, &peer);
        }
    }
    app.ui.event(Event::ShareStopped { reason: reason.to_string() });
}

/// Send our screen and its audio to this peer, if we're sharing and it's our turn to offer
/// (PROTOCOL.md).
fn attach_media(app: &Arc<App>, peer: &Arc<Peer>) {
    if !peer.can_offer.load(Ordering::SeqCst) {
        return; // after we've answered their first offer
    }
    let guard = app.share.lock().unwrap();
    let Some(share) = guard.as_ref() else { return };
    let existing = peer.media.lock().unwrap().as_ref().map(|m| {
        for t in &m.transceivers {
            t.set_property("direction", WebRTCRTPTransceiverDirection::Sendonly);
        }
        Inputs { video: m.inputs.video.clone(), audio: m.inputs.audio.clone() }
    });
    let inputs = match existing {
        Some(inputs) => inputs,
        None => match create_media_out(app, peer) {
            Ok(m) => {
                let inputs = Inputs { video: m.inputs.video.clone(), audio: m.inputs.audio.clone() };
                *peer.media.lock().unwrap() = Some(m);
                inputs
            }
            Err(e) => {
                app.problem("media", format!("could not send to {}: {e:#}", peer.name()));
                return;
            }
        },
    };
    share.add_outputs(&peer.key, &inputs);
    drop(guard);
    negotiate(app, peer);
}

/// Inside this peer's pipeline: appsrc (our H.264 / Opus) → RTP packets → webrtcbin.
fn create_media_out(app: &Arc<App>, peer: &Arc<Peer>) -> Result<MediaOut> {
    let (video_pt, audio_pt) = pick_payload_types(peer);
    // what the offers say, whether or not data has gone through yet.
    // Video: asks browsers to report lost pictures (PLI/FIR): they become keyframe requests. No
    // profile-level-id here: rtph264pay would hold the encoder to that level (see for_browsers).
    let video_prefs = gst::Caps::builder("application/x-rtp")
        .field("media", "video")
        .field("encoding-name", "H264")
        .field("clock-rate", 90000i32)
        .field("payload", video_pt as i32)
        .field("packetization-mode", "1")
        .field("level-asymmetry-allowed", "1")
        .field("rtcp-fb-nack-pli", true)
        .field("rtcp-fb-ccm-fir", true)
        .build();
    // Audio: stereo Opus, like the website sends
    let audio_prefs = gst::Caps::builder("application/x-rtp")
        .field("media", "audio")
        .field("encoding-name", "OPUS")
        .field("clock-rate", 48000i32)
        .field("encoding-params", "2")
        .field("payload", audio_pt as i32)
        .field("minptime", "10")
        .field("useinbandfec", "1")
        .field("stereo", "1")
        .field("sprop-stereo", "1")
        .build();
    let video_pay = gst::ElementFactory::make("rtph264pay")
        .property("pt", video_pt)
        .property("mtu", 1200u32) // leaves room for TURN and VPN headers
        .property("config-interval", -1i32) // SPS/PPS with every keyframe
        .property_from_str("aggregate-mode", "zero-latency")
        .build()
        .context("rtph264pay missing (gst-plugins-good)")?;
    let audio_pay = gst::ElementFactory::make("rtpopuspay").property("pt", audio_pt).build().context("rtpopuspay missing (gst-plugins-good)")?;

    peer.media_waiting.fetch_add(2, Ordering::SeqCst);
    let (video, video_t) = add_input(app, peer, "screen-video", video_pay, &video_prefs, &app.msid)?;
    let (audio, audio_t) = add_input(app, peer, "screen-audio", audio_pay, &audio_prefs, &app.msid)?;

    // their browser lost a picture or just started: the encoder sends a keyframe
    let weak_app = Arc::downgrade(app);
    video.static_pad("src").context("appsrc has no src pad")?.add_probe(gst::PadProbeType::EVENT_UPSTREAM, move |_, info| {
        let is_keyframe_request = info.event().and_then(|e| e.structure()).is_some_and(|s| s.name() == "GstForceKeyUnit");
        if is_keyframe_request {
            if let Some(share) = weak_app.upgrade().as_ref().and_then(|a| a.share.lock().ok()) {
                if let Some(share) = share.as_ref() {
                    debug("keyframe requested by a viewer");
                    share.request_keyframe();
                }
            }
        }
        gst::PadProbeReturn::Ok // appsrc just discards it
    });
    Ok(MediaOut { inputs: Inputs { video, audio }, transceivers: [video_t, audio_t] })
}

/// appsrc → payloader → a new sendonly transceiver of webrtcbin, in our stream (msid).
fn add_input(app: &Arc<App>, peer: &Arc<Peer>, name: &str, pay: gst::Element, prefs: &gst::Caps, msid: &str) -> Result<(gst_app::AppSrc, WebRTCRTPTransceiver)> {
    // timestamps come from the sharing pipeline as they are (same clock: util::use_shared_clock)
    let appsrc = gst_app::AppSrc::builder().name(name).is_live(true).format(gst::Format::Time).build();
    // a stuck connection drops its oldest data instead of piling it up
    crate::util::set_if_supported(appsrc.upcast_ref(), "max-buffers", "60");
    crate::util::set_if_supported(appsrc.upcast_ref(), "leaky-type", "downstream");
    peer.pipeline.add_many([appsrc.upcast_ref(), &pay])?;
    appsrc.link(&pay)?;

    let sink = peer.webrtc.request_pad_simple("sink_%u").context("webrtcbin refused an input")?;
    if sink.find_property("msid").is_some() {
        sink.set_property("msid", msid); // the screen's video and audio: one stream, one tile
    }
    let transceiver = sink.property::<WebRTCRTPTransceiver>("transceiver");
    transceiver.set_property("direction", WebRTCRTPTransceiverDirection::Sendonly);
    transceiver.set_property("codec-preferences", prefs);

    let (weak_app, weak_peer) = (Arc::downgrade(app), Arc::downgrade(peer));
    sink.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        if !matches!(info.event().map(|e| e.type_()), Some(gst::EventType::Caps)) {
            return gst::PadProbeReturn::Ok;
        }
        if let (Some(app), Some(peer)) = (weak_app.upgrade(), weak_peer.upgrade()) {
            if peer.media_waiting.fetch_sub(1, Ordering::SeqCst) == 1 {
                let app2 = app.clone();
                app.runtime.spawn_blocking(move || negotiate(&app2, &peer)); // not on the media thread
            }
        }
        gst::PadProbeReturn::Remove
    });
    pay.link_pads(Some("src"), &peer.webrtc, Some(&sink.name()))?;
    pay.sync_state_with_parent()?;
    appsrc.sync_state_with_parent()?;
    Ok((appsrc, transceiver))
}

/// The RTP payload type for our H.264. With BUNDLE, one number can't mean two codecs on the same
/// connection, so: reuse the number their browser already uses for this exact codec, otherwise
/// take one that hasn't appeared in either side's SDP.
fn pick_payload_types(peer: &Peer) -> (u32, u32) {
    let seen = peer.payload_types.lock().unwrap();
    let video = choose(&seen);
    (video, choose_opus(&seen, video))
}

fn choose(seen: &HashMap<u32, String>) -> u32 {
    let theirs = seen.iter().find(|(_, codec)| {
        let codec = codec.to_ascii_lowercase();
        codec.starts_with("h264/90000") && codec.contains("packetization-mode=1") && codec.contains("profile-level-id=42e0")
    });
    if let Some((pt, _)) = theirs {
        return *pt;
    }
    // numbers Chrome and Firefox don't hand out by default
    [123, 122, 121, 125, 124, 112, 113, 106, 105, 62, 61, 60]
        .into_iter()
        .chain(96..128)
        .find(|pt| !seen.contains_key(pt))
        .unwrap_or(123)
}

/// Opus: their number for it if we've seen one, else 111 (Chrome's) if free.
fn choose_opus(seen: &HashMap<u32, String>, taken: u32) -> u32 {
    if let Some((pt, _)) = seen.iter().find(|(pt, codec)| **pt != taken && codec.to_ascii_lowercase().starts_with("opus/48000")) {
        return *pt;
    }
    [111, 109, 114, 115, 116, 117]
        .into_iter()
        .chain(96..128)
        .find(|pt| *pt != taken && !seen.contains_key(pt))
        .unwrap_or(111)
}

/// Remember which payload type means which codec (see `pick_payload_type`).
fn record_payload_types(peer: &Peer, sdp: &str) {
    record(&mut peer.payload_types.lock().unwrap(), sdp);
}

fn record(seen: &mut HashMap<u32, String>, sdp: &str) {
    for line in sdp.lines() {
        if let Some(rest) = line.strip_prefix("a=rtpmap:") {
            if let Some((pt, codec)) = rest.split_once(' ').and_then(|(pt, c)| Some((pt.parse::<u32>().ok()?, c))) {
                seen.entry(pt).or_insert_with(|| codec.trim().to_string());
            }
        } else if let Some(rest) = line.strip_prefix("a=fmtp:") {
            if let Some((pt, params)) = rest.split_once(' ').and_then(|(pt, p)| Some((pt.parse::<u32>().ok()?, p))) {
                if let Some(codec) = seen.get_mut(&pt) {
                    if !codec.contains(' ') {
                        codec.push(' ');
                        codec.push_str(params.trim());
                    }
                }
            }
        }
    }
}

/// Details browsers need that webrtcbin doesn't write the way they expect:
///  - a=msid in each media section (webrtcbin only puts it in a=ssrc lines); without it a
///    browser doesn't know which stream a track belongs to and doesn't show it
///  - H.264 with profile-level-id=42e0.. (constrained baseline). Firefox compares that text and
///    refuses the video without it, and our encoder writes the same profile as "42c0.." when it
///    does write one.
fn for_browsers(sdp: &str) -> String {
    let mut out = String::with_capacity(sdp.len() + 256);
    let mut section: Vec<String> = Vec::new();
    for line in sdp.split_inclusive("\r\n") {
        if line.starts_with("m=") {
            finish_section(&mut section, &mut out);
        }
        section.push(line.to_string());
    }
    finish_section(&mut section, &mut out);
    out
}

fn finish_section(section: &mut Vec<String>, out: &mut String) {
    let is_media = section.first().is_some_and(|l| l.starts_with("m="));
    if is_media {
        // H.264 payload types in this section
        let h264: Vec<String> = section
            .iter()
            .filter_map(|l| {
                let (pt, codec) = l.strip_prefix("a=rtpmap:")?.split_once(' ')?;
                codec.to_ascii_uppercase().starts_with("H264/").then(|| pt.to_string())
            })
            .collect();
        for pt in &h264 {
            let prefix = format!("a=fmtp:{pt} ");
            match section.iter_mut().find(|l| l.starts_with(&prefix)) {
                Some(fmtp) => *fmtp = with_baseline_profile(fmtp),
                None => {
                    let at = section.iter().position(|l| l.starts_with(&format!("a=rtpmap:{pt} "))).map_or(section.len(), |i| i + 1);
                    section.insert(at, format!("{prefix}packetization-mode=1;profile-level-id=42e01f;level-asymmetry-allowed=1\r\n"));
                }
            }
        }
        let has_msid = section.iter().any(|l| l.starts_with("a=msid:"));
        let ssrc_msid = section.iter().find_map(|l| {
            let (_, value) = l.strip_prefix("a=ssrc:")?.split_once(" msid:")?;
            Some(value.trim_end().to_string())
        });
        if let (false, Some(msid)) = (has_msid, ssrc_msid) {
            section.push(format!("a=msid:{msid}\r\n"));
        }
    }
    for l in section.drain(..) {
        out.push_str(&l);
    }
}

/// "a=fmtp:123 packetization-mode=1;profile-level-id=42c01f" → "…42e01f"; adds it if missing.
fn with_baseline_profile(fmtp: &str) -> String {
    let (body, end) = fmtp.split_at(fmtp.trim_end().len());
    let key = "profile-level-id=";
    match body.find(key) {
        Some(i) => {
            let v = i + key.len();
            let mut s = body.to_string();
            // 42 = baseline family; the next byte holds the constraint flags
            if s.get(v..v + 2).is_some_and(|p| p.eq_ignore_ascii_case("42")) && s.get(v + 4..v + 6).is_some() {
                s.replace_range(v + 2..v + 4, "e0");
            }
            s + end
        }
        None => format!("{body};{key}42e01f{end}"),
    }
}

// ---------------------------------------------------------------------------------------------
// chat

#[derive(Default)]
struct Chat {
    log: Vec<ChatMsg>, // sorted by ts
    seen: HashSet<String>,
}

impl Chat {
    /// Adds a message unless we've seen its id; returns whether it was new.
    fn add(&mut self, m: ChatMsg) -> bool {
        if !self.seen.insert(m.id.clone()) {
            return false;
        }
        let i = self.log.partition_point(|x| x.ts <= m.ts);
        self.log.insert(i, m);
        if self.log.len() > MAX_HISTORY {
            let oldest = self.log.remove(0);
            self.seen.remove(&oldest.id);
        }
        true
    }
}

/// A thumbnail's most characters (the website's limit too).
const MAX_THUMB_CHARS: usize = 60_000;

/// Validate a chat frame from a peer, with the same limits as the website.
fn parse_chat(v: &Value) -> Option<ChatMsg> {
    if v["type"] != "chat" {
        return None;
    }
    let id = v["id"].as_str()?;
    let text = truncate(v["text"].as_str().unwrap_or(""), 2000);
    let file = v.get("file").and_then(|f| {
        // a picture's thumbnail: a JPEG data URL, kept small (PROTOCOL.md: Files)
        let thumb = f["thumb"].as_str().filter(|t| t.starts_with("data:image/jpeg;base64,") && t.len() <= MAX_THUMB_CHARS);
        let side = |k: &str| f[k].as_u64().filter(|v| *v <= 100_000).unwrap_or(0) as u32;
        Some(crate::events::FileInfo {
            name: crate::files::safe_name(f["name"].as_str()?),
            size: f["size"].as_u64()?,
            from: truncate(f["from"].as_str()?, 64),
            thumb: thumb.map(str::to_string),
            w: if thumb.is_some() { side("w") } else { 0 },
            h: if thumb.is_some() { side("h") } else { 0 },
        })
    });
    if text.trim().is_empty() && file.is_none() {
        return None;
    }
    Some(ChatMsg {
        id: truncate(id, 64),
        ts: v["ts"].as_f64().map(|t| t as i64).unwrap_or_else(now_ms),
        name: truncate(v["name"].as_str().unwrap_or("anon"), 32),
        text,
        file,
    })
}

fn chat_json(m: &ChatMsg) -> String {
    let mut frame = json!({ "type": "chat", "id": m.id, "ts": m.ts, "name": m.name, "text": m.text });
    if let Some(f) = &m.file {
        frame["file"] = json!({ "name": f.name, "size": f.size, "from": f.from });
        if let Some(thumb) = &f.thumb {
            frame["file"]["thumb"] = json!(thumb);
            frame["file"]["w"] = json!(f.w);
            frame["file"]["h"] = json!(f.h);
        }
    }
    frame.to_string()
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn setup_chat_channel(app: &Arc<App>, peer: &Arc<Peer>, dc: WebRTCDataChannel) {
    *peer.dc.lock().unwrap() = Some(dc.clone());
    // an old connection (from before a server reconnect) whose chat closes: they left
    let (weak_app, weak_peer) = (Arc::downgrade(app), Arc::downgrade(peer));
    dc.connect_on_close(move |_| {
        if let (Some(app), Some(peer)) = (weak_app.upgrade(), weak_peer.upgrade()) {
            if peer.orphan.load(Ordering::SeqCst) {
                let app2 = app.clone();
                app.runtime.spawn_blocking(move || drop_orphan(&app2, &peer, PeerChange::Left));
            }
        }
    });
    if peer.can_offer.load(Ordering::SeqCst) {
        // an offer may have been waiting for this channel. Not from inside webrtcbin's
        // "on-data-channel" callback though (webrtcbin is locked there): from another thread
        let (app2, peer2) = (app.clone(), peer.clone());
        app.runtime.spawn_blocking(move || negotiate(&app2, &peer2));
    }
    let weak_app = Arc::downgrade(app);
    // whoever is already here sends the newcomer the recent history (duplicates are dropped by id)
    let sync_history = {
        let weak_app = weak_app.clone();
        move |dc: &WebRTCDataChannel| {
            let Some(app) = weak_app.upgrade() else { return };
            for m in app.chat.lock().unwrap().log.iter() {
                dc.send_string(Some(&chat_json(m)));
            }
            dc.send_string(Some(&voice_json(&app.voice_state.lock().unwrap())));
        }
    };
    // webrtcbin sometimes loses the first messages that arrive on a channel it's still setting
    // up (seen ~1 in 25 joins, upstream race), and their history is exactly those. So once our
    // side is open we also ask for it again ("sync"); duplicates are dropped by id.
    let on_open = {
        let sync_history = sync_history.clone();
        move |dc: &WebRTCDataChannel| {
            sync_history(dc);
            dc.send_string(Some(&json!({ "type": "sync" }).to_string()));
        }
    };
    dc.connect_on_open(on_open.clone());
    if dc.property::<gst_webrtc::WebRTCDataChannelState>("ready-state") == gst_webrtc::WebRTCDataChannelState::Open {
        on_open(&dc);
    }
    let weak_for_data = weak_app.clone();
    let weak_voice_peer = Arc::downgrade(peer);
    dc.connect_on_message_data(move |_, data| {
        if let (Some(app), Some(data)) = (weak_for_data.upgrade(), data) {
            receive_file_data(&app, &data);
        }
    });
    dc.connect_on_message_string(move |dc, text| {
        let (Some(app), Some(text)) = (weak_app.upgrade(), text) else { return };
        let Ok(frame) = serde_json::from_str::<Value>(text) else { return };
        if frame["type"] == "sync" {
            sync_history(dc);
            return;
        }
        if frame["type"] == "typing" {
            if let Some(peer) = weak_voice_peer.upgrade() {
                app.ui.event(Event::Typing { name: peer.name() });
            }
            return;
        }
        if frame["type"] == "voice" {
            let Some(peer) = weak_voice_peer.upgrade() else { return };
            let state = VoiceState {
                on: frame["on"].as_bool().unwrap_or(false),
                muted: frame["muted"].as_bool().unwrap_or(false),
                deaf: frame["deaf"].as_bool().unwrap_or(false),
            };
            let changed = peer.voice_state.lock().unwrap().replace(state) != Some(state);
            if changed {
                app.ui.event(Event::VoiceState { id: peer.key.clone(), name: peer.name(), state });
            }
            return;
        }
        let tid = frame["tid"].as_str().and_then(crate::files::parse_tid);
        match (frame["type"].as_str(), tid) {
            (Some("file-get"), Some(tid)) => return serve_file(&app, dc, frame["id"].as_str().unwrap_or(""), tid),
            (Some("file-cancel"), Some(tid)) => {
                if let Some(stop) = app.files.sending.lock().unwrap().get(&tid) {
                    stop.store(true, Ordering::SeqCst);
                }
                return;
            }
            (Some("file-error"), Some(tid)) => {
                let why = truncate(frame["reason"].as_str().unwrap_or("they couldn't send it"), 200);
                return fail_download(&app, &tid, why);
            }
            _ => {}
        }
        let Some(m) = parse_chat(&frame) else { return };
        if app.chat.lock().unwrap().add(m.clone()) {
            // a small GIF: fetched by itself, to play in the chat
            let gif = m.file.as_ref().is_some_and(|f| crate::preview::is_gif(&f.name) && f.size <= crate::preview::GIF_AUTO_BYTES);
            let id = m.id.clone();
            app.ui.event(Event::Chat { msg: m, mine: false });
            // (the terminal shows no pictures; HOTARU_FETCH_PREVIEWS: it fetches them anyway, for tests)
            if gif && (app.ui.wants_media() || std::env::var_os("HOTARU_FETCH_PREVIEWS").is_some()) {
                let app2 = app.clone();
                app.runtime.spawn_blocking(move || get_file(&app2, &id, true));
            }
        }
    });
}

fn send_chat(app: &Arc<App>, text: &str) {
    let m = ChatMsg {
        id: uuid::Uuid::new_v4().to_string(),
        ts: now_ms(),
        name: app.name.clone(),
        text: truncate(&crate::emoji::shortcodes(text), 2000),
        file: None,
    };
    post_chat(app, m);
}

fn post_chat(app: &Arc<App>, m: ChatMsg) {
    app.chat.lock().unwrap().add(m.clone());
    let frame = chat_json(&m);
    app.ui.event(Event::Chat { msg: m, mine: true });
    broadcast(app, &frame);
}

/// A frame on everyone's chat channel; old connections too: chat goes directly to them, no
/// server needed.
fn broadcast(app: &Arc<App>, frame: &str) {
    for peer in app.all_peers() {
        if let Some(dc) = peer.dc.lock().unwrap().as_ref() {
            if dc.property::<gst_webrtc::WebRTCDataChannelState>("ready-state") == gst_webrtc::WebRTCDataChannelState::Open {
                dc.send_string(Some(frame));
            }
        }
    }
}

// ---- voice (PROTOCOL.md: Voice) ----------------------------------------------------------

/// The terminal's /set (the window's settings menu).
fn set(media: &mut MediaSettings, what: &str) -> Result<()> {
    let (key, value) = what.split_once(' ').map(|(k, v)| (k, v.trim())).unwrap_or((what, ""));
    let on = || match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => bail!("{key} is on or off"),
    };
    match key {
        "mic" => media.mic = if value == "default" { String::new() } else { value.to_string() },
        "noise" => media.noise_suppression = on()?,
        "gain" => media.auto_gain = on()?,
        "volume" => media.mic_volume = value.parse::<u32>().ok().filter(|v| *v <= 200).context("volume is a percentage, 0 to 200")?,
        "height" => media.max_height = value.parse().context("height is a number of pixels, or 0")?,
        "fps" => media.fps = value.parse::<u32>().ok().filter(|f| (1..=60).contains(f)).context("fps is 1 to 60")?,
        _ => bail!("no setting {key:?}"),
    }
    Ok(())
}

fn quality(media: &MediaSettings) -> crate::share::Quality {
    crate::share::Quality { max_height: media.max_height, fps: media.fps }
}

fn mic_settings(media: &MediaSettings) -> crate::voice::MicSettings {
    crate::voice::MicSettings {
        device: media.mic.clone(),
        noise_suppression: media.noise_suppression,
        auto_gain: media.auto_gain,
        // automatic volume sets the level itself: our own volume then stays out of it
        volume: if media.auto_gain && crate::voice::processing_available() { 1.0 } else { media.mic_volume.min(200) as f64 / 100.0 },
    }
}

/// The settings menu changed something: a microphone in use switches at once (everyone keeps
/// hearing us); the stream settings are for the next share or switch.
fn change_settings(app: &Arc<App>, media: MediaSettings) {
    let old = std::mem::replace(&mut *app.media.lock().unwrap(), media.clone());
    if old.mic_volume != media.mic_volume {
        if let Some(voice) = app.voice.lock().unwrap().as_ref() {
            voice.set_volume(mic_settings(&media).volume);
        }
    }
    if !old.voice_changed(&media) {
        return;
    }
    let mut voice = app.voice.lock().unwrap();
    let Some(current) = voice.as_ref() else { return };
    match current.restart(&mic_settings(&media)) {
        Ok(new) => {
            if let Some(old) = voice.replace(new) {
                old.close();
            }
            drop(voice);
            app.say("voice", "microphone switched");
        }
        Err(e) => {
            drop(voice);
            app.problem("voice", format!("couldn't switch the microphone: {e:#}"));
        }
    }
}

fn join_voice(app: &Arc<App>) {
    if app.voice.lock().unwrap().is_some() {
        return;
    }
    let weak = Arc::downgrade(app);
    let mic = mic_settings(&app.media.lock().unwrap());
    let voice = match crate::voice::Voice::start(&mic, move |speaking| {
        if let Some(app) = weak.upgrade() {
            app.ui.event(Event::Speaking { id: crate::events::ME.into(), speaking });
        }
    }) {
        Ok(voice) => voice,
        Err(e) => return app.problem("voice", format!("couldn't use your microphone: {e:#}")),
    };
    *app.voice.lock().unwrap() = Some(voice);
    set_voice(app, |v| *v = VoiceState { on: true, muted: false, deaf: false });
    for peer in app.peers.lock().unwrap().values().cloned().collect::<Vec<_>>() {
        attach_voice(app, &peer);
    }
}

fn leave_voice(app: &Arc<App>) {
    let Some(voice) = app.voice.lock().unwrap().take() else { return };
    voice.stop();
    for peer in app.peers.lock().unwrap().values().cloned().collect::<Vec<_>>() {
        let had = match peer.voice_out.lock().unwrap().as_ref() {
            Some((_, transceiver)) => {
                transceiver.set_property("direction", WebRTCRTPTransceiverDirection::Inactive);
                true
            }
            None => false,
        };
        if had {
            negotiate(app, &peer);
        }
    }
    set_voice(app, |v| *v = VoiceState::default());
}

/// Change our voice state, apply it (mic, others' voices) and tell everyone.
fn set_voice(app: &Arc<App>, change: impl FnOnce(&mut VoiceState)) {
    let state = {
        let mut current = app.voice_state.lock().unwrap();
        let mut next = *current;
        change(&mut next);
        if !next.on {
            next = VoiceState::default(); // muting or deafening outside voice does nothing
        }
        if next == *current {
            return;
        }
        *current = next;
        next
    };
    if let Some(voice) = app.voice.lock().unwrap().as_ref() {
        voice.set_muted(state.muted || state.deaf);
    }
    for peer in app.all_peers() {
        if let Some(volume) = peer.voice_in.lock().unwrap().as_ref() {
            volume.set_property("mute", state.deaf || !state.on); // in voice to hear it
        }
    }
    let frame = voice_json(&state);
    for peer in app.all_peers() {
        if let Some(dc) = peer.dc.lock().unwrap().as_ref() {
            if dc.property::<gst_webrtc::WebRTCDataChannelState>("ready-state") == gst_webrtc::WebRTCDataChannelState::Open {
                dc.send_string(Some(&frame));
            }
        }
    }
    app.ui.event(Event::VoiceState { id: crate::events::ME.into(), name: app.name.clone(), state });
}

fn voice_json(state: &VoiceState) -> String {
    json!({ "type": "voice", "on": state.on, "muted": state.muted, "deaf": state.deaf }).to_string()
}

/// Send our voice to this peer, if we're in voice and it's our turn to offer (as attach_media).
fn attach_voice(app: &Arc<App>, peer: &Arc<Peer>) {
    if !peer.can_offer.load(Ordering::SeqCst) || peer.orphan.load(Ordering::SeqCst) {
        return;
    }
    let guard = app.voice.lock().unwrap();
    let Some(voice) = guard.as_ref() else { return };
    let existing = peer.voice_out.lock().unwrap().as_ref().map(|(appsrc, transceiver)| {
        transceiver.set_property("direction", WebRTCRTPTransceiverDirection::Sendonly);
        appsrc.clone()
    });
    let appsrc = match existing {
        Some(appsrc) => appsrc,
        None => match create_voice_out(app, peer) {
            Ok((appsrc, transceiver)) => {
                *peer.voice_out.lock().unwrap() = Some((appsrc.clone(), transceiver));
                appsrc
            }
            Err(e) => {
                drop(guard);
                return app.problem("voice", format!("could not send your voice to {}: {e:#}", peer.name()));
            }
        },
    };
    voice.add_output(&peer.key, &appsrc);
    drop(guard);
    negotiate(app, peer);
}

/// Inside this peer's pipeline: appsrc (our voice, Opus) → RTP → webrtcbin, in our voice stream.
fn create_voice_out(app: &Arc<App>, peer: &Arc<Peer>) -> Result<(gst_app::AppSrc, WebRTCRTPTransceiver)> {
    let (_, pt) = pick_payload_types(peer);
    let prefs = gst::Caps::builder("application/x-rtp")
        .field("media", "audio")
        .field("encoding-name", "OPUS")
        .field("clock-rate", 48000i32)
        .field("encoding-params", "2")
        .field("payload", pt as i32)
        .field("minptime", "10")
        .field("useinbandfec", "1")
        .build();
    let pay = gst::ElementFactory::make("rtpopuspay").property("pt", pt).build().context("rtpopuspay missing (gst-plugins-good)")?;
    peer.media_waiting.fetch_add(1, Ordering::SeqCst);
    add_input(app, peer, "voice", pay, &prefs, &app.voice_msid).inspect_err(|_| {
        peer.media_waiting.fetch_sub(1, Ordering::SeqCst);
    })
}

/// The stream (msid) of the media section with this mid, in an SDP.
fn msid_for_mid(sdp: &str, mid: &str) -> Option<String> {
    let mid_line = format!("a=mid:{mid}");
    let section = sdp.split("\nm=").find(|section| section.lines().any(|l| l.trim_end() == mid_line))?;
    section.lines().find_map(|l| {
        let l = l.trim_end();
        if let Some(rest) = l.strip_prefix("a=msid:") {
            return rest.split_whitespace().next().map(String::from);
        }
        let (_, rest) = l.strip_prefix("a=ssrc:")?.split_once(" msid:")?;
        rest.split_whitespace().next().map(String::from)
    })
}

/// Which stream an incoming pad belongs to (its transceiver's mid, looked up in their SDP).
fn incoming_stream(webrtc: &gst::Element, pad: &gst::Pad) -> Option<String> {
    pad.find_property("transceiver")?;
    let transceiver = pad.property::<Option<WebRTCRTPTransceiver>>("transceiver")?;
    let mid = transceiver.property::<Option<String>>("mid")?;
    let remote = webrtc.property::<Option<WebRTCSessionDescription>>("remote-description")?;
    msid_for_mid(&remote.sdp().as_text().ok()?, &mid)
}

// ---- files (PROTOCOL.md: Files) ----------------------------------------------------------

/// Offer a file to the room: a chat message others can download it from.
fn send_file(app: &Arc<App>, path: &std::path::Path) {
    let size = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => meta.len(),
        _ => return app.ui.event(Event::Problem("room", format!("can't share {}: not a file", path.display()))),
    };
    let name = crate::files::safe_name(&path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let m = ChatMsg {
        id: uuid::Uuid::new_v4().to_string(),
        ts: now_ms(),
        name: app.name.clone(),
        text: format!("📎 {name} ({})", crate::files::human_size(size)),
        file: Some({
            let thumb = crate::preview::thumbnail(path);
            let (w, h) = thumb.as_ref().map(|t| (t.1, t.2)).unwrap_or((0, 0));
            crate::events::FileInfo { name, size, from: app.cid.clone(), thumb: thumb.map(|t| t.0), w, h }
        }),
    };
    app.files.offered.lock().unwrap().insert(m.id.clone(), path.to_path_buf());
    post_chat(app, m);
}

/// Download the file offered in chat message `id`, from whoever shared it, into Downloads (or,
/// for a GIF to play in the chat: `preview`, quietly into a temporary folder).
fn get_file(app: &Arc<App>, id: &str, preview: bool) {
    let fail = |why: String| {
        if preview {
            debug(format!("GIF preview {id}: {why}"));
        } else {
            app.ui.event(Event::File { id: id.to_string(), state: FileState::Failed(why) })
        }
    };
    let offer = app.chat.lock().unwrap().log.iter().find(|m| m.id == id).cloned();
    let Some((m, f)) = offer.and_then(|m| Some((m.clone(), m.file?))) else { return fail("no such file".into()) };
    if app.files.incoming.lock().unwrap().values().any(|d| d.offer == id && d.preview == preview) {
        return; // already coming
    }
    let open = |p: &Arc<Peer>| {
        p.dc.lock().unwrap().as_ref().is_some_and(|dc| {
            dc.property::<gst_webrtc::WebRTCDataChannelState>("ready-state") == gst_webrtc::WebRTCDataChannelState::Open
        })
    };
    let Some(peer) = app.all_peers().into_iter().find(|p| *p.cid.lock().unwrap() == f.from && open(p)) else {
        return fail(format!("{} isn't in the room anymore", m.name));
    };
    let dir = if preview { crate::files::previews_dir() } else { crate::files::downloads_dir() };
    let _ = std::fs::create_dir_all(&dir);
    let dest = crate::files::free_path(&dir, &f.name);
    let part = crate::files::part_of(&dest);
    let file = match std::fs::File::create(&part) {
        Ok(file) => file,
        Err(e) => return fail(format!("can't save to {}: {e}", dir.display())),
    };
    let tid = crate::files::new_tid();
    app.files.incoming.lock().unwrap().insert(
        tid,
        crate::files::Incoming {
            offer: id.to_string(),
            from: f.from.clone(),
            size: f.size,
            got: 0,
            shown: 0,
            shown_at: Instant::now(),
            speed: 0,
            rate_from: (Instant::now(), 0),
            last: Instant::now(),
            preview,
            file,
            part,
            dest,
        },
    );
    if !preview {
        app.ui.event(Event::File { id: id.to_string(), state: FileState::Downloading { percent: 0, speed: 0 } });
    }
    if f.size == 0 {
        return finish_download(app, &tid);
    }
    if let Some(dc) = peer.dc.lock().unwrap().as_ref() {
        dc.send_string(Some(&json!({ "type": "file-get", "id": id, "tid": crate::files::hex(&tid) }).to_string()));
    }
    // a transfer that stops coming (they left, their app closed) fails instead of hanging
    let app = app.clone();
    app.runtime.clone().spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let stalled = match app.files.incoming.lock().unwrap().get(&tid) {
                None => return, // done, failed or cancelled
                Some(d) => {
                    let here = app.all_peers().iter().any(|p| *p.cid.lock().unwrap() == d.from);
                    if !here { Some("they left before it finished") } else if d.last.elapsed() > Duration::from_secs(30) { Some("it stopped coming") } else { None }
                }
            };
            if let Some(why) = stalled {
                return fail_download(&app, &tid, why.to_string());
            }
        }
    });
}

/// Stop downloading the file in chat message `id`.
fn cancel_file(app: &Arc<App>, id: &str) {
    let found = {
        let mut incoming = app.files.incoming.lock().unwrap();
        let tid = incoming.iter().find(|(_, d)| d.offer == id).map(|(tid, _)| *tid);
        tid.and_then(|tid| incoming.remove(&tid).map(|d| (tid, d)))
    };
    let Some((tid, d)) = found else { return };
    drop(d.file);
    let _ = std::fs::remove_file(&d.part);
    for peer in app.all_peers().iter().filter(|p| *p.cid.lock().unwrap() == d.from) {
        if let Some(dc) = peer.dc.lock().unwrap().as_ref() {
            dc.send_string(Some(&json!({ "type": "file-cancel", "tid": crate::files::hex(&tid) }).to_string()));
        }
    }
    app.ui.event(Event::File { id: id.to_string(), state: FileState::Cancelled });
}

fn fail_download(app: &Arc<App>, tid: &crate::files::Tid, why: String) {
    let Some(d) = app.files.incoming.lock().unwrap().remove(tid) else { return };
    drop(d.file);
    let _ = std::fs::remove_file(&d.part);
    if d.preview {
        return debug(format!("GIF preview {}: {why}", d.offer));
    }
    app.ui.event(Event::File { id: d.offer, state: FileState::Failed(why) });
}

fn finish_download(app: &Arc<App>, tid: &crate::files::Tid) {
    let Some(d) = app.files.incoming.lock().unwrap().remove(tid) else { return };
    let crate::files::Incoming { offer, mut file, part, dest, preview, .. } = d;
    let saved = std::io::Write::flush(&mut file).and_then(|_| {
        drop(file);
        std::fs::rename(&part, &dest)
    });
    if preview {
        return match saved {
            Ok(()) => app.ui.event(Event::Preview { id: offer, path: dest }),
            Err(e) => debug(format!("GIF preview {offer}: {e}")),
        };
    }
    let state = match saved {
        Ok(()) => FileState::Done(dest),
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            FileState::Failed(format!("couldn't save it: {e}"))
        }
    };
    app.ui.event(Event::File { id: offer, state });
}

/// A piece of a file we're downloading (binary frame: transfer id, then the bytes).
fn receive_file_data(app: &Arc<App>, data: &[u8]) {
    if data.len() < 16 {
        return;
    }
    let tid: crate::files::Tid = data[..16].try_into().unwrap();
    let (progress, finished, broken) = {
        let mut incoming = app.files.incoming.lock().unwrap();
        let Some(d) = incoming.get_mut(&tid) else { return }; // cancelled, or not ours
        let bytes = &data[16..];
        let room = d.size.saturating_sub(d.got) as usize;
        match std::io::Write::write_all(&mut d.file, &bytes[..bytes.len().min(room)]) {
            Err(e) => (None, false, Some(format!("couldn't write it: {e}"))),
            Ok(()) => {
                d.got += bytes.len().min(room) as u64;
                d.last = Instant::now();
                let percent = (d.got * 100 / d.size.max(1)) as u8;
                let faster = crate::files::measure(&mut d.speed, &mut d.rate_from, d.got);
                // the window redraws for each: a new percentage or speed, at most 4 times a second
                let progress = (!d.preview && (percent != d.shown || faster) && d.shown_at.elapsed() >= Duration::from_millis(250)).then(|| {
                    d.shown = percent;
                    d.shown_at = Instant::now();
                    (d.offer.clone(), percent, d.speed)
                });
                (progress, d.got >= d.size, None)
            }
        }
    };
    if let Some(why) = broken {
        return fail_download(app, &tid, why);
    }
    if finished {
        return finish_download(app, &tid);
    }
    if let Some((id, percent, speed)) = progress {
        app.ui.event(Event::File { id, state: FileState::Downloading { percent, speed } });
    }
}

/// Someone asked for a file we shared: send it to them, paced so chat stays quick.
fn serve_file(app: &Arc<App>, dc: &WebRTCDataChannel, id: &str, tid: crate::files::Tid) {
    let refuse = |why: &str| {
        dc.send_string(Some(&json!({ "type": "file-error", "tid": crate::files::hex(&tid), "reason": why }).to_string()))
    };
    let Some(path) = app.files.offered.lock().unwrap().get(id).cloned() else {
        return refuse("that file isn't shared anymore (the app was restarted)");
    };
    let mut file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(_) => return refuse("the file isn't there anymore"),
    };
    let stop = Arc::new(AtomicBool::new(false));
    app.files.sending.lock().unwrap().insert(tid, stop.clone());
    let (app, dc) = (app.clone(), dc.clone());
    std::thread::spawn(move || {
        use std::io::Read;
        let open = |dc: &WebRTCDataChannel| {
            dc.property::<gst_webrtc::WebRTCDataChannelState>("ready-state") == gst_webrtc::WebRTCDataChannelState::Open
        };
        let mut buf = vec![0u8; 16 + crate::files::CHUNK];
        buf[..16].copy_from_slice(&tid);
        'send: loop {
            while dc.buffered_amount() > crate::files::MAX_BUFFERED {
                if stop.load(Ordering::SeqCst) || !open(&dc) {
                    break 'send;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            if stop.load(Ordering::SeqCst) || !open(&dc) {
                break;
            }
            match file.read(&mut buf[16..]) {
                Ok(0) => break,
                Ok(n) => dc.send_data(Some(&gst::glib::Bytes::from(&buf[..16 + n]))),
                Err(_) => {
                    let _ = dc.send_string(Some(
                        &json!({ "type": "file-error", "tid": crate::files::hex(&tid), "reason": "couldn't read the file" })
                            .to_string(),
                    ));
                    break;
                }
            }
        }
        app.files.sending.lock().unwrap().remove(&tid);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: &str, ts: i64) -> ChatMsg {
        ChatMsg { id: id.into(), ts, name: "x".into(), text: "hi".into(), file: None }
    }

    #[test]
    fn finds_the_stream_of_a_media_section() {
        let sdp = "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:0\r\n\
                   m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\na=msid:hotaru-voice-{abc} {t1}\r\n\
                   m=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:2\r\na=ssrc:5 msid:screen-x t2\r\n\
                   m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:10\r\na=msid:screen-x t3\r\n";
        assert_eq!(msid_for_mid(sdp, "1").as_deref(), Some("hotaru-voice-{abc}"));
        assert_eq!(msid_for_mid(sdp, "2").as_deref(), Some("screen-x"), "from an ssrc line");
        assert_eq!(msid_for_mid(sdp, "10").as_deref(), Some("screen-x"), "mid 1 isn't mid 10");
        assert_eq!(msid_for_mid(sdp, "0"), None);
        assert_eq!(msid_for_mid(sdp, "7"), None);
    }

    #[test]
    fn sdp_for_browsers() {
        let sdp = "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:0\r\n\
                   m=video 0 UDP/TLS/RTP/SAVPF 123\r\na=sendonly\r\na=rtpmap:123 H264/90000\r\n\
                   a=ssrc:1 msid:hotaru-x webrtctransceiver8\r\na=mid:video0\r\n";
        let out = for_browsers(sdp);
        assert!(out.contains("a=rtpmap:123 H264/90000\r\na=fmtp:123 packetization-mode=1;profile-level-id=42e01f;level-asymmetry-allowed=1\r\n"));
        assert!(out.ends_with("a=mid:video0\r\na=msid:hotaru-x webrtctransceiver8\r\n"));
        assert_eq!(out.matches("a=msid:").count(), 1, "only in the video section");
        assert_eq!(for_browsers(&out), out, "applying it twice changes nothing");
        assert_eq!(with_baseline_profile("a=fmtp:96 packetization-mode=1;profile-level-id=42C02A\r\n"), "a=fmtp:96 packetization-mode=1;profile-level-id=42e02A\r\n");
        assert_eq!(with_baseline_profile("a=fmtp:96 profile-level-id=640c1f\r\n"), "a=fmtp:96 profile-level-id=640c1f\r\n", "high profile untouched");
        assert_eq!(with_baseline_profile("a=fmtp:96 packetization-mode=1\r\n"), "a=fmtp:96 packetization-mode=1;profile-level-id=42e01f\r\n");
    }

    #[test]
    fn payload_type_reuses_theirs_or_avoids_theirs() {
        let sdp = "a=rtpmap:96 VP8/90000\r\na=rtpmap:106 H264/90000\r\na=fmtp:106 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n\
                   a=rtpmap:123 red/90000\r\n";
        let mut seen = HashMap::new();
        record(&mut seen, sdp);
        assert_eq!(choose(&seen), 106, "same codec as their browser: same number");
        assert_eq!(choose_opus(&seen, 106), 111);
        record(&mut seen, "a=rtpmap:109 opus/48000/2\r\n");
        assert_eq!(choose_opus(&seen, 106), 109, "Firefox's number for Opus");
        let mut seen = HashMap::new();
        record(&mut seen, "a=rtpmap:123 red/90000\r\na=rtpmap:122 ulpfec/90000\r\n");
        assert_eq!(choose(&seen), 121, "a number they don't use");
    }

    #[test]
    fn chat_dedupes_sorts_and_caps() {
        let mut chat = Chat::default();
        assert!(chat.add(msg("b", 20)));
        assert!(chat.add(msg("a", 10)));
        assert!(!chat.add(msg("a", 10)), "same id twice (history from two peers)");
        assert_eq!(chat.log.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        for i in 0..MAX_HISTORY + 5 {
            chat.add(msg(&format!("m{i}"), 100 + i as i64));
        }
        assert_eq!(chat.log.len(), MAX_HISTORY);
    }

    #[test]
    fn chat_frames_are_validated_like_the_website() {
        let ok = json!({ "type": "chat", "id": "1", "ts": 5.0, "name": "Suélen", "text": "oi" });
        assert_eq!(parse_chat(&ok).unwrap().name, "Suélen");
        assert!(parse_chat(&json!({ "type": "chat", "id": "1", "ts": 5, "name": "x", "text": "   " })).is_none());
        assert!(parse_chat(&json!({ "type": "other" })).is_none());
        let long = json!({ "type": "chat", "id": "1", "ts": 5, "name": "x", "text": "é".repeat(3000) });
        assert_eq!(parse_chat(&long).unwrap().text.chars().count(), 2000);
        let back: Value = serde_json::from_str(&chat_json(&parse_chat(&ok).unwrap())).unwrap();
        assert_eq!(back["text"], "oi");
    }
}
