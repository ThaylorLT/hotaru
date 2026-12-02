//! The window (step 4d): the room as in the website, drawn with Slint (ui/app.slint): everyone's
//! screens with their sound (volume per person, remembered by name), chat, sharing, fullscreen.
//!
//! Slint runs on the main thread; the room (room.rs) runs on a tokio runtime next to it. The room
//! sends `Event`s (`Window::event`), which are applied on the main thread; the window sends
//! `Command`s back. Pictures from others' screens come in as frames: only the newest frame per
//! person is kept until the window draws it, so a busy window skips frames instead of falling
//! behind.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use base64::Engine;
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use tokio::sync::{mpsc, oneshot};

use crate::crypto::Room;
use crate::events::{ChatMsg, Command, Event, FileInfo, FileState, Frame, Frontend, ME, MediaSettings, PeerChange, SHARE_CANCELLED, VoiceState, hhmm};
use crate::room::{Options, run, truncate};

slint::include_modules!();

/// Where "Create room" makes new rooms (the same server as the website).
pub const DEFAULT_SERVER: &str = "https://hotaru-1.onrender.com";

pub fn run_window() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    #[cfg(target_os = "windows")]
    crate::titlebar::select_backend()?;
    let ui = MainWindow::new()?;
    let settings = Settings::load();
    crate::themes::apply(&ui, &settings.theme, &settings.accent);
    ui.set_name_input(settings.name.clone().into());
    ui.set_room_input(settings.last_link.clone().into());
    ui.set_room_is_link(looks_like_link(&settings.last_link));

    let view = Rc::new(RefCell::new(View::new(&ui, settings)));
    VIEW.with(|v| *v.borrow_mut() = Some(view.clone()));

    ui.on_room_edited({
        let ui = ui.as_weak();
        move |text| {
            if let Some(ui) = ui.upgrade() {
                ui.set_room_is_link(looks_like_link(&text));
            }
        }
    });

    ui.on_join({
        let (ui_weak, view, handle) = (ui.as_weak(), view.clone(), runtime.handle().clone());
        move |name, room| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let name = truncate(name.trim(), 32);
            let name = if name.is_empty() { "anon".to_string() } else { name };
            let link = if looks_like_link(&room) { room.trim().to_string() } else { new_room_link(room.trim()) };
            let room = match Room::from_link(&link) {
                Ok(room) => room,
                Err(e) => {
                    ui.set_join_error(format!("{e:#}").into());
                    return;
                }
            };
            ui.set_join_error("".into());
            ui.set_joining(true);
            {
                let mut v = view.borrow_mut();
                v.settings.name = name.clone();
                v.settings.last_link = link.clone();
                v.settings.save();
                v.enter_room(&name, &room.label, &link);
            }
            let (commands, rx) = mpsc::unbounded_channel();
            view.borrow_mut().commands = Some(commands);
            let frontend = Arc::new(Window::default());
            let opts = Options { link, name, bitrate_kbps: None, media: view.borrow().settings.media.clone() };
            handle.spawn(async move {
                let result = run(opts, frontend.clone(), rx).await;
                if let Err(e) = result {
                    frontend.event(Event::Closed { reason: format!("{e:#}") });
                }
            });
        }
    });

    ui.on_send_chat({
        let view = view.clone();
        move |text| {
            let mut v = view.borrow_mut();
            v.typed_at = None; // the next message says so again
            v.command(Command::Chat(truncate(text.trim(), 2000)));
        }
    });
    ui.on_attach_file({
        let view = view.clone();
        move || {
            let Some(commands) = view.borrow().commands.clone() else { return };
            // the system's file dialog, off the window's thread so the window keeps drawing
            std::thread::spawn(move || {
                for path in rfd::FileDialog::new().set_title("Share files").pick_files().unwrap_or_default() {
                    let _ = commands.send(Command::SendFile(path));
                }
            });
        }
    });
    ui.on_file_action({
        let view = view.clone();
        move |id, action| view.borrow().file_action(&id, &action)
    });
    ui.on_share({
        let (view, ui) = (view.clone(), ui.as_weak());
        move || {
            if let Some(ui) = ui.upgrade() {
                ui.set_share_busy(true);
            }
            view.borrow().command(Command::Share);
        }
    });
    ui.on_stop({
        let view = view.clone();
        move || view.borrow().command(Command::Stop)
    });
    ui.on_switch_share({
        let view = view.clone();
        move || view.borrow().command(Command::Switch)
    });
    ui.on_leave({
        let view = view.clone();
        move || view.borrow().command(Command::Leave)
    });
    ui.on_voice_volume({
        let view = view.clone();
        move |id, percent| view.borrow_mut().set_voice_volume(&id, percent)
    });
    ui.on_join_voice({
        let view = view.clone();
        move || view.borrow().command(Command::JoinVoice)
    });
    ui.on_leave_voice({
        let view = view.clone();
        move || view.borrow().command(Command::LeaveVoice)
    });
    ui.on_toggle_mute({
        let view = view.clone();
        move || {
            let v = view.borrow().voice;
            view.borrow().command(Command::Mute(!(v.muted || v.deaf)));
        }
    });
    ui.on_toggle_deaf({
        let view = view.clone();
        move || {
            let v = view.borrow().voice;
            view.borrow().command(Command::Deafen(!v.deaf));
        }
    });
    ui.on_copy_link({
        let (view, ui) = (view.clone(), ui.as_weak());
        move || {
            if view.borrow_mut().copy_link() {
                if let Some(ui) = ui.upgrade() {
                    ui.invoke_show_copied();
                }
            }
        }
    });
    ui.on_chat_edited({
        let ui = ui.as_weak();
        let view = view.clone();
        move |text| {
            let Some(ui) = ui.upgrade() else { return };
            // tell the room we're typing, at most every 3 seconds (they show it for 5)
            if !text.trim().is_empty() {
                let mut v = view.borrow_mut();
                if v.typed_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(3)) {
                    v.typed_at = Some(Instant::now());
                    v.command(Command::Typing);
                }
            }
            let list: Vec<Suggestion> = crate::emoji::suggest(&text)
                .into_iter()
                .map(|(emoji, name, completed)| Suggestion { emoji: emoji.into(), name: name.into(), completed: completed.into() })
                .collect();
            ui.set_suggestion_index(0);
            ui.set_suggestions(ModelRc::new(VecModel::from(list)));
        }
    });
    ui.on_open_settings({
        let view = view.clone();
        move || view.borrow_mut().open_settings()
    });
    ui.on_setting({
        let view = view.clone();
        move |key, value| view.borrow_mut().change_setting(&key, value)
    });
    ui.on_focus_changed(|| {});
    ui.on_set_volume({
        let view = view.clone();
        move |id, volume, muted| view.borrow_mut().set_volume(&id, volume, muted)
    });
    ui.on_enter_fullscreen({
        let view = view.clone();
        move |id| view.borrow_mut().fullscreen(Some(id.to_string()))
    });
    ui.on_exit_fullscreen({
        let view = view.clone();
        move || view.borrow_mut().fullscreen(None)
    });
    ui.on_audio_chosen({
        let view = view.clone();
        move |i| view.borrow_mut().answer_audio(i)
    });
    ui.on_source_chosen({
        let view = view.clone();
        move |i| view.borrow_mut().answer_source(i)
    });
    ui.window().on_close_requested({
        let view = view.clone();
        move || {
            view.borrow().command(Command::Leave);
            slint::CloseRequestResponse::HideWindow
        }
    });
    updater(&ui);
    #[cfg(target_os = "windows")]
    crate::titlebar::attach(&ui, {
        let view = view.clone();
        move || view.borrow().command(Command::Leave)
    });
    window_events(&ui, &view);
    ui.on_paste_files({
        let view = view.clone();
        move || view.borrow_mut().paste_files()
    });

    ui.run()?;
    // the room gets a moment to say goodbye (close connections, stop sharing)
    runtime.shutdown_timeout(Duration::from_millis(500));
    Ok(())
}

