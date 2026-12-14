//! The settings menu, and the settings file: ~/.config/hotaru/settings.json (Windows:
//! %APPDATA%\hotaru\settings.json; a portable copy: settings.json next to hotaru.exe).

use super::*;

impl View {
    /// The settings menu: shown at once with what's known, the microphones filled in when listed
    /// (asking the system can take a moment).
    pub(super) fn open_settings(&mut self) {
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
            let cameras = crate::share::camera::cameras();
            let _ = slint::invoke_from_event_loop(move || {
                VIEW.with(|v| {
                    if let Some(view) = v.borrow().as_ref() {
                        let mut view = view.borrow_mut();
                        view.mics = mics;
                        view.cameras = cameras;
                        if let Some(ui) = view.ui.upgrade() {
                            view.show_settings(&ui);
                        }
                    }
                })
            });
        });
    }

    pub(super) fn show_settings(&self, ui: &MainWindow) {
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
        self.show_accent(ui);
        ui.set_mic_index(index as i32);
        // cameras: the saved one, else the first
        let mut cams = self.cameras.clone();
        let mut cam_index = cams.iter().position(|n| *n == self.settings.camera).unwrap_or(0);
        if !self.settings.camera.is_empty() && !cams.contains(&self.settings.camera) {
            cams.push(format!("{} (not connected)", self.settings.camera));
            cam_index = cams.len() - 1;
        }
        let cams: Vec<SharedString> = cams.into_iter().map(Into::into).collect();
        ui.set_cameras(ModelRc::new(VecModel::from(cams)));
        ui.set_camera_index(cam_index as i32);
        ui.set_message_sound(self.settings.message_sound);
        ui.set_chat_notices(self.settings.chat_notices);
        ui.set_my_avatar(self.avatar(&self.settings.name, true));
        ui.set_noise_suppression(m.noise_suppression);
        ui.set_auto_gain(m.auto_gain);
        ui.set_mic_volume(m.mic_volume as i32);
        ui.set_push_to_talk(m.push_to_talk);
        ui.set_sensitivity(m.sensitivity as f32 / 100.0);
        ui.set_ptt_key(crate::ptt::label(&self.settings.ptt_key).into());
        ui.set_ptt_hint(PTT_HINT.into());
        ui.set_resolution_index(RESOLUTIONS.iter().position(|h| *h == m.max_height).unwrap_or(0) as i32);
        ui.set_fps_index(FRAME_RATES.iter().position(|f| *f == m.fps).unwrap_or(0) as i32);
    }

    /// Which swatch is on (a picked color: the last one), and where the color picker starts.
    fn show_accent(&self, ui: &MainWindow) {
        let accent = &self.settings.accent;
        let custom = crate::themes::is_custom(accent);
        let choices = crate::themes::accent_choices(&self.settings.theme);
        let index = if custom { choices.len() } else { choices.iter().position(|a| a == accent).unwrap_or(0) };
        ui.set_accent_index(index as i32);
        ui.set_accent_custom(if custom { crate::themes::color(accent) } else { slint::Color::from_argb_u8(0, 0, 0, 0) });
        if !ui.get_accent_picker() {
            let (h, s, v) = crate::themes::hex_hsv(if accent.is_empty() { crate::themes::own_accent(&self.settings.theme) } else { accent });
            ui.set_picker_h(h);
            ui.set_picker_s(s);
            ui.set_picker_v(v);
        }
    }

    /// The color picker moved: the new accent shows at once, and is saved when the mouse lets go.
    pub(super) fn pick_accent(&mut self, h: f32, s: f32, v: f32, done: bool) {
        self.settings.accent = crate::themes::hsv_hex(h, s, v);
        if done {
            self.settings.save();
        }
        if let Some(ui) = self.ui.upgrade() {
            crate::themes::apply(&ui, &self.settings.theme, &self.settings.accent);
            self.show_accent(&ui);
        }
    }

    /// The camera button: on (the camera picked in the settings) or off.
    pub(super) fn toggle_camera(&mut self) {
        if self.camera_on {
            self.command(Command::CameraOff);
        } else {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_camera_busy(true);
            }
            self.command(Command::CameraOn(self.settings.camera.clone()));
        }
    }

    /// The settings menu's "press a key" box got one: push-to-talk's key from now on.
    pub(super) fn pick_ptt_key(&mut self, name: String) {
        self.settings.ptt_key = name;
        self.settings.save();
        if self.settings.media.push_to_talk {
            crate::ptt::watch(&self.settings.ptt_key);
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_picking_ptt_key(false);
            self.show_settings(&ui);
        }
    }

    /// One choice in the settings menu: saved, and the room told (a microphone in use switches
    /// at once).
    pub(super) fn change_setting(&mut self, key: &str, value: i32) {
        if key == "chat-notices" {
            self.settings.chat_notices = value != 0;
            self.settings.save();
            if let Some(ui) = self.ui.upgrade() {
                ui.set_chat_notices(self.settings.chat_notices);
            }
            return;
        }
        if key == "clear-history" {
            if let Some(dir) = Settings::history_dir() {
                crate::room::history::clear(&dir);
            }
            self.system("Saved chats deleted from this computer. (Anyone in a room still has theirs, and sends it when you join.)");
            return;
        }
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
        if key == "camera" {
            if let Some(name) = self.cameras.get(value.max(0) as usize).cloned() {
                self.settings.camera = name;
                self.settings.save();
                if self.camera_on {
                    // the new one now
                    self.command(Command::CameraOff);
                    self.command(Command::CameraOn(self.settings.camera.clone()));
                }
            }
            if let Some(ui) = self.ui.upgrade() {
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
            "push-to-talk" => m.push_to_talk = value != 0,
            "sensitivity" => m.sensitivity = value.clamp(0, 100) as u32,
            "resolution" => m.max_height = RESOLUTIONS.get(value.max(0) as usize).copied().unwrap_or(0),
            "fps" => m.fps = FRAME_RATES.get(value.max(0) as usize).copied().unwrap_or(60),
            _ => return,
        }
        if m == self.settings.media {
            return;
        }
        if m.push_to_talk {
            crate::ptt::watch(&self.settings.ptt_key);
        }
        self.settings.media = m.clone();
        self.settings.save();
        self.command(Command::Settings(m));
        if let Some(ui) = self.ui.upgrade() {
            self.show_settings(&ui);
        }
    }
}

