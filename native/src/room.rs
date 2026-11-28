//! Joining a Telinha room from the native app (step 4c, part 1: connection + chat).
//!
//! Speaks PROTOCOL.md, exactly like the website: encrypted signaling through the server's
//! WebSocket, one webrtcbin per person, the "chat" data channel, the newcomer makes the first
//! offer, and the peer with the higher id is "polite" when offers collide.
//!
//!   cargo run --release -- join "https://…onrender.com/#room.secret" --name Lucas
//! Type a line + Enter to chat, /quit to leave. Incoming screens are received (and counted) but
//! not shown yet. TELINHA_DEBUG=1 logs negotiation, TELINHA_DEBUG=sdp also prints every SDP.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use gst::prelude::*;
use gst_webrtc::{WebRTCDataChannel, WebRTCPeerConnectionState, WebRTCSDPType, WebRTCSessionDescription, WebRTCSignalingState};
use gstreamer as gst;
use gstreamer_sdp as gst_sdp;
use gstreamer_webrtc as gst_webrtc;
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::crypto::Room;

pub const USAGE: &str = "join <room link> [--name NAME]";

const MAX_HISTORY: usize = 200;

struct Options {
    link: String,
    name: String,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Options> {
    let mut link = None;
    let mut name = std::env::var("USER").unwrap_or_else(|_| "anon".into());
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--name" => name = args.next().context("--name needs a value")?,
            other if link.is_none() && !other.starts_with("--") => link = Some(other.to_string()),
            other => bail!("unknown option {other}\nusage: telinha {USAGE}"),
        }
    }
    let name = truncate(name.trim(), 32);
    Ok(Options { link: link.context(format!("usage: telinha {USAGE}"))?, name: if name.is_empty() { "anon".into() } else { name } })
}

/// TELINHA_DEBUG=1 prints every negotiation step.
fn debug(msg: impl AsRef<str>) {
    static ON: OnceLock<bool> = OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("TELINHA_DEBUG").is_some()) {
        eprintln!("[debug] {}", msg.as_ref());
    }
}

/// TELINHA_DEBUG=sdp also prints every SDP in full.
fn debug_sdp() -> bool {
    std::env::var("TELINHA_DEBUG").is_ok_and(|v| v == "sdp")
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

fn truncate(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// Shared by the WebSocket task, the keyboard task and GStreamer's callback threads.
struct App {
    room: Room,
    name: String,
    my_id: OnceLock<String>,
    /// JSON text frames for the server, written in order by one task
    out: mpsc::UnboundedSender<String>,
    peers: Mutex<HashMap<String, Arc<Peer>>>,
    chat: Mutex<Chat>,
    ice: Ice,
}

impl App {
    fn my_id(&self) -> &str {
        self.my_id.get().map(String::as_str).unwrap_or("")
    }

    /// Encrypt a payload for one peer and queue it for the server.
    fn signal(&self, to: &str, payload: Value) {
        let sealed = self.room.seal(payload.to_string().as_bytes(), self.my_id(), to);
        let _ = self.out.send(json!({ "type": "signal", "to": to, "data": sealed }).to_string());
    }

    fn peer(&self, id: &str) -> Option<Arc<Peer>> {
        self.peers.lock().unwrap().get(id).cloned()
    }
}

/// One person in the room and our WebRTC connection to them.
struct Peer {
    id: String,
    polite: bool,
    pipeline: gst::Pipeline,
    webrtc: gst::Element,
    name: Mutex<String>,
    /// joined after us: announce "X joined" once their encrypted hello arrives
    is_new: AtomicBool,
    making_offer: AtomicBool,
    ignore_offer: AtomicBool,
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
}

impl Peer {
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

pub async fn join(args: impl Iterator<Item = String>) -> Result<()> {
    let opts = parse_args(args)?;
    check_plugins()?;
    let room = Room::from_link(&opts.link)?;
    let ice = fetch_ice(&room.origin).await;

    let (ws, _) = tokio_tungstenite::connect_async(&room.ws_url)
        .await
        .with_context(|| format!("could not connect to {}", room.ws_url))?;
    let (mut ws_tx, mut ws_rx) = ws.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();

    let app = Arc::new(App {
        room,
        name: opts.name,
        my_id: OnceLock::new(),
        out: out_tx.clone(),
        peers: Mutex::default(),
        chat: Mutex::default(),
        ice,
    });

    // everything for the server goes through one writer, so messages keep their order
    tokio::spawn(async move {
        while let Some(text) = out_rx.recv().await {
            if ws_tx.send(Message::text(text)).await.is_err() {
                break;
            }
        }
    });
    out_tx.send(json!({ "type": "join", "room": app.room.room_id }).to_string())?;

    // keepalive, so free hosts don't treat an active room as idle (same as the website)
    let keepalive = out_tx.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(240));
        tick.tick().await;
        loop {
            tick.tick().await;
            if keepalive.send(r#"{"type":"ping"}"#.into()).is_err() {
                break;
            }
        }
    });

    // keyboard: each line is a chat message, /quit leaves
    let keyboard = app.clone();
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            match line.trim() {
                "/quit" => break,
                "" => {}
                text => send_chat(&keyboard, text),
            }
        }
        leave(&keyboard);
    });

    while let Some(msg) = ws_rx.next().await {
        let Message::Text(text) = msg.context("lost the connection to the server")? else { continue };
        let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else { continue };
        on_server_message(&app, v)?;
    }
    println!("[room] disconnected from the server");
    leave(&app);
    Ok(())
}