fn looks_like_link(text: &str) -> bool {
    let t = text.trim().to_lowercase();
    t.contains('#') || t.starts_with("http://") || t.starts_with("https://")
}

/// Same as the website's newFragment: "<slug>.<128-bit secret>".
fn new_room_link(label: &str) -> String {
    let slug: String = label
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .take(32)
        .collect();
    let mut secret = [0u8; 16];
    getrandom::fill(&mut secret).expect("the system's random numbers");
    let secret = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret);
    let fragment = if slug.is_empty() { secret } else { format!("{slug}.{secret}") };
    format!("{DEFAULT_SERVER}/#{fragment}")
}

// ---------------------------------------------------------------------------------------------
// the room → the window

/// The frontend the room talks to. Lives on the room's threads; everything it receives is
/// applied on the window's thread.
#[derive(Default)]
struct Window {
    frames: Arc<Frames>,
}

/// The newest picture per person, until the window takes it.
#[derive(Default)]
struct Frames {
    latest: Mutex<HashMap<String, Frame>>,
    scheduled: AtomicBool,
}

impl Frontend for Window {
    fn event(&self, event: Event) {
        if let Event::Frame { id, frame } = event {
            self.frames.latest.lock().unwrap().insert(id, frame);
            if !self.frames.scheduled.swap(true, Ordering::SeqCst) {
                let frames = self.frames.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    frames.scheduled.store(false, Ordering::SeqCst);
                    let latest: Vec<_> = frames.latest.lock().unwrap().drain().collect();
                    with_view(|v| {
                        for (id, frame) in latest {
                            v.show_frame(&id, frame);
                        }
                    });
                });
            }
            return;
        }
        let _ = slint::invoke_from_event_loop(move || with_view(|v| v.apply(event)));
    }

    fn wants_media(&self) -> bool {
        true
    }
}

thread_local! {
    static VIEW: RefCell<Option<Rc<RefCell<View>>>> = const { RefCell::new(None) };
}

fn with_view(f: impl FnOnce(&mut View)) {
    VIEW.with(|v| {
        if let Some(view) = v.borrow().as_ref() {
            f(&mut view.borrow_mut());
        }
    });
}

struct PeerView {
    name: String,
    state: i32,
    sharing: bool,
    /// their voice state (None until they've told us), and whether they're talking
    voice: Option<VoiceState>,
    speaking: bool,
}

#[derive(Clone)]
/// A GIF playing in the chat: its frames, the one showing, and when the next one's due; and
/// where it was saved (clicking it opens that).
struct Gif {
    frames: Vec<(slint::Image, Duration)>,
    at: usize,
    next: Instant,
    path: std::path::PathBuf,
}

struct ChatEntry {
    ts: i64,
    name: String,
    text: String,
    me: bool,
    sys: bool,
    /// the message's id (files need it)
    id: String,
    /// a shared file, and whether we shared it
    file: Option<FileInfo>,
    own_file: bool,
}

/// What the window shows, kept on the main thread.
struct View {
    ui: slint::Weak<MainWindow>,
    settings: Settings,
    commands: Option<mpsc::UnboundedSender<Command>>,
    my_name: String,
    link: String,
    peers: Vec<(String, PeerView)>, // in arrival order
    members: Rc<VecModel<Member>>,
    tiles: Rc<VecModel<Tile>>,
    tabs: Rc<VecModel<Tab>>,
    chat: Vec<ChatEntry>,
    lines: Rc<VecModel<Line>>,
    /// how downloads of shared files are going, by message id
    files: HashMap<String, FileState>,
    /// pictures in the chat: thumbnails by message id, and the GIFs playing (and the timer
    /// that moves them on)
    thumbs: HashMap<String, slint::Image>,
    gifs: HashMap<String, Gif>,
    gif_timer: slint::Timer,
    /// our voice, and whether we're talking
    voice: VoiceState,
    speaking: bool,
    sharing: bool,
    share_description: String,
    audio_status: String,
    audio_question: Option<(Vec<String>, oneshot::Sender<Option<String>>)>,
    source_question: Option<oneshot::Sender<Option<usize>>>,
    clipboard: Option<arboard::Clipboard>,
    /// the tile shown over the whole display, if any
    fullscreen_id: Option<String>,
    /// saving waits until the volume slider stops moving
    save_timer: slint::Timer,
    /// the settings menu's list of microphones (its first row, "System default", is "")
    mics: Vec<String>,
    /// the settings menu's microphone meter
    level_timer: slint::Timer,
    /// is the window in front? (new messages chime and dot the taskbar button when it isn't)
    focused: bool,
    unread: bool,
    /// who is typing, until when; the timer clears them out
    typing: HashMap<String, Instant>,
    typing_timer: slint::Timer,
    /// when we last told the room we're typing
    typed_at: Option<Instant>,
}

impl View {
    fn new(ui: &MainWindow, settings: Settings) -> View {
        let view = View {
            ui: ui.as_weak(),
            settings,
            commands: None,
            my_name: String::new(),
            link: String::new(),
            peers: Vec::new(),
            members: Rc::new(VecModel::default()),
            tiles: Rc::new(VecModel::default()),
            tabs: Rc::new(VecModel::default()),
            chat: Vec::new(),
            lines: Rc::new(VecModel::default()),
            files: HashMap::new(),
            thumbs: HashMap::new(),
            gifs: HashMap::new(),
            gif_timer: slint::Timer::default(),
            voice: VoiceState::default(),
            speaking: false,
            sharing: false,
            share_description: String::new(),
            audio_status: String::new(),
            audio_question: None,
            source_question: None,
            clipboard: None,
            fullscreen_id: None,
            save_timer: slint::Timer::default(),
            mics: Vec::new(),
            level_timer: slint::Timer::default(),
            focused: true,
            unread: false,
            typing: HashMap::new(),
            typing_timer: slint::Timer::default(),
            typed_at: None,
        };
        ui.set_members(ModelRc::from(view.members.clone()));
        ui.set_tiles(ModelRc::from(view.tiles.clone()));
        ui.set_tabs(ModelRc::from(view.tabs.clone()));
        ui.set_lines(ModelRc::from(view.lines.clone()));
        view
    }