/// Where push-to-talk works, under its key.
const PTT_HINT: &str = if cfg!(target_os = "windows") {
    "Works in any app, games too. Mouse side buttons work as well: click the box, then the button."
} else {
    "Works while hotaru has focus. In other apps it's the desktop's global shortcut \"Push to talk\": KDE and GNOME ask for the key; Hyprland: run hyprctl globalshortcuts and bind it, e.g. bind = , F13, global, <its name>."
};

/// The settings menu's stream choices, in its order (0: as captured).
pub(super) const RESOLUTIONS: [u32; 4] = [0, 1440, 1080, 720];

pub(super) const FRAME_RATES: [u32; 2] = [60, 30];

/// How many rooms the sidebar's Saved rooms keeps.
const MAX_SAVED: usize = 20;

/// A room we were in, for the Saved rooms list. The link holds the room's key (after the #), so it's
/// kept in the settings file only, never shown.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct SavedRoom {
    pub(super) link: String,
    /// the room's name ("" = it has none)
    pub(super) label: String,
    /// when we last joined it (`now_ms`)
    pub(super) at: i64,
    /// the newest message we saw in it (`now_ms`, 0 = none)
    pub(super) active: i64,
    /// kept at the top, in the order we put them
    pub(super) pinned: bool,
}

impl SavedRoom {
    /// Its last activity: the newest message we saw there (just going in doesn't count); a room
    /// with no messages yet: when we were last in it.
    pub(super) fn activity(&self) -> i64 {
        if self.active > 0 { self.active } else { self.at }
    }

    /// What a row of the rooms list says: "game-night · 2 h ago".
    pub(super) fn describe(&self, now: i64) -> String {
        let label = if self.label.is_empty() { "Unnamed room" } else { &self.label };
        format!("{label} · {}", ago(now - self.activity()))
    }
}

/// What makes two links the same room: the key after the # (the server in front may differ).
pub(super) fn room_key(link: &str) -> &str {
    link.split_once('#').map_or(link, |(_, key)| key)
}

/// "just now", "5 min ago", "3 h ago", "2 d ago".
fn ago(ms: i64) -> String {
    let minutes = ms.max(0) / 60_000;
    match minutes {
        0 => "just now".to_string(),
        1..=59 => format!("{minutes} min ago"),
        60..=1439 => format!("{} h ago", minutes / 60),
        _ => format!("{} d ago", minutes / 1440),
    }
}

