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
        ui.set_push_to_talk(self.settings.push_to_talk);
        ui.set_ptt_global_available(self.ptt_global.is_available());
        ui.set_ptt_key_label(ptt_key_label(&self.settings.ptt_key).into());
        ui.set_mic_volume(m.mic_volume as i32);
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
        if key == "push-to-talk" {
            let on = value != 0;
            self.settings.push_to_talk = on;
            self.settings.save();
            self.ptt_active = false;
            self.ptt_mouse_held = false;
            if let Some(ui) = self.ui.upgrade() {
                ui.set_push_to_talk(on);
                ui.set_ptt_active(false);
                ui.set_ptt_global_available(self.ptt_global.is_available());
            }
            if self.voice.on {
                // Turning PTT on mutes until the key is held; turning it off unmutes unless deafened
                if on {
                    self.command(Command::Mute(true));
                } else if !self.voice.deaf {
                    self.command(Command::Mute(false));
                }
            }
            self.sync_ptt_poller();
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

    pub(super) fn bind_ptt_key(&mut self, text: &str) {
        let key = normalize_ptt_key(text);
        if key.is_empty() {
            return;
        }
        self.settings.ptt_key = key;
        self.settings.save();
        if let Some(ui) = self.ui.upgrade() {
            ui.set_ptt_key_label(ptt_key_label(&self.settings.ptt_key).into());
        }
    }
}

pub(super) fn normalize_ptt_key(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    if raw == " " {
        return " ".into();
    }
    // Single printable ASCII letters normalize to lowercase so Shift doesn't break matching
    if raw.len() == 1 && raw.as_bytes()[0].is_ascii_alphabetic() {
        raw.to_ascii_lowercase()
    } else {
        raw.to_string()
    }
}

pub(super) fn ptt_key_matches(stored: &str, pressed: &str) -> bool {
    !stored.is_empty() && normalize_ptt_key(stored) == normalize_ptt_key(pressed)
}

pub(super) fn ptt_key_label(raw: &str) -> String {
    use slint::platform::Key;
    if raw.is_empty() || raw == " " {
        return "Space".into();
    }
    let named: &[(Key, &str)] = &[
        (Key::Tab, "Tab"),
        (Key::Backspace, "Backspace"),
        (Key::Return, "Enter"),
        (Key::Insert, "Insert"),
        (Key::Delete, "Delete"),
        (Key::Home, "Home"),
        (Key::End, "End"),
        (Key::PageUp, "PageUp"),
        (Key::PageDown, "PageDown"),
        (Key::UpArrow, "Up"),
        (Key::DownArrow, "Down"),
        (Key::LeftArrow, "Left"),
        (Key::RightArrow, "Right"),
        (Key::CapsLock, "CapsLock"),
        (Key::Shift, "Shift"),
        (Key::Control, "Ctrl"),
        (Key::Alt, "Alt"),
        (Key::F1, "F1"),
        (Key::F2, "F2"),
        (Key::F3, "F3"),
        (Key::F4, "F4"),
        (Key::F5, "F5"),
        (Key::F6, "F6"),
        (Key::F7, "F7"),
        (Key::F8, "F8"),
        (Key::F9, "F9"),
        (Key::F10, "F10"),
        (Key::F11, "F11"),
        (Key::F12, "F12"),
    ];
    for (key, label) in named {
        if raw == SharedString::from(*key).as_str() {
            return (*label).into();
        }
    }
    raw.to_uppercase()
}

/// The settings menu's stream choices, in its order (0: as captured).
pub(super) const RESOLUTIONS: [u32; 4] = [0, 1440, 1080, 720];

pub(super) const FRAME_RATES: [u32; 2] = [60, 30];

pub(super) struct Settings {
    pub(super) name: String,
    /// themes.rs: "dark", "light", "oled", "night", "aero"
    pub(super) theme: String,
    /// "": the theme's own; otherwise one of themes::ACCENTS
    pub(super) accent: String,
    pub(super) last_link: String,
    /// someone's sound, by their name: (volume 0–1, muted)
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
    /// chime for new messages while the window is behind others
    pub(super) message_sound: bool,
    /// push-to-talk mode: mic stays muted until `ptt_key` is held
    pub(super) push_to_talk: bool,
    /// raw Slint key text for push-to-talk (default: " " for Space)
    pub(super) ptt_key: String,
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
            name: saved["name"].as_str().map(String::from).unwrap_or_else(|| crate::util::user_name().unwrap_or_default()),
            theme: crate::themes::THEMES[crate::themes::index(saved["theme"].as_str().unwrap_or("dark"))].id.to_string(),
            accent: saved["accent"].as_str().filter(|a| crate::themes::valid_accent(a)).unwrap_or("").to_string(),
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
            voice_muted: saved["voiceMuted"].as_array().into_iter().flatten().filter_map(|n| Some(n.as_str()?.to_string())).collect(),
            avatar: saved["avatar"].as_str().filter(|a| a.starts_with("data:image/jpeg;base64,") && a.len() <= 40_000).unwrap_or("").to_string(),
            camera: saved["camera"].as_str().unwrap_or("").to_string(),
            chat_notices: saved["chatNotices"].as_bool().unwrap_or(true),
            chat_height: saved["chatHeight"].as_f64().map(|h| h.clamp(60.0, 2000.0) as f32).unwrap_or(240.0),
            message_sound: saved["messageSound"].as_bool().unwrap_or(true),
            push_to_talk: saved["pushToTalk"].as_bool().unwrap_or(false),
            ptt_key: saved["pttKey"].as_str().filter(|k| !k.is_empty()).map(normalize_ptt_key).unwrap_or_else(|| " ".into()),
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
            "volumes": volumes,
            "voiceDb": self.voice_volumes,
            "voiceMuted": self.voice_muted,
            "messageSound": self.message_sound,
            "pushToTalk": self.push_to_talk,
            "pttKey": self.ptt_key,
            "chatHeight": self.chat_height,
            "camera": self.camera,
            "chatNotices": self.chat_notices,
            "avatar": self.avatar,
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
    fn ptt_key_labels_and_matching() {
        assert_eq!(ptt_key_label(" "), "Space");
        assert_eq!(ptt_key_label(""), "Space");
        assert_eq!(ptt_key_label("v"), "V");
        assert_eq!(ptt_key_label(SharedString::from(slint::platform::Key::F2).as_str()), "F2");
        assert!(ptt_key_matches("v", "V"));
        assert!(ptt_key_matches(" ", " "));
        assert!(!ptt_key_matches("v", "b"));
        assert!(!ptt_key_matches("", "v"));
    }
}