fn leave(app: &Arc<App>) {
    for peer in app.peers.lock().unwrap().values() {
        let _ = peer.pipeline.set_state(gst::State::Null);
    }
    println!("[room] left");
    std::process::exit(0);
}

/// STUN/TURN servers from the server's /ice (TURN credentials come from Cloudflare there).
struct Ice {
    stun: Option<String>,
    turn: Vec<String>,
}

async fn fetch_ice(origin: &str) -> Ice {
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
    println!("[room] relay (TURN) {}", if ice.turn.is_empty() { "not available" } else { "available" });
    ice
}

// ---------------------------------------------------------------------------------------------
// signaling

fn on_server_message(app: &Arc<App>, v: Value) -> Result<()> {
    let id = |key: &str| v[key].as_str().unwrap_or("").to_string();
    match v["type"].as_str() {
        Some("welcome") => {
            let _ = app.my_id.set(id("id"));
            let label = if app.room.label.is_empty() { "room" } else { app.room.label.as_str() };
            println!("[room] joined \"{label}\" as {} (end-to-end encrypted)", app.name);
            for peer_id in v["peers"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                create_peer(app, peer_id, true)?;
                app.signal(peer_id, json!({ "hello": { "name": app.name } }));
            }
        }
        Some("peer-joined") => {
            let peer = create_peer(app, &id("id"), false)?;
            peer.is_new.store(true, Ordering::SeqCst);
            app.signal(&peer.id, json!({ "hello": { "name": app.name } }));
        }
        Some("peer-left") => {
            if let Some(peer) = app.peers.lock().unwrap().remove(&id("id")) {
                let name = peer.name();
                if name != "…" {
                    println!("[peer] {name} left");
                }
                let _ = peer.pipeline.set_state(gst::State::Null);
            }
        }
        Some("full") => bail!("this room is full (8 people)"),
        Some("signal") => {
            let from = id("from");
            match app.room.unseal(v["data"].as_str().unwrap_or(""), &from, app.my_id()) {
                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(payload) => on_signal(app, &from, payload),
                    Err(_) => eprintln!("[room] dropped a malformed message"),
                },
                Err(_) => eprintln!("[room] dropped a message that failed decryption"),
            }
        }
        _ => {}
    }
    Ok(())
}