    fn command(&self, command: Command) {
        if let Some(c) = &self.commands {
            let _ = c.send(command);
        }
    }

    fn enter_room(&mut self, name: &str, label: &str, link: &str) {
        self.my_name = name.to_string();
        self.link = link.to_string();
        self.peers.clear();
        self.chat.clear();
        self.lines.set_vec(Vec::new());
        self.tiles.set_vec(Vec::new());
        self.sharing = false;
        self.share_description.clear();
        self.audio_status.clear();
        self.fullscreen(None);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_room_label(if label.is_empty() { "room".into() } else { label.into() });
            ui.set_focused_id("".into());
            ui.set_sharing(false);
            ui.set_share_busy(false);
            ui.set_notice("Connecting…".into());
            ui.set_in_room(true);
        }
        self.refresh();
    }

    fn apply(&mut self, event: Event) {
        let Some(ui) = self.ui.upgrade() else { return };
        match event {
            Event::Info(_, text) => ui.set_notice(text.into()),
            Event::Problem(_, text) => self.system(&text),
            Event::Joined { .. } => {
                ui.set_joining(false);
                ui.set_notice("".into());
                self.system("You joined. Video, audio and messages are end-to-end encrypted.");
            }
            Event::Peer { id, name, change } => {
                match change {
                    PeerChange::Joined | PeerChange::Here => {
                        if !self.peers.iter().any(|(p, _)| *p == id) {
                            self.peers.push((id.clone(), PeerView { name: name.clone(), state: 0, sharing: false, voice: None, speaking: false }));
                            if let Some(&percent) = self.settings.voice_volumes.get(&name).filter(|p| **p != 0) {
                                self.command(Command::VoiceVolume { id: id.clone(), gain: voice_gain(percent) });
                            }
                        }
                        if change == PeerChange::Joined {
                            self.system(&format!("{name} joined"));
                        }
                    }
                    PeerChange::Connected | PeerChange::Failed => {
                        if let Some((_, p)) = self.peers.iter_mut().find(|(p, _)| *p == id) {
                            p.state = if change == PeerChange::Connected { 1 } else { 2 };
                            p.name = name.clone();
                        }
                    }
                    PeerChange::Left => {
                        self.peers.retain(|(p, _)| *p != id);
                        self.remove_tile(&id);
                        self.system(&format!("{name} left"));
                    }
                    PeerChange::Kept => {} // same connection, same row
                    PeerChange::Replaced | PeerChange::Gone => {
                        // same person, new connection (after a server reconnect): no "left"
                        self.peers.retain(|(p, _)| *p != id);
                        self.remove_tile(&id);
                    }
                }
                self.refresh();
            }
            Event::Chat { msg, mine } => self.add_chat(msg, mine),
            Event::Typing { name } => {
                self.typing.insert(name, Instant::now() + Duration::from_secs(5));
                self.show_typing();
            }
            Event::File { id, state } => self.file_state(id, state),
            Event::Preview { id, path } => {
                // read the frames off this thread, then play them
                std::thread::spawn(move || {
                    let Some(frames) = crate::preview::gif_frames(&path) else { return };
                    let _ = slint::invoke_from_event_loop(move || {
                        VIEW.with(|v| {
                            if let Some(view) = v.borrow().as_ref() {
                                view.borrow_mut().play_gif(id, path, frames);
                            }
                        })
                    });
                });
            }
            Event::VoiceState { id, name, state } => {
                if id == ME {
                    if state.on != self.voice.on {
                        self.system(if state.on { "You joined voice." } else { "You left voice." });
                    }
                    self.voice = state;
                    if !state.on {
                        self.speaking = false;
                    }
                } else if let Some((_, p)) = self.peers.iter_mut().find(|(p, _)| *p == id) {
                    // the first state we hear is how things are; after that, changes are news
                    let news = p.voice.is_some_and(|old| old.on != state.on);
                    p.voice = Some(state);
                    if !state.on {
                        p.speaking = false;
                    }
                    if news {
                        self.system(&format!("{name} {} voice", if state.on { "joined" } else { "left" }));
                    }
                }
                self.refresh();
            }
            Event::Speaking { id, speaking } => {
                if id == ME {
                    self.speaking = speaking;
                } else if let Some((_, p)) = self.peers.iter_mut().find(|(p, _)| *p == id) {
                    p.speaking = speaking;
                }
                self.refresh();
            }
            Event::Hearing { .. } => {}
            Event::RemoteMedia { id, name, kind } => {
                if kind != "video" && kind != "audio" {
                    return;
                }
                if let Some((_, p)) = self.peers.iter_mut().find(|(p, _)| *p == id) {
                    if !p.sharing {
                        p.sharing = true;
                        self.system(&format!("{name} started sharing"));
                    }
                }
                self.ensure_tile(&id, &name, false, "Connecting…");
                if kind == "audio" {
                    self.update_tile(&id, |t| t.has_audio = true);
                }
                self.refresh();
            }
            Event::RemoteStopped { id, name } => {
                if let Some((_, p)) = self.peers.iter_mut().find(|(p, _)| *p == id) {
                    p.sharing = false;
                }
                self.remove_tile(&id);
                self.system(&format!("{name} stopped sharing"));
                self.refresh();
            }
            Event::Frame { id, frame } => self.show_frame(&id, frame),
            Event::Sharing { description } => {
                self.sharing = true;
                self.share_description = description;
                ui.set_sharing(true);
                ui.set_share_busy(false);
                ui.set_notice("".into());
                self.ensure_tile("me", "You", true, "Sharing your screen");
                self.refresh();
            }
            Event::ShareStopped { reason } => {
                ui.set_share_busy(false);
                if self.sharing {
                    self.sharing = false;
                    ui.set_sharing(false);
                    self.remove_tile("me");
                    self.audio_status.clear();
                }
                // "stopped sharing" is what you just did; anything else is worth a line
                if reason != "stopped sharing" && reason != SHARE_CANCELLED {
                    eprintln!("[share] {reason}");
                    self.system(&upper_first(&reason));
                }
                ui.set_notice("".into());
                self.refresh();
            }
            Event::Audio(text) => {
                self.audio_status = text;
                self.refresh();
            }
            Event::AskAudioApp { apps, reply } => {
                ui.set_audio_apps(ModelRc::new(VecModel::from(apps.iter().map(SharedString::from).collect::<Vec<_>>())));
                ui.set_asking_audio(true);
                self.audio_question = Some((apps, reply));
            }
            Event::PickSource { sources, reply } => {
                let rows: Vec<ShareSource> = sources
                    .into_iter()
                    .map(|s| ShareSource {
                        title: s.title.into(),
                        detail: s.detail.into(),
                        has_icon: s.icon.is_some(),
                        icon: s.icon.map(slint::Image::from_rgba8).unwrap_or_default(),
                        screen: s.screen,
                    })
                    .collect();
                ui.set_share_sources(ModelRc::new(VecModel::from(rows)));
                ui.set_picking_source(true);
                self.source_question = Some(reply);
            }
            Event::Closed { reason } => {
                self.fullscreen(None);
                self.commands = None;
                ui.set_joining(false);
                ui.set_asking_audio(false);
                ui.set_picking_source(false);
                self.source_question = None;
                self.voice = VoiceState::default();
                self.speaking = false;
                self.typing.clear();
                self.show_typing();
                ui.set_in_room(false);
                if reason != "left" {
                    ui.set_join_error(upper_first(&reason).into());
                }
            }
        }
    }

    fn answer_source(&mut self, i: i32) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_picking_source(false);
        }
        if let Some(reply) = self.source_question.take() {
            let _ = reply.send(usize::try_from(i).ok());
        }
    }

    fn answer_audio(&mut self, i: i32) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_asking_audio(false);
        }
        if let Some((apps, reply)) = self.audio_question.take() {
            let _ = reply.send(usize::try_from(i).ok().and_then(|i| apps.get(i).cloned()));
        }
    }

    fn copy_link(&mut self) -> bool {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        // kept open: on Linux the clipboard is served by the app that set it
        match self.clipboard.as_mut().map(|c| c.set_text(self.link.clone())) {
            Some(Ok(())) => true,
            _ => {
                self.system(&format!("Couldn't reach the clipboard. The room link: {}", self.link));
                false
            }
        }
    }

    // --- screens

    fn ensure_tile(&mut self, id: &str, name: &str, me: bool, note: &str) {
        if self.tiles.iter().any(|t| t.id == id) {
            return;
        }
        // the volume you last set for this person
        let (volume, muted) = self.settings.volumes.get(name).copied().unwrap_or((1.0, false));
        if !me && (volume, muted) != (1.0, false) {
            self.command(Command::Volume { id: id.to_string(), volume, muted });
        }
        let tile = Tile {
            id: id.into(),
            name: name.into(),
            me,
            frame: Default::default(),
            has_frame: false,
            aspect: 16.0 / 9.0,
            note: note.into(),
            has_audio: false,
            volume: volume as f32,
            muted,
        };
        if me {
            self.tiles.insert(0, tile); // your own tile first, like the website
        } else {
            self.tiles.push(tile);
        }
    }

    fn remove_tile(&mut self, id: &str) {
        if let Some(i) = self.tiles.iter().position(|t| t.id == id) {
            self.tiles.remove(i);
        }
        if self.fullscreen_id.as_deref() == Some(id) {
            self.fullscreen(None);
        }
        if let Some(ui) = self.ui.upgrade() {
            if ui.get_focused_id() == id {
                ui.set_focused_id("".into());
            }
        }
    }

    fn show_frame(&mut self, id: &str, frame: Frame) {
        let aspect = frame.width() as f32 / frame.height().max(1) as f32;
        let image = slint::Image::from_rgba8(frame);
        self.update_tile(id, |t| {
            t.aspect = aspect;
            t.frame = image;
            t.has_frame = true;
        });
    }

    /// Change one tile (and the fullscreen copy of it).
    fn update_tile(&mut self, id: &str, change: impl FnOnce(&mut Tile)) {
        let Some(i) = self.tiles.iter().position(|t| t.id == id) else { return };
        let mut tile = self.tiles.row_data(i).unwrap();
        change(&mut tile);
        if self.fullscreen_id.as_deref() == Some(id) {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_big_tile(tile.clone());
            }
        }
        self.tiles.set_row_data(i, tile);
    }

    fn set_volume(&mut self, id: &str, volume: f32, muted: bool) {
        let volume = volume.clamp(0.0, 1.0);
        let mut name = String::new();
        self.update_tile(id, |t| {
            t.volume = volume;
            t.muted = muted;
            name = t.name.to_string();
        });
        self.command(Command::Volume { id: id.to_string(), volume: volume as f64, muted });
        if !name.is_empty() {
            self.settings.volumes.insert(name, (volume as f64, muted));
            self.save_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(400), || {
                with_view(|v| v.settings.save());
            });
        }
    }

    /// One tile over the whole display (Some), or back to the room (None).
    fn fullscreen(&mut self, id: Option<String>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let tile = id.as_ref().and_then(|id| self.tiles.iter().find(|t| t.id == id.as_str()));
        match tile {
            Some(tile) => {
                ui.set_big_tile(tile);
                ui.set_fullscreen(true);
                ui.window().set_fullscreen(true);
                self.fullscreen_id = id;
            }
            None => {
                if self.fullscreen_id.take().is_some() {
                    ui.set_fullscreen(false);
                    ui.window().set_fullscreen(false);
                }
            }
        }
    }

    // --- chat

    fn system(&mut self, text: &str) {
        self.insert_chat(ChatEntry {
            ts: now_ms(),
            name: String::new(),
            text: text.to_string(),
            me: false,
            sys: true,
            id: String::new(),
            file: None,
            own_file: false,
        });
    }

    fn add_chat(&mut self, msg: ChatMsg, mine: bool) {
        if let Some(thumb) = msg.file.as_ref().and_then(|f| f.thumb.as_deref()).and_then(crate::preview::decode_thumb) {
            self.thumbs.insert(msg.id.clone(), thumb);
        }
        let me = mine || msg.name == self.my_name;
        let own_file = mine && msg.file.is_some();
        if !me {
            if self.typing.remove(&msg.name).is_some() {
                self.show_typing();
            }
            // new (not history from before we came), and we're looking elsewhere
            if !self.focused && msg.ts > now_ms() - 60_000 {
                if self.settings.message_sound {
                    crate::attention::chime();
                }
                if !self.unread {
                    self.unread = true;
                    if let Some(ui) = self.ui.upgrade() {
                        crate::attention::set_unread_dot(ui.window(), true);
                    }
                }
            }
        }
        self.insert_chat(ChatEntry { ts: msg.ts, name: msg.name, text: msg.text, me, sys: false, id: msg.id, file: msg.file, own_file });
    }

    /// The window came to the front or went behind others.
    fn window_focused(&mut self, focused: bool) {
        self.focused = focused;
        if focused && self.unread {
            self.unread = false;
            if let Some(ui) = self.ui.upgrade() {
                crate::attention::set_unread_dot(ui.window(), false);
            }
        }
    }

    /// "Dani is typing", cleared 5 seconds after they last said so.
    fn show_typing(&mut self) {
        let now = Instant::now();
        self.typing.retain(|_, until| *until > now);
        let mut names: Vec<&str> = self.typing.keys().map(String::as_str).collect();
        names.sort_unstable();
        if let Some(ui) = self.ui.upgrade() {
            ui.set_typing(typing_text(&names).into());
        }
        if self.typing.is_empty() {
            self.typing_timer.stop();
        } else if !self.typing_timer.running() {
            self.typing_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), || with_view(|v| v.show_typing()));
        }
    }

    /// Keep the log sorted by time (history arrives out of order) and the grouping right.
    fn insert_chat(&mut self, entry: ChatEntry) {
        let Some(ui) = self.ui.upgrade() else { return };
        let at_bottom = ui.invoke_chat_at_bottom();
        let i = self.chat.partition_point(|e| e.ts <= entry.ts);
        self.chat.insert(i, entry);
        if self.chat.len() > 400 {
            self.chat.remove(0);
        }
        let lines: Vec<Line> = (0..self.chat.len()).map(|j| self.line(j)).collect();
        self.lines.set_vec(lines);
        if at_bottom {
            // after the new line has been laid out
            let weak = self.ui.clone();
            slint::Timer::single_shot(Duration::from_millis(15), move || {
                if let Some(ui) = weak.upgrade() {
                    ui.invoke_scroll_chat_to_bottom();
                }
            });
        }
    }

    // --- members, tabs, status bar

    fn refresh(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let v = self.voice;
        let mut members = vec![Member {
            name: self.my_name.clone().into(),
            me: true,
            state: 1,
            sharing: self.sharing,
            voice: v.on,
            muted: v.muted,
            deaf: v.deaf,
            speaking: self.speaking,
            id: ME.into(),
            voice_gain: 0,
            voice_db: "0 dB".into(),
            voice_louder: "".into(),
        }];
        members.extend(self.peers.iter().map(|(id, p)| {
            let v = p.voice.unwrap_or_default();
            Member {
                name: p.name.clone().into(),
                me: false,
                state: p.state,
                sharing: p.sharing,
                voice: v.on,
                muted: v.muted,
                deaf: v.deaf,
                speaking: p.speaking,
                id: id.clone().into(),
                voice_gain: self.settings.voice_volumes.get(&p.name).copied().unwrap_or(0),
                voice_db: db_text(self.settings.voice_volumes.get(&p.name).copied().unwrap_or(0)).into(),
                voice_louder: louder_text(self.settings.voice_volumes.get(&p.name).copied().unwrap_or(0)).into(),
            }
        }));
        // rows that only changed are updated in place: rebuilding them would close an open popup
        if self.members.row_count() == members.len() {
            for (i, m) in members.into_iter().enumerate() {
                if self.members.row_data(i).as_ref() != Some(&m) {
                    self.members.set_row_data(i, m);
                }
            }
        } else {
            self.members.set_vec(members);
        }
        ui.set_in_voice(v.on);
        ui.set_voice_muted(v.muted);
        ui.set_voice_deaf(v.deaf);

        let mut tabs = vec![Tab { id: "".into(), label: format!("All ({})", self.tiles.row_count()).into() }];
        tabs.extend(self.tiles.iter().map(|t| Tab { id: t.id.clone(), label: t.name.clone() }));
        self.tabs.set_vec(tabs);

        let total = self.peers.len() + 1;
        let connected = self.peers.iter().filter(|(_, p)| p.state == 1).count();
        ui.set_conn_status(if self.peers.is_empty() {
            "Just you here".into()
        } else {
            format!("{total} in room · {connected}/{} connected", self.peers.len()).into()
        });
        ui.set_share_status(if self.sharing {
            if self.audio_status.is_empty() {
                format!("Sharing your screen ({})", self.share_description).into()
            } else {
                format!("Sharing your screen · {}", self.audio_status).into()
            }
        } else {
            "".into()
        });
    }
}

