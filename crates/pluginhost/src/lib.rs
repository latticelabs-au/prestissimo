//! Prestissimo's plugin host: it finds plugins in the plugins folder, loads their DLLs, runs each
//! on its own thread ([`Runner`]) and answers their calls ([`Services`]). The UI's side is a
//! [`Bridge`]: the host never calls into the UI thread or waits on it.
//!
//! - Plugin code: `%LOCALAPPDATA%\prestissimo\plugins\<id>\`, a `manifest.toml` and the DLL
//!   ([`plugins_dir`]).
//! - Plugin data: `%APPDATA%\prestissimo\plugin-data\<id>\` ([`data_dir`]).
//!
//! The plugin's side of the boundary is the SDK, `prestissimo-plugin`.

mod calls;
mod loader;
mod manifest;
mod runner;

pub use calls::{Bridge, Services, ACT_LIMIT};
pub use loader::{discover, load, Found, LoadError, PluginDll};
pub use manifest::Manifest;
pub use runner::{RunState, Runner};

use std::path::PathBuf;

/// `%LOCALAPPDATA%\prestissimo\plugins`.
pub fn plugins_dir() -> PathBuf {
    env_dir("LOCALAPPDATA").join("prestissimo").join("plugins")
}

/// `%APPDATA%\prestissimo\plugin-data\<id>`.
pub fn data_dir(id: &str) -> PathBuf {
    env_dir("APPDATA").join("prestissimo").join("plugin-data").join(id)
}

fn env_dir(name: &str) -> PathBuf {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_code_is_in_local_app_data_and_plugin_data_in_app_data() {
        let code = plugins_dir();
        assert!(code.ends_with(r"prestissimo\plugins"), "{}", code.display());
        let data = data_dir("audiobooks");
        assert!(data.ends_with(r"prestissimo\plugin-data\audiobooks"), "{}", data.display());
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            assert!(code.starts_with(local));
        }
        if let Some(roaming) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            assert!(data.starts_with(roaming));
        }
    }
}