fn on_signal(app: &Arc<App>, from: &str, data: Value) {
    let Some(peer) = app.peer(from) else { return };
    if let Some(hello) = data.get("hello") {
        let name = truncate(hello["name"].as_str().unwrap_or("anon"), 32);
        *peer.name.lock().unwrap() = name.clone();
        let verb = if peer.is_new.swap(false, Ordering::SeqCst) { "joined" } else { "is here" };
        println!("[peer] {name} {verb}");
    } else if data.get("stopped").is_some() {
        println!("[media] {} stopped sharing", peer.name());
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
            let summary: Vec<&str> = sdp.lines().filter(|l| l.starts_with("m=") || matches!(*l, "a=sendrecv" | "a=sendonly" | "a=recvonly" | "a=inactive") || l.starts_with("a=rtpmap")).collect();
            if debug_sdp() {
                debug(format!("peer {}: our {kind}:\n{sdp}", peer.id));
            } else {
                debug(format!("peer {}: our {kind}:\n    {}", peer.id, summary.join("\n    ")));
            }
            app.signal(&peer.id, json!({ "description": { "type": kind, "sdp": sdp } }))
        }
        Err(e) => eprintln!("[webrtc] could not serialize {kind}: {e}"),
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
        eprintln!("[webrtc] could not parse the remote description");
        return;
    };
    if debug_sdp() {
        debug(format!("peer {}: their {}:\n{}", peer.id, desc["type"].as_str().unwrap_or("?"), desc["sdp"].as_str().unwrap_or("")));
    }
    let description = WebRTCSessionDescription::new(sdp_type, sdp);

    if sdp_type == WebRTCSDPType::Answer {
        debug(format!("peer {}: got answer", peer.id));
        note_dtls_role(peer, desc["sdp"].as_str().unwrap_or(""));
        let peer2 = peer.clone();
        let applied = gst::Promise::with_change_func(move |reply| {
            if let Some(e) = promise_error(&reply) {
                eprintln!("[webrtc] could not apply {}'s answer: {e}", peer2.name());
            }
        });
        peer.webrtc.emit_by_name::<()>("set-remote-description", &[&description, &applied]);
        return;
    }

    let collision = peer.making_offer.load(Ordering::SeqCst) || peer.signaling_state() != WebRTCSignalingState::Stable;
    let ignore = !peer.polite && collision;
    peer.ignore_offer.store(ignore, Ordering::SeqCst);
    if ignore {
        return; // we're impolite: the other side drops its offer and answers ours
    }
    if collision {
        // we're polite: drop our own pending offer, then take theirs
        let rollback = WebRTCSessionDescription::new(WebRTCSDPType::Rollback, gst_sdp::SDPMessage::new());
        peer.webrtc.emit_by_name::<()>("set-local-description", &[&rollback, &None::<gst::Promise>]);
    }
    note_dtls_role(peer, desc["sdp"].as_str().unwrap_or(""));
    debug(format!("peer {}: got offer (polite={}, collision={collision})", peer.id, peer.polite));
    let (app, peer2) = (app.clone(), peer.clone());
    let after_remote = gst::Promise::with_change_func(move |reply| {
        if let Some(e) = promise_error(&reply) {
            eprintln!("[webrtc] could not apply {}'s offer: {e}", peer2.name());
            return;
        }
        debug(format!("peer {}: offer applied, creating answer", peer2.id));
        let (app, peer3) = (app.clone(), peer2.clone());
        let answered = gst::Promise::with_change_func(move |reply| match reply {
            Ok(Some(s)) => match s.get::<WebRTCSessionDescription>("answer") {
                Ok(answer) => {
                    let answer = keep_dtls_role(&peer3, answer);
                    // send before applying it, so the answer reaches them before our ICE candidates
                    send_description(&app, &peer3, &answer);
                    debug(format!("peer {}: answer sent", peer3.id));
                    peer3.webrtc.emit_by_name::<()>("set-local-description", &[&answer, &None::<gst::Promise>]);
                    peer3.can_offer.store(true, Ordering::SeqCst); // first offer answered: we may offer from now on
                }
                Err(_) => eprintln!("[webrtc] could not create an answer: {s}"),
            },
            _ => eprintln!("[webrtc] could not create an answer"),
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
            debug(format!("peer {}: {keep} kept in our SDP (we're the DTLS server)", peer.id));
            WebRTCSessionDescription::new(kind, sdp)
        }
        Err(_) => desc,
    }
}

fn negotiate(app: &Arc<App>, peer: &Arc<Peer>) {
    if !peer.can_offer.load(Ordering::SeqCst) {
        debug(format!("peer {}: negotiation-needed ignored (not our turn to offer yet)", peer.id));
        return;
    }
    if peer.signaling_state() != WebRTCSignalingState::Stable || peer.making_offer.swap(true, Ordering::SeqCst) {
        return; // mid-negotiation: webrtcbin asks again once things are stable
    }
    let (app, peer2) = (app.clone(), peer.clone());
    let created = gst::Promise::with_change_func(move |reply| {
        if let Ok(Some(s)) = reply {
            if let Ok(offer) = s.get::<WebRTCSessionDescription>("offer") {
                let offer = keep_dtls_role(&peer2, offer);
                if peer2.signaling_state() == WebRTCSignalingState::Stable {
                    debug(format!("peer {}: sending offer", peer2.id));
                    send_description(&app, &peer2, &offer); // before applying: offer first, candidates after
                    peer2.webrtc.emit_by_name::<()>("set-local-description", &[&offer, &None::<gst::Promise>]);
                }
            }
        }
        peer2.making_offer.store(false, Ordering::SeqCst);
    });
    peer.webrtc.emit_by_name::<()>("create-offer", &[&None::<gst::Structure>, &created]);
}

// ---------------------------------------------------------------------------------------------
// peers

fn create_peer(app: &Arc<App>, id: &str, initiator: bool) -> Result<Arc<Peer>> {
    let pipeline = gst::Pipeline::with_name(&format!("peer-{id}"));
    let webrtc = gst::ElementFactory::make("webrtcbin")
        .name("webrtc")
        .property_from_str("bundle-policy", "max-bundle") // what browsers use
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
        id: id.to_string(),
        polite: number(app.my_id()) > number(id),
        pipeline: pipeline.clone(),
        webrtc: webrtc.clone(),
        name: Mutex::new("…".into()),
        is_new: AtomicBool::new(false),
        making_offer: AtomicBool::new(false),
        ignore_offer: AtomicBool::new(false),
        can_offer: AtomicBool::new(false),
        dtls_server: AtomicBool::new(false),
        dc: Mutex::new(None),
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
            app.signal(&peer.id, json!({ "candidate": { "candidate": candidate, "sdpMLineIndex": mline } }));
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
        let Some((_, peer)) = get() else { return };
        match w.property::<WebRTCPeerConnectionState>("connection-state") {
            WebRTCPeerConnectionState::Connected => println!("[peer] connected to {}", peer.name()),
            WebRTCPeerConnectionState::Failed => println!("[peer] connection to {} failed", peer.name()),
            _ => {}
        }
    });
    // incoming media (someone shares their screen): discarded for now, shown in a later step
    let get = both.clone();
    let weak_pipeline = pipeline.downgrade();
    webrtc.connect_pad_added(move |_, pad| {
        let (Some(pipeline), Some((_, peer))) = (weak_pipeline.upgrade(), get()) else { return };
        let Ok(sink) = gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build() else { return };
        if pipeline.add(&sink).is_ok() && sink.sync_state_with_parent().is_ok() {
            let _ = pad.link(&sink.static_pad("sink").expect("fakesink has a sink pad"));
        }
        let kind = pad
            .current_caps()
            .and_then(|c| c.structure(0).and_then(|s| s.get::<String>("media").ok()))
            .unwrap_or_else(|| "media".into());
        println!("[media] receiving {kind} from {}", peer.name());
    });

    // errors inside webrtcbin are posted on the bus, not returned: print them
    let bus = pipeline.bus().expect("pipelines have a bus");
    let peer_id = id.to_string();
    std::thread::spawn(move || {
        for msg in bus.iter_timed(gst::ClockTime::NONE) {
            match msg.view() {
                gst::MessageView::Error(e) => eprintln!("[webrtc] peer {peer_id}: {} ({:?})", e.error(), e.debug()),
                gst::MessageView::Warning(w) => debug(format!("peer {peer_id} warning: {} ({:?})", w.error(), w.debug())),
                gst::MessageView::Eos(_) => break,
                _ => {}
            }
        }
    });
    let get = both.clone();
    webrtc.connect_notify(Some("signaling-state"), move |w, _| {
        if let Some((_, peer)) = get() {
            debug(format!("peer {}: signaling {:?}", peer.id, w.property::<WebRTCSignalingState>("signaling-state")));
        }
    });

    app.peers.lock().unwrap().insert(id.to_string(), peer.clone());
    pipeline.set_state(gst::State::Playing).context("could not start WebRTC")?;

    if initiator {
        // the newcomer opens the chat channel, which also makes it send the first offer
        let dc = webrtc.emit_by_name::<WebRTCDataChannel>("create-data-channel", &[&"chat", &None::<gst::Structure>]);
        setup_chat_channel(app, &peer, dc);
        peer.can_offer.store(true, Ordering::SeqCst);
        negotiate(app, &peer); // in case webrtcbin's request came before we were ready
    }
    Ok(peer)
}

