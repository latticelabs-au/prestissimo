//! The one-time carry-over from the Audiobooks that was compiled into Prestissimo. It kept its
//! sign-in in `%APPDATA%\prestissimo\audiobookshelf.json` and its speed, volume and device id in
//! `%APPDATA%\prestissimo\audiobooks.json`. The plugin keeps the sign-in as its secret
//! `credentials` and the rest as its settings.
//!
//! The old files are found beside the plugin's data folder, never through `%APPDATA%`: Prestissimo
//! gives the plugin `%APPDATA%\prestissimo\plugin-data\audiobooks`, and the folder two up holds
//! them. A host with any other data folder (a test's) never reads the PC's real files.
//!
//! Each is carried once: with the secret or the device id already kept, nothing old is read.

use crate::abs::{CredentialStore, Credentials, FILE_NAME};
use crate::settings::clamp_speed;
use prestissimo_plugin::serde_json::{json, Value};
use prestissimo_plugin::Host;
use std::path::{Path, PathBuf};

/// The secret that holds the sign-in, as [`Credentials::to_json`] writes it.
pub const CREDENTIALS: &str = "credentials";
/// The old settings file's name in `%APPDATA%\prestissimo`.
const OLD_SETTINGS: &str = "audiobooks.json";
/// An old settings file is a hundred bytes; anything far larger is not one.
const MAX_OLD_SETTINGS: u64 = 64 * 1024;

/// Carries the old sign-in and settings over, each once (see the module's documentation). Reads
/// files, so it runs on the plugin's worker, never on its event thread.
pub fn carry_over(host: &Host) {
    let Some(old) = host.data_dir().ok().and_then(|dir| old_folder(&dir)) else { return };
    if host.secret(CREDENTIALS).is_none() {
        carry_sign_in(host, &old);
    }
    if host.setting("device_id").is_none() {
        carry_settings(host, &old);
    }
}

/// `%APPDATA%\prestissimo`, when `data` is `%APPDATA%\prestissimo\plugin-data\audiobooks`.
fn old_folder(data: &Path) -> Option<PathBuf> {
    let named = |p: &Path, name: &str| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name));
    let parent = data.parent()?;
    (named(data, crate::ID) && named(parent, "plugin-data")).then(|| parent.parent().map(Path::to_path_buf)).flatten()
}

/// The old sign-in becomes the secret, read back, and only then is its file removed: the refresh
/// token rotates, so a second copy would only go stale. A file that does not read stays, and is
/// never quoted.
fn carry_sign_in(host: &Host, old: &Path) {
    let store = CredentialStore::at(old.join(FILE_NAME));
    let credentials = match store.load() {
        Ok(Some(credentials)) => credentials,
        Ok(None) => return,
        Err(_) => return host.log("The old Audiobookshelf sign-in could not be read, so it was left as it is."),
    };
    let json = credentials.to_json();
    host.set_secret(CREDENTIALS, Some(&json));
    let kept = host.secret(CREDENTIALS).and_then(|back| Credentials::from_json(&back).ok());
    if kept.as_ref() != Some(&credentials) {
        return host.log("The old Audiobookshelf sign-in could not be kept, so its file was left as it is.");
    }
    if store.delete().is_err() {
        host.log("The old Audiobookshelf sign-in was carried over, but its file could not be removed.");
    }
    host.log("Carried over the Audiobookshelf sign-in.");
}

/// The old speed, volume and device id become settings, and the old file goes. A file that does
/// not read stays.
fn carry_settings(host: &Host, old: &Path) {
    let path = old.join(OLD_SETTINGS);
    let Ok(meta) = std::fs::metadata(&path) else { return };
    let read = (meta.len() <= MAX_OLD_SETTINGS).then(|| std::fs::read_to_string(&path).ok()).flatten();
    let Some(Value::Object(old_settings)) = read.and_then(|text| prestissimo_plugin::serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok()) else {
        return host.log("The old Audiobooks settings could not be read, so they were left as they are.");
    };
    if let Some(speed) = old_settings.get("speed").and_then(Value::as_f64) {
        host.set_setting("speed", json!(clamp_speed(speed)));
    }
    if let Some(volume) = old_settings.get("volume").and_then(Value::as_u64) {
        host.set_setting("volume", json!(volume.min(100)));
    }
    if let Some(device_id) = old_settings.get("device_id").and_then(Value::as_str).filter(|d| !d.is_empty()) {
        host.set_setting("device_id", json!(device_id));
        if host.setting("device_id").as_ref().and_then(Value::as_str) != Some(device_id) {
            return host.log("The old Audiobooks settings could not be kept, so their file was left as it is.");
        }
    }
    let _ = std::fs::remove_file(&path);
    host.log("Carried over the speed, volume and device id.");
}
