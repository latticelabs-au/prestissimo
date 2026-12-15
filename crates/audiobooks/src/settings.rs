//! The plugin's own settings, kept across runs: speed, volume and this PC's device id (how the
//! server tells this player's listening sessions apart). Nothing secret: the sign-in lives in the
//! credentials file of prestissimo_audiobookshelf.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub(crate) const DEFAULT_SPEED: f64 = 1.0;
pub(crate) const DEFAULT_VOLUME: u8 = 80;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Settings {
    pub speed: f64,
    pub volume: u8,
    pub device_id: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { speed: DEFAULT_SPEED, volume: DEFAULT_VOLUME, device_id: String::new() }
    }
}

impl Settings {
    /// `%APPDATA%\prestissimo\audiobooks.json`.
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("prestissimo").join("audiobooks.json"))
    }

    /// The saved settings, or the defaults; a device id is made on first use.
    pub fn load(path: Option<&Path>) -> Settings {
        let mut s: Settings = path.and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        s.speed = clamp_speed(s.speed);
        s.volume = s.volume.min(100);
        if s.device_id.is_empty() {
            s.device_id = new_device_id();
            s.save(path);
        }
        s
    }

    /// Saves, quietly: a setting that could not be saved is used anyway.
    pub fn save(&self, path: Option<&Path>) {
        let Some(path) = path else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }
}

/// Speeds in steps of 0.1 between 0.5 and 3.0.
pub(crate) fn clamp_speed(speed: f64) -> f64 {
    if !speed.is_finite() {
        return DEFAULT_SPEED;
    }
    ((speed * 10.0).round() / 10.0).clamp(prestissimo_bookplayer::MIN_SPEED, prestissimo_bookplayer::MAX_SPEED)
}

fn new_device_id() -> String {
    // Not secret and not security relevant: it only has to differ between PCs.
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.write_u32(std::process::id());
    format!("prestissimo-{:016x}", h.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_with_a_device_id_made_once() {
        let dir = std::env::temp_dir().join(format!("prs-audiobooks-settings-{}", std::process::id()));
        let path = dir.join("audiobooks.json");
        let first = Settings::load(Some(&path));
        assert!(first.device_id.starts_with("prestissimo-"));
        let mut changed = first.clone();
        changed.speed = 1.7;
        changed.volume = 55;
        changed.save(Some(&path));
        assert_eq!(Settings::load(Some(&path)), changed, "the same device id comes back");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn speeds_are_tenths_within_the_players_range() {
        assert_eq!(clamp_speed(1.24), 1.2);
        assert_eq!(clamp_speed(9.0), 3.0);
        assert_eq!(clamp_speed(0.1), 0.5);
        assert_eq!(clamp_speed(f64::NAN), 1.0);
    }
}