// ---------------------------------------------------------------------------------------------
// chat

#[derive(Clone, Debug, PartialEq)]
struct ChatMsg {
    id: String,
    ts: i64,
    name: String,
    text: String,
}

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

/// Validate a chat frame from a peer, with the same limits as the website.
fn parse_chat(v: &Value) -> Option<ChatMsg> {
    if v["type"] != "chat" {
        return None;
    }
    let id = v["id"].as_str()?;
    let text = truncate(v["text"].as_str().unwrap_or(""), 2000);
    if text.trim().is_empty() {
        return None;
    }
    Some(ChatMsg {
        id: truncate(id, 64),
        ts: v["ts"].as_f64().map(|t| t as i64).unwrap_or_else(now_ms),
        name: truncate(v["name"].as_str().unwrap_or("anon"), 32),
        text,
    })
}

fn chat_json(m: &ChatMsg) -> String {
    json!({ "type": "chat", "id": m.id, "ts": m.ts, "name": m.name, "text": m.text }).to_string()
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn hhmm(ts_ms: i64) -> String {
    gst::DateTime::from_unix_epoch_local_time(ts_ms / 1000)
        .ok()
        .and_then(|d| Some(format!("{:02}:{:02}", d.hour()?, d.minute()?)))
        .unwrap_or_else(|| "--:--".into())
}

fn setup_chat_channel(app: &Arc<App>, peer: &Arc<Peer>, dc: WebRTCDataChannel) {
    *peer.dc.lock().unwrap() = Some(dc.clone());
    let weak_app = Arc::downgrade(app);
    // whoever is already here sends the newcomer the recent history (duplicates are dropped by id)
    let sync_history = {
        let weak_app = weak_app.clone();
        move |dc: &WebRTCDataChannel| {
            let Some(app) = weak_app.upgrade() else { return };
            for m in app.chat.lock().unwrap().log.iter() {
                dc.send_string(Some(&chat_json(m)));
            }
        }
    };
    dc.connect_on_open(sync_history.clone());
    if dc.property::<gst_webrtc::WebRTCDataChannelState>("ready-state") == gst_webrtc::WebRTCDataChannelState::Open {
        sync_history(&dc);
    }
    dc.connect_on_message_string(move |_, text| {
        let (Some(app), Some(text)) = (weak_app.upgrade(), text) else { return };
        let Some(m) = serde_json::from_str::<Value>(text).ok().as_ref().and_then(parse_chat) else { return };
        if app.chat.lock().unwrap().add(m.clone()) {
            println!("[chat] {} {}: {}", hhmm(m.ts), m.name, m.text);
        }
    });
}

fn send_chat(app: &Arc<App>, text: &str) {
    let m = ChatMsg { id: uuid::Uuid::new_v4().to_string(), ts: now_ms(), name: app.name.clone(), text: truncate(text, 2000) };
    app.chat.lock().unwrap().add(m.clone());
    let frame = chat_json(&m);
    for peer in app.peers.lock().unwrap().values() {
        if let Some(dc) = peer.dc.lock().unwrap().as_ref() {
            if dc.property::<gst_webrtc::WebRTCDataChannelState>("ready-state") == gst_webrtc::WebRTCDataChannelState::Open {
                dc.send_string(Some(&frame));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: &str, ts: i64) -> ChatMsg {
        ChatMsg { id: id.into(), ts, name: "x".into(), text: "hi".into() }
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