pub(super) struct Settings {
    pub(super) name: String,
    /// themes.rs: "dark", "light", "oled", "night", "aero"
    pub(super) theme: String,
    /// "": the theme's own; otherwise one of themes::ACCENTS
    pub(super) accent: String,
    pub(super) last_link: String,
    /// the sidebar's Saved rooms: the newest first
    pub(super) saved_rooms: Vec<SavedRoom>,
    /// someone's sound, by their name: (volume 0–2, 1 is 100%; muted)
    pub(super) volumes: HashMap<String, (f64, bool)>,
    /// how loud someone's voice plays, by their name: dB (see voice_gain)
    pub(super) voice_volumes: HashMap<String, i32>,
    /// whose voice is muted for us (the person menu), by name
    pub(super) voice_muted: std::collections::BTreeSet<String>,
    /// "Bia joined", "Bia started sharing"… in the chat
    pub(super) chat_notices: bool,
    /// the camera to use, by name ("" = the first there is)
    pub(super) camera: String,
    /// the chat's height in the room, in pixels (the line above it drags)
    pub(super) chat_height: f32,
    /// our profile picture: a small JPEG data URL ("" = none)
    pub(super) avatar: String,
    /// the settings menu: microphone and stream
    pub(super) media: MediaSettings,
    /// push-to-talk's key, by name (ptt.rs; "" = not picked yet)
    pub(super) ptt_key: String,
    /// chime for new messages while the window is behind others
    pub(super) message_sound: bool,
    /// our keys (friends.rs): made on the first start, kept for good (the friend code comes from them)
    pub(super) identity: crate::friends::Identity,
    /// our friends, and the friend codes we asked that haven't answered yet
    pub(super) friends: Vec<crate::friends::Card>,
    pub(super) asked: Vec<String>,
}

impl Settings {
    pub(super) fn path() -> Option<std::path::PathBuf> {
        if let Some(dir) = crate::util::portable_dir() {
            return Some(dir.join("settings.json"));
        }
        Some(Self::config_dir()?.join("hotaru").join("settings.json"))
    }

    /// Where the app was called Telinha: read once when there are no Hotaru settings yet, so
    /// nobody loses their name and volumes to the rename.
    pub(super) fn old_path() -> Option<std::path::PathBuf> {
        Some(Self::config_dir()?.join("telinha").join("settings.json"))
    }

    /// Rooms' saved chat (room/history.rs): next to the settings file.
    pub(super) fn history_dir() -> Option<std::path::PathBuf> {
        Some(Self::path()?.parent()?.join("history"))
    }

    pub(super) fn config_dir() -> Option<std::path::PathBuf> {
        Some(if cfg!(windows) {
            std::path::PathBuf::from(std::env::var_os("APPDATA")?)
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?
        })
    }

