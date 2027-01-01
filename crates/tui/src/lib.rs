//! prestissimo's terminal UI: a native Apple Music player front end (ratatui + crossterm, no browser
//! engine). Playback runs in the `prestissimo-engine` child process, driven over [`engine::EngineLink`].
//!
//! The window ([`window`]) is a view of the player and nothing more: it attaches to the player over
//! the control pipe, starting one when none runs, sends it the terminal's keys and writes what it
//! draws.
//!
//! The player's loop ([`player`]) sleeps until something happens: the engine, or the inbox, which
//! carries remote control, background results and, from the window attached, its keys and size.
//! While a song plays it also ticks at 4 Hz for the progress bar, and a second after the volume or
//! view last changed it wakes once to save them (and, a second after Apple Music's queue last
//! changed, once to hand it to the thread that keeps it in its file); otherwise, idle, there is no
//! timer at all. It redraws only when the state changed, only while a window is attached, and draws
//! only the visible rows of any list. After each pass it tells the media overlay, and the plugins
//! that watch, what plays when that changed.

pub mod app;
pub mod autoplay;
pub mod browse_worker;
/// Which build this is: the version, and the program file's size and write time.
pub mod build;
pub mod catalog;
/// Putting text on the clipboard (Win32, in process), and saying honestly how it went.
pub mod clipboard;
pub mod control;
pub mod engine;
pub mod inbox;
/// The in-process mode interface: what the player offers a plugin in its own process.
pub mod inproc;
pub mod login;
/// The player's look: its colours and drawing helpers.
pub mod look;
pub mod media_keys;
pub mod online;
/// The audio output: the device Prestissimo plays on, for every source.
pub mod output;
/// The player's side of the plugin host: what DLL plugins ask of the player, through the inbox.
pub mod plugin_bridge;
/// `prestissimo plugin install, update, remove and list`.
pub mod plugin_cli;
/// The player's one loop: it plays and serves, and draws only while a window is attached.
pub mod player;
/// DLL plugins as the player's plugins: loading them at start, their screens and their log.
pub mod plugins_dll;
pub mod queue;
/// Apple Music's queue on disk: kept as it changes, restored as the player starts.
pub mod queue_file;
/// The claude.ai relay, run by the player on threads of its own while claude.ai is connected.
pub mod relay;
pub mod rng;
/// The window attached to the player: what the player draws into, and how it gets there.
pub mod screen;
pub mod setup;
pub mod sidebar;
pub mod signin;
pub mod launch;
pub mod state;
/// The icon by the clock: its menu, tooltip and theme.
pub mod tray;
pub mod ui;
/// The player's one volume and mute.
pub mod volume;
/// The window: a view of the player, attached over the control pipe.
pub mod window;

pub use app::{App, View};
/// The "more" menus, ratings and mute (a child module of `app`).
pub use app::actions;
/// Apple Music's pages, stations and the sidebar's keys (a child module of `app`).
pub use app::pages;
/// Sources, the play bar's feed and the one transport key map (a child module of `app`).
pub use app::source;
/// Settings, the keys overlay and Hide songs (a child module of `app`).
pub use app::settings;
pub use catalog::{Catalog, FakeCatalog};
pub use engine::{EngineLink, ProcessEngine, RecordingEngine};
pub use inbox::{inbox, Inbox, Notifier, Update};
pub use state::Saved;

use std::time::Duration;

/// The progress-bar tick while playing (4 Hz).
pub const TICK: Duration = Duration::from_millis(250);
/// The saved state (volume, view) is written once it has stopped changing for this long, and on
/// quit: holding `+` writes the file once, not thirty times a second.
pub const SAVE_DELAY: Duration = Duration::from_secs(1);

/// Held by this library's tests that measure time against a frame or a tight budget, so none of
/// them shares the CPU with another (the integration suites keep their own). Taken after the
/// setup, for the part that is measured.
#[cfg(test)]
pub(crate) fn budget_lock() -> std::sync::MutexGuard<'static, ()> {
    static BUDGET: std::sync::Mutex<()> = std::sync::Mutex::new(());
    BUDGET.lock().unwrap_or_else(|e| e.into_inner())
}