/// Same rule as the website: same person, within 5 minutes, no system line in between.
/// The window's winit events we need (a window has one hook for all of them): files dragged in
/// and dropped (shared in the room; winit reports these on Windows and X11, not Wayland), and
/// (Windows, our own title bar) being maximized some other way, like Win+Up.
fn window_events(ui: &MainWindow, view: &Rc<RefCell<View>>) {
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
    let (weak, view) = (ui.as_weak(), view.clone());
    ui.window().on_winit_window_event(move |_window, event| {
        let Some(ui) = weak.upgrade() else { return EventResult::Propagate };
        match event {
            WindowEvent::Focused(focused) => view.borrow_mut().window_focused(*focused),
            WindowEvent::HoveredFile(_) => ui.set_dropping(ui.get_in_room()),
            WindowEvent::HoveredFileCancelled => ui.set_dropping(false),
            WindowEvent::DroppedFile(path) => {
                ui.set_dropping(false);
                if ui.get_in_room() {
                    view.borrow().command(Command::SendFile(path.clone()));
                }
            }
            #[cfg(target_os = "windows")]
            WindowEvent::Resized(_) => ui.set_is_maximized(_window.is_maximized()),
            _ => {}
        }
        EventResult::Propagate
    });
}

/// Who is typing, for the line over the message box (the dots are drawn after it).
fn typing_text(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [a] => format!("{a} is typing"),
        [a, b] => format!("{a} and {b} are typing"),
        [a, b, c] => format!("{a}, {b} and {c} are typing"),
        _ => "Several people are typing".into(),
    }
}

