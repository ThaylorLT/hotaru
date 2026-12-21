//! The window: the room as in the website, drawn with Slint (ui/app.slint): everyone's
//! screens with their sound (volume per person, remembered by name), chat, sharing, fullscreen.
//!
//! Here: starting the window, the room's events, and the screens (tiles). The rest, one file each:
//! chat.rs, settings.rs, volume.rs (voice volume per person), updater.rs.
//!
//! Slint runs on the main thread; the room (room/) runs on a tokio runtime next to it. The room
//! sends `Event`s (`Window::event`), which are applied on the main thread; the window sends
//! `Command`s back. Pictures from others' screens come in as frames: only the newest frame per
//! person is kept until the window draws it, so a busy window skips frames instead of falling
//! behind.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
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
use crate::util::now_ms;

slint::include_modules!();

mod avatar;
mod chat;
mod friends;
mod popout;
mod settings;
mod updater;
mod volume;

use chat::*;
use settings::*;
use updater::*;
use volume::*;

/// Where "Create room" makes new rooms (the same server as the website).
pub const DEFAULT_SERVER: &str = "https://hotaru-1.onrender.com";

pub fn run_window() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    #[cfg(target_os = "windows")]
    crate::titlebar::select_backend()?;
    let ui = MainWindow::new()?;
    let settings = Settings::load();
    crate::themes::apply(&ui, &settings.theme, &settings.accent);
    // the first start: no name yet, so we ask (the computer's user name if left empty)
    let asking_name = settings.name.trim().is_empty();
    ui.set_asking_name(asking_name);
    ui.set_suggested_name(default_name().into());
    ui.set_name_edit(settings.name.clone().into());
    ui.set_my_saved_name(settings.name.clone().into());

    crate::ptt::init(runtime.handle().clone());
    if settings.media.push_to_talk {
        crate::ptt::watch(&settings.ptt_key);
    }
    let view = Rc::new(RefCell::new(View::new(&ui, settings, runtime.handle().clone())));
    VIEW.with(|v| *v.borrow_mut() = Some(view.clone()));

    // the room that closed on us (the server unreachable…): again
    ui.on_retry({
        let view = view.clone();
        move || {
            let link = view.borrow().link.clone();
            view.borrow_mut().go_to(link);
        }
    });
    // Settings → Profile: a new name; in a room, we come back in under it
    ui.on_name_changed({
        let view = view.clone();
        move |name| view.borrow_mut().rename(&name)
    });

    // a row of the sidebar's rooms: leave this room, then join that one
    ui.on_switch_room({
        let view = view.clone();
        move |index| view.borrow_mut().switch_room(index)
    });

    // the sidebar's Saved rooms were opened: say how long ago each was, as of now
    ui.on_saved_shown({
        let view = view.clone();
        move || view.borrow().show_saved()
    });
    // the add field under the saved rooms: its button says "Add room" once it holds a link
    ui.on_add_edited({
        let ui = ui.as_weak();
        move |text| {
            if let Some(ui) = ui.upgrade() {
                ui.set_add_is_link(looks_like_link(&text));
                ui.set_add_error("".into());
            }
        }
    });
    ui.on_add_room({
        let view = view.clone();
        move |text| view.borrow_mut().add_room(&text)
    });
    ui.on_forget_room({
        let view = view.clone();
        move |index| view.borrow_mut().forget_room(index)
    });
    ui.on_add_friend({
        let (view, ui_weak) = (view.clone(), ui.as_weak());
        move |text| {
            let result = view.borrow_mut().add_friend(&text);
            if let Some(ui) = ui_weak.upgrade() {
                match result {
                    Ok(()) => {
                        ui.set_friend_error("".into());
                        ui.set_friend_text("".into());
                        ui.set_adding_friend(false);
                    }
                    Err(e) => ui.set_friend_error(e.into()),
                }
            }
        }
    });
    ui.on_friend_yes({
        let view = view.clone();
        move |i| view.borrow_mut().friend_yes(i)
    });
    ui.on_friend_no({
        let view = view.clone();
        move |i| view.borrow_mut().friend_no(i)
    });
    ui.on_friend_open({
        let view = view.clone();
        move |i| view.borrow_mut().friend_open(i)
    });
    ui.on_friend_call({
        let view = view.clone();
        move |i| view.borrow_mut().friend_call(i)
    });
    ui.on_call_yes({
        let view = view.clone();
        move || view.borrow_mut().call_yes()
    });
    ui.on_call_no({
        let view = view.clone();
        move || view.borrow_mut().call_no()
    });
    ui.on_copy_friend_code({
        let (view, ui_weak) = (view.clone(), ui.as_weak());
        move || {
            if view.borrow_mut().copy_friend_code()
                && let Some(ui) = ui_weak.upgrade() {
                    ui.set_code_copied(true);
                    let ui_weak = ui.as_weak();
                    slint::Timer::single_shot(Duration::from_millis(1500), move || {
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_code_copied(false);
                        }
                    });
                }
        }
    });
    ui.on_pin_room({
        let view = view.clone();
        move |index, on| view.borrow_mut().pin_room(index, on)
    });
    ui.on_drop_room({
        let view = view.clone();
        move |from, to| view.borrow_mut().drop_room(from, to)
    });
    ui.on_move_room({
        let view = view.clone();
        move |index, by| view.borrow_mut().move_room(index, by)
    });

    ui.on_send_chat({
        let view = view.clone();
        move |text| {
            let mut v = view.borrow_mut();
            v.typed_at = None; // the next message says so again
            let reply = v.take_reply();
            v.command(Command::Chat { text: truncate(text.trim(), 2000), reply });
        }
    });
    ui.on_reply_to({
        let view = view.clone();
        move |id| view.borrow_mut().reply_to(&id)
    });
    ui.on_copy_line({
        let view = view.clone();
        move |id| {
            let v = view.borrow();
            if let Some(e) = v.chat.iter().find(|e| e.id == id.as_str())
                && let Ok(mut clipboard) = arboard::Clipboard::new() {
                    let _ = clipboard.set_text(e.text.clone());
                }
        }
    });
    ui.on_cancel_reply({
        let view = view.clone();
        move || {
            view.borrow_mut().take_reply();
        }
    });
    ui.on_jump_to({
        let view = view.clone();
        move |id| view.borrow_mut().jump_to(&id)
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
    ui.on_person_toggle({
        let view = view.clone();
        move |id, what| view.borrow_mut().person_toggle(&id, &what)
    });
    ui.on_join_voice({
        let view = view.clone();
        move || {
            view.borrow_mut().end_other_call(); // one call at a time: joining here ends the other
            view.borrow().command(Command::JoinVoice)
        }
    });
    ui.on_call_room_back({
        let view = view.clone();
        move || view.borrow_mut().back_to_call()
    });
    ui.on_call_room_leave({
        let view = view.clone();
        move || view.borrow_mut().leave_call()
    });
    ui.on_leave_voice({
        let view = view.clone();
        move || view.borrow().command(Command::LeaveVoice)
    });
    // out of voice here, with a call in another room: they're the call's
    ui.on_toggle_mute({
        let view = view.clone();
        move || {
            let mut v = view.borrow_mut();
            match v.call.as_ref().filter(|_| !v.voice.on).map(|c| c.voice) {
                Some(c) => v.call_mute(!(c.muted || c.deaf)),
                None => {
                    let s = v.voice;
                    v.command(Command::Mute(!(s.muted || s.deaf)));
                }
            }
        }
    });
    ui.on_toggle_deaf({
        let view = view.clone();
        move || {
            let mut v = view.borrow_mut();
            match v.call.as_ref().filter(|_| !v.voice.on).map(|c| c.voice) {
                Some(c) => v.call_deafen(!c.deaf),
                None => {
                    let s = v.voice;
                    v.command(Command::Deafen(!s.deaf));
                }
            }
        }
    });
    ui.on_enable_phone_mic({
        let view = view.clone();
        move || view.borrow().command(Command::EnablePhoneMic)
    });
    ui.on_disable_phone_mic({
        let view = view.clone();
        move || view.borrow().command(Command::DisablePhoneMic)
    });
    ui.on_copy_link({
        let (view, ui) = (view.clone(), ui.as_weak());
        move || {
            if view.borrow_mut().copy_link()
                && let Some(ui) = ui.upgrade() {
                    ui.invoke_show_copied();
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
    ui.on_choose_avatar({
        let view = view.clone();
        move || view.borrow().choose_avatar()
    });
    ui.on_crop_done({
        let view = view.clone();
        move |use_it| view.borrow_mut().crop_done(use_it)
    });
    ui.on_remove_avatar({
        let view = view.clone();
        move || view.borrow_mut().set_avatar(String::new())
    });
    ui.set_chat_height(view.borrow().settings.chat_height);
    ui.on_chat_resized({
        let view = view.clone();
        move |height| {
            let mut v = view.borrow_mut();
            v.settings.chat_height = height;
            v.settings.save();
        }
    });
    ui.on_toggle_camera({
        let view = view.clone();
        move || view.borrow_mut().toggle_camera()
    });
    ui.on_accent_picked({
        let view = view.clone();
        move |h, s, v, done| view.borrow_mut().pick_accent(h, s, v, done)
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
    // push-to-talk: the key in the window, and picking it in the settings
    ui.on_ptt_key_event(|text, down| crate::ptt::window_key(&text, down));
    ui.on_ptt_pick({
        let view = view.clone();
        move |text| {
            let name = if text == "Mouse4" || text == "Mouse5" { Some(text.to_string()) } else { crate::ptt::key_name(&text) };
            match name {
                Some(name) => view.borrow_mut().pick_ptt_key(name),
                None => {
                    if let Some(ui) = view.borrow().ui.upgrade() {
                        ui.set_picking_ptt_key(false); // Escape, or a key that can't be it
                    }
                }
            }
        }
    });
    ui.on_pop_out({
        let view = view.clone();
        move |id| {
            let v = view.clone();
            view.borrow_mut().pop_out(&id, &v)
        }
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
            view.borrow_mut().close_popouts();
            view.borrow().command(Command::Leave);
            slint::CloseRequestResponse::HideWindow
        }
    });
    updater(&ui);
    #[cfg(target_os = "windows")]
    crate::titlebar::attach(&ui, {
        let view = view.clone();
        move || {
            view.borrow_mut().close_popouts();
            view.borrow().command(Command::Leave)
        }
    });
    window_events(&ui, &view);
    ui.on_paste_files({
        let view = view.clone();
        move || view.borrow_mut().paste_files()
    });

    view.borrow().show_saved();
    // the identity is made on the first start: kept from now on (the friend code comes from it)
    view.borrow().settings.save();
    view.borrow_mut().start_friends(runtime.handle());
    ui.on_name_chosen({
        let (ui_weak, view, handle) = (ui.as_weak(), view.clone(), runtime.handle().clone());
        move |name| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let name = truncate(name.trim(), 32);
            let name = if name.is_empty() { default_name() } else { name };
            {
                let mut v = view.borrow_mut();
                v.settings.name = name.clone();
                v.settings.save();
            }
            ui.set_name_edit(name.clone().into());
            ui.set_my_saved_name(name.into());
            ui.set_asking_name(false);
            view.borrow().tell_friends();
            open_last_room(&ui, &view, &handle);
        }
    });
    if !asking_name {
        open_last_room(&ui, &view, runtime.handle());
    }

    ui.run()?;
    // the room gets a moment to say goodbye (close connections, stop sharing)
    runtime.shutdown_timeout(Duration::from_millis(500));
    Ok(())
}

/// Join the room at `link` (at startup, the sidebar's + or a row of its rooms).
fn join_room(ui: &MainWindow, view: &Rc<RefCell<View>>, handle: &tokio::runtime::Handle, name: &str, link: String) {
    let name = truncate(name.trim(), 32);
    let name = if name.is_empty() { "anon".to_string() } else { name };
    let room = match Room::from_link(&link) {
        Ok(room) => room,
        Err(e) => {
            ui.set_join_error(format!("{e:#}").into());
            return;
        }
    };
    ui.set_join_error("".into());
    ui.set_can_retry(false);
    ui.set_joining(true);
    {
        let mut v = view.borrow_mut();
        v.settings.name = name.clone();
        v.settings.last_link = link.clone();
        // a friend's room: their name on it, and not among the rooms (the friend is the way in)
        let friend = v.friend_room_name(&link);
        if friend.is_none() {
            v.settings.remember_room(&link, &room.label, now_ms());
        }
        v.settings.save();
        v.enter_room(&name, friend.as_deref().unwrap_or(&room.label), &link);
    }
    let (commands, rx) = mpsc::unbounded_channel();
    // our picture goes to everyone we connect to
    let avatar = view.borrow().settings.avatar.clone();
    if !avatar.is_empty() {
        let _ = commands.send(Command::Avatar(avatar));
    }
    view.borrow_mut().commands = Some(commands);
    let session = {
        let mut v = view.borrow_mut();
        v.sessions += 1;
        v.session = v.sessions;
        v.session
    };
    let frontend = Arc::new(Window { session, ..Window::default() });
    let opts = Options {
        link,
        name,
        bitrate_kbps: None,
        media: view.borrow().settings.media.clone(),
        history: Settings::history_dir(),
        friend_code: view.borrow().settings.identity.code(),
    };
    handle.spawn(async move {
        let result = run(opts, frontend.clone(), rx).await;
        if let Err(e) = result {
            frontend.event(Event::Closed { reason: format!("{e:#}") });
        }
    });
}

/// No start screen: straight into the room we were last in (or the newest saved one), if any.
fn open_last_room(ui: &MainWindow, view: &Rc<RefCell<View>>, handle: &tokio::runtime::Handle) {
    let (first, name) = {
        let v = view.borrow();
        let last = &v.settings.last_link;
        let first = if !last.is_empty() { Some(last.clone()) } else { v.settings.saved_rooms.first().map(|r| r.link.clone()) };
        (first, v.settings.name.clone())
    };
    if let Some(link) = first {
        join_room(ui, view, handle, &name, link);
    }
}

/// The first start's name box left empty: the computer's user name.
fn default_name() -> String {
    let name = truncate(crate::util::user_name().unwrap_or_default().trim(), 32);
    if name.is_empty() { "anon".to_string() } else { name }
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
/// `session`: which room it is (the window may show one room while a call goes on in another).
#[derive(Default)]
struct Window {
    frames: Arc<Frames>,
    session: u64,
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
                let (frames, session) = (self.frames.clone(), self.session);
                let _ = slint::invoke_from_event_loop(move || {
                    frames.scheduled.store(false, Ordering::SeqCst);
                    let latest: Vec<_> = frames.latest.lock().unwrap().drain().collect();
                    with_view(|v| {
                        if v.session != session {
                            return; // a call in the background: its screens aren't shown
                        }
                        for (id, frame) in latest {
                            v.show_frame(&id, frame);
                        }
                    });
                });
            }
            return;
        }
        let session = self.session;
        let _ = slint::invoke_from_event_loop(move || with_view(|v| v.route(session, event)));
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
    /// their screen came with sound
    screen_audio: bool,
    /// their camera is on
    camera: bool,
}

/// What the window shows, kept on the main thread.
struct View {
    ui: slint::Weak<MainWindow>,
    settings: Settings,
    commands: Option<mpsc::UnboundedSender<Command>>,
    my_name: String,
    link: String,
    /// the room's threads run here (joining another room from a row of the sidebar)
    runtime: tokio::runtime::Handle,
    /// a room to join as soon as the one we're leaving has closed (its link)
    pending_join: Option<String>,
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
    /// the cameras there are (the settings' Video tab), and whether ours is on
    cameras: Vec<String>,
    camera_on: bool,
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
    /// whose screens we've hidden (the person menu), by name, until we leave
    hidden: std::collections::HashSet<String>,
    /// profile pictures, by name (ours: `settings.avatar`)
    avatars: HashMap<String, slint::Image>,
    /// the message we're answering (the bar above the message box)
    replying: Option<crate::events::Reply>,
    my_avatar: Option<slint::Image>,
    /// a picture being cropped (avatar.rs), and how much it's shrunk on screen
    cropping: Option<(image::DynamicImage, f32)>,
    friends: friends::FriendsView,
    popouts: HashMap<String, PopOutWindow>, // tile id → its own window (popout.rs)
    /// which room the window shows (its events; others' are a call in the background, or a room
    /// we've left that's still closing), and how many rooms we've started
    session: u64,
    sessions: u64,
    /// the call we're in while the window shows another room: it goes on in the background
    call: Option<CallRoom>,
    /// the room is telling everything again (Command::Resync): no notices for what isn't news
    quiet: bool,
    shown_call: Option<String>, // the call's room, as the room rows last showed it
    mic_hidden: HashSet<String>, // peer keys hidden because they are bound as phone mics
}

/// A call going on in a room the window doesn't show (the voice panel's "In call").
struct CallRoom {
    commands: mpsc::UnboundedSender<Command>,
    link: String,
    label: String,
    session: u64,
    voice: VoiceState,
    people: std::collections::HashSet<String>,
}

impl View {
    fn new(ui: &MainWindow, settings: Settings, runtime: tokio::runtime::Handle) -> View {
        let my_avatar = crate::preview::decode_thumb(&settings.avatar);
        let view = View {
            ui: ui.as_weak(),
            settings,
            commands: None,
            my_name: String::new(),
            link: String::new(),
            runtime,
            pending_join: None,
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
            cameras: Vec::new(),
            camera_on: false,
            level_timer: slint::Timer::default(),
            focused: true,
            unread: false,
            typing: HashMap::new(),
            typing_timer: slint::Timer::default(),
            typed_at: None,
            hidden: Default::default(),
            avatars: HashMap::new(),
            replying: None,
            my_avatar,
            cropping: None,
            friends: Default::default(),
            popouts: HashMap::new(),
            session: 0,
            sessions: 0,
            call: None,
            quiet: false,
            shown_call: None,
            mic_hidden: HashSet::new(),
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
        self.mic_hidden.clear();
        self.chat.clear();
        self.lines.set_vec(Vec::new());
        self.take_reply();
        self.tiles.set_vec(Vec::new());
        self.close_popouts();
        self.sharing = false;
        self.share_description.clear();
        self.audio_status.clear();
        self.fullscreen(None);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_room_label(if label.is_empty() { "room".into() } else { label.into() });
            ui.set_focused_id("".into());
            ui.set_sharing(false);
            ui.set_share_busy(false);
            ui.set_phone_mic_code("".into());
            ui.set_phone_mic_bound("".into());
            ui.set_notice("Connecting…".into());
            ui.set_in_room(true);
        }
        self.show_saved();
        self.refresh();
    }

    /// The sidebar's rooms: every saved one, newest first, the one we're in marked.
    fn show_saved(&self) {
        if let Some(ui) = self.ui.upgrade() {
            let now = now_ms();
            let rooms = &self.settings.saved_rooms;
            let pinned = |i: usize| rooms.get(i).is_some_and(|r| r.pinned);
            let rows: Vec<RoomRow> = rooms
                .iter()
                .enumerate()
                .map(|(i, r)| RoomRow {
                    text: r.describe(now).into(),
                    current: !self.link.is_empty() && room_key(&r.link) == room_key(&self.link),
                    in_call: match &self.call {
                        Some(c) => room_key(&r.link) == room_key(&c.link),
                        None => self.voice.on && !self.link.is_empty() && room_key(&r.link) == room_key(&self.link),
                    },
                    pinned: r.pinned,
                    can_up: r.pinned && i > 0 && pinned(i - 1),
                    can_down: r.pinned && pinned(i + 1),
                })
                .collect();
            ui.set_saved_rooms(ModelRc::new(VecModel::from(rows)));
        }
    }

    /// To the room at `link`: in a room, leave it first (`Event::Closed` then joins the other one,
    /// since a room closes on its own threads); otherwise straight there.
    fn go_to(&mut self, link: String) {
        if self.pending_join.is_some() || link.is_empty() {
            return; // already on our way
        }
        // the room our call is in: back to it (nothing restarts)
        if self.call.as_ref().is_some_and(|c| room_key(&c.link) == room_key(&link)) {
            self.back_to_call();
            return;
        }
        // in a call here and off to another room: the call goes on in the background
        if self.commands.is_some() && self.voice.on && room_key(&link) != room_key(&self.link) {
            self.background_call();
            let (name, runtime) = (self.settings.name.clone(), self.runtime.clone());
            let _ = slint::invoke_from_event_loop(move || {
                let Some(view) = VIEW.with(|v| v.borrow().clone()) else { return };
                let Some(ui) = view.borrow().ui.upgrade() else { return };
                join_room(&ui, &view, &runtime, &name, link);
            });
            return;
        }
        if self.commands.is_some() {
            self.pending_join = Some(link);
            self.command(Command::Leave);
            return;
        }
        let (name, runtime) = (self.settings.name.clone(), self.runtime.clone());
        let _ = slint::invoke_from_event_loop(move || {
            let Some(view) = VIEW.with(|v| v.borrow().clone()) else { return };
            let Some(ui) = view.borrow().ui.upgrade() else { return };
            join_room(&ui, &view, &runtime, &name, link);
        });
    }

    /// The room we show, in a call, keeps going behind the next room we open: its screens go
    /// quiet (they're not on show), the window forgets it until we're back (Command::Resync).
    fn background_call(&mut self) {
        let Some(commands) = self.commands.take() else { return };
        for (id, p) in &self.peers {
            if p.sharing {
                let _ = commands.send(Command::Volume { id: id.clone(), volume: 0.0, muted: true });
            }
        }
        let label = self.ui.upgrade().map(|ui| ui.get_room_label().to_string()).unwrap_or_default();
        self.call = Some(CallRoom {
            commands,
            link: self.link.clone(),
            label,
            session: self.session,
            voice: self.voice,
            people: self.peers.iter().map(|(id, _)| id.clone()).collect(),
        });
        self.voice = VoiceState::default();
        self.speaking = false;
        self.sharing = false;
        self.camera_on = false;
        if let Some(ui) = self.ui.upgrade() {
            ui.set_sharing(false);
            ui.set_camera_on(false);
        }
    }

    /// Back to the room our call is in: the room shown now ends (unless it's the call), and the
    /// call's room tells everything again.
    fn back_to_call(&mut self) {
        let Some(call) = self.call.take() else { return };
        if let Some(c) = self.commands.take() {
            let _ = c.send(Command::Leave); // its "closed" comes for another session: not shown
        }
        self.pending_join = None;
        self.commands = Some(call.commands);
        self.session = call.session;
        self.voice = VoiceState::default();
        self.speaking = false;
        self.sharing = false;
        self.camera_on = false;
        self.settings.last_link = call.link.clone();
        self.settings.save();
        let name = self.settings.name.clone();
        self.enter_room(&name, &call.label, &call.link);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_saved_view(false);
            ui.set_sharing(false);
            ui.set_camera_on(false);
        }
        self.quiet = true;
        self.command(Command::Resync);
    }

    /// Joining voice here ends a call in another room.
    fn end_other_call(&mut self) {
        if let Some(call) = self.call.take() {
            let _ = call.commands.send(Command::Leave);
            self.refresh();
        }
    }

    /// The call panel's x: leave the call in the background room.
    fn leave_call(&mut self) {
        self.end_other_call();
    }

    /// Mute and deafen while the window shows another room: they're the call's.
    fn call_mute(&mut self, mute: bool) {
        if let Some(call) = &self.call {
            let _ = call.commands.send(Command::Mute(mute));
        }
    }

    fn call_deafen(&mut self, deaf: bool) {
        if let Some(call) = &self.call {
            let _ = call.commands.send(Command::Deafen(deaf));
        }
    }

    /// An event from one of the rooms: the one on show, or the call behind it.
    fn route(&mut self, session: u64, event: Event) {
        if session == self.session {
            self.apply(event);
        } else if self.call.as_ref().is_some_and(|c| c.session == session) {
            self.call_event(event);
        }
        // anything else: a room we've left, still closing
    }

    /// What we keep of the call in the background: who's there, our voice, whether it ended.
    fn call_event(&mut self, event: Event) {
        let Some(call) = self.call.as_mut() else { return };
        match event {
            Event::Peer { id, change, .. } => match change {
                PeerChange::Joined | PeerChange::Here | PeerChange::Kept => {
                    call.people.insert(id);
                }
                PeerChange::Left | PeerChange::Gone | PeerChange::Replaced => {
                    call.people.remove(&id);
                }
                _ => {}
            },
            Event::VoiceState { id, state, .. } if id == ME => {
                call.voice = state;
                if !state.on {
                    self.end_other_call(); // no call any more: nothing keeps that room
                }
            }
            Event::Closed { .. } => self.call = None,
            Event::AskAudioApp { reply, .. } => drop(reply), // not on show: nobody to ask
            Event::PickSource { reply, .. } => drop(reply),
            _ => return,
        }
        self.refresh();
    }

    /// The + under the rooms: a room name makes a new room, a link joins that room.
    fn add_room(&mut self, text: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let text = text.trim();
        let link = if looks_like_link(text) { text.to_string() } else { new_room_link(text) };
        if let Err(e) = Room::from_link(&link) {
            ui.set_add_error(format!("{e:#}").into());
        } else if self.commands.is_some() && room_key(&link) == room_key(&self.link) {
            ui.set_add_error("You're already in this room.".into());
        } else {
            ui.set_add_error("".into());
            ui.set_add_text("".into());
            ui.set_add_is_link(false);
            ui.set_adding(false);
            ui.set_saved_view(false);
            self.go_to(link);
        }
    }

    /// The x of a row of the sidebar's rooms: off the list; the one we're in, we also leave.
    fn forget_room(&mut self, index: i32) {
        let Some(link) = usize::try_from(index).ok().and_then(|i| self.settings.saved_rooms.get(i).map(|r| r.link.clone())) else { return };
        self.settings.forget_room(&link);
        if room_key(&link) == room_key(&self.settings.last_link) {
            self.settings.last_link.clear(); // not back in it next time
        }
        self.settings.save();
        if self.commands.is_some() && room_key(&link) == room_key(&self.link) {
            self.command(Command::Leave);
        }
        if self.call.as_ref().is_some_and(|c| room_key(&c.link) == room_key(&link)) {
            self.leave_call();
        }
        self.show_saved();
    }

    /// Right-click on a row of the rooms: pin it to the top, or unpin it.
    fn pin_room(&mut self, index: i32, pin: bool) {
        let Ok(i) = usize::try_from(index) else { return };
        self.settings.pin_room(i, pin);
        self.settings.save();
        self.show_saved();
    }

    /// A row of the rooms dragged to another place (pinned there, or back by its activity).
    fn drop_room(&mut self, from: i32, to: i32) {
        let (Ok(from), Ok(to)) = (usize::try_from(from), usize::try_from(to)) else { return };
        self.settings.drop_room(from, to);
        self.settings.save();
        self.show_saved();
    }

    /// Right-click on a pinned row: one place up or down among the pinned.
    fn move_room(&mut self, index: i32, by: i32) {
        let Ok(i) = usize::try_from(index) else { return };
        self.settings.move_room(i, by);
        self.settings.save();
        self.show_saved();
    }

    /// A message in the room we're in: its place among the unpinned rooms (their order is by
    /// activity). Saved when the order changes; otherwise with the next save.
    pub(super) fn room_activity(&mut self, ts: i64) {
        if self.link.is_empty() {
            return;
        }
        let link = self.link.clone();
        if self.settings.room_active(&link, ts) {
            self.settings.save();
            self.show_saved();
        }
    }

    /// A row of the sidebar's rooms was clicked: there.
    fn switch_room(&mut self, index: i32) {
        if let Some(link) = usize::try_from(index).ok().and_then(|i| self.settings.saved_rooms.get(i).map(|r| r.link.clone())) {
            self.go_to(link);
        }
    }

    /// Settings → Profile: a new name, saved; in a room, we leave and come back in under it.
    fn rename(&mut self, name: &str) {
        let name = truncate(name.trim(), 32);
        if name.is_empty() || name == self.settings.name {
            return;
        }
        self.settings.name = name.clone();
        self.settings.save();
        self.tell_friends(); // the name friends see
        if let Some(ui) = self.ui.upgrade() {
            ui.set_my_saved_name(name.clone().into());
            ui.set_name_edit(name.into());
        }
        if self.commands.is_some() {
            let link = self.link.clone();
            self.go_to(link);
        }
    }

    fn apply(&mut self, event: Event) {
        let Some(ui) = self.ui.upgrade() else { return };
        match event {
            Event::Info(_, text) => ui.set_notice(text.into()),
            Event::Problem(_, text) => self.system(&text),
            Event::Joined { .. } => {
                ui.set_joining(false);
                ui.set_notice("".into());
                if !self.quiet {
                    self.system("You joined. Video, audio and messages are end-to-end encrypted.");
                }
                // the room a call opened: into voice
                if self.friends.voice_on_join.as_deref().is_some_and(|l| room_key(l) == room_key(&self.link)) {
                    self.friends.voice_on_join = None;
                    self.end_other_call();
                    self.command(Command::JoinVoice);
                }
            }
            Event::Peer { id, name, change } => {
                match change {
                    PeerChange::Joined | PeerChange::Here => {
                        if !self.peers.iter().any(|(p, _)| *p == id) {
                            self.peers.push((id.clone(), PeerView { name: name.clone(), state: 0, sharing: false, voice: None, speaking: false, screen_audio: false, camera: false }));
                            if self.heard_gain(&name) != 1.0 {
                                self.command(Command::VoiceVolume { id: id.clone(), gain: self.heard_gain(&name) });
                            }
                        }
                        if change == PeerChange::Joined {
                            self.notice(&format!("{name} joined"));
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
                        self.remove_tile(&format!("{id}/camera"));
                        self.notice(&format!("{name} left"));
                    }
                    PeerChange::Kept => {} // same connection, same row
                    PeerChange::Replaced | PeerChange::Gone => {
                        // same person, new connection (after a server reconnect): no "left"
                        self.peers.retain(|(p, _)| *p != id);
                        self.remove_tile(&id);
                        self.remove_tile(&format!("{id}/camera"));
                    }
                }
                self.refresh();
            }
            Event::Chat { msg, mine } => {
                self.room_activity(msg.ts);
                self.add_chat(msg, mine)
            }
            Event::PeerCode { name, code } => {
                self.friends.peer_codes.insert(name, code);
                self.refresh();
                self.show_friends();
            }
            Event::Avatar { name, data } => {
                match crate::preview::decode_thumb(&data) {
                    Some(picture) => self.avatars.insert(name, picture),
                    None => self.avatars.remove(&name),
                };
                self.refresh();
                self.redraw_chat();
            }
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
            Event::PhoneMicCode { code } => {
                ui.set_phone_mic_code(code.into());
            }
            Event::PhoneMicBound { name } => {
                ui.set_phone_mic_bound(name.into());
            }
            Event::PeerMicHidden { id, hidden } => {
                if hidden {
                    self.mic_hidden.insert(id);
                } else {
                    self.mic_hidden.remove(&id);
                }
                self.refresh();
            }
            Event::VoiceState { id, name, state } => {
                if id == ME {
                    let call_changed = state.on != self.voice.on;
                    if call_changed && !self.quiet {
                        self.system(if state.on { "You joined voice." } else { "You left voice." });
                    }
                    self.voice = state;
                    if call_changed {
                        self.call_screens(state.on);
                    }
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
                        self.notice(&format!("{name} {} voice", if state.on { "joined" } else { "left" }));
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
            Event::RemoteMedia { id, name, kind } if kind != "camera" => {
                if kind != "video" && kind != "audio" {
                    return;
                }
                let mut started = false;
                if let Some((_, p)) = self.peers.iter_mut().find(|(p, _)| *p == id) {
                    if !p.sharing {
                        (p.sharing, p.screen_audio, started) = (true, false, true);
                    }
                    p.screen_audio |= kind == "audio";
                }
                if started && !self.quiet {
                    self.notice(&format!("{name} started sharing"));
                }
                if !self.watching(&name) {
                    // hidden (the person menu), or we're not in the call: no tile, no sound
                    self.command(Command::Volume { id: id.clone(), volume: 0.0, muted: true });
                } else {
                    self.ensure_tile(&id, &name, false, "Connecting…");
                    if kind == "audio" {
                        self.update_tile(&id, |t| t.has_audio = true);
                    }
                }
                self.refresh();
            }
            Event::RemoteMedia { id, name, .. } => {
                let peer_id = id.trim_end_matches("/camera").to_string();
                let mut turned_on = false;
                if let Some((_, p)) = self.peers.iter_mut().find(|(p, _)| *p == peer_id) {
                    turned_on = !p.camera;
                    p.camera = true;
                }
                if turned_on && !self.quiet {
                    self.notice(&format!("{name} turned their camera on"));
                }
                if self.watching(&name) {
                    self.ensure_tile(&id, &format!("{name} (camera)"), false, "Connecting…");
                }
                self.refresh();
            }
            Event::RemoteCameraOff { id, name } => {
                let peer_id = id.trim_end_matches("/camera");
                if let Some((_, p)) = self.peers.iter_mut().find(|(p, _)| *p == peer_id) {
                    p.camera = false;
                }
                self.remove_tile(&id);
                self.notice(&format!("{name} turned their camera off"));
                self.refresh();
            }
            Event::CameraOn { .. } => {
                self.camera_on = true;
                ui.set_camera_on(true);
                ui.set_camera_busy(false);
                self.ensure_tile(&format!("{ME}/camera"), "You (camera)", true, "");
                self.refresh();
            }
            Event::CameraOff { reason } => {
                self.camera_on = false;
                ui.set_camera_on(false);
                ui.set_camera_busy(false);
                self.remove_tile(&format!("{ME}/camera"));
                if reason != "turned off" {
                    self.system(&upper_first(&reason));
                }
                self.refresh();
            }
            Event::RemoteStopped { id, name } => {
                if let Some((_, p)) = self.peers.iter_mut().find(|(p, _)| *p == id) {
                    p.sharing = false;
                }
                self.remove_tile(&id);
                self.notice(&format!("{name} stopped sharing"));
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
            Event::Resynced => {
                self.quiet = false;
                self.refresh();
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
                self.mic_hidden.clear();
                ui.set_phone_mic_code("".into());
                ui.set_phone_mic_bound("".into());
                self.typing.clear();
                self.show_typing();
                if let Some(link) = self.pending_join.take() {
                    // on to the other room, without "no room" in between; after this event, once
                    // the view is free again
                    let (name, runtime) = (self.settings.name.clone(), self.runtime.clone());
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(view) = VIEW.with(|v| v.borrow().clone()) else { return };
                        let Some(ui) = view.borrow().ui.upgrade() else { return };
                        join_room(&ui, &view, &runtime, &name, link);
                    });
                    return;
                }
                ui.set_in_room(false);
                self.close_popouts();
                self.show_saved();
                if reason != "left" {
                    ui.set_can_retry(true);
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

    /// Their screen and camera show (and sound) only in the call, and when not hidden.
    fn watching(&self, name: &str) -> bool {
        self.voice.on && !self.hidden.contains(name)
    }

    /// We joined or left the call: others' screens show or go (newer versions only send them to
    /// people in the call; older ones still send, and we keep theirs out of sight and silent).
    fn call_screens(&mut self, on: bool) {
        let peers: Vec<_> = self.peers.iter().map(|(id, p)| (id.clone(), p.name.clone(), p.sharing, p.screen_audio, p.camera)).collect();
        for (id, name, sharing, screen_audio, camera) in peers {
            if on && !self.hidden.contains(&name) {
                if sharing {
                    self.ensure_tile(&id, &name, false, "Connecting…");
                    self.update_tile(&id, |t| t.has_audio = screen_audio);
                }
                if camera {
                    self.ensure_tile(&format!("{id}/camera"), &format!("{name} (camera)"), false, "Connecting…");
                }
                let (volume, muted) = self.settings.volumes.get(&name).copied().unwrap_or((1.0, false));
                self.command(Command::Volume { id: id.clone(), volume, muted });
            } else if !on {
                self.remove_tile(&id);
                self.remove_tile(&format!("{id}/camera"));
                self.command(Command::Volume { id, volume: 0.0, muted: true });
            }
        }
    }

    fn ensure_tile(&mut self, id: &str, name: &str, me: bool, note: &str) {
        if self.tiles.iter().any(|t| t.id == id) {
            return;
        }
        // the volume you last set for this person
        let (volume, muted) = self.settings.volumes.get(name).copied().unwrap_or((1.0, false));
        if !me {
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
        self.close_popout(id);
        if self.fullscreen_id.as_deref() == Some(id) {
            self.fullscreen(None);
        }
        if let Some(ui) = self.ui.upgrade()
            && ui.get_focused_id() == id {
                ui.set_focused_id("".into());
            }
    }

    fn show_frame(&mut self, id: &str, frame: Frame) {
        let aspect = frame.width() as f32 / frame.height().max(1) as f32;
        let image = slint::Image::from_rgba8(frame);
        self.popout_frame(id, &image, aspect);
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
        if self.fullscreen_id.as_deref() == Some(id)
            && let Some(ui) = self.ui.upgrade() {
                ui.set_big_tile(tile.clone());
            }
        self.tiles.set_row_data(i, tile);
    }

    fn set_volume(&mut self, id: &str, volume: f32, muted: bool) {
        let volume = volume.clamp(0.0, 2.0);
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

    /// Someone joined, left, started or stopped sharing, turned their camera on or off: in the
    /// chat unless the settings say not to (they can flood it).
    fn notice(&mut self, text: &str) {
        if self.settings.chat_notices {
            self.system(text);
        }
    }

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
            reply: None,
        });
    }

    // --- members, tabs, status bar

    fn refresh(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        // (the rows show which room has the call)
        let call_key = self.call.as_ref().map(|c| room_key(&c.link).to_string()).or_else(|| self.voice.on.then(|| room_key(&self.link).to_string()));
        if call_key != self.shown_call {
            self.shown_call = call_key;
            self.show_saved();
        }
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
            avatar: self.avatar(&self.my_name.clone(), true),
            voice_off: false,
            hidden: false,
            camera: self.camera_on,
            voice_gain: 0,
            voice_db: "0 dB".into(),
            voice_louder: "".into(),
            friend: 0,
        }];
        members.extend(self.peers.iter().filter(|(id, _)| !self.mic_hidden.contains(id)).map(|(id, p)| {
            let v = p.voice.unwrap_or_default();
            Member {
                name: p.name.clone().into(),
                me: false,
                state: p.state,
                sharing: p.sharing || v.sharing,
                voice: v.on,
                muted: v.muted,
                deaf: v.deaf,
                speaking: p.speaking,
                id: id.clone().into(),
                avatar: self.avatar(&p.name, false),
                voice_off: self.settings.voice_muted.contains(&p.name),
                camera: p.camera || v.camera,
                hidden: self.hidden.contains(&p.name),
                voice_gain: self.settings.voice_volumes.get(&p.name).copied().unwrap_or(0),
                voice_db: db_text(self.settings.voice_volumes.get(&p.name).copied().unwrap_or(0)).into(),
                voice_louder: louder_text(self.settings.voice_volumes.get(&p.name).copied().unwrap_or(0)).into(),
                friend: self.friend_state(&p.name),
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
        // a call in another room: its panel, and the mic/sound buttons are its own
        match self.call.as_ref() {
            Some(call) => {
                ui.set_call_room(if call.label.is_empty() { "room".into() } else { call.label.clone().into() });
                ui.set_call_people(call.people.len() as i32 + 1);
                if !v.on {
                    ui.set_voice_muted(call.voice.muted);
                    ui.set_voice_deaf(call.voice.deaf);
                }
            }
            None => ui.set_call_room("".into()),
        }

        let hidden: Vec<&str> = self.peers.iter().filter(|(_, p)| p.sharing && self.hidden.contains(&p.name)).map(|(_, p)| p.name.as_str()).collect();
        // outside the call: who's sharing, and that joining voice shows it
        let sharing: Vec<&str> = self.peers.iter()
            .filter(|(_, p)| p.sharing || p.camera || p.voice.is_some_and(|v| v.sharing || v.camera))
            .map(|(_, p)| p.name.as_str()).collect();
        ui.set_hidden_note(if !v.on && !sharing.is_empty() { outside_note(&sharing) } else { hidden_note(&hidden) }.into());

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

/// The empty stage's note when we're not in the call and someone shares.
fn outside_note(names: &[&str]) -> String {
    match names {
        [one] => format!("{one} is sharing: join voice to watch."),
        _ => format!("{} people are sharing: join voice to watch.", names.len()),
    }
}

/// The empty stage's note when the only screens shared are ones you've hidden.
fn hidden_note(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => format!("{one}'s screen is hidden. Click their name to show it."),
        _ => "The screens shared are hidden. Click a name to show one.".into(),
    }
}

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

fn upper_first(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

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
}

