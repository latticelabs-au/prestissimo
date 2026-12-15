//! The plugin's own settings, kept by Prestissimo as host settings across runs: speed, volume and
//! this PC's device id (how the server tells this player's listening sessions apart). Nothing
//! secret: the sign-in is a host secret.

use prestissimo_plugin::serde_json::json;
use prestissimo_plugin::Host;

pub(crate) const DEFAULT_SPEED: f64 = 1.0;
pub(crate) const DEFAULT_VOLUME: u8 = 80;
/// The player service's range of speeds.
pub(crate) const MIN_SPEED: f64 = 0.5;
pub(crate) const MAX_SPEED: f64 = 3.0;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Settings {
    pub speed: f64,
    pub volume: u8,
    pub device_id: String,
}

impl Settings {
    /// The kept settings, or the defaults; a device id is made, and kept, on first use.
    pub fn load(host: &Host) -> Settings {
        let speed = host.setting("speed").and_then(|v| v.as_f64()).map_or(DEFAULT_SPEED, clamp_speed);
        let volume = host.setting("volume").and_then(|v| v.as_u64()).map_or(DEFAULT_VOLUME, |v| v.min(100) as u8);
        let mut device_id = host.setting("device_id").and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
        if device_id.is_empty() {
            device_id = new_device_id();
            host.set_setting("device_id", json!(device_id));
        }
        Settings { speed, volume, device_id }
    }

    /// Keeps all three. A setting the host could not keep is used anyway.
    pub fn save(&self, host: &Host) {
        host.set_setting("speed", json!(self.speed));
        host.set_setting("volume", json!(self.volume));
        host.set_setting("device_id", json!(self.device_id));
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
        assert_eq!((first.speed, first.volume), (DEFAULT_SPEED, DEFAULT_VOLUME));
        let mut changed = first.clone();
        changed.speed = 1.7;
        changed.volume = 55;
        changed.save(&host);
        assert_eq!(Settings::load(&host), changed, "the same device id comes back");
        let made = test.calls().iter().filter(|c| matches!(c, HostCall::SetSetting { key, .. } if key == "device_id")).count();
        assert_eq!(made, 2, "made once at the first load, then kept again by the save");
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
        host.set_setting("volume", json!(250));
        let loaded = Settings::load(&host);
        assert_eq!((loaded.speed, loaded.volume), (MAX_SPEED, 100));
    }
}