/// Someone's voice volume: dB, from -40 to +20 (ears hear in dB: +10 dB sounds twice as loud);
/// below -40, muted.
const MUTED_DB: i32 = -100;
const MAX_DB: i32 = 20;

fn clamp_db(db: i32) -> i32 {
    if db < -40 { MUTED_DB } else { db.min(MAX_DB) }
}

/// The factor its volume element plays at.
fn voice_gain(db: i32) -> f64 {
    match clamp_db(db) {
        MUTED_DB => 0.0,
        db => 10f64.powf(db as f64 / 20.0),
    }
}

/// "+10 dB", "-6 dB", "Muted"
fn db_text(db: i32) -> String {
    match clamp_db(db) {
        MUTED_DB => "Muted".into(),
        db if db > 0 => format!("+{db} dB"),
        db => format!("{db} dB"),
    }
}

/// How much louder it sounds: +10 dB is twice as loud, "+100%". Empty for as it comes.
fn louder_text(db: i32) -> String {
    let p = match clamp_db(db) {
        0 => return String::new(),
        MUTED_DB => -100,
        db => ((2f64.powf(db as f64 / 10.0) - 1.0) * 100.0).round() as i32,
    };
    if p > 0 { format!("+{p}%") } else { format!("{p}%") }
}

/// A volume saved by an older version (percent of the signal, -100 to +200) in dB, to 2 dB.
fn db_from_percent(percent: i64) -> i32 {
    let gain = 1.0 + percent.clamp(-100, 200) as f64 / 100.0;
    if gain <= 0.0 { return MUTED_DB }
    clamp_db(((20.0 * gain.log10()) / 2.0).round() as i32 * 2)
}

impl View {
    /// The settings menu: shown at once with what's known, the microphones filled in when listed
    /// (asking the system can take a moment).
    fn open_settings(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_mic_processing(crate::voice::processing_available());
        self.show_settings(&ui);
        ui.set_settings_open(true);
        // the microphone's meter, while the menu is open
        let weak = ui.as_weak();
        self.level_timer.start(slint::TimerMode::Repeated, Duration::from_millis(80), move || {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_settings_open() {
                return;
            }
            let level = crate::voice::level();
            ui.set_mic_live(level.is_some());
            ui.set_mic_level(level.unwrap_or(0.0));
        });
        std::thread::spawn(|| {
            let mics = crate::voice::microphones();
            let _ = slint::invoke_from_event_loop(move || {
                VIEW.with(|v| {
                    if let Some(view) = v.borrow().as_ref() {
                        let mut view = view.borrow_mut();
                        view.mics = mics;
                        if let Some(ui) = view.ui.upgrade() {
                            view.show_settings(&ui);
                        }
                    }
                })
            });
        });
    }