    pub(super) fn load() -> Settings {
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
            // none yet: the first start asks (ui/mod.rs)
            name: saved["name"].as_str().map(String::from).unwrap_or_default(),
            theme: crate::themes::THEMES[crate::themes::index(saved["theme"].as_str().unwrap_or("dark"))].id.to_string(),
            accent: saved["accent"].as_str().filter(|a| crate::themes::valid_accent(a)).unwrap_or("").to_string(),
            last_link: saved["lastRoom"].as_str().unwrap_or("").to_string(),
            saved_rooms: saved["savedRooms"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| {
                    let link = r["link"].as_str().filter(|l| !l.is_empty())?;
                    Some(SavedRoom {
                        link: link.to_string(),
                        label: r["label"].as_str().unwrap_or("").to_string(),
                        at: r["at"].as_i64().unwrap_or(0),
                        active: r["active"].as_i64().unwrap_or(0),
                        pinned: r["pinned"].as_bool().unwrap_or(false),
                    })
                })
                .take(MAX_SAVED)
                .collect(),
            volumes: saved["volumes"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(name, v)| Some((name.clone(), (v["volume"].as_f64()?.clamp(0.0, 2.0), v["muted"].as_bool().unwrap_or(false)))))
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
            voice_muted: saved["voiceMuted"].as_array().into_iter().flatten().filter_map(|n| Some(n.as_str()?.to_string())).collect(),
            avatar: saved["avatar"].as_str().filter(|a| a.starts_with("data:image/jpeg;base64,") && a.len() <= 40_000).unwrap_or("").to_string(),
            camera: saved["camera"].as_str().unwrap_or("").to_string(),
            chat_notices: saved["chatNotices"].as_bool().unwrap_or(true),
            ptt_key: saved["pttKey"].as_str().unwrap_or("").to_string(),
            chat_height: saved["chatHeight"].as_f64().map(|h| h.clamp(60.0, 2000.0) as f32).unwrap_or(240.0),
            message_sound: saved["messageSound"].as_bool().unwrap_or(true),
            identity: crate::friends::Identity::from_json(&saved["identity"]).unwrap_or_else(crate::friends::Identity::generate),
            friends: saved["friends"].as_array().into_iter().flatten().filter_map(crate::friends::Card::from_json).collect(),
            asked: saved["asked"].as_array().into_iter().flatten().filter_map(|c| crate::friends::normalize_code(c.as_str()?)).collect(),
            media: {
                let d = MediaSettings::default();
                let m = &saved["media"];
                MediaSettings {
                    mic: m["mic"].as_str().unwrap_or("").to_string(),
                    noise_suppression: m["noiseSuppression"].as_bool().unwrap_or(d.noise_suppression),
                    auto_gain: m["autoGain"].as_bool().unwrap_or(d.auto_gain),
                    mic_volume: m["micVolume"].as_u64().map(|v| v.min(200) as u32).unwrap_or(d.mic_volume),
                    push_to_talk: m["pushToTalk"].as_bool().unwrap_or(d.push_to_talk),
                    sensitivity: m["sensitivity"].as_u64().map(|v| v.min(100) as u32).unwrap_or(d.sensitivity),
                    max_height: m["maxHeight"].as_u64().map(|h| h as u32).filter(|h| RESOLUTIONS.contains(h)).unwrap_or(d.max_height),
                    fps: m["fps"].as_u64().map(|f| f as u32).filter(|f| FRAME_RATES.contains(f)).unwrap_or(d.fps),
                }
            },
        }
    }

    /// The rooms list's order: the pinned ones first, as we put them; then the others by their
    /// last activity, newest first.
    fn sort_rooms(&mut self) {
        let (mut pinned, mut others): (Vec<_>, Vec<_>) = std::mem::take(&mut self.saved_rooms).into_iter().partition(|r| r.pinned);
        others.sort_by_key(|r| std::cmp::Reverse(r.activity()));
        pinned.append(&mut others);
        self.saved_rooms = pinned;
    }

    /// We joined this room: in the list (once, even if its link was written differently), as
    /// active now. Past the limit, the least active unpinned rooms go.
    pub(super) fn remember_room(&mut self, link: &str, label: &str, now: i64) {
        let old = self.saved_rooms.iter().position(|r| room_key(&r.link) == room_key(link)).map(|i| self.saved_rooms.remove(i));
        let (active, pinned) = old.map_or((0, false), |r| (r.active, r.pinned));
        self.saved_rooms.push(SavedRoom { link: link.to_string(), label: label.to_string(), at: now, active, pinned });
        self.sort_rooms();
        while self.saved_rooms.len() > MAX_SAVED {
            match self.saved_rooms.iter().rposition(|r| !r.pinned) {
                Some(i) => self.saved_rooms.remove(i),
                None => self.saved_rooms.pop().unwrap(),
            };
        }
    }

    /// A message in this room (at `ts`): its activity. Whether the order changed.
    pub(super) fn room_active(&mut self, link: &str, ts: i64) -> bool {
        let Some(room) = self.saved_rooms.iter_mut().find(|r| room_key(&r.link) == room_key(link)) else { return false };
        if ts <= room.active {
            return false;
        }
        room.active = ts;
        let before: Vec<String> = self.saved_rooms.iter().map(|r| r.link.clone()).collect();
        self.sort_rooms();
        self.saved_rooms.iter().map(|r| &r.link).ne(before.iter())
    }

    /// Pin a room (to the end of the pinned ones) or unpin it (back among the others).
    pub(super) fn pin_room(&mut self, index: usize, pin: bool) {
        let Some(room) = self.saved_rooms.get(index) else { return };
        if room.pinned == pin {
            return;
        }
        let mut room = self.saved_rooms.remove(index);
        room.pinned = pin;
        let after_pinned = self.saved_rooms.iter().take_while(|r| r.pinned).count();
        self.saved_rooms.insert(after_pinned, room);
        self.sort_rooms();
    }

    /// A room dragged from one place of the list to another (`to`: its place once dropped).
    /// Among the pinned rooms, it's pinned there. Right under them: a pinned room stays pinned
    /// (the last one), and an unpinned one gets pinned if that's higher than its activity would
    /// put it. Further down it's unpinned, back to its place by activity.
    pub(super) fn drop_room(&mut self, from: usize, to: usize) {
        if from >= self.saved_rooms.len() {
            return;
        }
        let mut room = self.saved_rooms.remove(from);
        let pinned = self.saved_rooms.iter().take_while(|r| r.pinned).count();
        let natural = pinned + self.saved_rooms.iter().filter(|r| !r.pinned && r.activity() > room.activity()).count();
        let to = to.min(self.saved_rooms.len());
        if to < pinned || (to == pinned && (room.pinned || to < natural)) {
            room.pinned = true;
            self.saved_rooms.insert(to, room);
        } else {
            room.pinned = false;
            self.saved_rooms.push(room);
            self.sort_rooms();
        }
    }

    /// A pinned room one place up (-1) or down (1) among the pinned ones.
    pub(super) fn move_room(&mut self, index: usize, by: i32) {
        let other = if by < 0 { index.checked_sub(1) } else { Some(index + 1) };
        let Some(other) = other else { return };
        let both_pinned = |i: usize| self.saved_rooms.get(i).is_some_and(|r| r.pinned);
        if both_pinned(index) && both_pinned(other) {
            self.saved_rooms.swap(index, other);
        }
    }

    /// Take a room off the list (it's saved again if we join it again).
    pub(super) fn forget_room(&mut self, link: &str) {
        self.saved_rooms.retain(|r| room_key(&r.link) != room_key(link));
    }

    pub(super) fn save(&self) {
        let Some(path) = Self::path() else { return };
        let _ = std::fs::create_dir_all(path.parent().unwrap());
        let volumes: serde_json::Map<String, Value> =
            self.volumes.iter().map(|(name, (v, m))| (name.clone(), json!({ "volume": v, "muted": m }))).collect();
        let body = json!({
            "name": self.name,
            "theme": self.theme,
            "accent": self.accent,
            "lastRoom": self.last_link,
            "savedRooms": self.saved_rooms.iter().map(|r| json!({ "link": r.link, "label": r.label, "at": r.at, "active": r.active, "pinned": r.pinned })).collect::<Vec<_>>(),
            "volumes": volumes,
            "voiceDb": self.voice_volumes,
            "voiceMuted": self.voice_muted,
            "messageSound": self.message_sound,
            "chatHeight": self.chat_height,
            "camera": self.camera,
            "chatNotices": self.chat_notices,
            "pttKey": self.ptt_key,
            "avatar": self.avatar,
            "identity": self.identity.to_json(),
            "friends": self.friends.iter().map(crate::friends::Card::to_json).collect::<Vec<_>>(),
            "asked": self.asked,
            "media": {
                "mic": self.media.mic,
                "noiseSuppression": self.media.noise_suppression,
                "autoGain": self.media.auto_gain,
                "micVolume": self.media.mic_volume,
                "pushToTalk": self.media.push_to_talk,
                "sensitivity": self.media.sensitivity,
                "maxHeight": self.media.max_height,
                "fps": self.media.fps,
            },
        });
        let _ = std::fs::write(&path, serde_json::to_string_pretty(&body).unwrap_or_default());
        // it holds our secret key: ours alone to read
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings::load()
    }

    #[test]
    fn saved_rooms_newest_first_without_repeats() {
        let mut s = settings();
        s.saved_rooms.clear();
        s.remember_room("https://a.example/#one.AAAAAAAAAAAAAAAAAAAAAA", "one", 1);
        s.remember_room("https://a.example/#two.BBBBBBBBBBBBBBBBBBBBBB", "two", 2);
        // the same room, reached through another server's link: moves up, no second row
        s.remember_room("https://b.example/#one.AAAAAAAAAAAAAAAAAAAAAA", "one", 3);
        let labels: Vec<_> = s.saved_rooms.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["one", "two"]);
        assert_eq!(s.saved_rooms[0].at, 3);
    }

    #[test]
    fn a_forgotten_room_is_gone() {
        let mut s = settings();
        s.saved_rooms.clear();
        s.remember_room("https://a.example/#one.AAAAAAAAAAAAAAAAAAAAAA", "one", 1);
        s.remember_room("https://a.example/#two.BBBBBBBBBBBBBBBBBBBBBB", "two", 2);
        s.forget_room("https://other.example/#one.AAAAAAAAAAAAAAAAAAAAAA");
        assert_eq!(s.saved_rooms.len(), 1);
        assert_eq!(s.saved_rooms[0].label, "two");
    }

    #[test]
    fn saved_rooms_are_capped() {
        let mut s = settings();
        s.saved_rooms.clear();
        for i in 0..MAX_SAVED + 5 {
            s.remember_room(&format!("https://a.example/#room{i}.AAAAAAAAAAAAAAAAAAAAAA"), "", i as i64);
        }
        assert_eq!(s.saved_rooms.len(), MAX_SAVED);
        assert_eq!(s.saved_rooms[0].at, (MAX_SAVED + 4) as i64);
    }

    #[test]
    fn pinned_first_in_our_order_then_by_activity() {
        let mut s = settings();
        s.saved_rooms.clear();
        let link = |n: &str| format!("https://a.example/#{n}.AAAAAAAAAAAAAAAAAAAAAA");
        for (i, n) in ["a", "b", "c", "d"].iter().enumerate() {
            s.remember_room(&link(n), n, i as i64 * 10);
        }
        let order = |s: &Settings| s.saved_rooms.iter().map(|r| r.label.clone()).collect::<Vec<_>>().join("");
        assert_eq!(order(&s), "dcba", "newest first");
        assert!(s.room_active(&link("a"), 100), "a message moves a room up");
        assert_eq!(order(&s), "adcb");
        assert!(!s.room_active(&link("a"), 50), "an older message changes nothing");
        s.pin_room(3, true); // b
        assert_eq!(order(&s), "badc");
        s.pin_room(3, true); // c, after b
        assert_eq!(order(&s), "bcad", "pinned first, in the order they were pinned");
        s.move_room(1, -1);
        assert_eq!(order(&s), "cbad", "moved up among the pinned");
        s.move_room(1, 1);
        assert_eq!(order(&s), "cbad", "not past the pinned ones");
        assert!(!s.room_active(&link("d"), 1000) || order(&s) == "cbda", "activity never passes a pinned room");
        assert_eq!(order(&s), "cbda");
        s.remember_room(&link("b"), "b", 2000);
        assert!(s.saved_rooms[1].pinned && s.saved_rooms[1].label == "b", "joining again keeps it pinned, in place");
        s.pin_room(0, false);
        assert_eq!(order(&s), "bdac", "unpinned: back by its activity");
    }

    #[test]
    fn dragging_rooms() {
        let mut s = settings();
        s.saved_rooms.clear();
        let link = |n: &str| format!("https://a.example/#{n}.AAAAAAAAAAAAAAAAAAAAAA");
        for (i, n) in ["a", "b", "c", "d"].iter().enumerate() {
            s.remember_room(&link(n), n, i as i64 * 10);
        }
        let order = |s: &Settings| {
            s.saved_rooms.iter().map(|r| format!("{}{}", if r.pinned { "^" } else { "" }, r.label)).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(order(&s), "d c b a");
        s.drop_room(2, 0);
        assert_eq!(order(&s), "^b d c a", "dragged to the top: pinned there");
        s.drop_room(1, 1);
        assert_eq!(order(&s), "^b d c a", "dropped where it was: nothing changes");
        s.drop_room(3, 3);
        assert_eq!(order(&s), "^b d c a", "among the others: they go by activity");
        s.drop_room(3, 0);
        assert_eq!(order(&s), "^a ^b d c", "above a pinned one: pinned, first");
        s.drop_room(0, 1);
        assert_eq!(order(&s), "^b ^a d c", "the pinned ones in the order we drag them");
        s.drop_room(0, 3);
        assert_eq!(order(&s), "^a d c b", "dragged down among the others: unpinned, by its activity");
        s.drop_room(2, 1);
        assert_eq!(order(&s), "^a ^c d b", "right under the pinned ones, higher than its activity: pinned");
    }

    #[test]
    fn rows_say_how_long_ago() {
        let room = SavedRoom { link: "x".into(), label: "game-night".into(), at: 0, active: 0, pinned: false };
        assert_eq!(room.describe(30_000), "game-night · just now");
        assert_eq!(room.describe(5 * 60_000), "game-night · 5 min ago");
        assert_eq!(room.describe(3 * 3_600_000), "game-night · 3 h ago");
        assert_eq!(room.describe(2 * 86_400_000), "game-night · 2 d ago");
        let unnamed = SavedRoom { link: "x".into(), label: String::new(), at: 0, active: 0, pinned: false };
        assert_eq!(unnamed.describe(0), "Unnamed room · just now");
    }
}
