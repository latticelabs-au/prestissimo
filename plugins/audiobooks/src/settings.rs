//! The plugin's own settings, kept by Prestissimo as host settings across runs: speed and
//! this PC's device id (how the server tells this player's listening sessions apart). Nothing
//! secret: the sign-in is a host secret.

use prestissimo_plugin::serde_json::json;
use prestissimo_plugin::Host;

pub(crate) const DEFAULT_SPEED: f64 = 1.0;
/// The player service's range of speeds.
pub(crate) const MIN_SPEED: f64 = 0.5;
pub(crate) const MAX_SPEED: f64 = 3.0;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Settings {
    pub speed: f64,
    pub device_id: String,
    /// The book library shown, by the server's id, when the server has more than one. A kept id
    /// the server no longer has is not used.
    pub library: Option<String>,
}

impl Settings {
    /// The kept settings, or the defaults; a device id is made, and kept, on first use.
    pub fn load(host: &Host) -> Settings {
        let speed = host.setting("speed").and_then(|v| v.as_f64()).map_or(DEFAULT_SPEED, clamp_speed);
        let mut device_id = host.setting("device_id").and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
        if device_id.is_empty() {
            device_id = new_device_id();
            host.set_setting("device_id", json!(device_id));
        }
        let library = host.setting("library").and_then(|v| v.as_str().map(str::to_owned)).filter(|id| !id.is_empty());
        Settings { speed, device_id, library }
    }

    /// Keeps both. A setting the host could not keep is used anyway.
    pub fn save(&self, host: &Host) {
        host.set_setting("speed", json!(self.speed));
        host.set_setting("device_id", json!(self.device_id));
        if let Some(library) = &self.library {
            host.set_setting("library", json!(library));
        }
    }
}

/// Speeds in steps of 0.1 between 0.5 and 3.0.
pub(crate) fn clamp_speed(speed: f64) -> f64 {
    if !speed.is_finite() {
        return DEFAULT_SPEED;
    }
    ((speed * 10.0).round() / 10.0).clamp(MIN_SPEED, MAX_SPEED)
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
    use prestissimo_plugin::testkit::TestHost;
    use prestissimo_plugin::HostCall;

    #[test]
    fn settings_round_trip_with_a_device_id_made_once() {
        let test = TestHost::new();
        let host = test.host();
        let first = Settings::load(&host);
        assert!(first.device_id.starts_with("prestissimo-"));
        assert_eq!(first.speed, DEFAULT_SPEED);
        let mut changed = first.clone();
        changed.speed = 1.7;
        changed.save(&host);
        assert_eq!(Settings::load(&host), changed, "the same device id comes back");
        let made = test.calls().iter().filter(|c| matches!(c, HostCall::SetSetting { key, .. } if key == "device_id")).count();
        assert_eq!(made, 2, "made once at the first load, then kept again by the save");
    }

    #[test]
    fn the_library_chosen_is_kept_by_its_id() {
        let test = TestHost::new();
        let host = test.host();
        assert_eq!(Settings::load(&host).library, None);
        let mut chosen = Settings::load(&host);
        chosen.library = Some("lib-2".into());
        chosen.save(&host);
        assert_eq!(Settings::load(&host).library.as_deref(), Some("lib-2"));
    }

    #[test]
    fn speeds_are_tenths_within_the_players_range() {
        assert_eq!(clamp_speed(1.24), 1.2);
        assert_eq!(clamp_speed(9.0), 3.0);
        assert_eq!(clamp_speed(0.1), 0.5);
        assert_eq!(clamp_speed(f64::NAN), 1.0);
        // Kept out of range by hand: brought back in on load.
        let test = TestHost::new();
        let host = test.host();
        host.set_setting("speed", json!(7.25));
        let loaded = Settings::load(&host);
        assert_eq!(loaded.speed, MAX_SPEED);
    }
}