    fn show_settings(&self, ui: &MainWindow) {
        let m = &self.settings.media;
        let mut names = vec!["System default".to_string()];
        names.extend(self.mics.iter().cloned());
        let mut index = 0;
        if !m.mic.is_empty() {
            index = match self.mics.iter().position(|n| *n == m.mic) {
                Some(i) => i + 1,
                None => {
                    names.push(format!("{} (not connected)", m.mic));
                    names.len() - 1
                }
            };
        }
        let names: Vec<SharedString> = names.into_iter().map(Into::into).collect();
        ui.set_mics(ModelRc::new(VecModel::from(names)));
        ui.set_theme_index(crate::themes::index(&self.settings.theme) as i32);
        ui.set_accents(ModelRc::new(VecModel::from(crate::themes::swatches(&self.settings.theme))));
        let choices = crate::themes::accent_choices(&self.settings.theme);
        ui.set_accent_index(choices.iter().position(|a| *a == self.settings.accent).unwrap_or(0) as i32);
        ui.set_mic_index(index as i32);
        ui.set_message_sound(self.settings.message_sound);
        ui.set_noise_suppression(m.noise_suppression);
        ui.set_auto_gain(m.auto_gain);
        ui.set_mic_volume(m.mic_volume as i32);
        ui.set_resolution_index(RESOLUTIONS.iter().position(|h| *h == m.max_height).unwrap_or(0) as i32);
        ui.set_fps_index(FRAME_RATES.iter().position(|f| *f == m.fps).unwrap_or(0) as i32);
    }

    /// One choice in the settings menu: saved, and the room told (a microphone in use switches
    /// at once).
    fn change_setting(&mut self, key: &str, value: i32) {
        if key == "message-sound" {
            self.settings.message_sound = value != 0;
            self.settings.save();
            if let Some(ui) = self.ui.upgrade() {
                ui.set_message_sound(self.settings.message_sound);
            }
            return;
        }
        if key == "theme" || key == "accent" {
            let i = value.max(0) as usize;
            if key == "theme" {
                self.settings.theme = crate::themes::THEMES.get(i).map(|t| t.id).unwrap_or("dark").to_string();
            } else {
                self.settings.accent = crate::themes::accent_choices(&self.settings.theme).get(i).copied().unwrap_or("").to_string();
            }
            self.settings.save();
            if let Some(ui) = self.ui.upgrade() {
                crate::themes::apply(&ui, &self.settings.theme, &self.settings.accent);
                self.show_settings(&ui);
            }
            return;
        }
        let mut m = self.settings.media.clone();
        match key {
            "mic" => {
                let i = value.max(0) as usize;
                if i == 0 {
                    m.mic.clear();
                } else if let Some(name) = self.mics.get(i - 1) {
                    m.mic = name.clone();
                } // else: the saved one that isn't connected, kept
            }
            "noise-suppression" => m.noise_suppression = value != 0,
            "auto-gain" => m.auto_gain = value != 0,
            "mic-volume" => m.mic_volume = value.clamp(0, 200) as u32,
            "resolution" => m.max_height = RESOLUTIONS.get(value.max(0) as usize).copied().unwrap_or(0),
            "fps" => m.fps = FRAME_RATES.get(value.max(0) as usize).copied().unwrap_or(60),
            _ => return,
        }
        if m == self.settings.media {
            return;
        }
        self.settings.media = m.clone();
        self.settings.save();
        self.command(Command::Settings(m));
        if let Some(ui) = self.ui.upgrade() {
            self.show_settings(&ui);
        }
    }

    /// Ctrl+V in the room: files copied in a file manager, or a copied picture (a screenshot), are
    /// shared like files. Anything else (text) is left to the chat box: returns false.
    fn paste_files(&mut self) -> bool {
        let Ok(mut clipboard) = arboard::Clipboard::new() else { return false };
        let files: Vec<_> = clipboard.get().file_list().unwrap_or_default().into_iter().filter(|p| p.is_file()).collect();
        if !files.is_empty() {
            for path in files {
                self.command(Command::SendFile(path));
            }
            return true;
        }
        let Ok(image) = clipboard.get().image() else { return false };
        match save_pasted_image(&image) {
            Ok(path) => self.command(Command::SendFile(path)),
            Err(e) => self.system(&format!("Couldn't share the pasted picture: {e:#}")),
        }
        true
    }

    /// How loud someone's voice plays (remembered by their name).
    fn set_voice_volume(&mut self, id: &str, db: i32) {
        let db = clamp_db(db);
        let Some(name) = self.peers.iter().find(|(p, _)| p == id).map(|(_, p)| p.name.clone()) else { return };
        if db == 0 {
            self.settings.voice_volumes.remove(&name);
        } else {
            self.settings.voice_volumes.insert(name, db);
        }
        self.settings.save();
        self.command(Command::VoiceVolume { id: id.to_string(), gain: voice_gain(db) });
        self.refresh();
    }

    /// Chat entry `j` as the window shows it.
    fn line(&self, j: usize) -> Line {
        let e = &self.chat[j];
        let cont = j > 0 && same_run(&self.chat[j - 1], e);
        let mut line = Line {
            time: hhmm(e.ts).into(),
            name: e.name.clone().into(),
            text: e.text.clone().into(),
            me: e.me,
            sys: e.sys,
            cont,
            id: e.id.clone().into(),
            ..Default::default()
        };
        if let Some(f) = &e.file {
            line.file = true;
            line.file_name = f.name.clone().into();
            line.file_size = crate::files::human_size(f.size).into();
            let (state, action, failed) = match (e.own_file, self.files.get(&e.id)) {
                (true, _) => ("you shared this".to_string(), "", false),
                (false, None | Some(FileState::Cancelled)) => (String::new(), "Download", false),
                (false, Some(FileState::Downloading { percent, speed })) => {
                    let left = f.size - f.size * (*percent as u64) / 100;
                    let rate = crate::files::speed_and_eta(*speed, left);
                    let rate = if rate.is_empty() { rate } else { format!(" · {rate}") };
                    (format!("downloading… {percent}%{rate}"), "Cancel", false)
                }
                (false, Some(FileState::Done(_))) => ("saved to Downloads".to_string(), "Show", false),
                (false, Some(FileState::Failed(why))) => (format!("failed: {why}"), "Retry", true),
            };
            line.file_state = state.into();
            line.file_action = action.into();
            line.file_failed = failed;
            let picture = self.gifs.get(&e.id).map(|g| g.frames[g.at].0.clone()).or_else(|| self.thumbs.get(&e.id).cloned());
            if let Some(picture) = picture {
                let size = picture.size();
                let (w, h) = if f.w > 0 && f.h > 0 { (f.w, f.h) } else { (size.width, size.height) };
                let (w, h) = crate::preview::display_size(w, h);
                line.preview = picture;
                line.has_preview = w > 0.0;
                line.preview_w = w;
                line.preview_h = h;
            }
        }
        line
    }

