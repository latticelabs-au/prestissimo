//! Prestissimo's plugin host: it finds plugins in the plugins folder, loads their DLLs, runs each
//! on its own thread ([`Runner`]) and answers their calls ([`Services`]). The UI's side is a
//! [`Bridge`]: the host never calls into the UI thread or waits on it.
//!
//! The services: the player service ([`PlayerService`]), which plays for whichever plugin played
//! last, with the usual rules for books; the download service ([`Downloads`]), which fetches a
//! plugin's files into its own data folder; watching ([`WatchHub`]), which tells the plugins that
//! watch each change of what plays, from every source; and storage ([`Storage`]), a plugin's
//! settings and its secrets (encrypted to the user's Windows account, in a file only that account
//! can open: prestissimo-secrets, whose owner-only rule [`private_file`] re-exports).
//!
//! - Plugin code: `%LOCALAPPDATA%\prestissimo\plugins\<id>\`, a `manifest.toml` and the DLL
//!   ([`plugins_dir`]).
//! - Plugin data: `%APPDATA%\prestissimo\plugin-data\<id>\` ([`data_dir`]).
//! - The plugin list, fetched when asked and kept for a day: [`market`].
//!
//! The plugin's side of the boundary is the SDK, `prestissimo-plugin`.

mod calls;
mod downloads;
mod loader;
mod manifest;
pub mod market;
mod player;
pub mod private_file;
mod runner;
mod storage;
mod watch;

pub use calls::{Bridge, Services, ACT_LIMIT};
pub use downloads::{Downloads, STALL_AFTER};
pub use loader::{discover, load, Found, LoadError, PluginDll};
pub use manifest::{check_id, Manifest};
pub use player::{NowState, OutputFactory, PlayerService, RELEASE_AFTER, RESTART_WITHIN};
/// The audio outputs the player service plays to: [`NullOutput`] is a silent one, for tests.
/// [`output_devices`] lists the outputs, and [`watch_output_devices`] hears Windows say they changed.
pub use prestissimo_bookplayer::{devices as output_devices, watch_devices as watch_output_devices, AudioOutput, Device as OutputDevice, DeviceWatch as OutputWatch, Error, ErrorKind, Format, NullOutput, Wake};
pub use runner::{RunState, Runner};
pub use storage::{encrypt_plain_secrets, Storage};
pub use watch::{changed, now_ms, WatchHub, APPLE_MUSIC, SEEK_SLACK};

use std::ffi::OsString;
use std::path::PathBuf;

/// `%LOCALAPPDATA%\prestissimo\plugins`. None when `%LOCALAPPDATA%` is unset, empty or not a full
/// path: then no plugin loads, rather than plugins from a folder relative to wherever Prestissimo
/// started.
pub fn plugins_dir() -> Option<PathBuf> {
    under(std::env::var_os("LOCALAPPDATA"), &["prestissimo", "plugins"])
}

/// `%APPDATA%\prestissimo\plugin-data\<id>`. None when `%APPDATA%` is unset, empty or not a full
/// path.
pub fn data_dir(id: &str) -> Option<PathBuf> {
    data_root().map(|root| root.join(id))
}

/// `%APPDATA%\prestissimo\plugin-data`, where each plugin's data folder is ([`data_dir`]). None
/// when `%APPDATA%` is unset, empty or not a full path.
pub fn data_root() -> Option<PathBuf> {
    under(std::env::var_os("APPDATA"), &["prestissimo", "plugin-data"])
}

/// `parts` under the folder `base` names, when it names a full path.
fn under(base: Option<OsString>, parts: &[&str]) -> Option<PathBuf> {
    let base = PathBuf::from(base?);
    base.is_absolute().then(|| parts.iter().fold(base, |path, part| path.join(part)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// Set in a child copy of this test program, which then checks the folders it was given.
    const CHILD: &str = "PRESTISSIMO_PLUGINHOST_DIRS_CHILD";

    #[test]
    fn plugin_code_is_in_local_app_data_and_plugin_data_in_app_data() {
        if std::env::var_os(CHILD).is_some() {
            return;
        }
        let code = plugins_dir().expect("LOCALAPPDATA is set on a Windows account");
        assert!(code.ends_with(r"prestissimo\plugins"), "{}", code.display());
        let data = data_dir("audiobooks").expect("APPDATA is set on a Windows account");
        assert!(data.ends_with(r"prestissimo\plugin-data\audiobooks"), "{}", data.display());
        assert!(code.starts_with(std::env::var_os("LOCALAPPDATA").unwrap()));
        assert!(data.starts_with(std::env::var_os("APPDATA").unwrap()));
    }

    /// Without `%LOCALAPPDATA%` or `%APPDATA%`, or with one empty or not a full path, there is no
    /// plugins folder and no data folder, so no plugin loads: never from a folder relative to
    /// wherever Prestissimo started.
    #[test]
    fn without_a_full_app_data_path_there_is_no_plugin_folder() {
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(plugins_dir(), None);
            assert_eq!(data_dir("audiobooks"), None);
            return;
        }
        let me = std::env::current_exe().unwrap();
        for value in [None, Some(""), Some("."), Some(r"prestissimo-relative\folder")] {
            let mut child = Command::new(&me);
            child.args(["--exact", "tests::without_a_full_app_data_path_there_is_no_plugin_folder", "--test-threads=1"]).env(CHILD, "1");
            match value {
                None => child.env_remove("LOCALAPPDATA").env_remove("APPDATA"),
                Some(v) => child.env("LOCALAPPDATA", v).env("APPDATA", v),
            };
            let out = child.output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "with {value:?}: {stdout}{}", String::from_utf8_lossy(&out.stderr));
            assert!(stdout.contains("1 passed"), "the check ran with {value:?}: {stdout}");
        }
    }
}
