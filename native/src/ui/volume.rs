//! Each person's voice volume, in dB (the volume popup): remembered by name.

use super::*;

/// Someone's voice volume: dB, from -40 to +20 (ears hear in dB: +10 dB sounds twice as loud);
/// below -40, muted.
pub(super) const MUTED_DB: i32 = -100;
pub(super) const MAX_DB: i32 = 20;

impl View {
    /// How loud someone's voice plays (remembered by their name).
    pub(super) fn set_voice_volume(&mut self, id: &str, db: i32) {
        let db = clamp_db(db);
        let Some(name) = self.peers.iter().find(|(p, _)| p == id).map(|(_, p)| p.name.clone()) else { return };
        if db == 0 {
            self.settings.voice_volumes.remove(&name);
        } else {
            self.settings.voice_volumes.insert(name.clone(), db);
        }
        self.settings.save();
        self.command(Command::VoiceVolume { id: id.to_string(), gain: self.heard_gain(&name) });
        self.refresh();
    }

    /// How loud we play someone's voice: their volume, or nothing while muted for us.
    pub(super) fn heard_gain(&self, name: &str) -> f64 {
        if self.settings.voice_muted.contains(name) {
            return 0.0;
        }
        voice_gain(self.settings.voice_volumes.get(name).copied().unwrap_or(0))
    }

    /// The person menu: mute their voice for us (remembered by name), or hide their screen (and
    /// its sound) until we show it again or leave.
    pub(super) fn person_toggle(&mut self, id: &str, what: &str) {
        let Some(p) = self.peers.iter().find(|(p, _)| p == id).map(|(_, p)| p) else { return };
        let (name, sharing, screen_audio, camera) = (p.name.clone(), p.sharing, p.screen_audio, p.camera);
        match what {
            "voice" => {
                if !self.settings.voice_muted.remove(&name) {
                    self.settings.voice_muted.insert(name.clone());
                }
                self.settings.save();
                self.command(Command::VoiceVolume { id: id.to_string(), gain: self.heard_gain(&name) });
            }
            "screen" => {
                if self.hidden.remove(&name) {
                    // back: its tile (the next picture fills it) and its sound as you had it
                    if sharing {
                        self.ensure_tile(id, &name, false, "Connecting…");
                        self.update_tile(id, |t| t.has_audio = screen_audio);
                    }
                    if camera {
                        self.ensure_tile(&format!("{id}/camera"), &format!("{name} (camera)"), false, "Connecting…");
                    }
                    let (volume, muted) = self.settings.volumes.get(&name).copied().unwrap_or((1.0, false));
                    self.command(Command::Volume { id: id.to_string(), volume, muted });
                } else {
                    self.hidden.insert(name.clone());
                    self.remove_tile(id);
                    self.remove_tile(&format!("{id}/camera"));
                    self.command(Command::Volume { id: id.to_string(), volume: 0.0, muted: true });
                }
            }
            _ => return,
        }
        self.refresh();
    }
}

pub(super) fn clamp_db(db: i32) -> i32 {
    if db < -40 { MUTED_DB } else { db.min(MAX_DB) }
}

/// The factor its volume element plays at.
pub(super) fn voice_gain(db: i32) -> f64 {
    match clamp_db(db) {
        MUTED_DB => 0.0,
        db => 10f64.powf(db as f64 / 20.0),
    }
}

/// "+10 dB", "-6 dB", "Muted"
pub(super) fn db_text(db: i32) -> String {
    match clamp_db(db) {
        MUTED_DB => "Muted".into(),
        db if db > 0 => format!("+{db} dB"),
        db => format!("{db} dB"),
    }
}

/// How much louder it sounds: +10 dB is twice as loud, "+100%". Empty for as it comes.
pub(super) fn louder_text(db: i32) -> String {
    let p = match clamp_db(db) {
        0 => return String::new(),
        MUTED_DB => -100,
        db => ((2f64.powf(db as f64 / 10.0) - 1.0) * 100.0).round() as i32,
    };
    if p > 0 { format!("+{p}%") } else { format!("{p}%") }
}

/// A volume saved by an older version (percent of the signal, -100 to +200) in dB, to 2 dB.
pub(super) fn db_from_percent(percent: i64) -> i32 {
    let gain = 1.0 + percent.clamp(-100, 200) as f64 / 100.0;
    if gain <= 0.0 { return MUTED_DB }
    clamp_db(((20.0 * gain.log10()) / 2.0).round() as i32 * 2)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