    /// A download moved on: update its line.
    fn file_state(&mut self, id: String, state: FileState) {
        self.files.insert(id.clone(), state);
        if let Some(j) = self.chat.iter().position(|e| e.id == id) {
            self.lines.set_row_data(j, self.line(j));
        }
    }

    /// A GIF from the chat, downloaded: play it on its line.
    fn play_gif(&mut self, id: String, path: std::path::PathBuf, frames: Vec<(slint::SharedPixelBuffer<slint::Rgba8Pixel>, Duration)>) {
        let frames: Vec<_> = frames.into_iter().map(|(b, d)| (slint::Image::from_rgba8(b), d)).collect();
        let next = std::time::Instant::now() + frames[0].1;
        self.gifs.insert(id.clone(), Gif { frames, at: 0, next, path });
        if let Some(j) = self.chat.iter().position(|e| e.id == id) {
            self.lines.set_row_data(j, self.line(j));
        }
        if !self.gif_timer.running() {
            self.gif_timer.start(slint::TimerMode::Repeated, Duration::from_millis(20), || {
                VIEW.with(|v| {
                    if let Some(view) = v.borrow().as_ref() {
                        view.borrow_mut().next_gif_frames();
                    }
                })
            });
        }
    }

    fn next_gif_frames(&mut self) {
        let now = std::time::Instant::now();
        let mut due = Vec::new();
        for (id, g) in self.gifs.iter_mut() {
            if g.frames.len() > 1 && now >= g.next {
                g.at = (g.at + 1) % g.frames.len();
                g.next = now + g.frames[g.at].1;
                due.push(id.clone());
            }
        }
        for id in due {
            if let Some(j) = self.chat.iter().position(|e| e.id == id) {
                self.lines.set_row_data(j, self.line(j));
            }
        }
    }

    /// A file line's button.
    fn file_action(&self, id: &str, action: &str) {
        match action {
            // its picture: open it, if we have it; otherwise download it
            "Preview" => match (self.files.get(id), self.gifs.get(id)) {
                (Some(FileState::Done(path)), _) => crate::files::open(path),
                (_, Some(gif)) => crate::files::open(&gif.path),
                (Some(FileState::Downloading { .. }), _) => {}
                _ if self.chat.iter().any(|e| e.id == id && e.own_file) => {}
                _ => self.command(Command::GetFile(id.to_string())),
            },
            "Download" | "Retry" => self.command(Command::GetFile(id.to_string())),
            "Cancel" => self.command(Command::CancelFile(id.to_string())),
            "Show" => {
                if let Some(FileState::Done(path)) = self.files.get(id) {
                    crate::files::show(path);
                }
            }
            _ => {}
        }
    }
}

fn same_run(prev: &ChatEntry, e: &ChatEntry) -> bool {
    !prev.sys && !e.sys && prev.name == e.name && e.ts - prev.ts < 5 * 60_000
}

fn upper_first(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

// ---------------------------------------------------------------------------------------------
// settings: ~/.config/hotaru/settings.json (Windows: %APPDATA%\hotaru\settings.json; a
// portable copy: settings.json next to hotaru.exe)

/// The settings menu's stream choices, in its order (0: as captured).
const RESOLUTIONS: [u32; 4] = [0, 1440, 1080, 720];
const FRAME_RATES: [u32; 2] = [60, 30];

struct Settings {
    name: String,
    /// themes.rs: "dark", "light", "oled", "night", "aero"
    theme: String,
    /// "": the theme's own; otherwise one of themes::ACCENTS
    accent: String,
    last_link: String,
    /// someone's sound, by their name: (volume 0–1, muted)
    volumes: HashMap<String, (f64, bool)>,
    /// how loud someone's voice plays, by their name: dB (see voice_gain)
    voice_volumes: HashMap<String, i32>,
    /// the settings menu: microphone and stream
    media: MediaSettings,
    /// chime for new messages while the window is behind others
    message_sound: bool,
}

impl Settings {
    fn path() -> Option<std::path::PathBuf> {
        if let Some(dir) = crate::util::portable_dir() {
            return Some(dir.join("settings.json"));
        }
        Some(Self::config_dir()?.join("hotaru").join("settings.json"))
    }

    /// Where the app was called Telinha: read once when there are no Hotaru settings yet, so
    /// nobody loses their name and volumes to the rename.
    fn old_path() -> Option<std::path::PathBuf> {
        Some(Self::config_dir()?.join("telinha").join("settings.json"))
    }

    fn config_dir() -> Option<std::path::PathBuf> {
        Some(if cfg!(windows) {
            std::path::PathBuf::from(std::env::var_os("APPDATA")?)
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?
        })
    }

    fn load() -> Settings {
        let path = Self::path();
        let from = match &path {
            Some(p) if !p.exists() && crate::util::portable_dir().is_none() => Self::old_path(),
            _ => path,
        };
        let saved: Value = from
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        Settings {
            name: saved["name"].as_str().map(String::from).unwrap_or_else(|| crate::util::user_name().unwrap_or_default()),
            theme: crate::themes::THEMES[crate::themes::index(saved["theme"].as_str().unwrap_or("dark"))].id.to_string(),
            accent: saved["accent"].as_str().filter(|a| crate::themes::ACCENTS.contains(a)).unwrap_or("").to_string(),
            last_link: saved["lastRoom"].as_str().unwrap_or("").to_string(),
            volumes: saved["volumes"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(name, v)| Some((name.clone(), (v["volume"].as_f64()?.clamp(0.0, 1.0), v["muted"].as_bool().unwrap_or(false)))))
                        .collect()
                })
                .unwrap_or_default(),
            // dB now ("voiceDb"); older versions saved percent of the signal ("voiceVolumes")
            voice_volumes: match saved["voiceDb"].as_object() {
                Some(m) => m.iter().filter_map(|(name, v)| Some((name.clone(), clamp_db(v.as_i64()? as i32)))).collect(),
                None => saved["voiceVolumes"]
                    .as_object()
                    .map(|m| m.iter().filter_map(|(name, v)| Some((name.clone(), db_from_percent(v.as_i64()?)))).filter(|(_, db)| *db != 0).collect())
                    .unwrap_or_default(),
            },
            message_sound: saved["messageSound"].as_bool().unwrap_or(true),
            media: {
                let d = MediaSettings::default();
                let m = &saved["media"];
                MediaSettings {
                    mic: m["mic"].as_str().unwrap_or("").to_string(),
                    noise_suppression: m["noiseSuppression"].as_bool().unwrap_or(d.noise_suppression),
                    auto_gain: m["autoGain"].as_bool().unwrap_or(d.auto_gain),
                    mic_volume: m["micVolume"].as_u64().map(|v| v.min(200) as u32).unwrap_or(d.mic_volume),
                    max_height: m["maxHeight"].as_u64().map(|h| h as u32).filter(|h| RESOLUTIONS.contains(h)).unwrap_or(d.max_height),
                    fps: m["fps"].as_u64().map(|f| f as u32).filter(|f| FRAME_RATES.contains(f)).unwrap_or(d.fps),
                }
            },
        }
    }

    fn save(&self) {
        let Some(path) = Self::path() else { return };
        let _ = std::fs::create_dir_all(path.parent().unwrap());
        let volumes: serde_json::Map<String, Value> =
            self.volumes.iter().map(|(name, (v, m))| (name.clone(), json!({ "volume": v, "muted": m }))).collect();
        let body = json!({
            "name": self.name,
            "theme": self.theme,
            "accent": self.accent,
            "lastRoom": self.last_link,
            "volumes": volumes,
            "voiceDb": self.voice_volumes,
            "messageSound": self.message_sound,
            "media": {
                "mic": self.media.mic,
                "noiseSuppression": self.media.noise_suppression,
                "autoGain": self.media.auto_gain,
                "micVolume": self.media.mic_volume,
                "maxHeight": self.media.max_height,
                "fps": self.media.fps,
            },
        });
        let _ = std::fs::write(path, serde_json::to_string_pretty(&body).unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_is_typing() {
        assert_eq!(typing_text(&[]), "");
        assert_eq!(typing_text(&["Dani"]), "Dani is typing");
        assert_eq!(typing_text(&["Dani", "Lucas"]), "Dani and Lucas are typing");
        assert_eq!(typing_text(&["Ana", "Dani", "Lucas"]), "Ana, Dani and Lucas are typing");
        assert_eq!(typing_text(&["Ana", "Bia", "Dani", "Lucas"]), "Several people are typing");
    }

    #[test]
    fn voice_volume_percent_to_factor() {
        assert_eq!(voice_gain(0), 1.0);
        assert!((voice_gain(20) - 10.0).abs() < 1e-9);
        assert!((voice_gain(-6) - 0.501).abs() < 0.001);
        assert_eq!(voice_gain(-42), 0.0, "below -40 dB: muted");
        assert!((voice_gain(90) - 10.0).abs() < 1e-9, "capped at +20 dB");
        assert_eq!((db_text(10), louder_text(10)), ("+10 dB".to_string(), "+100%".to_string()));
        assert_eq!((db_text(20), louder_text(20)), ("+20 dB".to_string(), "+300%".to_string()));
        assert_eq!((db_text(-10), louder_text(-10)), ("-10 dB".to_string(), "-50%".to_string()));
        assert_eq!((db_text(-100), louder_text(-100)), ("Muted".to_string(), "-100%".to_string()));
        assert_eq!(louder_text(0), "");
        // older saves: +100% of the signal was +6 dB, -100% muted
        assert_eq!(db_from_percent(100), 6);
        assert_eq!(db_from_percent(-100), MUTED_DB);
        assert_eq!(db_from_percent(0), 0);
    }

    #[test]
    fn new_links_work_like_the_website() {
        let link = new_room_link("Game Night!");
        assert!(link.starts_with("https://hotaru-1.onrender.com/#game-night."), "{link}");
        let room = Room::from_link(&link).unwrap();
        assert_eq!(room.label, "game-night");
        assert!(new_room_link("").split('#').nth(1).unwrap().len() >= 22);
        assert_ne!(new_room_link("x"), new_room_link("x"));
    }

    #[test]
    fn links_are_recognized() {
        assert!(looks_like_link("https://hotaru-1.onrender.com/#a.b"));
        assert!(!looks_like_link("game night"));
    }

    #[test]
    fn chat_runs() {
        let e = |name: &str, ts: i64, sys: bool| ChatEntry {
            ts,
            name: name.into(),
            text: "x".into(),
            me: false,
            sys,
            id: String::new(),
            file: None,
            own_file: false,
        };
        assert!(same_run(&e("a", 0, false), &e("a", 60_000, false)));
        assert!(!same_run(&e("a", 0, false), &e("a", 6 * 60_000, false)));
        assert!(!same_run(&e("a", 0, false), &e("b", 1, false)));
        assert!(!same_run(&e("", 0, true), &e("a", 1, false)));
    }
}

/// The updater (update.rs): ask GitHub in the background; a newer release shows on the start
/// screen. "Update" installs it (installed on Windows) or opens its download page.
fn updater(ui: &MainWindow) {
    if !crate::update::enabled() {
        return;
    }
    let found: Arc<Mutex<Option<crate::update::Release>>> = Arc::default();
    std::thread::spawn({
        let ui = ui.as_weak();
        let found = found.clone();
        move || match crate::update::check() {
            Ok(Some(release)) => {
                let version = release.version.clone();
                *found.lock().unwrap() = Some(release);
                let _ = ui.upgrade_in_event_loop(move |ui| ui.set_update_version(version.into()));
            }
            Ok(None) => {}
            Err(e) => eprintln!("update check: {e:#}"),
        }
    });
    ui.on_update_now({
        let ui = ui.as_weak();
        move || {
            let (Some(release), Some(window)) = (found.lock().unwrap().clone(), ui.upgrade()) else { return };
            if !crate::update::installs_itself(&release) {
                crate::update::open_page(&release);
                window.set_update_status(format!("Opened hotaru {}'s download page in your browser.", release.version).into());
                return;
            }
            window.set_update_busy(true);
            window.set_update_status("Downloading the update…".into());
            let ui = ui.clone();
            std::thread::spawn(move || {
                let progress = {
                    let ui = ui.clone();
                    move |p: u8| {
                        let _ = ui.upgrade_in_event_loop(move |ui| {
                            ui.set_update_status(format!("Downloading the update… {p}%").into())
                        });
                    }
                };
                match crate::update::install(&release, progress, true) {
                    // Windows: the installer takes it from here, and opens hotaru again when it's
                    // done; Linux: the new version is already starting
                    Ok(()) => std::process::exit(0),
                    Err(e) => {
                        let text = format!("Update failed: {e:#}");
                        let _ = ui.upgrade_in_event_loop(move |ui| {
                            ui.set_update_busy(false);
                            ui.set_update_status(text.into());
                        });
                    }
                }
            });
        }
    });
}

/// A pasted picture, as a PNG file to share: "pasted 20-42-11.png" in a temporary folder (it's
/// read again each time someone downloads it, so it stays until the system clears it).
fn save_pasted_image(image: &arboard::ImageData) -> anyhow::Result<std::path::PathBuf> {
    let dir = std::env::temp_dir().join("hotaru-pasted");
    std::fs::create_dir_all(&dir)?;
    let name = format!("pasted {}.png", hhmm(now_ms()).replace(':', "-") + &chrono_seconds());
    let path = crate::files::free_path(&dir, &name);
    let file = std::io::BufWriter::new(std::fs::File::create(&path)?);
    let mut encoder = png::Encoder::new(file, image.width as u32, image.height as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&image.bytes)?;
    Ok(path)
}

/// "-SS": seconds, for pasted pictures' names.
fn chrono_seconds() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("-{:02}", secs % 60)
}
