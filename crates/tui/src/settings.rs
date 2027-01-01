//! Settings (SETTINGS track): the web app's settings, in the terminal and a little better. `,`
//! opens it from anywhere (Alt+, while typing a search), and so does the sidebar's last row. Up
//! and Down pick an item, Enter or Space runs or toggles it, Left and Right change an option, Esc
//! goes back. `?` (Alt+? while typing) shows every key in a scrollable overlay, from anywhere.
//!
//! Its sections, top to bottom: Account (signed in or not, the storefront, Sign in again, Sign out
//! after a question), Playback (Autoplay, Keep playback warm, lyrics open at start, Hide
//! songs (nothing, explicit songs or clean versions, one choice of the three), the audio output:
//! the outputs Windows has, "System default" first, and the choice, which applies to Apple Music
//! and to every plugin's playback at once; and Windows' sound settings),
//! Library (when it last synced, how many songs, Sync now, Auto sync every), AI assistants (each
//! client `prestissimo connect` knows, connected or not, and Enter connects or disconnects it),
//! Interface (the sidebar, the screen Prestissimo opens on), Plugins (each plugin found in the
//! plugins folder, on or off, see [`plugins`], and Browse plugins, the marketplace, see
//! [`market`]) and About and help (the version, the update check, the update command, the keys,
//! the README).
//!
//! The choices are saved with the rest of the state ([`Saved`]). Whatever is slow or leaves the
//! app (the account, the AI clients' configs and programs, GitHub, the clipboard, Windows'
//! settings, the browser, the plugin list and installing plugins) runs on the settings worker
//! ([`start`]): a channel send, never a wait;
//! its answers come back through the inbox as [`Update::Settings`]. The library's auto sync is a
//! timer thread ([`start_auto_sync`]) that sleeps until the next sync is due and then asks for the
//! same resync as Sync now; nothing polls.
//!
//! This module is a child of crate::app (declared there), so its `impl App` block reaches the
//! app's state the way app.rs itself does; crate::ui's settings_ui draws it.

use super::search::Wanted;
use super::{App, Cursor, Hold, Nav, PlayState};
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use crate::inbox::{Notifier, Update};
use crate::setup::ai_clients::{Assistant, Status, WEB_COMMAND};
use crate::output::{Listed, OutputDevice};
use crate::state::{AutoSync, Hide, OpenOn, Saved};
use crossterm::event::KeyCode;
use prestissimo_apple::browse::{Item as PageItem, Page};
use prestissimo_apple::Song;
use prestissimo_pluginhost::market::{Fetched, Market};
use prestissimo_pluginhost::Found;
use prestissimo_protocol::Command;
use serde_json::Value;
use std::panic::AssertUnwindSafe;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The Plugins section: the plugins found, on or off, and why one did not load.
#[path = "settings_plugins.rs"]
pub mod plugins;
pub use plugins::{PluginEntry, PluginsInfo};

/// Settings › Plugins › Marketplace: the plugin list, installing and updating.
#[path = "settings_market.rs"]
pub mod market;
pub use market::MarketPage;

/// This build's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Where the update check asks (one GET, only when the user picks it or reaches About).
pub const RELEASES_URL: &str = "https://api.github.com/repos/latticelabs-au/prestissimo/releases/latest";
/// The README's one-line install, which also updates.
pub const UPDATE_COMMAND: &str = "irm https://github.com/latticelabs-au/prestissimo/releases/latest/download/install.ps1 | iex";
/// Help: the README on GitHub.
pub const HELP_URL: &str = "https://github.com/latticelabs-au/prestissimo#readme";
/// Windows' sound settings.
pub const SOUND_SETTINGS: &str = "ms-settings:sound";
/// The audio outputs are asked for again at most this often when playback may have met one that
/// went away.
pub const OUTPUTS_FRESH: Duration = Duration::from_secs(30);
/// The AI assistants are asked about again when Settings opens, at most this often.
pub const ASSISTANTS_FRESH: Duration = Duration::from_secs(30);
/// A sync asked for here counts as under way for at most this long: one that failed (offline)
/// says so on the status line and must not hold Sync now back for good.
pub const SYNC_PATIENCE: Duration = Duration::from_secs(10 * 60);
/// What the help bar says while Settings is open.
pub const HINT: &str = "↑/↓ choose  enter change  ←/→ option  esc back  ? keys  q quit";

// ---------------------------------------------------------------------------------------------
// The page: sections and items
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Account,
    Playback,
    Library,
    Assistants,
    Interface,
    Plugins,
    About,
}

impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Section::Account => "Account",
            Section::Playback => "Playback",
            Section::Library => "Library",
            Section::Assistants => "AI assistants",
            Section::Interface => "Interface",
            Section::Plugins => "Plugins",
            Section::About => "About and help",
        }
    }
}

/// One item of the page. Some only say something (the account's state, the storefront, the
/// output, the library's figures, the version): the cursor steps over them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    SignedIn,
    Storefront,
    SignInAgain,
    SignOut,
    Autoplay,
    WarmUp,
    KeepPlaying,
    Lyrics,
    /// Which songs to leave out: none, the explicit ones or the clean versions.
    HideSongs,
    SoundOutput,
    /// A choice of audio output: 0 is the system default, then each output found.
    Output(usize),
    SoundSettings,
    LastSynced,
    SongCount,
    SyncNow,
    AutoSync,
    Assistant(Assistant),
    Sidebar,
    OpenOn,
    Version,
    CheckUpdates,
    CopyUpdateCommand,
    Keys,
    Help,
    /// A plugin found in the plugins folder, by its place in the list.
    Plugin(usize),
    BrowsePlugins,
    PluginsFolder,
    PluginsNote,
}

impl Item {
    pub fn label(self) -> &'static str {
        match self {
            Item::SignedIn => "Apple Music",
            Item::Storefront => "Storefront",
            Item::SignInAgain => "Sign in again",
            Item::SignOut => "Sign out",
            Item::Autoplay => "Autoplay",
            Item::WarmUp => "Keep playback warm",
            Item::KeepPlaying => "Keep playing when the window closes",
            Item::Lyrics => "Lyrics open at start",
            Item::HideSongs => "Hide songs",
            Item::SoundOutput => "Sound output",
            // Its name is the output's (see App::settings_label).
            Item::Output(_) => "Output",
            Item::SoundSettings => "Sound settings",
            Item::LastSynced => "Last synced",
            Item::SongCount => "Songs",
            Item::SyncNow => "Sync now",
            Item::AutoSync => "Auto sync every",
            Item::Assistant(a) => a.name(),
            Item::Sidebar => "Sidebar",
            Item::OpenOn => "Open on",
            Item::Version => "Version",
            Item::CheckUpdates => "Check for updates",
            Item::CopyUpdateCommand => "Copy the update command",
            Item::Keys => "Keys",
            Item::Help => "Help",
            // Its name is the plugin's (see App::settings_label).
            Item::Plugin(_) => "Plugin",
            Item::BrowsePlugins => "Browse plugins",
            Item::PluginsFolder => "Plugins folder",
            Item::PluginsNote => "Turning one on or off",
        }
    }

    /// Whether the cursor stops on it (it does something).
    pub fn selectable(self) -> bool {
        !matches!(self, Item::SignedIn | Item::Storefront | Item::SoundOutput | Item::LastSynced | Item::SongCount | Item::Version | Item::PluginsNote)
    }

    /// What it does, for the line under the page (some say more as things stand: see
    /// [`App::settings_about`]).
    pub fn about(self) -> &'static str {
        match self {
            Item::SignedIn | Item::Storefront => "Your Apple Music account on this PC",
            Item::SignInAgain => "Opens Apple's own sign-in window, as at the first start",
            Item::SignOut => "Deletes the saved sign-in and the sign-in window's data; playback stops (asked first)",
            Item::Autoplay => "When the queue ends, similar songs follow it (also o)",
            Item::WarmUp => "Keeps playback ready while Prestissimo runs, so a song starts or resumes at once after any pause; off, it stops after 10 idle minutes",
            Item::KeepPlaying => "Closing the window leaves Prestissimo playing; its icon by the clock opens it again",
            Item::Lyrics => "Opens the lyrics pane when Prestissimo starts (l shows or hides it any time)",
            Item::HideSongs => {
                "Leaves explicit songs, or the clean versions of them, out of search results, pages, Autoplay and stations (and the albums marked so)"
            }
            Item::SoundOutput => "Where everything plays: Apple Music and every plugin, on the output chosen below",
            Item::Output(_) => "Enter plays Apple Music and every plugin on this output at once; it is remembered, and when it goes away the system default plays",
            Item::SoundSettings => "Opens Windows' sound settings",
            Item::LastSynced | Item::SongCount => "Your library is a copy kept on this PC, so lists and search never wait",
            Item::SyncNow => "Brings the copy of your library up to date with Apple Music now",
            Item::AutoSync => "Syncs your library again while Prestissimo runs",
            Item::Assistant(_) => "Lets the AI client play, search and queue music in Prestissimo",
            Item::Sidebar => "The sidebar on the left of a window at least 100 columns wide (also b)",
            Item::OpenOn => "The screen Prestissimo starts on",
            Item::Version => "The version of Prestissimo running",
            Item::CheckUpdates => "Asks GitHub for the latest release",
            Item::CopyUpdateCommand => "Puts the one-line update on the clipboard: paste it into PowerShell",
            Item::Keys => "Every key, also with ? from anywhere",
            Item::Help => "Opens Prestissimo's README in your browser",
            Item::Plugin(_) => "Enter or Space turns it on or off, x removes it; changes take effect once Prestissimo restarts (quit it with q or from its icon, then open it again)",
            Item::BrowsePlugins => "The plugin list, to search, install and update plugins: fetched now and kept on this PC for a day",
            Item::PluginsFolder => "Each plugin is a folder here, named after its id, with its manifest.toml and DLL; enter opens it",
            Item::PluginsNote => "Plugins load when Prestissimo starts",
        }
    }
}

/// A line of the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Header(Section),
    Item(Item),
    Gap,
}

/// The page, top to bottom, without the Plugins section, which comes before About and help once
/// the player has told Settings what it found (see [`plugins`]).
pub const ROWS: &[Row] = &[
    Row::Header(Section::Account),
    Row::Item(Item::SignedIn),
    Row::Item(Item::Storefront),
    Row::Item(Item::SignInAgain),
    Row::Item(Item::SignOut),
    Row::Gap,
    Row::Header(Section::Playback),
    Row::Item(Item::Autoplay),
    Row::Item(Item::WarmUp),
    Row::Item(Item::KeepPlaying),
    Row::Item(Item::Lyrics),
    Row::Item(Item::HideSongs),
    Row::Item(Item::SoundOutput),
    // The outputs found follow it (see [`App::rebuild_settings_rows`]).
    Row::Item(Item::Output(0)),
    Row::Item(Item::SoundSettings),
    Row::Gap,
    Row::Header(Section::Library),
    Row::Item(Item::LastSynced),
    Row::Item(Item::SongCount),
    Row::Item(Item::SyncNow),
    Row::Item(Item::AutoSync),
    Row::Gap,
    Row::Header(Section::Assistants),
    Row::Item(Item::Assistant(Assistant::ClaudeCode)),
    Row::Item(Item::Assistant(Assistant::Codex)),
    Row::Item(Item::Assistant(Assistant::ClaudeDesktop)),
    Row::Item(Item::Assistant(Assistant::ClaudeWeb)),
    Row::Gap,
    Row::Header(Section::Interface),
    Row::Item(Item::Sidebar),
    Row::Item(Item::OpenOn),
    Row::Gap,
    Row::Header(Section::About),
    Row::Item(Item::Version),
    Row::Item(Item::CheckUpdates),
    Row::Item(Item::CopyUpdateCommand),
    Row::Item(Item::Keys),
    Row::Item(Item::Help),
];

fn selectable(i: usize) -> bool {
    matches!(ROWS.get(i), Some(Row::Item(item)) if item.selectable())
}

/// The row of an item.
pub fn row_of(item: Item) -> usize {
    ROWS.iter().position(|r| *r == Row::Item(item)).unwrap_or(0)
}

/// The section row `i` is in.
pub fn section_of(i: usize) -> Option<Section> {
    ROWS.get(..=i)?.iter().rev().find_map(|r| match r {
        Row::Header(s) => Some(*s),
        _ => None,
    })
}

/// Every key, for the keys overlay: a heading (an empty key) and the keys under it.
pub const KEYS: &[(&str, &str)] = &[
    ("", "Anywhere"),
    ("1 to 9", "Home, New, Radio, Search, Songs, Albums, Artists, Playlists, Queue"),
    ("Alt+1 to Alt+9", "the same, also while typing a search"),
    ("0  Alt+0", "the next mode: Apple Music, then each plugin's (Alt+0 while typing)"),
    ("/", "search your library and Apple Music"),
    ("Space", "pause or play, in every mode"),
    ("n  p", "next and previous song (chapter, in a book)"),
    ("←/→", "seek 5 seconds (a book skips by its own lengths; along a shelf on a page)"),
    ("[  ]", "slower and faster, in a book"),
    ("+  -", "volume, one for every mode"),
    ("m", "mute and unmute"),
    ("s", "shuffle the queue"),
    ("r", "repeat: off, all, one"),
    ("o", "Autoplay on or off"),
    ("l", "lyrics"),
    ("Shift+↑  Shift+↓", "scroll unsynced lyrics (Shift+PageUp  Shift+PageDown: a page)"),
    (".", "actions for what is under the cursor, or the playing song"),
    (",", "Settings (Alt+, while typing)"),
    ("?", "these keys (Alt+? while typing)"),
    ("b", "the sidebar on or off (below 100 columns, opens it over the screen)"),
    ("Tab", "between the sidebar and the list (opens it over a narrow screen)"),
    ("q", "quit"),
    ("Ctrl+C", "asks to press it again within 2 seconds, then quits"),
    ("", "Lists"),
    ("↑/↓  j  k", "move"),
    ("PageUp  PageDown", "a screen at a time"),
    ("Home  End  g  G", "to the top or the bottom"),
    ("Enter", "play a song, open an album, playlist or artist"),
    ("Esc  Backspace  h", "back"),
    ("a  A", "add to the queue: last, or next"),
    ("P  S", "play or shuffle all of an opened album or playlist"),
    ("x  Delete", "remove from the queue (in the Queue)"),
    ("", "Pages: Home, New, Radio, an artist, an album"),
    ("↑/↓", "between shelves"),
    ("←/→", "along a shelf"),
    ("Enter", "play a song (its shelf follows), open an item, play a station"),
    ("P  S", "on an artist's page: play or shuffle their top songs"),
    ("F", "on an artist's page: favourite them (again: remove them)"),
    ("r", "try again, on a page that could not load"),
    ("", "Search"),
    ("Enter", "play or open the row (from the box: and leave the box)"),
    ("r", "try again, when the browse categories could not load"),
    ("", "The search box"),
    ("Esc  Tab  Shift+Tab", "leave the box for the results (a pasted Tab stays a space)"),
    ("←/→  Home  End", "move in the query"),
    ("Ctrl+U  Ctrl+W", "clear the query, delete a word"),
    ("", "Menus and questions"),
    ("↑/↓  Enter", "choose"),
    ("Esc", "close"),
    ("y", "yes, where a menu asks first (delete, sign out)"),
    ("", "Settings"),
    ("↑/↓", "pick an item"),
    ("Enter  Space", "run it, or turn it on or off"),
    ("←/→", "change an option"),
    ("u", "on a plugin: update it, when the plugin list has a newer version"),
    ("x", "on a plugin: remove it (asked first)"),
    ("Esc", "back"),
    ("", "Browse plugins"),
    ("/", "search the plugin list"),
    ("i  u", "install or update the plugin under the cursor"),
    ("Enter  Esc", "a plugin's details, and back"),
    ("", "Media keys and the Windows media overlay"),
    ("Play/Pause  Next  Previous  Stop", "work too, also while a game has focus"),
];

// ---------------------------------------------------------------------------------------------
// The state
// ---------------------------------------------------------------------------------------------

/// The account, as the worker last found it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Account {
    /// Not asked (nothing to ask with here, or Settings has not opened yet).
    #[default]
    Unknown,
    Checking,
    SignedOut,
    /// Signed in: the storefront's code and name, or why they could not be read.
    SignedIn { storefront: Result<(String, String), String> },
}

/// Where an AI assistant stands, as Settings knows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Link {
    #[default]
    Unknown,
    Checking,
    /// Connecting or disconnecting: what it says meanwhile.
    Working(&'static str),
    Known(Status),
}

/// The update check's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheck {
    /// A newer release is out: its version.
    Newer(String),
    Same,
    /// This build is newer than the latest release (a build from source): the release's version.
    Older(String),
    /// No release is published.
    NoRelease,
    /// Why it could not be told.
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Check {
    #[default]
    NotChecked,
    Checking,
    Done(UpdateCheck),
}

/// The library as Settings shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LibraryInfo {
    /// "YYYY-MM-DDTHH:MM:SSZ".
    pub last_synced: Option<String>,
    pub songs: Option<usize>,
    /// A sync asked for here has not finished.
    pub syncing: bool,
}

/// `text` as a sentence: its first letter a capital and a full stop at its end (or the mark it
/// has). Messages that carry a host's or a library's error text go through it.
pub(crate) fn sentence(text: &str) -> String {
    let text = text.trim();
    let mut chars = text.chars();
    let Some(first) = chars.next() else { return String::new() };
    let mut said: String = first.to_uppercase().chain(chars).collect();
    if !said.ends_with(['.', '!', '?']) {
        said.push('.');
    }
    said
}

/// A question waiting for `y`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirm {
    SignOut,
    /// Unlinking claude.ai signs out every AI client connected through the relay.
    Unlink(Assistant),
    /// Removing the plugin with this key, named as it was asked. By key, not by row: the rows
    /// move when the plugins folder is listed anew while the question is open.
    RemovePlugin { key: String, name: String },
    /// Replacing the plugin with this key (installed by hand, or from another repository, as
    /// `how` says) with the listed one.
    ReplacePlugin { key: String, name: String, how: &'static str },
}

/// When the library's auto sync is due: what the timer thread ([`start_auto_sync`]) is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    /// The last sync (or the start of one under way), seconds since the epoch; None: never.
    pub last: Option<u64>,
    pub every: AutoSync,
}

/// The settings the app holds.
#[derive(Default)]
pub struct Settings {
    /// The page is on screen (over the view, which stays where it was).
    pub open: bool,
    /// The page's rows: [`ROWS`], with the Plugins section once there is one.
    pub rows: Vec<Row>,
    /// Its selected row (an index into `rows`) and first row shown.
    pub cursor: Cursor,
    /// The keys overlay, while open: its first line shown.
    pub keys: Option<usize>,
    /// The last first entry the keys overlay can start at (set as it is drawn: wrapping makes it
    /// depend on the width); 0 until drawn.
    pub keys_max: std::cell::Cell<usize>,
    pub confirm: Option<Confirm>,
    pub lyrics: bool,
    /// Which songs are left out (Settings' Hide songs).
    pub hide: Hide,
    pub warm_up: bool,
    pub keep_playing: bool,
    pub auto_sync: AutoSync,
    pub open_on: OpenOn,
    pub account: Account,
    /// Per assistant, in [`Assistant::ALL`]'s order.
    pub assistants: [Link; 4],
    pub update: Check,
    pub library: LibraryInfo,
    /// The worker ([`start`]); None in the demo, headless and most tests.
    worker: Option<Box<dyn FnMut(Request)>>,
    /// Sync now: the same resync an action that changed the library asks for (false when it
    /// could not be asked for).
    sync: Option<Box<dyn FnMut() -> bool>>,
    /// Tells the auto sync timer when the next sync is due.
    schedule: Option<Box<dyn FnMut(Schedule)>>,
    /// When the last sync asked for (at launch, by Sync now) started: the timer counts from it
    /// until the sync's own time is known.
    sync_started: Option<u64>,
    /// A start straight into a plugin's mode (main.rs) holds the library sync back until Apple
    /// Music's mode first comes on screen: whether a sync was due at launch. The timer is not told
    /// meanwhile.
    deferred_sync: Option<bool>,
    /// What runs once, the first time Apple Music's mode comes on screen
    /// ([`App::on_apple_music_shown`]).
    on_shown: Option<Box<dyn FnOnce()>>,
    assistants_asked: Option<Instant>,
    /// The user asked for the update check (its answer goes to the status line too).
    update_asked: bool,
    /// The plugins found, and which are off.
    pub plugins: PluginsInfo,
}

impl Settings {
    pub fn new(saved: &Saved) -> Self {
        let first = (0..ROWS.len()).find(|&i| selectable(i)).unwrap_or(0);
        Settings {
            rows: ROWS.to_vec(),
            cursor: Cursor { selected: first, top: 0 },
            lyrics: saved.lyrics,
            hide: saved.hide,
            warm_up: saved.warm_up,
            keep_playing: saved.keep_playing,
            auto_sync: saved.auto_sync,
            open_on: saved.open_on,
            ..Settings::default()
        }
    }

    fn link(&self, a: Assistant) -> &Link {
        &self.assistants[index(a)]
    }

    /// The item on row `i`, when it is one.
    pub fn item_at(&self, i: usize) -> Option<Item> {
        match self.rows.get(i) {
            Some(Row::Item(item)) => Some(*item),
            _ => None,
        }
    }

    /// Whether the cursor stops on row `i`.
    fn selectable_at(&self, i: usize) -> bool {
        self.item_at(i).is_some_and(Item::selectable)
    }

    /// The first row the cursor stops on.
    fn first_selectable(&self) -> usize {
        (0..self.rows.len()).find(|&i| self.selectable_at(i)).unwrap_or(0)
    }

    /// The section row `i` is in.
    pub fn section_at(&self, i: usize) -> Option<Section> {
        self.rows.get(..=i)?.iter().rev().find_map(|r| match r {
            Row::Header(s) => Some(*s),
            _ => None,
        })
    }
}

fn index(a: Assistant) -> usize {
    Assistant::ALL.iter().position(|x| *x == a).unwrap_or(0)
}

// ---------------------------------------------------------------------------------------------
// Pure helpers: values, times, versions
// ---------------------------------------------------------------------------------------------

/// How a value shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    On,
    Off,
    /// An option Left and Right change.
    Choice,
    Plain,
    Muted,
    Good,
    Warn,
    /// Runs something: no value, Enter does it.
    Action,
}

pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Seconds since the epoch for "YYYY-MM-DDTHH:MM:SS..." (UTC); None when malformed.
pub fn iso8601_to_unix(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days from civil (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()
}

/// "just now", "1 minute ago", "3 hours ago", "2 days ago".
pub fn ago(secs: u64) -> String {
    let (n, unit) = match secs {
        0..60 => return "just now".into(),
        60..3600 => (secs / 60, "minute"),
        3600..86_400 => (secs / 3600, "hour"),
        _ => (secs / 86_400, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// "in about 3 hours", "within a minute".
pub fn within(d: Duration) -> String {
    let s = d.as_secs();
    let (n, unit) = match s {
        0..60 => return "within a minute".into(),
        60..3600 => (s.div_ceil(60), "minute"),
        3600..86_400 => ((s + 1800) / 3600, "hour"),
        _ => ((s + 43_200) / 86_400, "day"),
    };
    format!("in about {n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// What the library's last sync shows: "2026-12-13 03:12 UTC (2 hours ago)", or "Never".
pub fn synced_text(last: Option<&str>, now: u64) -> String {
    let Some((at, t)) = last.and_then(|s| Some((s, iso8601_to_unix(s)?))) else { return "Never".into() };
    format!("{} UTC ({})", at.get(..16).unwrap_or(at).replace('T', " "), ago(now.saturating_sub(t)))
}

/// 12345 as "12,345".
pub fn grouped(n: usize) -> String {
    let d = n.to_string();
    let mut s = String::with_capacity(d.len() + d.len() / 3);
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i) % 3 == 0 {
            s.push(',');
        }
        s.push(c);
    }
    s
}

/// How long until the next auto sync: None when it is off; zero when one is due (or the library
/// never synced). Counted from the last sync; a clock that went back never puts it off by more
/// than one interval.
pub fn due_in(last: Option<u64>, every: AutoSync, now: u64) -> Option<Duration> {
    let every = every.every()?.as_secs();
    let Some(last) = last else { return Some(Duration::ZERO) };
    let due = last.saturating_add(every);
    Some(Duration::from_secs(due.saturating_sub(now).min(every)))
}

/// A release version: major, minor, patch, and whether it is a release (a pre-release such as
/// 0.3.0-beta sorts before 0.3.0).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u64, u64, u64, bool);

impl Version {
    /// "v0.3.0", "0.3", "0.3.0-beta.1"; None for anything else.
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim();
        let s = s.strip_prefix(['v', 'V']).unwrap_or(s);
        let (core, pre) = match s.find(['-', '+']) {
            Some(i) => (&s[..i], s[i..].starts_with('-')),
            None => (s, false),
        };
        let mut parts = core.split('.');
        let mut next = |required: bool| -> Option<u64> {
            match parts.next() {
                Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => p.parse().ok(),
                None if !required => Some(0),
                _ => None,
            }
        };
        let v = Version(next(true)?, next(false)?, next(false)?, !pre);
        parts.next().is_none().then_some(v)
    }
}

/// What GitHub's answer to [`RELEASES_URL`] means for this build (`current`).
pub fn update_verdict(status: u16, body: &str, current: &str) -> UpdateCheck {
    match status {
        200 => {}
        404 => return UpdateCheck::NoRelease,
        403 | 429 => return UpdateCheck::Failed("GitHub is limiting requests: try again later".into()),
        s => return UpdateCheck::Failed(format!("GitHub answered HTTP {s}")),
    }
    let Ok(json) = serde_json::from_str::<Value>(body) else { return UpdateCheck::Failed("GitHub's answer could not be read".into()) };
    let Some(tag) = json.get("tag_name").and_then(Value::as_str) else {
        return UpdateCheck::Failed("GitHub's answer names no version".into());
    };
    let shown = tag.trim().trim_start_matches(['v', 'V']).to_string();
    let (Some(latest), Some(mine)) = (Version::parse(tag), Version::parse(current)) else {
        return UpdateCheck::Failed(format!("the latest release's version ({}) could not be read", shown.chars().take(20).collect::<String>()));
    };
    match latest.cmp(&mine) {
        std::cmp::Ordering::Greater => UpdateCheck::Newer(shown),
        std::cmp::Ordering::Equal => UpdateCheck::Same,
        std::cmp::Ordering::Less => UpdateCheck::Older(shown),
    }
}

/// A short reason from an Apple Music failure: a refused sign-in says so.
fn reason(e: &anyhow::Error) -> String {
    let text = format!("{e:#}");
    if text.contains("HTTP 401") || text.contains("HTTP 403") {
        return "Apple refused the sign-in: sign in again".into();
    }
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() > 80 {
        format!("{}...", line.chars().take(77).collect::<String>())
    } else {
        line.to_string()
    }
}

// ---------------------------------------------------------------------------------------------
// The app's side
// ---------------------------------------------------------------------------------------------

impl<C: Catalog, E: EngineLink> App<C, E> {
    // ---- wiring ----

    /// Where Settings' slow work goes: the worker ([`start`]) runs it off this thread and answers
    /// through the inbox. Without it, the account, the AI assistants and the update check say
    /// they are not available here.
    pub fn set_settings_worker(&mut self, ask: impl FnMut(Request) + 'static) {
        self.settings.worker = Some(Box::new(ask));
        // The output chosen may have gone since the last run: look, once there is a worker.
        if self.output_state.is_some() {
            self.ask_outputs();
        }
    }

    /// Sync now's resync (`sync`, the path an action that changed the library uses; false when
    /// the sync could not be asked for) and the auto sync timer (`schedule`, [`start_auto_sync`]),
    /// told at once when the next sync is due. `syncing_now`: a sync started at launch, which the
    /// timer counts from.
    pub fn set_settings_sync(&mut self, sync: impl FnMut() -> bool + 'static, schedule: impl FnMut(Schedule) + 'static, syncing_now: bool) {
        self.settings.sync = Some(Box::new(sync));
        self.settings.schedule = Some(Box::new(schedule));
        if syncing_now {
            self.settings.sync_started = Some(now_unix());
        }
        self.refresh_library_info();
        self.reschedule();
    }

    // ---- what the screen reads ----

    /// Whether Settings is on screen.
    pub fn settings_open(&self) -> bool {
        self.settings.open
    }

    /// Whether closing the window leaves the player playing (Settings' "Keep playing when the
    /// window closes"; on unless turned off).
    pub fn keep_playing(&self) -> bool {
        self.settings.keep_playing
    }

    /// The item under Settings' cursor.
    pub fn settings_selected(&self) -> Option<Item> {
        self.settings.item_at(self.settings.cursor.selected)
    }

    /// An item's name: a plugin's own, or the item's label.
    pub fn settings_label(&self, item: Item) -> &str {
        match item {
            Item::Plugin(i) => self.plugin_label(i),
            Item::Output(i) => self.output.label(i),
            _ => item.label(),
        }
    }

    /// Whether an item's row is drawn dim: a plugin that did not load.
    pub fn settings_dim(&self, item: Item) -> bool {
        matches!(item, Item::Plugin(i) if self.plugin_failed(i))
    }

    /// Whether the keys overlay is open.
    pub fn keys_open(&self) -> bool {
        self.settings.keys.is_some()
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// What an item shows, and how.
    pub fn settings_value(&self, item: Item) -> (String, Tone) {
        let s = &self.settings;
        let flag = |on: bool| if on { ("On".to_string(), Tone::On) } else { ("Off".to_string(), Tone::Off) };
        let text = |t: &str, tone| (t.to_string(), tone);
        let worker = s.worker.is_some();
        match item {
            Item::SignedIn => match &s.account {
                Account::Unknown if !worker => text("Not known here", Tone::Muted),
                Account::Unknown | Account::Checking => text("Checking...", Tone::Muted),
                Account::SignedOut => text("Not signed in", Tone::Warn),
                Account::SignedIn { .. } => text("Signed in", Tone::Good),
            },
            Item::Storefront => match &s.account {
                Account::SignedIn { storefront: Ok((code, name)) } if name.is_empty() => (code.to_uppercase(), Tone::Plain),
                Account::SignedIn { storefront: Ok((code, name)) } => (format!("{} · {name}", code.to_uppercase()), Tone::Plain),
                Account::SignedIn { storefront: Err(why) } => (why.clone(), Tone::Warn),
                Account::Checking | Account::Unknown if worker => text("Checking...", Tone::Muted),
                _ => text("Not known", Tone::Muted),
            },
            Item::SignInAgain if self.sign_in_open => text("Apple's sign-in window is open", Tone::Muted),
            Item::Autoplay => flag(self.autoplay),
            Item::WarmUp => flag(s.warm_up),
            Item::KeepPlaying => flag(s.keep_playing),
            Item::Lyrics => flag(s.lyrics),
            Item::HideSongs => text(s.hide.label(), Tone::Choice),
            Item::SoundOutput if self.player.no_output => text("No output is active: connect speakers or headphones", Tone::Warn),
            Item::SoundOutput if self.output.is_absent() => {
                text(&format!("{} is not available: playing on the system default", self.output.name()), Tone::Warn)
            }
            Item::SoundOutput => text(self.output.name(), Tone::Plain),
            Item::Output(i) if self.output.is_chosen(i) => text("In use", Tone::Good),
            Item::LastSynced if self.sync_under_way() => text("Syncing now...", Tone::Muted),
            Item::LastSynced => (synced_text(s.library.last_synced.as_deref(), now_unix()), Tone::Plain),
            Item::SongCount => s.library.songs.map_or_else(|| text("Not known", Tone::Muted), |n| (grouped(n), Tone::Plain)),
            Item::SyncNow if self.sync_under_way() => text("Syncing...", Tone::Muted),
            Item::AutoSync => text(s.auto_sync.label(), Tone::Choice),
            Item::Assistant(a) => match s.link(a) {
                Link::Unknown if !worker => text("Not known here", Tone::Muted),
                Link::Unknown | Link::Checking => text("Checking...", Tone::Muted),
                Link::Working(w) => text(w, Tone::Muted),
                Link::Known(Status::Connected) => text("Connected", Tone::Good),
                Link::Known(Status::OtherCopy(_)) => text("Connected to another copy", Tone::Warn),
                Link::Known(Status::NotConnected) => text("Not connected", Tone::Plain),
                Link::Known(Status::NotFound(_)) => text("Not installed", Tone::Muted),
                Link::Known(Status::Unknown(_)) => text("Cannot tell", Tone::Warn),
            },
            Item::Sidebar => flag(self.sidebar.on),
            Item::OpenOn => text(s.open_on.label(), Tone::Choice),
            Item::Plugin(i) => self.plugin_value(i),
            Item::PluginsNote => text("takes effect after a restart", Tone::Muted),
            Item::PluginsFolder => match &s.plugins.folder {
                Some(folder) => (folder.display().to_string(), Tone::Muted),
                None => text("Not known: %LOCALAPPDATA% is not set to a full path", Tone::Warn),
            },
            Item::Version => text(VERSION, Tone::Plain),
            Item::CheckUpdates => match &s.update {
                Check::NotChecked => text("", Tone::Action),
                Check::Checking => text("Checking...", Tone::Muted),
                Check::Done(UpdateCheck::Same) => text("Up to date", Tone::Good),
                Check::Done(UpdateCheck::Newer(v)) => (format!("Update {v} available"), Tone::Warn),
                Check::Done(UpdateCheck::Older(_)) => text("Up to date (newer than the release)", Tone::Good),
                Check::Done(UpdateCheck::NoRelease) => text("No release is published yet", Tone::Muted),
                Check::Done(UpdateCheck::Failed(_)) => text("Could not check", Tone::Warn),
            },
            _ => text("", Tone::Action),
        }
    }

    /// The line under the page: what the selected item does, or more on where it stands.
    pub fn settings_about(&self) -> String {
        let s = &self.settings;
        let Some(item) = s.item_at(s.cursor.selected) else { return String::new() };
        match item {
            Item::Plugin(i) => self.plugin_about(i),
            Item::Assistant(a) => match (a, s.link(a)) {
                (Assistant::ClaudeWeb, Link::Known(Status::Connected)) => {
                    "Enter unlinks this PC: every AI client connected through your relay is signed out (asked first)".into()
                }
                (Assistant::ClaudeWeb, _) => format!("Set up in a terminal: enter copies `{WEB_COMMAND}` (it puts your own relay on Cloudflare)"),
                (_, Link::Known(Status::Connected)) => format!("Enter disconnects {}", a.name()),
                (_, Link::Known(Status::OtherCopy(path))) => format!("It runs {path}: enter connects this copy instead"),
                (_, Link::Known(Status::NotFound(what))) => format!("Not installed ({what}); enter prepares it anyway"),
                (_, Link::Known(Status::Unknown(why))) => why.clone(),
                _ => format!("Enter connects {}: {}", a.name(), item.about().to_lowercase().replace("lets the ai client", "it can then")),
            },
            Item::CheckUpdates => match &s.update {
                Check::Done(UpdateCheck::Failed(why)) => sentence(&format!("Could not check: {why}")),
                Check::Done(UpdateCheck::Newer(v)) => format!("Version {v} is out. Copy the update command and run it in PowerShell."),
                Check::Done(UpdateCheck::Older(v)) => format!("The latest release is {v}. This build is newer."),
                _ => item.about().into(),
            },
            Item::AutoSync => {
                let last = self.last_sync_for_schedule();
                match due_in(last, s.auto_sync, now_unix()) {
                    Some(_) if self.sync_under_way() => format!("{}; a sync is under way", item.about()),
                    Some(d) => format!("{}; the next sync is due {}", item.about(), within(d)),
                    None => item.about().into(),
                }
            }
            _ => item.about().into(),
        }
    }

    // ---- opening and closing ----

    /// Opens Settings over the view (`,`, or the sidebar's Settings). The account and the AI
    /// assistants are asked about (the account once, the assistants at most every
    /// [`ASSISTANTS_FRESH`]), and the library's figures read again.
    pub(crate) fn open_settings(&mut self) {
        let s = &mut self.settings;
        s.open = true;
        s.keys = None;
        if !s.selectable_at(s.cursor.selected) {
            s.cursor.selected = s.first_selectable();
        }
        self.search.focused = false;
        self.sidebar.focused = false;
        let rows = self.sidebar_rows();
        let at = self.sidebar.settings_row();
        self.sidebar.point_at(at, rows);
        self.fit_settings();
        self.refresh_library_info();
        if self.settings.account == Account::Unknown {
            self.ask_account();
        }
        self.ask_assistants(false);
        self.ask_outputs();
        self.maybe_check_about();
        self.ask_kept_plugin_list();
        self.dirty = true;
    }

    /// Back to the view (Esc, `,`, or another place chosen).
    fn close_settings(&mut self) {
        self.settings.open = false;
        self.settings.confirm = None;
        self.settings.plugins.page = None;
        self.settings.plugins.market = None;
        self.dirty = true;
        // The sidebar's cursor goes back to the view, unless the user is choosing in it, and the
        // view's page is brought up to date (Hide songs may have changed).
        // In a plugin's mode there is no view under Settings to bring up to date: Apple Music's
        // pages are asked for when its mode is back.
        if !self.sidebar.focused && self.plugin.is_none() {
            self.show_root(self.view);
        }
    }

    // ---- the audio output ----

    /// Where lines for `headless.log` go: what the player did by itself that a person may want to
    /// look up later (it moved what plays because the chosen output went or came back). Rare, and
    /// never an id or a secret.
    pub fn set_log(&mut self, log: impl FnMut(&str) + 'static) {
        self.log = Some(Box::new(log));
    }

    /// A line for `headless.log` (see [`App::set_log`]).
    pub(crate) fn log(&mut self, line: &str) {
        if let Some(log) = self.log.as_mut() {
            log(line);
        }
    }

    /// The state file the audio output chosen is kept in: it is read now, and applied to the
    /// engine and the player service, and each choice after is written there. The player reads it
    /// as it starts, before anything can start an engine, and tells the engine link then
    /// (`main.rs`), so the engine's first command is that output. The outputs are asked for (on
    /// their thread, once there is one), so that one gone since the last run falls back to the
    /// system default with a word.
    pub fn set_output_state(&mut self, path: std::path::PathBuf) {
        self.output = crate::output::Output::new(crate::state::load_output(&path));
        self.output_state = Some(path);
        // The system default is what every player starts on: nothing to tell any of them. An engine
        // link told this output already is told nothing; one that was not may have a song built or
        // playing on the default by now, which the engine moves to the output itself.
        if self.output.device().is_some() {
            self.apply_output();
        }
        self.ask_outputs();
    }

    /// Plays every source on the output as chosen: the engine, and the player service (which moves
    /// what plays at once, at the same place). The engine moves what it holds itself (the song that
    /// plays, at its place, a paused one paused, so Space is still a warm resume, and what it built
    /// ahead), from what each pipeline holds and with no new preparation, so nothing is sent but the
    /// output (prestissimo-engine's `follow_output`). A song that plays while its output went is left
    /// to Windows, which moves it to the default by itself: no restart for it either.
    pub(crate) fn apply_output(&mut self) {
        let device = self.output.device().map(str::to_owned);
        // An engine link told this output already (a player that took a song over told it before
        // the song was prepared) is told nothing: the engine plays on it, and the song it built for
        // the Play stays built.
        if !self.engine.has_output(device.as_deref()) {
            self.send(Command::SetOutput { device: device.clone() });
        }
        if let Some(host) = &self.plugin_host {
            if let Err(why) = host.services.player().set_output(device) {
                self.background_status(why);
            }
        }
        self.dirty = true;
    }

    /// The song's pipeline failed as it played and the app waits to hear whether it survived (see
    /// the engine's errors in `on_engine_event`): when that came as its output went or came back,
    /// it plays again from its place, on the output there is now. The engine moves such a song to
    /// the output there is by itself (built again from what it holds, or joined again at its place
    /// when it cannot be), and the app only hears it load and play; this is for a failure that still
    /// reached the app (no output at all as it failed, or a song the engine gave up on).
    fn recover_failed_song(&mut self) {
        let p = &self.player;
        if p.state == PlayState::Playing && p.hold == Hold::Held && p.report_due.is_some() && p.last_error.is_some() {
            let at = p.shown;
            self.start_current((at > 0.0).then_some(at), false);
        }
    }

    /// Asks for the active outputs: the settings worker hands this to the outputs' own thread
    /// ([`crate::output::Watch`]), which also lists them by itself whenever Windows says they
    /// changed. Nothing waits.
    pub(crate) fn ask_outputs(&mut self) {
        self.outputs_asked = Some(Instant::now());
        // Not a thing to complain of where there is no worker (the demo, tests): the choice stands,
        // and an output that is not there plays on the default one.
        if let Some(ask) = self.settings.worker.as_mut() {
            ask(Request::Outputs);
        }
    }

    /// What moving the output takes along now, for the log: Apple Music's song (playing, or on its
    /// way) and the book a plugin plays.
    fn what_moves(&self) -> &'static str {
        let song = matches!(self.player.state, PlayState::Playing | PlayState::Loading);
        let book = self.plugin_host.as_ref().is_some_and(|host| host.services.player().now().is_some_and(|(_, now)| now.playing));
        match (song, book) {
            (true, true) => "Apple Music's song and the book playing move to",
            (true, false) => "Apple Music's song moves to",
            (false, true) => "the book playing moves to",
            (false, false) => "nothing plays now, and what plays next plays on",
        }
    }

    /// [`App::ask_outputs`], unless it was asked a moment ago: for the times playback may have met
    /// a device that went away (no output, a new song).
    pub(crate) fn ask_outputs_soon(&mut self) {
        if self.outputs_asked.is_none_or(|at| at.elapsed() >= OUTPUTS_FRESH) {
            self.ask_outputs();
        }
    }

    /// What Windows lists now ([`Outcome::Outputs`]). The chosen output being gone, everything
    /// plays on the system default meanwhile and the status line says so. The choice stays saved:
    /// when a later listing has the output again, everything plays on it again. A book that fell
    /// to the default by itself while the chosen output is listed (it came back before this
    /// listing was read) is moved back to the chosen output.
    fn outputs_listed(&mut self, list: Result<Vec<OutputDevice>, String>) {
        // Not listed: nothing is known of the choice, which stands.
        let Ok(devices) = list else { return };
        let fell_back = std::mem::take(&mut self.output_fallback);
        match self.output.listed(devices) {
            Listed::Same => {
                if fell_back && self.output.device().is_some() {
                    if let Some(host) = &self.plugin_host {
                        let name = self.output.name().to_owned();
                        match host.services.player().return_to_chosen_output() {
                            Ok(()) => {
                                self.log(&format!("{name} is listed again: the book that fell to the system default output moves back to it"));
                                self.background_status(format!("{name} is available again: Prestissimo plays on it."));
                            }
                            Err(why) => self.background_status(why),
                        }
                    }
                }
            }
            Listed::Gone(name) => {
                let moves = self.what_moves();
                self.apply_output();
                self.recover_failed_song();
                self.log(&format!("{name} is not listed: {moves} the system default output"));
                self.background_status(format!("{name} is not available: Prestissimo plays on the system default output."));
            }
            Listed::Back(name) => {
                let moves = self.what_moves();
                self.apply_output();
                self.recover_failed_song();
                self.log(&format!("{name} is listed again: {moves} it"));
                self.background_status(format!("{name} is available again: Prestissimo plays on it."));
            }
        }
        self.rebuild_settings_rows();
    }

    /// Choice `i` of the outputs (Enter on its row): everything plays on it from now on.
    fn choose_output(&mut self, i: usize) {
        if !self.output.choose(i) {
            return;
        }
        self.save_output();
        // The engine moves what it holds there itself. Letting go of a missing output changes
        // nothing heard: the default plays already, and naming it to the engine moves nothing.
        self.apply_output();
        self.status = Some(match self.output.device() {
            Some(_) => format!("Playing on {}", self.output.name()),
            None => "Playing on the system default output".to_owned(),
        });
    }

    /// Keeps the choice in the state file.
    fn save_output(&mut self) {
        let Some(path) = &self.output_state else { return };
        if let Err(e) = crate::state::save_output(path, self.output.choice()) {
            self.background_status(format!("The output could not be saved: {e:#}"));
        }
    }

    // ---- keys ----

    /// What the keys overlay drew: the last entry it can start at.
    pub(crate) fn note_keys_max(&self, max: usize) {
        self.settings.keys_max.set(max);
    }

    /// The answer to Settings' open question ([`crate::app::question`] decides which key gives it):
    /// yes does what the question asked, no keeps things as they are.
    pub(crate) fn answer_settings_question(&mut self, yes: bool) {
        let Some(question) = self.settings.confirm.take() else { return };
        self.dirty = true;
        if !yes {
            return;
        }
        match question {
            Confirm::SignOut => {
                if self.ask_settings_worker(Request::SignOut) {
                    self.status = Some("Signing out...".into());
                }
            }
            Confirm::Unlink(a) => self.change_assistant(a, false),
            Confirm::RemovePlugin { key, .. } => self.remove_plugin_key(&key),
            Confirm::ReplacePlugin { key, name, .. } => self.replace_plugin_key(&key, &name),
        }
    }

    /// Settings' keys, after an open actions menu's and before everything else: the keys overlay
    /// takes every key (Settings' question is answered before, by `App::question_key`); `,` and `?` work from anywhere (with Alt while
    /// typing a search); while Settings is open its keys move and change it, and the keys that
    /// would act on the view under it do nothing. False when the key is someone else's (a digit
    /// or `/` closes Settings first).
    pub(crate) fn settings_key(&mut self, code: KeyCode, ctrl: bool, alt: bool) -> bool {
        if let Some(scroll) = self.settings.keys {
            self.dirty = true;
            // The last first entry the box allows, as it was drawn; until it is drawn, the end.
            let max = match self.settings.keys_max.get() {
                0 => KEYS.len().saturating_sub(1),
                drawn => drawn,
            };
            let scroll = scroll.min(max);
            let page = self.rows.max(1);
            self.settings.keys = match code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Backspace | KeyCode::Char('?' | 'q') => None,
                KeyCode::Char(',') => {
                    self.settings.keys = None;
                    self.open_settings();
                    return true;
                }
                KeyCode::Up | KeyCode::Char('k') => Some(scroll.saturating_sub(1)),
                KeyCode::Down | KeyCode::Char('j') => Some((scroll + 1).min(max)),
                KeyCode::PageUp => Some(scroll.saturating_sub(page)),
                KeyCode::PageDown | KeyCode::Char(' ') => Some((scroll + page).min(max)),
                KeyCode::Home | KeyCode::Char('g') => Some(0),
                KeyCode::End | KeyCode::Char('G') => Some(max),
                _ => Some(scroll),
            };
            return true;
        }
        // A question is answered before any key gets here: see `App::question_key`.
        // Apple Music's search box is not on screen in a plugin's mode, whatever its focus.
        let typing = self.search_focused() && self.plugin.is_none();
        // `,` and `?`: plain (or AltGr) unless typing, Alt anywhere.
        let anywhere = (alt && !ctrl) || (ctrl == alt && !typing);
        match code {
            KeyCode::Char(',') if anywhere => {
                if self.settings.open {
                    // From the sidebar nothing follows, so the view's page is brought up to date
                    // here (close_settings leaves it to the sidebar's Enter).
                    let from_sidebar = self.sidebar.focused;
                    self.close_settings();
                    if from_sidebar {
                        self.show_root(self.view);
                    }
                } else {
                    self.open_settings();
                }
                return true;
            }
            KeyCode::Char('?') if anywhere => {
                self.settings.keys = Some(0);
                self.dirty = true;
                return true;
            }
            _ => {}
        }
        if !self.settings.open {
            return false;
        }
        let plain = ctrl == alt;
        // A place, from Settings' rows or its sidebar: Settings closes, and the key goes there. A
        // digit plain, AltGr or Alt (0 only when a plugin has a mode, and not with Ctrl, as the
        // player takes it); `/` plain or AltGr. Anything else goes nowhere, so it leaves Settings
        // open (a plugin's settings page keeps what was typed).
        let place = match code {
            KeyCode::Char('1'..='9') => !(ctrl && !alt),
            KeyCode::Char('0') => !ctrl && self.has_modes(),
            KeyCode::Char('/') => plain,
            _ => false,
        };
        if place {
            // From the sidebar, close_settings leaves the page under Settings to the sidebar's
            // Enter, which does not follow here: `0` to a plugin's mode would leave it stale.
            let from_sidebar = self.sidebar.focused;
            self.close_settings();
            if from_sidebar {
                self.show_root(self.view);
            }
            return false;
        }
        // `r` is repeat here, never a retry of a page under Settings that failed to load.
        if plain && code == KeyCode::Char('r') {
            self.cycle_repeat();
            return true;
        }
        // The sidebar has the focus: its keys are its own, with any modifier, as outside Settings,
        // and choosing another place leaves Settings. Back keys close Settings, as on its rows,
        // rather than a page under it, and keys that act on the list under it stop here.
        if self.sidebar.focused {
            if code == KeyCode::Enter {
                if self.sidebar.entry(self.sidebar.cursor.selected) != Some(crate::sidebar::Entry::Settings) {
                    self.close_settings();
                }
                return false;
            }
            if code == KeyCode::Backspace || (plain && code == KeyCode::Char('h')) {
                // Nothing follows from the sidebar, so the view's page is brought up to date here.
                self.close_settings();
                self.show_root(self.view);
                return true;
            }
            return Self::list_key(code, plain);
        }
        match code {
            KeyCode::Up | KeyCode::Char('k') if plain => self.settings_nav(Nav::Up),
            KeyCode::Down | KeyCode::Char('j') if plain => self.settings_nav(Nav::Down),
            KeyCode::PageUp => self.settings_nav(Nav::PageUp),
            KeyCode::PageDown => self.settings_nav(Nav::PageDown),
            KeyCode::Home | KeyCode::Char('g') if plain => self.settings_nav(Nav::Top),
            KeyCode::End | KeyCode::Char('G') if plain => self.settings_nav(Nav::Bottom),
            // Enter on a plugin with a settings page opens it; Space turns the plugin on or off.
            KeyCode::Enter => {
                if !self.open_selected_page() {
                    self.run_selected(0);
                }
            }
            KeyCode::Char(' ') if plain => self.run_selected(0),
            KeyCode::Right => self.run_selected(1),
            KeyCode::Left => self.run_selected(-1),
            KeyCode::Esc | KeyCode::Backspace => self.close_settings(),
            KeyCode::Char('h') if plain => self.close_settings(),
            // On a plugin's row: `u` updates it, `x` removes it (asked first).
            KeyCode::Char('u') if plain && matches!(self.settings_selected(), Some(Item::Plugin(_))) => {
                if let Some(Item::Plugin(i)) = self.settings_selected() {
                    self.update_plugin_row(i);
                }
            }
            KeyCode::Char('x') if plain && matches!(self.settings_selected(), Some(Item::Plugin(_))) => {
                if let Some(Item::Plugin(i)) = self.settings_selected() {
                    self.ask_remove_plugin(i);
                }
            }
            // Keys that would act on the list under Settings (not on screen) do nothing here, nor
            // does a Ctrl or Alt key that is not a character (Ctrl+Up, Alt+Home), except Tab, which
            // still moves to the sidebar and back.
            _ if Self::list_key(code, plain) => {}
            _ if !plain && !matches!(code, KeyCode::Char(_) | KeyCode::Tab | KeyCode::BackTab) => {}
            // The rest are the player's own (n, p, +, -, s, r, o, m, l, b, Tab, q...).
            _ => return false,
        }
        self.dirty = true;
        true
    }

    /// Whether a key would act on the list under Settings, which is not on screen: `a A x P S F .`
    /// plain, and Delete with any modifier.
    fn list_key(code: KeyCode, plain: bool) -> bool {
        match code {
            KeyCode::Char('a' | 'A' | 'x' | 'P' | 'S' | 'F' | '.') => plain,
            KeyCode::Delete => true,
            _ => false,
        }
    }

    fn settings_nav(&mut self, nav: Nav) {
        let i = self.settings.cursor.selected;
        let s = &self.settings;
        let last = s.rows.len().saturating_sub(1);
        let page = self.rows.max(1);
        let next = |from: usize| (from..s.rows.len()).find(|&j| s.selectable_at(j));
        let prev = |from: usize| (0..=from.min(last)).rev().find(|&j| s.selectable_at(j));
        let to = match nav {
            Nav::Up => i.checked_sub(1).and_then(prev),
            Nav::Down => next(i + 1),
            Nav::PageUp => prev(i.saturating_sub(page)).or_else(|| next(0)),
            Nav::PageDown => next((i + page).min(last)).or_else(|| prev(last)),
            Nav::Top => next(0),
            Nav::Bottom => prev(last),
        };
        if let Some(to) = to {
            self.settings.cursor.selected = to;
        }
        self.fit_settings();
        self.maybe_check_about();
    }

    /// Keeps the selected item in view, with what only says something above it (its section's
    /// heading, the figures before it) when there is room.
    pub(crate) fn fit_settings(&mut self) {
        let rows = self.rows.max(1);
        let s = &mut self.settings;
        let len = s.rows.len();
        s.cursor.fit(len, rows);
        let selected = s.cursor.selected;
        let mut lead = 0;
        while lead < 4.min(rows - 1) && selected > lead && !s.selectable_at(selected - lead - 1) {
            lead += 1;
        }
        s.cursor.top = s.cursor.top.min(selected - lead);
    }

    /// Enter on a plugin that gave a settings page: the page opens. False otherwise.
    fn open_selected_page(&mut self) -> bool {
        match self.settings.item_at(self.settings.cursor.selected) {
            Some(Item::Plugin(i)) => self.open_plugin_page(i),
            _ => false,
        }
    }

    /// The selected item's action: `step` 0 for Enter and Space, 1 for Right, -1 for Left.
    fn run_selected(&mut self, step: i8) {
        if let Some(item) = self.settings.item_at(self.settings.cursor.selected) {
            self.run_item(item, step);
        }
    }

    pub(crate) fn run_item(&mut self, item: Item, step: i8) {
        self.dirty = true;
        let choose = step != 0;
        match item {
            // Toggles: any of Enter, Space, Left and Right flips them.
            Item::Autoplay => self.toggle_autoplay(),
            Item::WarmUp => {
                let on = !self.settings.warm_up;
                self.settings.warm_up = on;
                // On keeps the engine warm from now on, as at the start: the engine running stays up
                // with nothing playing, and a stopped one is warmed now. Off stops warming it, and
                // the engine running exits after its 10 idle minutes from now on (issue #116).
                self.auto_warm = on;
                self.engine.stay_warm(on);
                if on {
                    self.maybe_warm();
                }
                self.status = Some(if on {
                    "Keep playback warm on: playback stays ready, so a song starts or resumes at once".into()
                } else {
                    "Keep playback warm off: playback stops after 10 idle minutes, and starts a few seconds later then".into()
                });
            }
            Item::KeepPlaying => {
                self.settings.keep_playing = !self.settings.keep_playing;
                self.status = Some(if self.settings.keep_playing {
                    "Closing the window leaves Prestissimo playing".into()
                } else {
                    "Closing the window quits Prestissimo".into()
                });
            }
            Item::Lyrics => {
                self.settings.lyrics = !self.settings.lyrics;
                self.status = Some(if self.settings.lyrics {
                    "Lyrics open when Prestissimo starts (l shows or hides them now)".into()
                } else {
                    "Lyrics stay closed when Prestissimo starts (l shows them)".into()
                });
            }
            Item::Plugin(i) => self.toggle_plugin(i),
            Item::Sidebar => {
                self.flip_sidebar();
            }
            // Options: Enter and Right go forward, Left back.
            Item::AutoSync => {
                self.settings.auto_sync = cycle(&AutoSync::ALL, self.settings.auto_sync, step);
                self.reschedule();
                self.status = Some(match self.settings.auto_sync {
                    AutoSync::Off => "Auto sync off: the library syncs when Prestissimo starts, or with Sync now".into(),
                    every => format!("Your library syncs every {} while Prestissimo runs", every.label().trim_start_matches("1 ")),
                });
            }
            Item::HideSongs => {
                let hide = cycle(&Hide::ALL, self.settings.hide, step);
                self.set_hide(hide);
            }
            Item::OpenOn => {
                self.settings.open_on = cycle(&OpenOn::ALL, self.settings.open_on, step);
                self.status = Some(match self.settings.open_on {
                    OpenOn::Last => "Prestissimo opens where you left it".into(),
                    o => format!("Prestissimo opens on {}", o.label()),
                });
            }
            // Actions: Enter and Space only.
            _ if choose => {}
            Item::SignInAgain => self.sign_in_again(),
            Item::SignOut => {
                if self.settings.worker.is_some() {
                    self.settings.confirm = Some(Confirm::SignOut);
                } else {
                    self.status = Some("Signing out is not available here: run `prestissimo setup --sign-out`".into());
                }
            }
            Item::Output(i) => self.choose_output(i),
            Item::SoundSettings => self.open_target(SOUND_SETTINGS, "Windows' sound settings are open"),
            Item::SyncNow => self.sync_now(),
            Item::Assistant(a) => self.assistant_enter(a),
            Item::CheckUpdates => {
                self.settings.update_asked = true;
                self.ask_update();
            }
            Item::CopyUpdateCommand => {
                self.ask_settings_worker(Request::Copy {
                    text: UPDATE_COMMAND.into(),
                    said: "The update command is on the clipboard: paste it into PowerShell".into(),
                    what: "the update command".into(),
                });
            }
            Item::Keys => self.settings.keys = Some(0),
            Item::Help => self.open_target(HELP_URL, "Prestissimo's README is open in your browser"),
            Item::BrowsePlugins => self.open_market(),
            Item::PluginsFolder => self.open_plugins_folder(),
            Item::SignedIn | Item::Storefront | Item::SoundOutput | Item::LastSynced | Item::SongCount | Item::Version | Item::PluginsNote => {}
        }
    }

    /// Hide songs changed to `hide`: what is on screen follows at once.
    fn set_hide(&mut self, hide: Hide) {
        self.settings.hide = hide;
        // Search afresh: the library's results now, Apple Music's again (its worker remembers
        // them, so that is quick).
        self.search.catalog = Default::default();
        self.search.dirty = !self.search.query.trim().is_empty();
        // Pages: what the choice hides leaves them at once (the ones opened on top too, so `P`
        // and `S` on an artist's page never play one); either way they are asked for again (the
        // browse worker remembers them, so that is quick), which brings back what the choice
        // before it had hidden.
        self.hide_changed(hide);
        // An album opened from search lists its songs again under the new choice (which brings
        // back what the choice before it had hidden). One that cannot be asked for again (no
        // album worker, no catalogue id) only loses the songs the new choice hides. The cursor
        // stays on the song it was on, whatever rows come or go above it.
        let open = self.search.album.as_ref().map(|a| {
            // An album still waiting for its tracks has no song under the cursor: what it was
            // waiting to put the cursor on stays.
            let wanted = a.wanted.clone().filter(|_| a.open.songs.is_empty());
            (a.open.item.clone(), a.from_catalog, wanted.unwrap_or_else(|| Wanted::at(&a.open.songs, a.open.cursor.selected)))
        });
        if let Some((album, from_catalog, wanted)) = open {
            if !from_catalog || (album.catalog_id.is_some() && self.album_fetcher.is_some()) {
                self.open_search_album(album, from_catalog);
                self.keep_album_cursor(wanted);
            } else if hide.is_on() {
                if let Some(a) = self.search.album.as_mut() {
                    a.open.songs.retain(|s| !hide.hides(s.rating));
                }
                self.keep_album_cursor(wanted);
            }
        }
        self.status = Some(match hide {
            Hide::Off => "Every song shows again".into(),
            Hide::Explicit => "Explicit songs are hidden from search, pages, Autoplay and stations".into(),
            Hide::Clean => "Clean versions are hidden from search, pages, Autoplay and stations: the originals show".into(),
        });
    }

    /// Puts the cursor of the album opened from search back where `wanted` says, once its songs
    /// are listed again: at once for a library album, and for an Apple Music album when its
    /// tracks come ([`App::set_catalog_album_tracks`]).
    fn keep_album_cursor(&mut self, wanted: Wanted) {
        let rows = self.open_rows();
        let Some(a) = self.search.album.as_mut() else { return };
        if a.loading.is_some() {
            a.wanted = Some(wanted);
        } else {
            a.open.cursor.selected = wanted.row_in(&a.open.songs);
            a.open.cursor.fit(a.open.songs.len(), rows);
        }
    }

    fn sign_in_again(&mut self) {
        if self.sign_in_open {
            self.status = Some("Apple's sign-in window is open already".into());
            return;
        }
        match self.sign_in.as_mut() {
            Some(open) => {
                open();
                self.sign_in_open = true;
                self.sign_in_declined = false;
                self.status = Some("Apple's sign-in window is open: sign in there".into());
            }
            None => self.status = Some("Signing in is not available here: run `prestissimo setup`".into()),
        }
    }

    /// A sync asked for here has not finished, and has not taken past [`SYNC_PATIENCE`].
    fn sync_under_way(&self) -> bool {
        self.settings.library.syncing && self.settings.sync_started.is_some_and(|t| now_unix().saturating_sub(t) < SYNC_PATIENCE.as_secs())
    }

    fn sync_now(&mut self) {
        if self.sync_under_way() {
            self.status = Some("Your library is syncing already".into());
            return;
        }
        match self.settings.sync.as_mut().map(|sync| sync()) {
            Some(true) => {
                self.settings.library.syncing = true;
                self.settings.sync_started = Some(now_unix());
                self.reschedule();
                self.status = Some("Syncing your library...".into());
            }
            // The library's background work is gone: nothing would answer.
            Some(false) => self.status = Some("Syncing is not available right now: restart Prestissimo".into()),
            None => self.status = Some("Syncing is not available here".into()),
        }
    }

    fn assistant_enter(&mut self, a: Assistant) {
        if self.settings.worker.is_none() {
            self.status = Some("AI assistants are connected with `prestissimo connect` here".into());
            return;
        }
        let link = self.settings.link(a).clone();
        match (a, link) {
            (_, Link::Working(_) | Link::Checking) => self.status = Some(format!("{}: one moment...", a.name())),
            (Assistant::ClaudeWeb, Link::Known(Status::Connected)) => self.settings.confirm = Some(Confirm::Unlink(a)),
            (Assistant::ClaudeWeb, _) => {
                self.ask_settings_worker(Request::Copy {
                    text: WEB_COMMAND.into(),
                    said: format!("Run `{WEB_COMMAND}` in a terminal (it is on the clipboard): it sets up your own relay on Cloudflare"),
                    what: "the claude.ai setup command".into(),
                });
            }
            (_, Link::Known(Status::Connected)) => self.change_assistant(a, false),
            _ => self.change_assistant(a, true),
        }
    }

    /// Connects or disconnects one assistant on the worker.
    fn change_assistant(&mut self, a: Assistant, connect: bool) {
        let request = if connect { Request::Connect(a) } else { Request::Disconnect(a) };
        if self.ask_settings_worker(request) {
            self.settings.assistants[index(a)] = Link::Working(if connect { "Connecting..." } else { "Disconnecting..." });
        }
    }

    fn open_target(&mut self, target: &str, said: &str) {
        self.ask_settings_worker(Request::Open { target: target.into(), said: said.into() });
    }

    /// Hands a request to the worker; false (with a word on the status line) without one.
    fn ask_settings_worker(&mut self, request: Request) -> bool {
        self.dirty = true;
        match self.settings.worker.as_mut() {
            Some(ask) => {
                ask(request);
                true
            }
            None => {
                self.status = Some("Not available here".into());
                false
            }
        }
    }

    fn ask_account(&mut self) {
        if let Some(ask) = self.settings.worker.as_mut() {
            ask(Request::Account);
            self.settings.account = Account::Checking;
        }
    }

    /// Asks about the AI assistants unless that was done in the last [`ASSISTANTS_FRESH`]
    /// (`always`: whatever the time).
    fn ask_assistants(&mut self, always: bool) {
        let fresh = self.settings.assistants_asked.is_some_and(|t| t.elapsed() < ASSISTANTS_FRESH);
        if fresh && !always {
            return;
        }
        let Some(ask) = self.settings.worker.as_mut() else { return };
        ask(Request::Assistants);
        self.settings.assistants_asked = Some(Instant::now());
        for link in self.settings.assistants.iter_mut() {
            if matches!(link, Link::Unknown) {
                *link = Link::Checking;
            }
        }
    }

    fn ask_update(&mut self) {
        if let Some(ask) = self.settings.worker.as_mut() {
            ask(Request::CheckUpdate);
            self.settings.update = Check::Checking;
        } else {
            self.status = Some("Checking for updates is not available here".into());
        }
    }

    /// The update check runs by itself the first time the cursor reaches About and help.
    fn maybe_check_about(&mut self) {
        let in_about = self.settings.section_at(self.settings.cursor.selected) == Some(Section::About);
        if in_about && self.settings.update == Check::NotChecked && self.settings.worker.is_some() {
            self.ask_update();
        }
    }

    fn refresh_library_info(&mut self) {
        let songs = self.catalog.song_count().ok();
        let last = self.catalog.last_synced();
        let info = &mut self.settings.library;
        info.songs = songs;
        info.last_synced = last;
    }

    /// The last sync as the timer counts it: the library's, or a sync under way that started later.
    fn last_sync_for_schedule(&self) -> Option<u64> {
        let synced = self.settings.library.last_synced.as_deref().and_then(iso8601_to_unix);
        match (synced, self.settings.sync_started) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// Holds Apple Music's library sync back (a start straight into a plugin's mode): neither the
    /// sync at launch (`due`) nor the auto sync timer runs until [`App::release_deferred_sync`].
    pub fn defer_library_sync(&mut self, due: bool) {
        self.settings.deferred_sync = Some(due);
    }

    /// What runs once, the first time Apple Music's mode comes on screen in a window (or after a
    /// start straight into a plugin's mode, once that mode goes): a player started at sign-in lets
    /// its library sync open Apple's sign-in window from then on (main.rs,
    /// [`crate::signin::Hold`]). It never waits.
    pub fn on_apple_music_shown(&mut self, shown: impl FnOnce() + 'static) {
        self.settings.on_shown = Some(Box::new(shown));
    }

    /// Apple Music's mode came on screen: what waited for it runs ([`App::on_apple_music_shown`]),
    /// a refused sign-in may open Apple's window again ([`App::hold_sign_in_window`]), and after a
    /// start straight into a plugin's, the sync due at launch runs now, and the auto sync timer is
    /// told.
    pub(crate) fn release_deferred_sync(&mut self) {
        // Someone looks at Apple Music: a refused sign-in may open Apple's window again.
        self.sign_in_quiet = false;
        if let Some(shown) = self.settings.on_shown.take() {
            shown();
        }
        let Some(due) = self.settings.deferred_sync.take() else { return };
        if due && self.settings.sync.is_some() {
            self.sync_now();
        }
        self.reschedule();
    }

    /// Tells the auto sync timer when the next sync is due.
    fn reschedule(&mut self) {
        if self.settings.deferred_sync.is_some() {
            return;
        }
        let schedule = Schedule { last: self.last_sync_for_schedule(), every: self.settings.auto_sync };
        if let Some(tell) = self.settings.schedule.as_mut() {
            tell(schedule);
        }
    }

    // ---- answers ----

    /// The library synced (crate::inbox::Update::LibraryChanged): its figures are read again and
    /// the next auto sync counts from now.
    pub(crate) fn library_synced(&mut self) {
        self.settings.library.syncing = false;
        self.refresh_library_info();
        self.reschedule();
    }

    /// A sync could not be done (not signed in, offline, the library unreadable): Sync now is
    /// ready again at once; the reason is on the status line.
    pub(crate) fn library_sync_failed(&mut self) {
        self.settings.library.syncing = false;
        self.dirty = true;
    }

    /// Apple's sign-in window closed: the account is asked about again.
    pub(crate) fn account_changed(&mut self) {
        if self.settings.account != Account::Unknown || self.settings.open {
            self.ask_account();
        }
    }

    /// An answer from the worker ([`Update::Settings`]).
    pub(crate) fn settings_outcome(&mut self, outcome: Outcome) {
        self.dirty = true;
        match outcome {
            Outcome::Account { signed_in, storefront } => {
                self.settings.account = if signed_in {
                    Account::SignedIn { storefront: storefront.unwrap_or_else(|| Err("Not known".into())) }
                } else {
                    Account::SignedOut
                };
            }
            Outcome::Assistants(list) => {
                for (a, status) in list {
                    let link = &mut self.settings.assistants[index(a)];
                    // A change under way answers for itself.
                    if !matches!(link, Link::Working(_)) {
                        *link = Link::Known(status);
                    }
                }
            }
            Outcome::Changed { assistant, said, statuses } => {
                for (a, status) in statuses {
                    self.settings.assistants[index(a)] = Link::Known(status);
                }
                self.settings.assistants_asked = Some(Instant::now());
                if matches!(self.settings.link(assistant), Link::Working(_)) {
                    // No word on where it stands now: asked again.
                    self.settings.assistants[index(assistant)] = Link::Unknown;
                    self.ask_assistants(true);
                }
                let message = match said {
                    Ok(m) if m.is_empty() => format!("{}: done", assistant.name()),
                    Ok(m) => m,
                    Err(why) => format!("{}: {why}", assistant.name()),
                };
                self.background_status(message);
            }
            Outcome::SignedOut(Ok(message)) => {
                self.settings.account = Account::SignedOut;
                self.stop_for_sign_out();
                self.background_status(message);
            }
            Outcome::SignedOut(Err(why)) => self.background_status(format!("Signing out failed: {why}")),
            Outcome::Update(check) => {
                if std::mem::take(&mut self.settings.update_asked) {
                    // A newer version, an older one and a failure are said once, on the about line
                    // under the page while the item is selected, so the status line adds no copy.
                    let message = match &check {
                        UpdateCheck::Same => Some(format!("Prestissimo {VERSION} is up to date.")),
                        UpdateCheck::NoRelease => Some("No release of Prestissimo is published yet.".to_owned()),
                        UpdateCheck::Newer(_) | UpdateCheck::Older(_) | UpdateCheck::Failed(_) => None,
                    };
                    if let Some(message) = message {
                        self.background_status(message);
                    }
                }
                self.settings.update = Check::Done(check);
            }
            Outcome::Copied(done) => self.copy_finished(done),
            Outcome::Done(Ok(message)) => {
                if !message.is_empty() {
                    self.background_status(message);
                }
            }
            Outcome::Done(Err(why)) => self.background_status(why),
            Outcome::PluginIndex(list) => self.plugin_list_came(list),
            Outcome::PluginChanged { id, said, found } => self.plugin_changed(id, said, found),
            Outcome::Outputs(list) => self.outputs_listed(list),
        }
    }

    /// After signing out: playback stops and the engine goes (it holds the old sign-in), and
    /// nothing is sent to it by itself until the user plays something; that play brings Apple's
    /// sign-in window.
    fn stop_for_sign_out(&mut self) {
        let alive = self.player.engine_alive;
        if self.player.state != PlayState::Stopped {
            if alive {
                self.send(Command::Stop);
            }
            let p = &mut self.player;
            p.state = PlayState::Stopped;
            p.position = 0.0;
            p.shown = 0.0;
            p.at = None;
            p.report_due = None;
            p.last_error = None;
            // Reports still in flight about the song are stale.
            p.hold = Hold::Released;
        }
        if alive {
            self.send(Command::Shutdown);
            self.player.engine_alive = false;
        }
        self.player.halted = true;
        self.player.fatal = None;
        self.sign_in_declined = true;
        self.last_prefetch = None;
        self.autoplay_resume = false;
    }

    // ---- Hide songs ----

    /// A background answer without the songs and albums Hide songs leaves out: Apple Music's
    /// search answers (and an album's tracks opened from them), pages and Autoplay's songs. A
    /// station's songs are filtered where they arrive (see [`crate::pages`]: a batch the filter
    /// emptied asks for more). Everything else passes as it came. With nothing hidden the answer
    /// is returned as it is, so the common case costs one comparison.
    pub(crate) fn hide_in(&self, update: Update) -> Update {
        let hide = self.settings.hide;
        if !hide.is_on() {
            return update;
        }
        match update {
            Update::CatalogResults { query, mut found } => {
                found.songs.retain(|s| !hide.hides(s.rating));
                found.albums.retain(|a| !hide.hides(a.rating));
                found.top.retain(|item| !item_hidden(hide, item));
                Update::CatalogResults { query, found }
            }
            Update::CatalogAlbumTracks { album_id, songs } => Update::CatalogAlbumTracks { album_id, songs: self.without_hidden(songs) },
            Update::AutoplaySongs { seed, songs } => Update::AutoplaySongs { seed, songs: self.without_hidden(songs) },
            Update::Page { key, page } => Update::Page { key, page: page.map(|p| self.page_without_hidden(p)) },
            other => other,
        }
    }

    /// `songs` without the ones Hide songs leaves out.
    pub(crate) fn without_hidden(&self, mut songs: Vec<Song>) -> Vec<Song> {
        let hide = self.settings.hide;
        if hide.is_on() {
            songs.retain(|s| !hide.hides(s.rating));
        }
        songs
    }

    /// A page without the songs and albums Hide songs leaves out.
    pub(crate) fn page_without_hidden(&self, mut page: Page) -> Page {
        let hide = self.settings.hide;
        if hide.is_on() {
            for shelf in &mut page.shelves {
                shelf.items.retain(|item| !item_hidden(hide, item));
            }
        }
        page
    }

    /// The search view's library results (songs and albums) without the ones Hide songs leaves out.
    pub(crate) fn drop_hidden_results(&mut self) {
        let hide = self.settings.hide;
        if hide.is_on() {
            self.search.results.retain(|s| !hide.hides(s.rating));
            self.search.albums.retain(|a| !hide.hides(a.rating));
        }
    }

    // ---- the saved state ----

    /// `base` (the app's own fields) with Settings' choices.
    pub(crate) fn settings_saved(&self, base: Saved) -> Saved {
        let s = &self.settings;
        Saved {
            lyrics: s.lyrics,
            hide: s.hide,
            warm_up: s.warm_up,
            keep_playing: s.keep_playing,
            auto_sync: s.auto_sync,
            open_on: s.open_on,
            ..base
        }
    }
}

/// Whether Hide songs' `hide` leaves a page item out: a song or an album with the rating it names.
pub(crate) fn item_hidden(hide: Hide, item: &PageItem) -> bool {
    match item {
        PageItem::Song(s) => hide.hides(s.rating),
        PageItem::Album(a) => hide.hides(a.rating),
        _ => false,
    }
}

/// The next (`step` 0 or 1) or previous (-1) of `all` after `now`, round.
fn cycle<T: Copy + PartialEq>(all: &[T], now: T, step: i8) -> T {
    let i = all.iter().position(|x| *x == now).unwrap_or(0);
    let n = all.len();
    let j = if step < 0 { (i + n - 1) % n } else { (i + 1) % n };
    all[j]
}

// ---------------------------------------------------------------------------------------------
// The worker
// ---------------------------------------------------------------------------------------------

/// What the app asks the settings worker for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Whether a sign-in is saved, and the account's storefront.
    Account,
    /// Every AI assistant's status.
    Assistants,
    Connect(Assistant),
    Disconnect(Assistant),
    /// `prestissimo setup --sign-out`'s work.
    SignOut,
    /// One GET to [`RELEASES_URL`].
    CheckUpdate,
    /// Puts `text` on the clipboard; `said` goes to the status line when it was copied, and `what`
    /// (the words after "copy": "the update command") names it in the lines for any other outcome.
    Copy { text: String, said: String, what: String },
    /// Opens a URL or a Windows settings page; `said` goes to the status line.
    Open { target: String, said: String },
    /// The plugin list: fetched when the one kept is a day old (`fetch`, for Browse plugins), or
    /// only the one kept on this PC (never the network).
    PluginIndex { fetch: bool },
    /// Installs a plugin from the plugin list, by id.
    InstallPlugin(String),
    UpdatePlugin(String),
    RemovePlugin(String),
    /// Puts the listed plugin over the one installed with its id, from by hand or another repository.
    ReplacePlugin(String),
    /// The active audio outputs.
    Outputs,
}

/// The worker's answers (through the inbox as [`Update::Settings`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Account { signed_in: bool, storefront: Option<Result<(String, String), String>> },
    Assistants(Vec<(Assistant, Status)>),
    /// A connect or disconnect finished: what it said, then every status read afresh.
    Changed { assistant: Assistant, said: Result<String, String>, statuses: Vec<(Assistant, Status)> },
    SignedOut(Result<String, String>),
    Update(UpdateCheck),
    /// An open finished: a word for the status line.
    Done(Result<String, String>),
    /// A copy to the clipboard finished: how it went, for the app to say and, when the clipboard
    /// could not be set here, to ask the window's terminal to (see [`crate::clipboard`]).
    Copied(crate::clipboard::Finished),
    /// The plugin list, or why there is none.
    PluginIndex(Result<Fetched, String>),
    /// A plugin installed, updated or removed (or not): what happened, in a sentence, and the
    /// plugins folder as found after (None when that is not known).
    PluginChanged { id: String, said: Result<String, String>, found: Option<Vec<Found>> },
    /// The active audio outputs, or why they could not be listed.
    Outputs(Result<Vec<OutputDevice>, String>),
}

/// What the worker does, behind a trait so tests never touch the network, the clipboard, the
/// real configs or the saved sign-in.
pub trait Jobs {
    /// Whether a sign-in is saved; then the storefront's code and name (or why not).
    fn account(&mut self) -> (bool, Option<Result<(String, String), String>>);
    fn assistants(&mut self) -> Vec<(Assistant, Status)>;
    fn connect(&mut self, a: Assistant) -> Result<String, String>;
    fn disconnect(&mut self, a: Assistant) -> Result<String, String>;
    /// Deletes the saved sign-in; what happened, on one line.
    fn sign_out(&mut self) -> Result<String, String>;
    /// GitHub's answer to [`RELEASES_URL`]: its HTTP status and body.
    fn latest_release(&mut self) -> Result<(u16, String), String>;
    /// Puts `text` on the clipboard and checks it landed. Waits for another program that has the
    /// clipboard open: only ever on the worker.
    fn copy(&mut self, text: &str) -> crate::clipboard::Outcome;
    fn open(&mut self, target: &str) -> Result<(), String>;
    /// The plugin list: fetched when the one kept is a day old (`fetch`), or only the one kept.
    fn plugin_index(&mut self, fetch: bool) -> Result<Fetched, String>;
    /// Installs, updates or removes a plugin by id: what happened, in a sentence.
    fn install_plugin(&mut self, id: &str) -> Result<String, String>;
    fn update_plugin(&mut self, id: &str) -> Result<String, String>;
    fn remove_plugin(&mut self, id: &str) -> Result<String, String>;
    /// Replaces the plugin installed with this id by the listed one.
    fn replace_plugin(&mut self, _id: &str) -> Result<String, String> {
        Err("Plugins cannot be replaced here.".into())
    }
    /// The plugins folder's folders, read now.
    fn plugins_found(&mut self) -> Vec<Found>;
    /// The active audio outputs, in Windows' order, for a worker that lists them itself (fakes in
    /// tests). On this PC they are listed on a thread of their own instead ([`Worker`]).
    fn outputs(&mut self) -> Result<Vec<OutputDevice>, String> {
        Err("The outputs are not listed here.".into())
    }
}

/// Runs one request.
pub fn answer<J: Jobs + ?Sized>(jobs: &mut J, request: Request) -> Outcome {
    match request {
        Request::Account => {
            let (signed_in, storefront) = jobs.account();
            Outcome::Account { signed_in, storefront }
        }
        Request::Assistants => Outcome::Assistants(jobs.assistants()),
        Request::Connect(a) => {
            let said = jobs.connect(a);
            Outcome::Changed { assistant: a, said, statuses: jobs.assistants() }
        }
        Request::Disconnect(a) => {
            let said = jobs.disconnect(a);
            Outcome::Changed { assistant: a, said, statuses: jobs.assistants() }
        }
        Request::SignOut => {
            let said = jobs.sign_out();
            if said.is_ok() {
                // Every worker's Apple Music client holds the old token: each is made afresh
                // (finding no token) the next time it is needed.
                crate::signin::sign_in_changed();
            }
            Outcome::SignedOut(said)
        }
        Request::CheckUpdate => Outcome::Update(match jobs.latest_release() {
            Ok((status, body)) => update_verdict(status, &body, VERSION),
            Err(why) => UpdateCheck::Failed(why),
        }),
        Request::Copy { text, said, what } => {
            let outcome = jobs.copy(&text);
            Outcome::Copied(crate::clipboard::Finished::new(text, outcome, said, what))
        }
        Request::Open { target, said } => Outcome::Done(jobs.open(&target).map(|()| said).map_err(|why| format!("{target} could not be opened: {why}"))),
        Request::PluginIndex { fetch } => Outcome::PluginIndex(jobs.plugin_index(fetch)),
        Request::InstallPlugin(id) => {
            let said = jobs.install_plugin(&id);
            Outcome::PluginChanged { id, said, found: Some(jobs.plugins_found()) }
        }
        Request::UpdatePlugin(id) => {
            let said = jobs.update_plugin(&id);
            Outcome::PluginChanged { id, said, found: Some(jobs.plugins_found()) }
        }
        Request::RemovePlugin(id) => {
            let said = jobs.remove_plugin(&id);
            Outcome::PluginChanged { id, said, found: Some(jobs.plugins_found()) }
        }
        Request::ReplacePlugin(id) => {
            let said = jobs.replace_plugin(&id);
            Outcome::PluginChanged { id, said, found: Some(jobs.plugins_found()) }
        }
        Request::Outputs => Outcome::Outputs(jobs.outputs()),
    }
}

/// What a request that panicked (a bug) answers, so the app is never left waiting.
fn failed(request: &Request) -> Outcome {
    let why = || Err("it failed unexpectedly".to_string());
    match request {
        Request::Account => Outcome::Account { signed_in: false, storefront: None },
        Request::Assistants => Outcome::Assistants(Vec::new()),
        Request::Connect(a) | Request::Disconnect(a) => Outcome::Changed { assistant: *a, said: why(), statuses: Vec::new() },
        Request::SignOut => Outcome::SignedOut(why()),
        Request::CheckUpdate => Outcome::Update(UpdateCheck::Failed("it failed unexpectedly".into())),
        Request::Copy { .. } | Request::Open { .. } => Outcome::Done(why()),
        Request::PluginIndex { .. } => Outcome::PluginIndex(Err("The list of plugins could not be read: it failed unexpectedly.".into())),
        Request::InstallPlugin(id) | Request::UpdatePlugin(id) | Request::RemovePlugin(id) | Request::ReplacePlugin(id) => {
            Outcome::PluginChanged { id: id.clone(), said: Err(format!("The plugin {id} could not be changed: it failed unexpectedly.")), found: None }
        }
        Request::Outputs => Outcome::Outputs(Err("it failed unexpectedly".into())),
    }
}

/// Where the app's Settings requests go on this PC ([`start`]): the audio outputs to their own
/// thread ([`crate::output::Watch`]), so a listing never waits behind a slow job (an update check, a
/// plugin download), and everything else to the settings worker. Dropped with the app, as the player
/// goes: the outputs' thread then lets go of Windows' word before the process ends.
pub struct Worker {
    settings: Sender<Request>,
    outputs: crate::output::Watch,
}

impl Worker {
    /// A worker over these two (fakes in tests).
    pub fn new(settings: Sender<Request>, outputs: crate::output::Watch) -> Worker {
        Worker { settings, outputs }
    }

    /// Hands `request` to whoever does it. Never waits.
    pub fn send(&self, request: Request) {
        match request {
            Request::Outputs => self.outputs.list(),
            request => {
                let _ = self.settings.send(request);
            }
        }
    }
}

/// Starts the settings worker on this PC, and the outputs' thread, which hears Windows say the
/// outputs changed from now on (with a window or not) and lists them then; returns where requests
/// go.
pub fn start(notifier: Notifier) -> Worker {
    let outputs = crate::output::Watch::start(notifier.clone(), crate::state::log_headless);
    Worker::new(start_with(SystemJobs, notifier), outputs)
}

/// [`start`]'s settings worker with the jobs given (fakes in tests). One thread, asleep on its
/// channel between requests; it ends when the app lets go of the sender.
pub fn start_with<J: Jobs + Send + 'static>(mut jobs: J, notifier: Notifier) -> Sender<Request> {
    let (tx, rx) = mpsc::channel::<Request>();
    let _ = std::thread::Builder::new().name("settings".into()).spawn(move || {
        for request in rx {
            let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| answer(&mut jobs, request.clone()))).unwrap_or_else(|_| failed(&request));
            notifier.send(Update::Settings(outcome));
        }
    });
    tx
}

/// The real PC's jobs. The audio outputs are not among them: they have a thread of their own
/// ([`Worker`]).
pub struct SystemJobs;

impl Jobs for SystemJobs {
    fn account(&mut self) -> (bool, Option<Result<(String, String), String>>) {
        if !prestissimo_apple::has_user_token() {
            return (false, None);
        }
        let storefront = prestissimo_apple::Client::new().map_err(|e| reason(&e)).map(|c| {
            let code = c.storefront.clone();
            let name = c
                .api_get(&format!("/v1/storefronts/{code}"), &[])
                .ok()
                .and_then(|v| v["data"][0]["attributes"]["name"].as_str().map(str::to_owned))
                .unwrap_or_default();
            (code, name)
        });
        (true, Some(storefront))
    }

    fn assistants(&mut self) -> Vec<(Assistant, Status)> {
        crate::setup::ai_clients::system_statuses()
    }

    fn connect(&mut self, a: Assistant) -> Result<String, String> {
        crate::setup::ai_clients::system_connect(a)
    }

    fn disconnect(&mut self, a: Assistant) -> Result<String, String> {
        crate::setup::ai_clients::system_disconnect(a)
    }

    fn sign_out(&mut self) -> Result<String, String> {
        let token = crate::setup::token_path().map_err(|e| format!("{e:#}"))?;
        let profile = crate::login::Config::apple().user_data;
        let env = std::env::var("PRESTISSIMO_USER_TOKEN").is_ok_and(|t| !t.trim().is_empty());
        let mut out = Vec::new();
        crate::setup::sign_out(&token, &profile, env, &mut out).map_err(|e| format!("{e:#}"))?;
        Ok(String::from_utf8_lossy(&out).lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" "))
    }

    fn latest_release(&mut self) -> Result<(u16, String), String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(15)))
            .user_agent(format!("prestissimo/{VERSION}"))
            .build()
            .into();
        let mut resp = agent
            .get(RELEASES_URL)
            .header("Accept", "application/vnd.github+json")
            .call()
            .map_err(|e| format!("GitHub could not be reached ({e})"))?;
        let status = resp.status().as_u16();
        let body = resp.body_mut().with_config().limit(1 << 20).read_to_string().map_err(|e| format!("GitHub's answer could not be read ({e})"))?;
        Ok((status, body))
    }

    fn copy(&mut self, text: &str) -> crate::clipboard::Outcome {
        crate::clipboard::copy(text)
    }

    fn open(&mut self, target: &str) -> Result<(), String> {
        open_target(target)
    }

    fn plugin_index(&mut self, fetch: bool) -> Result<Fetched, String> {
        let market = standard_market()?;
        if fetch {
            market.index(SystemTime::now())
        } else {
            market.cached().ok_or_else(|| "No plugin list is kept on this PC yet.".into())
        }
    }

    fn install_plugin(&mut self, id: &str) -> Result<String, String> {
        crate::plugin_cli::install_plugin(&standard_market()?, id)
    }

    fn update_plugin(&mut self, id: &str) -> Result<String, String> {
        crate::plugin_cli::update_plugin(&standard_market()?, id)
    }

    fn remove_plugin(&mut self, id: &str) -> Result<String, String> {
        crate::plugin_cli::remove_plugin(&standard_market()?, id)
    }

    fn replace_plugin(&mut self, id: &str) -> Result<String, String> {
        crate::plugin_cli::replace_plugin(&standard_market()?, id)
    }

    fn plugins_found(&mut self) -> Vec<Found> {
        Market::standard().map(|m| prestissimo_pluginhost::discover(m.root())).unwrap_or_default()
    }
}

/// The plugin marketplace on this PC's folders.
fn standard_market() -> Result<Market, String> {
    Market::standard().ok_or_else(|| "Plugins are off: %LOCALAPPDATA% is not set to a full path.".into())
}

/// Opens a URL or a Windows settings page (`ms-settings:...`) with the shell, as a click would.
pub use crate::inproc::open_target;

// ---------------------------------------------------------------------------------------------
// Auto sync
// ---------------------------------------------------------------------------------------------

/// How Apple Music's library sync starts in a player (main.rs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaunchSync {
    /// The library syncs at launch (the rest of the player's start goes on meanwhile).
    pub now: bool,
    /// The sync due at launch and the auto sync timer wait until Apple Music's mode comes on
    /// screen ([`App::defer_library_sync`]).
    pub deferred: bool,
    /// Apple's sign-in window waits for a window that shows Apple Music's mode
    /// ([`crate::signin::Hold`]).
    pub sign_in_held: bool,
}

/// [`LaunchSync`] for a library `due` a sync (empty, or last synced over an hour ago) in a player
/// started straight into a plugin's mode (`plugin_start`: it asks nothing of Apple Music until
/// Apple Music's mode comes on screen), or by Windows at sign-in (`at_sign_in`: it syncs at launch
/// when due and by Settings' Auto sync as any player does, since claude.ai's library tools read the
/// library it keeps and it may run for days with no window, but opens no sign-in window for a sync
/// until a window shows Apple Music's mode), or as any other player (it syncs at launch when due).
pub fn launch_sync(plugin_start: bool, at_sign_in: bool, due: bool) -> LaunchSync {
    LaunchSync { now: due && !plugin_start, deferred: plugin_start, sign_in_held: at_sign_in }
}

/// Starts the auto sync timer: a thread asleep until the next sync is due (by the last
/// [`Schedule`] it was sent), which then calls `sync` (the same resync as Sync now) and sleeps
/// again. Off, it sleeps until told otherwise. It ends when the app lets go of the sender.
pub fn start_auto_sync(sync: impl FnMut() + Send + 'static) -> Sender<Schedule> {
    start_auto_sync_with(sync, now_unix)
}

fn start_auto_sync_with(mut sync: impl FnMut() + Send + 'static, clock: fn() -> u64) -> Sender<Schedule> {
    let (tx, rx) = mpsc::channel::<Schedule>();
    let _ = std::thread::Builder::new().name("auto-sync".into()).spawn(move || {
        let mut plan: Option<Schedule> = None;
        loop {
            let wait = plan.and_then(|p| due_in(p.last, p.every, clock()));
            let told = match wait {
                None => match rx.recv() {
                    Ok(s) => s,
                    Err(_) => return,
                },
                Some(d) => match rx.recv_timeout(d) {
                    Ok(s) => s,
                    Err(RecvTimeoutError::Timeout) => {
                        sync();
                        // Counted from now until the app says when the sync finished.
                        if let Some(p) = plan.as_mut() {
                            p.last = Some(clock());
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                },
            };
            plan = Some(told);
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::FakeCatalog;
    use crate::engine::RecordingEngine;
    use crate::inbox::inbox;
    use crate::app::View;
    use crossterm::event::{KeyEvent, KeyModifiers};
    use prestissimo_apple::browse::{Shelf, Station};
    use prestissimo_apple::{Album, ContentRating};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    type TestApp = App<FakeCatalog, RecordingEngine>;
    type Asked = Rc<RefCell<Vec<Request>>>;

    fn song(i: usize, explicit: bool) -> Song {
        rated(i, if explicit { ContentRating::Explicit } else { ContentRating::None })
    }

    fn rated(i: usize, rating: ContentRating) -> Song {
        Song {
            catalog_id: Some(format!("c{i}")),
            library_id: Some(format!("i.{i}")),
            name: format!("Song {i:03}"),
            artist: format!("Artist {}", i % 3),
            album: format!("Album {}", i / 4),
            duration_ms: 200_000,
            rating,
            ..Default::default()
        }
    }

    fn app_with(saved: Saved) -> TestApp {
        let songs = (0..12).map(|i| song(i, i % 2 == 1)).collect();
        let mut app = App::new(FakeCatalog::new(songs), RecordingEngine::default(), saved);
        app.resize(120, 50);
        app
    }

    fn app() -> TestApp {
        app_with(Saved { view: View::Songs, ..Saved::default() })
    }

    /// An app with a recording worker.
    fn with_worker(saved: Saved) -> (TestApp, Asked) {
        let mut app = app_with(saved);
        let asked: Asked = Rc::default();
        let a = asked.clone();
        app.set_settings_worker(move |r| a.borrow_mut().push(r));
        (app, asked)
    }

    fn key(app: &mut TestApp, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        app.prepare();
    }

    fn ch(app: &mut TestApp, c: char) {
        key(app, KeyCode::Char(c));
    }

    fn alt(app: &mut TestApp, c: char) {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));
        app.prepare();
    }

    /// Puts the cursor on `item` (Settings open).
    fn select(app: &mut TestApp, item: Item) {
        if !app.settings_open() {
            ch(app, ',');
        }
        let to = row_of(item);
        key(app, KeyCode::Home);
        for _ in 0..ROWS.len() {
            if app.settings.cursor.selected == to {
                return;
            }
            key(app, KeyCode::Down);
        }
        panic!("{item:?} cannot be selected");
    }

    fn selected(app: &TestApp) -> Option<Item> {
        match ROWS.get(app.settings.cursor.selected) {
            Some(Row::Item(i)) => Some(*i),
            _ => None,
        }
    }

    fn screen(app: &TestApp, w: u16, h: u16) -> Vec<String> {
        let area = Rect::new(0, 0, w, h);
        let mut buf = Buffer::empty(area);
        crate::ui::draw(&mut buf, area, app);
        (0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect()).collect()
    }

    fn temp_state(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("prestissimo-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("state.json")
    }

    #[test]
    fn comma_opens_settings_from_anywhere_and_alt_comma_while_typing() {
        let mut app = app();
        ch(&mut app, ',');
        assert!(app.settings_open());
        assert_eq!(selected(&app), Some(Item::SignInAgain), "the first item that does something");
        ch(&mut app, ',');
        assert!(!app.settings_open(), "`,` again goes back");
        // Typing a search: `,` is text, Alt+, opens Settings.
        ch(&mut app, '/');
        ch(&mut app, ',');
        assert_eq!(app.search_query(), ",");
        assert!(!app.settings_open());
        alt(&mut app, ',');
        assert!(app.settings_open() && !app.search_focused());
        // Esc goes back to the view it covered; a digit goes to that view.
        key(&mut app, KeyCode::Esc);
        assert!(!app.settings_open());
        assert_eq!(app.view(), View::Search);
        ch(&mut app, ',');
        ch(&mut app, '9');
        assert!(!app.settings_open());
        assert_eq!(app.view(), View::Queue);
        // Keys that act on the list under it do nothing while it is open; playback keys work.
        ch(&mut app, ',');
        let queue = app.queue().len();
        ch(&mut app, 'a');
        ch(&mut app, '+');
        assert_eq!(app.queue().len(), queue);
        assert_eq!(app.volume_percent(), 55, "volume works from Settings");
        assert!(app.settings_open());
        // Left and Right never seek from Settings.
        key(&mut app, KeyCode::Right);
        assert!(!app.engine().sent.iter().any(|c| matches!(c, Command::Seek { .. })));
    }

    #[test]
    fn ctrl_or_alt_keys_in_settings_never_reach_the_list_under_it() {
        let mut app = app();
        // A queue, shown, with Settings open over it.
        key(&mut app, KeyCode::Enter);
        ch(&mut app, '9');
        assert_eq!(app.view(), View::Queue);
        let queue = app.queue().len();
        assert!(queue > 2);
        // Off the playing song, which the queue never removes, so a Delete that got through shows.
        key(&mut app, KeyCode::Down);
        let row = app.queue_cursor.selected;
        assert_eq!(row, 1);
        ch(&mut app, ',');
        assert!(app.settings_open());
        let held_keys = [
            (KeyCode::Delete, KeyModifiers::CONTROL),
            (KeyCode::Delete, KeyModifiers::ALT),
            (KeyCode::Up, KeyModifiers::CONTROL),
            (KeyCode::Home, KeyModifiers::ALT),
            (KeyCode::Char('5'), KeyModifiers::CONTROL),
            (KeyCode::Char('/'), KeyModifiers::CONTROL),
            (KeyCode::Char('/'), KeyModifiers::ALT),
        ];
        let check = |app: &TestApp, what: String| {
            assert!(app.settings_open(), "{what} closed Settings");
            assert_eq!(app.queue().len(), queue, "{what} reached the queue under Settings");
            assert_eq!(app.queue_cursor.selected, row, "{what} moved the queue's cursor");
            assert!(!app.actions_open(), "{what} opened the actions menu over Settings");
            assert_eq!(app.view(), View::Queue);
        };
        for (code, held) in held_keys {
            app.handle_key(KeyEvent::new(code, held));
            app.prepare();
            check(&app, format!("{held:?}+{code:?}"));
        }
        // The same with the sidebar holding the focus: Tab moves there, Ctrl+Tab too.
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::CONTROL));
        app.prepare();
        assert!(app.sidebar.focused, "Ctrl+Tab still moves to the sidebar");
        for code in [KeyCode::Delete, KeyCode::Char('x'), KeyCode::Char('.')] {
            key(&mut app, code);
            check(&app, format!("{code:?} in the sidebar"));
        }
        app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL));
        app.prepare();
        check(&app, "Ctrl+Delete in the sidebar".into());
        key(&mut app, KeyCode::Tab);
        assert!(!app.sidebar.focused);
        // From the sidebar, a digit closes Settings and goes to that view, as from its rows.
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        app.prepare();
        assert!(app.sidebar.focused);
        ch(&mut app, '5');
        assert!(!app.settings_open(), "5 in the sidebar left Settings open");
        assert_eq!(app.view(), View::Songs);
        // Ctrl+Enter on another place in the sidebar opens it, as Enter does.
        ch(&mut app, ',');
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        app.prepare();
        let queue_row = app.sidebar.row_of(View::Queue);
        app.sidebar.point_at(queue_row, 20);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
        app.prepare();
        assert!(!app.settings_open(), "Ctrl+Enter in the sidebar left Settings open");
        assert_eq!(app.view(), View::Queue, "Ctrl+Enter in the sidebar did not open the place");
    }

    #[test]
    fn the_sidebar_over_a_narrow_terminal_takes_the_keys_in_settings_and_the_sidebar_item_still_flips_the_choice() {
        let mut app = app_with(Saved { view: View::Songs, sidebar: true, ..Saved::default() });
        app.resize(80, 24);
        ch(&mut app, ',');
        assert!(app.settings_open());
        let row = app.settings_selected();
        key(&mut app, KeyCode::Tab);
        assert!(app.sidebar_overlay(), "Tab opens the sidebar over Settings");
        let at = app.sidebar.cursor.selected;
        key(&mut app, KeyCode::Down);
        assert_ne!(app.sidebar.cursor.selected, at, "Down moves the overlay's cursor");
        assert_eq!(app.settings_selected(), row, "and not the row under it");
        key(&mut app, KeyCode::Esc);
        assert!(app.settings_open(), "Esc closes the overlay, not Settings: {:?}", app.settings_selected());
        assert!(!app.sidebar_overlay());
        // The Sidebar item flips the saved choice at any width.
        while app.settings_selected() != Some(Item::Sidebar) {
            key(&mut app, KeyCode::Down);
        }
        key(&mut app, KeyCode::Enter);
        assert!(!app.sidebar.on && !app.sidebar_overlay());
        key(&mut app, KeyCode::Enter);
        assert!(app.sidebar.on && !app.sidebar_overlay());
    }

    #[test]
    fn back_keys_in_settings_sidebar_close_settings_not_a_page_under_it() {
        let mut app = app();
        // An album open in the Albums view, with Settings over it and its sidebar focused.
        ch(&mut app, '6');
        key(&mut app, KeyCode::Enter);
        assert!(app.list_open(), "an album is open");
        for back in [KeyCode::Backspace, KeyCode::Char('h')] {
            ch(&mut app, ',');
            key(&mut app, KeyCode::Tab);
            assert!(app.settings_open() && app.sidebar.focused);
            key(&mut app, back);
            assert!(!app.settings_open(), "{back:?} in the sidebar left Settings open");
            assert!(app.list_open(), "{back:?} in the sidebar closed the album under Settings");
            if app.sidebar.focused {
                key(&mut app, KeyCode::Tab);
            }
        }
        // `/` from the sidebar closes Settings, then focuses the search box.
        ch(&mut app, ',');
        key(&mut app, KeyCode::Tab);
        ch(&mut app, '/');
        assert!(!app.settings_open() && app.search_focused());
        // Alt and a digit closes Settings and goes to that view, from its rows or its sidebar.
        alt(&mut app, ',');
        assert!(app.settings_open());
        alt(&mut app, '5');
        assert!(!app.settings_open());
        assert_eq!(app.view(), View::Songs);
        alt(&mut app, ',');
        key(&mut app, KeyCode::Tab);
        assert!(app.settings_open() && app.sidebar.focused);
        alt(&mut app, '7');
        assert!(!app.settings_open());
        assert_eq!(app.view(), View::Artists);
    }

    #[test]
    fn the_cursor_steps_over_headings_and_figures_and_keeps_the_heading_in_view() {
        let mut app = app();
        app.resize(120, 14); // 7 list rows
        ch(&mut app, ',');
        let mut seen = Vec::new();
        for _ in 0..ROWS.len() {
            seen.push(selected(&app).unwrap());
            key(&mut app, KeyCode::Down);
        }
        seen.dedup();
        let expected: Vec<Item> =
            ROWS.iter().filter_map(|r| if let Row::Item(i) = r { Some(*i) } else { None }).filter(|i| i.selectable()).collect();
        assert_eq!(seen, expected, "every item that does something, in order, nothing else");
        // At the bottom the About heading is in view above Check for updates.
        key(&mut app, KeyCode::Home);
        assert_eq!(app.settings.cursor.top, 0, "the Account heading shows");
        select(&mut app, Item::Autoplay);
        let c = app.settings.cursor;
        assert!(c.top <= row_of(Item::Autoplay) - 1, "the Playback heading is in view: {c:?}");
        key(&mut app, KeyCode::End);
        assert_eq!(selected(&app), Some(Item::Help));
        key(&mut app, KeyCode::PageUp);
        assert!(selected(&app).is_some_and(Item::selectable));
    }

    #[test]
    fn every_toggle_and_option_round_trips_through_the_saved_state() {
        let path = temp_state("round-trip");
        let mut app = app_with(Saved { view: View::Albums, ..Saved::default() });
        let before = app.saved();
        assert_eq!((before.lyrics, before.hide, before.warm_up, before.keep_playing), (false, Hide::Off, true, true));
        for item in [Item::Autoplay, Item::WarmUp, Item::KeepPlaying, Item::Lyrics, Item::Sidebar] {
            select(&mut app, item);
            key(&mut app, KeyCode::Enter);
        }
        select(&mut app, Item::HideSongs);
        key(&mut app, KeyCode::Right);
        key(&mut app, KeyCode::Right);
        select(&mut app, Item::AutoSync);
        key(&mut app, KeyCode::Right);
        key(&mut app, KeyCode::Right);
        select(&mut app, Item::OpenOn);
        key(&mut app, KeyCode::Left);
        let saved = app.saved();
        let want = Saved {
            autoplay: false,
            warm_up: false,
            keep_playing: false,
            lyrics: true,
            hide: Hide::Clean,
            sidebar: false,
            auto_sync: AutoSync::SixHours,
            open_on: OpenOn::Last,
            ..before
        };
        assert_eq!(saved, want);
        crate::state::save(&path, &saved).unwrap();
        let loaded = crate::state::load(&path);
        assert_eq!(loaded, want, "everything survives a restart");
        // A new app starts with them: the lyrics pane open, on the last screen.
        let again = App::new(FakeCatalog::demo(10), RecordingEngine::default(), Saved { view: loaded.start_view(), ..loaded });
        assert!(again.lyrics_shown());
        assert_eq!(again.view(), View::Albums);
        assert_eq!(again.saved(), want);
        assert_eq!(again.settings_value(Item::AutoSync), ("6 hours".to_string(), Tone::Choice));
        assert_eq!(again.settings_value(Item::OpenOn), ("Last screen".to_string(), Tone::Choice));
        assert_eq!(again.settings_value(Item::HideSongs), ("Clean versions".to_string(), Tone::Choice));
        // Each again: back to how it was.
        for item in [Item::Autoplay, Item::WarmUp, Item::KeepPlaying, Item::Lyrics, Item::Sidebar] {
            select(&mut app, item);
            key(&mut app, KeyCode::Char(' '));
        }
        select(&mut app, Item::HideSongs);
        key(&mut app, KeyCode::Left);
        key(&mut app, KeyCode::Left);
        select(&mut app, Item::AutoSync);
        key(&mut app, KeyCode::Left);
        key(&mut app, KeyCode::Left);
        select(&mut app, Item::OpenOn);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.saved(), before);
        // Options go round.
        assert_eq!(cycle(&AutoSync::ALL, AutoSync::Day, 1), AutoSync::Off);
        assert_eq!(cycle(&OpenOn::ALL, OpenOn::Home, -1), OpenOn::Last);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Keep playback warm changed while the player runs reaches the engine link at once, which
    /// tells the engine running (issue #116): on, a stopped engine is warmed now too; off, nothing is
    /// warmed from then on.
    #[test]
    fn the_warm_up_switch_reaches_the_engine_link_and_on_warms_a_stopped_engine() {
        let mut app = app();
        assert_eq!(Item::WarmUp.label(), "Keep playback warm");
        select(&mut app, Item::WarmUp);
        app.engine_mut().take_sent();
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.engine().stay_warm, [false]);
        assert!(app.status().is_some_and(|s| s.starts_with("Keep playback warm off") && s.contains("10 idle minutes")), "the status line names the setting");
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Up);
        assert!(app.engine_mut().take_sent().iter().all(|c| !matches!(c, Command::Warm { .. })), "off: nothing warms");
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.engine().stay_warm, [false, true]);
        assert!(app.status().is_some_and(|s| s.starts_with("Keep playback warm on")));
        assert!(app.engine_mut().take_sent().iter().any(|c| matches!(c, Command::Warm { .. })), "on: the stopped engine is warmed now");
    }

    #[test]
    fn keep_playing_toggles_and_is_saved() {
        let path = temp_state("keep-playing");
        let mut app = app();
        // On by default, right after Keep playback warm.
        assert!(app.keep_playing());
        assert_eq!(app.settings_value(Item::KeepPlaying), ("On".to_string(), Tone::On));
        assert_eq!(Item::KeepPlaying.label(), "Keep playing when the window closes");
        assert_eq!(
            Item::KeepPlaying.about(),
            "Closing the window leaves Prestissimo playing; its icon by the clock opens it again"
        );
        assert_eq!(row_of(Item::KeepPlaying), row_of(Item::WarmUp) + 1);
        assert!(Item::KeepPlaying.selectable());
        // Enter turns it off: Off is shown, the app says so, and the state written holds false.
        select(&mut app, Item::KeepPlaying);
        key(&mut app, KeyCode::Enter);
        assert!(!app.keep_playing());
        assert_eq!(app.settings_value(Item::KeepPlaying), ("Off".to_string(), Tone::Off));
        assert_eq!(app.status(), Some("Closing the window quits Prestissimo"));
        assert!(!app.saved().keep_playing);
        crate::state::save(&path, &app.saved()).unwrap();
        assert!(!crate::state::load(&path).keep_playing, "it survives a restart");
        // A new app starts with it off.
        let again = App::new(FakeCatalog::demo(10), RecordingEngine::default(), crate::state::load(&path));
        assert!(!again.keep_playing());
        assert_eq!(again.settings_value(Item::KeepPlaying), ("Off".to_string(), Tone::Off));
        // Space, Right and Left flip it back on and off again, as every toggle does.
        key(&mut app, KeyCode::Char(' '));
        assert!(app.keep_playing());
        assert_eq!(app.status(), Some("Closing the window leaves Prestissimo playing"));
        key(&mut app, KeyCode::Right);
        assert!(!app.keep_playing());
        key(&mut app, KeyCode::Left);
        assert!(app.keep_playing());
        assert!(app.saved().keep_playing);
        // Turning it off or on touches nothing else Settings holds.
        assert_eq!(app.saved(), Saved { view: View::Songs, ..Saved::default() });
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn an_old_state_file_starts_the_app_with_every_settings_default() {
        let path = temp_state("old");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"volume": 0.25, "view": "queue", "autoplay": true, "sidebar": true}"#).unwrap();
        let loaded = crate::state::load(&path);
        let app = App::new(FakeCatalog::demo(10), RecordingEngine::default(), Saved { view: loaded.start_view(), ..loaded });
        assert_eq!(app.view(), View::Home, "Open on: Home, as before");
        assert!(!app.lyrics_shown());
        assert_eq!(app.settings_value(Item::HideSongs), ("Off".to_string(), Tone::Choice));
        assert_eq!(app.settings_value(Item::WarmUp), ("On".to_string(), Tone::On));
        assert_eq!(app.settings_value(Item::KeepPlaying), ("On".to_string(), Tone::On));
        assert!(app.keep_playing());
        assert_eq!(app.settings_value(Item::AutoSync), ("Off".to_string(), Tone::Choice));
        assert_eq!(app.settings_value(Item::OpenOn), ("Home".to_string(), Tone::Choice));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn hidden_explicit_songs_leave_search_pages_autoplay_and_stations() {
        let mut app = app();
        let (n, inbox) = inbox();
        app.set_inbox(inbox);
        let deliver = |app: &mut TestApp, u: Update| {
            n.send(u);
            app.poll_inbox();
            app.prepare();
        };
        let pages: Rc<RefCell<Vec<crate::pages::BrowseRequest>>> = Rc::default();
        let p = pages.clone();
        app.set_browse_source(move |r| p.borrow_mut().push(r));
        let autoplay: Rc<RefCell<Vec<crate::autoplay::Request>>> = Rc::default();
        let a = autoplay.clone();
        app.set_autoplay_source(move |r| a.borrow_mut().push(r));
        // Search: every song matches "song"; the odd ones are explicit.
        ch(&mut app, '/');
        for c in "song".chars() {
            ch(&mut app, c);
        }
        assert_eq!(app.search_results().len(), 12);
        key(&mut app, KeyCode::Esc);
        select(&mut app, Item::HideSongs);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.settings.hide, Hide::Explicit);
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.search_results().len(), 6, "searched again without them");
        assert!(app.search_results().iter().all(|s| !s.rating.is_explicit()));
        // The library's albums in a search leave too, by their own rating: the explicit one goes,
        // the edit and the unrated one stay.
        app.search.albums = vec![
            Album { name: "Edited".into(), rating: ContentRating::Clean, ..Album::default() },
            Album { name: "Original".into(), rating: ContentRating::Explicit, ..Album::default() },
            Album { name: "Plain".into(), ..Album::default() },
        ];
        app.drop_hidden_results();
        assert_eq!(app.search.albums.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Edited", "Plain"]);
        // Apple Music's answers to a search, and an album's tracks opened from it.
        let found = crate::online::Found {
            songs: vec![song(100, true), song(101, false)],
            albums: vec![
                Album { name: "Edition A".into(), rating: ContentRating::Explicit, ..Album::default() },
                Album { name: "Edition B".into(), rating: ContentRating::Clean, ..Album::default() },
                Album { name: "Edition C".into(), ..Album::default() },
            ],
            top: vec![
                PageItem::Song(song(102, true)),
                PageItem::Song(song(103, false)),
                PageItem::Album(Album { name: "Top Original".into(), rating: ContentRating::Explicit, ..Album::default() }),
                PageItem::Album(Album { name: "Top Edition".into(), rating: ContentRating::Clean, ..Album::default() }),
            ],
            ..Default::default()
        };
        match app.hide_in(Update::CatalogResults { query: "song".into(), found }) {
            Update::CatalogResults { found, .. } => {
                assert_eq!(found.songs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Song 101"]);
                assert_eq!(found.albums.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Edition B", "Edition C"], "only the explicit album is left out");
                assert!(matches!(found.top.as_slice(), [PageItem::Song(s), PageItem::Album(a)] if s.name == "Song 103" && a.name == "Top Edition"), "{:?}", found.top);
            }
            other => panic!("{other:?}"),
        }
        match app.hide_in(Update::CatalogAlbumTracks { album_id: "1".into(), songs: vec![song(104, true), song(105, false)] }) {
            Update::CatalogAlbumTracks { songs, .. } => assert_eq!(songs.len(), 1),
            other => panic!("{other:?}"),
        }
        // Pages: a shelf of songs loses the explicit ones, the rest stays.
        ch(&mut app, '1');
        let shelf = Shelf { title: "Hits".into(), items: vec![PageItem::Song(song(20, true)), PageItem::Song(song(21, false))] };
        deliver(&mut app, Update::Page { key: "home".into(), page: Ok(Page { title: "Home".into(), shelves: vec![shelf], ..Page::default() }) });
        let page = app.shown_page().unwrap();
        assert_eq!(page.page.shelves[0].items.len(), 1);
        assert!(matches!(&page.page.shelves[0].items[0], PageItem::Song(s) if s.name == "Song 021"));
        // Autoplay: the explicit songs it found never join the queue.
        ch(&mut app, '5');
        key(&mut app, KeyCode::End);
        key(&mut app, KeyCode::Enter);
        let seed = app.queue().current().unwrap().catalog_id.clone().unwrap();
        assert_eq!(autoplay.borrow().len(), 1, "the last song asks for Autoplay");
        let before = app.queue().len();
        deliver(&mut app, Update::AutoplaySongs { seed, songs: vec![song(30, true), song(31, false), song(32, true)] });
        assert_eq!(app.queue().len(), before + 1);
        assert_eq!(app.queue().entries().last().unwrap().song.name, "Song 031");
        // Stations: only the clean songs play.
        app.play_station(Station { id: "ra.1".into(), name: "Radio".into(), ..Station::default() });
        deliver(&mut app, Update::StationTracks { station_id: "ra.1".into(), songs: vec![song(40, true), song(41, false), song(42, false)] });
        let queued: Vec<&str> = app.queue().entries().iter().map(|e| e.song.name.as_str()).collect();
        assert_eq!(queued, ["Song 041", "Song 042"]);
        // Off again (Enter goes to Clean versions, which leaves explicit songs alone, and Enter
        // once more goes round to Off): they come back.
        select(&mut app, Item::HideSongs);
        key(&mut app, KeyCode::Enter);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.settings.hide, Hide::Off);
        assert_eq!(app.without_hidden(vec![song(1, true)]).len(), 1);
        assert!(matches!(app.hide_in(Update::StationTracks { station_id: "x".into(), songs: vec![song(1, true)] }), Update::StationTracks { songs, .. } if songs.len() == 1));
    }

    /// The same paths for Hide songs on "Clean versions": the songs Apple marks clean go, the
    /// explicit ones and the ones with no rating stay.
    #[test]
    fn hidden_clean_versions_leave_search_pages_autoplay_and_stations() {
        // The library: songs 0 to 11. Edits are 0, 3, 6 and 9; explicit are 1 and 5; the rest have
        // no rating.
        let songs: Vec<Song> = (0..12)
            .map(|i| rated(i, if i % 3 == 0 { ContentRating::Clean } else if i % 4 == 1 { ContentRating::Explicit } else { ContentRating::None }))
            .collect();
        let mut app = App::new(FakeCatalog::new(songs), RecordingEngine::default(), Saved { view: View::Songs, ..Saved::default() });
        app.resize(120, 50);
        let (n, inbox) = inbox();
        app.set_inbox(inbox);
        let deliver = |app: &mut TestApp, u: Update| {
            n.send(u);
            app.poll_inbox();
            app.prepare();
        };
        let pages: Rc<RefCell<Vec<crate::pages::BrowseRequest>>> = Rc::default();
        let p = pages.clone();
        app.set_browse_source(move |r| p.borrow_mut().push(r));
        let autoplay: Rc<RefCell<Vec<crate::autoplay::Request>>> = Rc::default();
        let a = autoplay.clone();
        app.set_autoplay_source(move |r| a.borrow_mut().push(r));
        ch(&mut app, '/');
        for c in "song".chars() {
            ch(&mut app, c);
        }
        assert_eq!(app.search_results().len(), 12);
        key(&mut app, KeyCode::Esc);
        // One Right from Off is Explicit, the next is Clean versions.
        select(&mut app, Item::HideSongs);
        key(&mut app, KeyCode::Right);
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.search_results().len(), 10, "explicit songs 1 and 5 left");
        select(&mut app, Item::HideSongs);
        key(&mut app, KeyCode::Right);
        assert_eq!(app.settings.hide, Hide::Clean);
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.search_results().len(), 8, "searched again: songs 0, 3, 6 and 9 are edits");
        assert!(app.search_results().iter().all(|s| !s.rating.is_clean()));
        assert_eq!(app.search_results().iter().filter(|s| s.rating.is_explicit()).count(), 2, "the explicit originals stay");
        // The library's albums in a search leave too, by their own rating.
        app.search.albums = vec![
            Album { name: "Edited".into(), rating: ContentRating::Clean, ..Album::default() },
            Album { name: "Original".into(), rating: ContentRating::Explicit, ..Album::default() },
            Album { name: "Plain".into(), ..Album::default() },
        ];
        app.drop_hidden_results();
        assert_eq!(app.search.albums.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Original", "Plain"]);
        // Apple Music's answers: songs, albums and Top Results; and an album's tracks opened from it.
        let found = crate::online::Found {
            songs: vec![rated(100, ContentRating::Clean), rated(101, ContentRating::Explicit), rated(102, ContentRating::None)],
            albums: vec![
                Album { name: "Edition A".into(), rating: ContentRating::Clean, ..Album::default() },
                Album { name: "Edition B".into(), rating: ContentRating::Explicit, ..Album::default() },
            ],
            top: vec![
                PageItem::Song(rated(103, ContentRating::Clean)),
                PageItem::Song(rated(104, ContentRating::Explicit)),
                PageItem::Album(Album { name: "Top Edition".into(), rating: ContentRating::Clean, ..Album::default() }),
                PageItem::Album(Album { name: "Top Original".into(), rating: ContentRating::None, ..Album::default() }),
            ],
            ..Default::default()
        };
        match app.hide_in(Update::CatalogResults { query: "song".into(), found }) {
            Update::CatalogResults { found, .. } => {
                assert_eq!(found.songs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Song 101", "Song 102"]);
                assert_eq!(found.albums.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Edition B"]);
                assert!(matches!(found.top.as_slice(), [PageItem::Song(s), PageItem::Album(a)] if s.name == "Song 104" && a.name == "Top Original"));
            }
            other => panic!("{other:?}"),
        }
        match app.hide_in(Update::CatalogAlbumTracks { album_id: "1".into(), songs: vec![rated(105, ContentRating::Clean), rated(106, ContentRating::None)] }) {
            Update::CatalogAlbumTracks { songs, .. } => assert_eq!(songs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Song 106"]),
            other => panic!("{other:?}"),
        }
        // Pages: a shelf of songs and albums loses the edits, the rest stays.
        ch(&mut app, '1');
        let shelf = Shelf {
            title: "Hits".into(),
            items: vec![
                PageItem::Song(rated(20, ContentRating::Clean)),
                PageItem::Song(rated(21, ContentRating::Explicit)),
                PageItem::Album(Album { name: "Edited".into(), rating: ContentRating::Clean, ..Album::default() }),
                PageItem::Album(Album { name: "Original".into(), rating: ContentRating::Explicit, ..Album::default() }),
            ],
        };
        deliver(&mut app, Update::Page { key: "home".into(), page: Ok(Page { title: "Home".into(), shelves: vec![shelf], ..Page::default() }) });
        let page = app.shown_page().unwrap();
        assert!(matches!(page.page.shelves[0].items.as_slice(), [PageItem::Song(s), PageItem::Album(a)] if s.name == "Song 021" && a.name == "Original"));
        // Autoplay: the edits it found never join the queue.
        ch(&mut app, '5');
        key(&mut app, KeyCode::End);
        key(&mut app, KeyCode::Enter);
        let seed = app.queue().current().unwrap().catalog_id.clone().unwrap();
        assert_eq!(autoplay.borrow().len(), 1, "the last song asks for Autoplay");
        let before = app.queue().len();
        deliver(&mut app, Update::AutoplaySongs { seed, songs: vec![rated(30, ContentRating::Clean), rated(31, ContentRating::Explicit), rated(32, ContentRating::Clean), rated(33, ContentRating::None)] });
        assert_eq!(app.queue().len(), before + 2);
        let tail: Vec<&str> = app.queue().entries().iter().rev().take(2).map(|e| e.song.name.as_str()).collect();
        assert_eq!(tail, ["Song 033", "Song 031"]);
        // Stations: only the songs that are not edits play.
        app.play_station(Station { id: "ra.1".into(), name: "Radio".into(), ..Station::default() });
        deliver(&mut app, Update::StationTracks { station_id: "ra.1".into(), songs: vec![rated(40, ContentRating::Clean), rated(41, ContentRating::Explicit), rated(42, ContentRating::None)] });
        let queued: Vec<&str> = app.queue().entries().iter().map(|e| e.song.name.as_str()).collect();
        assert_eq!(queued, ["Song 041", "Song 042"]);
        // Back to Explicit: edits pass and explicit songs do not.
        select(&mut app, Item::HideSongs);
        key(&mut app, KeyCode::Left);
        assert_eq!(app.settings.hide, Hide::Explicit);
        assert_eq!(app.without_hidden(vec![rated(1, ContentRating::Clean), rated(2, ContentRating::Explicit), rated(3, ContentRating::None)]).len(), 2);
    }

    #[test]
    fn sign_out_is_asked_first_and_only_y_signs_out() {
        let (mut app, asked) = with_worker(Saved { view: View::Songs, ..Saved::default() });
        // Something plays, so signing out has playback to stop.
        ch(&mut app, '5');
        key(&mut app, KeyCode::Enter);
        app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: "c0".into(), position: 1.0, duration: 200.0, first_audio_ms: None });
        select(&mut app, Item::SignOut);
        asked.borrow_mut().clear();
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.settings.confirm, Some(Confirm::SignOut));
        let text = screen(&app, 120, 50).join("\n");
        assert!(text.contains("Sign out of Apple Music?"), "{text}");
        // Enter (a held key) and other keys do not answer it; Esc closes it.
        key(&mut app, KeyCode::Enter);
        ch(&mut app, 'q');
        assert!(asked.borrow().is_empty() && !app.should_quit());
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.settings.confirm, None);
        assert!(app.settings_open(), "Esc closed only the question");
        // Asked again, y signs out on the worker.
        key(&mut app, KeyCode::Enter);
        ch(&mut app, 'y');
        assert_eq!(*asked.borrow(), [Request::SignOut]);
        app.engine_mut().take_sent();
        app.settings_outcome(Outcome::SignedOut(Ok("Signed out of Apple Music: the saved token and the sign-in window's data are deleted.".into())));
        assert_eq!(app.settings_value(Item::SignedIn), ("Not signed in".to_string(), Tone::Warn));
        assert_eq!(app.player().state, PlayState::Stopped);
        assert_eq!(app.engine_mut().take_sent(), [Command::Stop, Command::Shutdown], "the engine forgets the sign-in");
        assert!(app.status().unwrap().starts_with("Signed out"));
        // Nothing goes to the engine by itself now; the user's next play does.
        key(&mut app, KeyCode::Esc);
        key(&mut app, KeyCode::Down);
        assert!(app.engine_mut().take_sent().iter().all(|c| !matches!(c, Command::Warm { .. } | Command::Prefetch { .. })));
        // Without a worker, Sign out says how instead of asking.
        let mut bare = app_with(Saved::default());
        select(&mut bare, Item::SignOut);
        key(&mut bare, KeyCode::Enter);
        assert_eq!(bare.settings.confirm, None);
        assert!(bare.status().unwrap().contains("--sign-out"));
    }

    #[test]
    fn the_account_shows_what_the_worker_found() {
        let (mut app, asked) = with_worker(Saved::default());
        ch(&mut app, ',');
        assert_eq!(asked.borrow()[0], Request::Account);
        assert!(asked.borrow().contains(&Request::Assistants));
        assert_eq!(app.settings_value(Item::SignedIn).0, "Checking...");
        app.settings_outcome(Outcome::Account { signed_in: true, storefront: Some(Ok(("au".into(), "Australia".into()))) });
        assert_eq!(app.settings_value(Item::SignedIn), ("Signed in".to_string(), Tone::Good));
        assert_eq!(app.settings_value(Item::Storefront).0, "AU · Australia");
        // Opening again does not ask about the account again.
        ch(&mut app, ',');
        asked.borrow_mut().clear();
        ch(&mut app, ',');
        assert!(!asked.borrow().contains(&Request::Account));
        // Sign in again opens Apple's window through the app's sign-in.
        let opened = Rc::new(RefCell::new(0));
        let o = opened.clone();
        app.set_sign_in(move || *o.borrow_mut() += 1);
        select(&mut app, Item::SignInAgain);
        key(&mut app, KeyCode::Enter);
        key(&mut app, KeyCode::Enter);
        assert_eq!(*opened.borrow(), 1, "one window at a time");
        assert!(app.sign_in_open());
        assert_eq!(app.settings_value(Item::SignInAgain).0, "Apple's sign-in window is open");
    }

    #[test]
    fn ai_assistants_connect_and_disconnect_on_the_worker() {
        let (mut app, asked) = with_worker(Saved::default());
        ch(&mut app, ',');
        let all = |s: Status| Assistant::ALL.iter().map(|a| (*a, s.clone())).collect::<Vec<_>>();
        app.settings_outcome(Outcome::Assistants(all(Status::NotConnected)));
        asked.borrow_mut().clear();
        select(&mut app, Item::Assistant(Assistant::Codex));
        key(&mut app, KeyCode::Enter);
        assert_eq!(*asked.borrow(), [Request::Connect(Assistant::Codex)]);
        assert_eq!(app.settings_value(Item::Assistant(Assistant::Codex)).0, "Connecting...");
        key(&mut app, KeyCode::Enter);
        assert_eq!(asked.borrow().len(), 1, "not twice while it works");
        let mut statuses = all(Status::NotConnected);
        statuses[1].1 = Status::Connected;
        app.settings_outcome(Outcome::Changed { assistant: Assistant::Codex, said: Ok("Codex: prestissimo is registered".into()), statuses });
        assert_eq!(app.settings_value(Item::Assistant(Assistant::Codex)), ("Connected".to_string(), Tone::Good));
        assert_eq!(app.status(), Some("Codex: prestissimo is registered"));
        key(&mut app, KeyCode::Enter);
        assert_eq!(asked.borrow().last(), Some(&Request::Disconnect(Assistant::Codex)));
        // A failure says which assistant and why.
        app.settings_outcome(Outcome::Changed { assistant: Assistant::Codex, said: Err("config.toml is not UTF-8".into()), statuses: Vec::new() });
        assert_eq!(app.status(), Some("Codex: config.toml is not UTF-8"));
        // claude.ai is set up in a terminal: Enter copies the command; unlinking is asked first.
        asked.borrow_mut().clear();
        select(&mut app, Item::Assistant(Assistant::ClaudeWeb));
        key(&mut app, KeyCode::Enter);
        assert!(matches!(&asked.borrow()[0], Request::Copy { text, .. } if text == WEB_COMMAND));
        app.settings_outcome(Outcome::Assistants(vec![(Assistant::ClaudeWeb, Status::Connected)]));
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.settings.confirm, Some(Confirm::Unlink(Assistant::ClaudeWeb)));
        ch(&mut app, 'y');
        assert_eq!(asked.borrow().last(), Some(&Request::Disconnect(Assistant::ClaudeWeb)));
    }

    #[test]
    fn sync_now_and_auto_sync_use_the_resync_and_the_timer() {
        let mut app = app();
        let syncs = Rc::new(RefCell::new(0));
        let schedules: Rc<RefCell<Vec<Schedule>>> = Rc::default();
        let (s, t) = (syncs.clone(), schedules.clone());
        app.set_settings_sync(
            move || {
                *s.borrow_mut() += 1;
                true
            },
            move |x| t.borrow_mut().push(x),
            false,
        );
        assert_eq!(*schedules.borrow(), [Schedule { last: None, every: AutoSync::Off }], "told at once");
        select(&mut app, Item::AutoSync);
        key(&mut app, KeyCode::Right);
        assert_eq!(schedules.borrow().last().unwrap().every, AutoSync::Hour);
        select(&mut app, Item::SyncNow);
        key(&mut app, KeyCode::Enter);
        key(&mut app, KeyCode::Enter);
        assert_eq!(*syncs.borrow(), 1, "not again while it syncs");
        assert_eq!(app.settings_value(Item::SyncNow).0, "Syncing...");
        let last = schedules.borrow().last().unwrap().last.unwrap();
        assert!(last.abs_diff(now_unix()) < 5, "the timer counts from the sync's start");
        // A sync that never reported back (it failed offline) holds Sync now back only so long.
        app.settings.sync_started = Some(now_unix() - SYNC_PATIENCE.as_secs() - 1);
        assert_eq!(app.settings_value(Item::SyncNow).1, Tone::Action);
        key(&mut app, KeyCode::Enter);
        assert_eq!(*syncs.borrow(), 2);
        app.library_synced();
        assert!(!app.settings.library.syncing);
        assert_eq!(app.settings_value(Item::SongCount).0, "12");
        // A sync that failed (not signed in, say) says why and frees Sync now at once.
        let (n, inbox) = inbox();
        app.set_inbox(inbox);
        key(&mut app, KeyCode::Enter);
        assert_eq!(*syncs.borrow(), 3);
        assert!(app.settings.library.syncing);
        n.send(Update::SyncFailed("Library sync failed: not signed in to Apple Music (Settings: Sign in again)".into()));
        app.poll_inbox();
        assert!(!app.settings.library.syncing);
        assert!(app.status().unwrap().contains("not signed in"));
        assert_eq!(app.settings_value(Item::SyncNow).1, Tone::Action);
        // Started with a sync at launch: counted from then.
        let mut app = app_with(Saved::default());
        let first: Rc<RefCell<Vec<Schedule>>> = Rc::default();
        let f = first.clone();
        app.set_settings_sync(|| true, move |x| f.borrow_mut().push(x), true);
        assert!(first.borrow()[0].last.is_some());
        // Nothing to ask (the library's background work is gone): it says so, and is not syncing.
        let mut gone = app_with(Saved::default());
        gone.set_settings_sync(|| false, |_| {}, false);
        select(&mut gone, Item::SyncNow);
        key(&mut gone, KeyCode::Enter);
        assert!(!gone.settings.library.syncing);
        assert!(gone.status().unwrap().starts_with("Syncing is not available"), "{:?}", gone.status());
    }

    /// A player Windows started at sign-in for claude.ai (issue #115) may run for days with no
    /// window, and claude.ai's library tools read the library it keeps. With a stale library (and
    /// a saved sign-in) it syncs at launch and by the clock with no window attached. Only Apple's
    /// sign-in window waits, for a window that shows Apple Music's mode, and a sync whose sign-in
    /// Apple refused meanwhile is asked for again then, once.
    #[test]
    fn a_player_started_at_sign_in_syncs_at_launch_and_by_the_clock_with_no_window() {
        let plan = launch_sync(false, true, true);
        assert_eq!(plan, LaunchSync { now: true, deferred: false, sign_in_held: true }, "not held back");
        // As main.rs starts it: a player with no window, nothing deferred, the hold, the timer,
        // and what lets the hold go.
        let mut app = app();
        app.set_headless();
        if plan.deferred {
            app.defer_library_sync(true);
        }
        let hold = crate::signin::Hold::new(plan.sign_in_held);
        let schedules: Rc<RefCell<Vec<Schedule>>> = Rc::default();
        let t = schedules.clone();
        app.set_settings_sync(|| true, move |x| t.borrow_mut().push(x), plan.now);
        let asked_again = Rc::new(RefCell::new(0));
        {
            let (hold, again) = (hold.clone(), asked_again.clone());
            app.on_apple_music_shown(move || {
                if hold.let_go() {
                    *again.borrow_mut() += 1;
                }
            });
        }
        assert!(!app.window, "no window attached");
        assert_eq!(schedules.borrow().len(), 1, "the auto sync timer is told at once, with no window");
        let last = schedules.borrow()[0].last.expect("counted from the sync at launch");
        assert!(last.abs_diff(now_unix()) < 5, "the sync at launch runs now");
        // Apple refuses the sync's sign-in: no sign-in window while nobody shows Apple Music.
        assert!(hold.holds_back());
        app.library_sync_failed();
        // The clock goes on: each sync that ends tells the timer when the next is due.
        app.library_synced();
        assert_eq!(schedules.borrow().len(), 2, "told again by the clock, with no window");
        assert_eq!(*asked_again.borrow(), 0);

        // A window shows Apple Music's mode: the sync refused meanwhile is asked for again, and may
        // open the sign-in window now.
        app.window_attached(None);
        assert_eq!(*asked_again.borrow(), 1);
        assert!(!hold.holds_back());
        app.window_attached(None);
        assert_eq!(*asked_again.borrow(), 1, "once");

        // Any other player syncs at launch when due; a start in a plugin's mode holds it back.
        assert_eq!(launch_sync(false, false, true), LaunchSync { now: true, deferred: false, sign_in_held: false });
        assert_eq!(launch_sync(true, false, true), LaunchSync { now: false, deferred: true, sign_in_held: false });
        assert!(!launch_sync(false, true, false).now, "a library synced within the hour waits for the clock");
    }

    #[test]
    fn signing_out_makes_every_worker_make_its_apple_music_client_afresh() {
        let before = crate::signin::generation();
        // A worker's client, kept from before the sign-out.
        let mut kept: crate::signin::Kept<&str> = crate::signin::Kept::default();
        let (old, stamp) = kept.take_or(|| Ok::<_, ()>("the old account's client")).unwrap();
        kept.keep(old, stamp);
        let mut jobs = FakeJobs { log: Arc::default() };
        assert_eq!(answer(&mut jobs, Request::SignOut), Outcome::SignedOut(Ok("Signed out".into())));
        assert!(crate::signin::generation() > before, "the sign-in changed");
        let (client, _) = kept.take_or(|| Ok::<_, ()>("a fresh client")).unwrap();
        assert_eq!(client, "a fresh client", "the next request reads the token afresh");
    }

    #[test]
    fn keys_that_act_on_the_view_under_settings_do_nothing_there() {
        let mut app = app();
        let requests: Rc<RefCell<Vec<crate::actions::Request>>> = Rc::default();
        let log = requests.clone();
        let (_keep, outcomes) = mpsc::channel();
        app.set_actions(move |r| log.borrow_mut().push(r), outcomes);
        // An Apple Music artist's page with Settings over it: F favourites nobody, and P, S, a,
        // A, x and . do nothing either.
        app.open_page("artist:42");
        ch(&mut app, ',');
        assert!(app.settings_open());
        let queue = app.queue().len();
        for c in ['F', 'P', 'S', 'a', 'A', 'x', '.'] {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), if c.is_ascii_uppercase() { KeyModifiers::SHIFT } else { KeyModifiers::NONE }));
            app.prepare();
        }
        assert!(app.settings_open());
        assert!(requests.borrow().is_empty(), "nothing went to Apple Music: {:?}", requests.borrow());
        assert_eq!(app.queue().len(), queue);
        assert!(!app.actions_open());
        // Back on the page, F is the artist's Favourite again.
        key(&mut app, KeyCode::Esc);
        app.handle_key(KeyEvent::new(KeyCode::Char('F'), KeyModifiers::SHIFT));
        assert!(requests.borrow().iter().any(|r| matches!(r, crate::actions::Request::Rate { .. })), "{:?}", requests.borrow());
    }

    #[test]
    fn auto_sync_is_due_from_the_last_sync_and_the_interval() {
        let h = 3600;
        assert_eq!(due_in(Some(1000), AutoSync::Off, 5000), None, "off: never");
        assert_eq!(due_in(None, AutoSync::Hour, 5000), Some(Duration::ZERO), "never synced: now");
        assert_eq!(due_in(Some(10 * h), AutoSync::Hour, 10 * h + 600), Some(Duration::from_secs(h - 600)));
        assert_eq!(due_in(Some(10 * h), AutoSync::SixHours, 10 * h + 600), Some(Duration::from_secs(6 * h - 600)));
        assert_eq!(due_in(Some(10 * h), AutoSync::Day, 40 * h), Some(Duration::ZERO), "overdue: now");
        assert_eq!(due_in(Some(50 * h), AutoSync::Day, 10 * h), Some(Duration::from_secs(24 * h)), "a clock that went back waits one interval");
        assert_eq!(within(Duration::from_secs(5)), "within a minute");
        assert_eq!(within(Duration::from_secs(3 * h + 100)), "in about 3 hours");
        assert_eq!(ago(30), "just now");
        assert_eq!(ago(61), "1 minute ago");
        assert_eq!(ago(2 * 86_400 + 5), "2 days ago");
        assert_eq!(iso8601_to_unix("2026-12-12T00:00:00Z"), Some(1_797_033_600));
        assert_eq!(iso8601_to_unix("2026-13-12T00:00:00Z"), None);
        assert_eq!(synced_text(Some("2026-12-12T00:00:00Z"), 1_797_033_600 + 7200), "2026-12-12 00:00 UTC (2 hours ago)");
        assert_eq!(synced_text(None, 0), "Never");
        assert_eq!(grouped(50_000), "50,000");
    }

    #[test]
    fn the_auto_sync_timer_sleeps_until_due_then_asks_for_one_sync() {
        static NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(100_000);
        fn clock() -> u64 {
            NOW.load(std::sync::atomic::Ordering::SeqCst)
        }
        let (tx, rx) = mpsc::channel::<()>();
        let tx = Mutex::new(tx);
        let timer = start_auto_sync_with(move || tx.lock().unwrap().send(()).unwrap(), clock);
        let wait = Duration::from_millis(150);
        // Off: nothing.
        timer.send(Schedule { last: Some(0), every: AutoSync::Off }).unwrap();
        assert!(rx.recv_timeout(wait).is_err());
        // Synced just now, every hour: not yet.
        timer.send(Schedule { last: Some(clock()), every: AutoSync::Hour }).unwrap();
        assert!(rx.recv_timeout(wait).is_err());
        // Overdue: one sync at once, then asleep (counted from then) until told again.
        timer.send(Schedule { last: Some(clock() - 7200), every: AutoSync::Hour }).unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert!(rx.recv_timeout(wait).is_err(), "one sync, not a stream of them");
        // The app lets go: the thread ends.
        drop(timer);
    }

    #[test]
    fn the_update_check_reads_githubs_answers() {
        let body = |tag: &str| format!(r#"{{"tag_name": "{tag}", "name": "Prestissimo {tag}", "html_url": "https://example.invalid/r"}}"#);
        assert_eq!(update_verdict(200, &body("v0.3.0"), "0.2.0"), UpdateCheck::Newer("0.3.0".into()));
        assert_eq!(update_verdict(200, &body("v0.2.0"), "0.2.0"), UpdateCheck::Same);
        assert_eq!(update_verdict(200, &body("0.1.9"), "0.2.0"), UpdateCheck::Older("0.1.9".into()));
        assert_eq!(update_verdict(200, &body("v0.10.0"), "0.9.5"), UpdateCheck::Newer("0.10.0".into()), "numbers, not text");
        assert_eq!(update_verdict(200, &body("v0.3.0-beta.1"), "0.3.0"), UpdateCheck::Older("0.3.0-beta.1".into()));
        assert_eq!(update_verdict(200, &body("v1"), "0.9.0"), UpdateCheck::Newer("1".into()));
        // Garbage, in every form: a failure that says so, never a panic or a wrong answer.
        assert!(matches!(update_verdict(200, "not json", "0.2.0"), UpdateCheck::Failed(_)));
        assert!(matches!(update_verdict(200, "{}", "0.2.0"), UpdateCheck::Failed(_)));
        assert!(matches!(update_verdict(200, r#"{"tag_name": 3}"#, "0.2.0"), UpdateCheck::Failed(_)));
        assert!(matches!(update_verdict(200, &body("latest"), "0.2.0"), UpdateCheck::Failed(_)));
        assert!(matches!(update_verdict(200, &body("v1.2.3.4"), "0.2.0"), UpdateCheck::Failed(_)));
        assert!(matches!(update_verdict(500, "", "0.2.0"), UpdateCheck::Failed(m) if m.contains("500")));
        assert!(matches!(update_verdict(403, "rate limited", "0.2.0"), UpdateCheck::Failed(m) if m.contains("try again")));
        assert_eq!(update_verdict(404, "{}", "0.2.0"), UpdateCheck::NoRelease);
        assert_eq!(Version::parse(VERSION).map(|_| ()), Some(()), "this build's own version reads");
    }

    /// A plugin that has no description of its own says, under the page, that a change to the
    /// plugins takes effect once Prestissimo restarts, and how to restart it.
    #[test]
    fn a_plugin_with_no_description_says_how_a_change_takes_effect() {
        assert_eq!(
            Item::Plugin(0).about(),
            "Enter or Space turns it on or off, x removes it; changes take effect once Prestissimo restarts (quit it with q or from its icon, then open it again)"
        );
    }

    #[test]
    fn the_result_of_checking_for_updates_is_said_once_on_the_about_line() {
        let (mut app, asked) = with_worker(Saved::default());
        select(&mut app, Item::CheckUpdates);
        key(&mut app, KeyCode::Enter);
        assert!(asked.borrow().contains(&Request::CheckUpdate));
        app.settings_outcome(Outcome::Update(UpdateCheck::Newer("1.3.0".into())));
        let lines = screen(&app, 80, 30).join("\n");
        assert_eq!(lines.matches("is out").count(), 1, "said once:\n{lines}");
        assert!(lines.contains("Update 1.3.0 available"), "the value is not cut at 80 columns:\n{lines}");
        assert!(app.status().is_none(), "no second copy on the status line: {:?}", app.status());
        // A failure and an older release are said on the about line alone, as sentences.
        app.settings_outcome(Outcome::Update(UpdateCheck::Failed("the server did not answer".into())));
        assert_eq!(app.settings_about(), "Could not check: the server did not answer.");
        assert!(app.status().is_none());
        app.settings_outcome(Outcome::Update(UpdateCheck::Older("0.1.0".into())));
        assert_eq!(app.settings_about(), "The latest release is 0.1.0. This build is newer.");
    }

    #[test]
    fn a_sentence_has_a_capital_and_a_full_stop() {
        assert_eq!(sentence("missing field `api` at line 3"), "Missing field `api` at line 3.");
        assert_eq!(sentence("Already one."), "Already one.");
        assert_eq!(sentence("  what now?  "), "What now?");
        assert_eq!(sentence(""), "");
    }

    /// The label column is as wide as the longest label and two more, and no wider than half the
    /// window (`look::columns`), so at 80 columns the longest label of the page ("Keep playing when
    /// the window closes", 35 cells) is drawn whole and the values start in the middle of the
    /// window at the latest. A label is never cut to give the values more room, so what the values
    /// say has to fit the room they get.
    #[test]
    fn the_label_column_fits_the_longest_label_and_the_values_get_the_rest() {
        let (mut app, _) = with_worker(Saved::default());
        ch(&mut app, ',');
        let lines = screen(&app, 80, 30);
        let labels: Vec<&str> = ROWS.iter().filter_map(|r| if let Row::Item(i) = r { Some(app.settings_label(*i)) } else { None }).collect();
        let widest = labels.iter().copied().max_by_key(|l| l.chars().count()).unwrap();
        let longest = widest.chars().count();
        let (label_x, label_w, value_x) = crate::look::columns(Rect::new(0, 0, 80, 30), longest);
        assert_eq!(label_w as usize, longest + 2, "the label column fits the longest label and two more");
        assert!(value_x <= 80 / 2, "the values start in the middle of the window at the latest: {value_x}");
        assert!(lines.iter().any(|l| l.chars().skip(label_x as usize).collect::<String>().starts_with(widest)), "{widest:?} is drawn whole:\n{}", lines.join("\n"));
        let (label, value) = (app.settings_label(Item::SignedIn).to_owned(), app.settings_value(Item::SignedIn).0);
        let row = lines.iter().find(|l| l.contains(&label)).unwrap_or_else(|| panic!("{}", lines.join("\n")));
        assert!(row.chars().skip(value_x as usize).collect::<String>().starts_with(&value), "{value:?} starts at column {value_x}: {row:?}");
        // What the values get is 80 - value_x - 1 cells. The update check that finds this build
        // newer than the release is the longest value a page in its usual state shows, and it
        // fits (it was cut at 80 columns when it read "Up to date (newer than the latest release)").
        app.settings_outcome(Outcome::Update(UpdateCheck::Older("0.1.0".into())));
        let said = app.settings_value(Item::CheckUpdates).0;
        let room = 80 - value_x as usize - 1;
        assert!(said.chars().count() <= room, "{said:?} fits in the {room} cells the values get");
    }

    #[test]
    fn about_checks_for_updates_once_by_itself_and_again_when_asked() {
        let (mut app, asked) = with_worker(Saved::default());
        select(&mut app, Item::OpenOn);
        assert!(!asked.borrow().contains(&Request::CheckUpdate), "not before About");
        key(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), Some(Item::CheckUpdates));
        assert_eq!(asked.borrow().iter().filter(|r| **r == Request::CheckUpdate).count(), 1, "reaching About checks");
        app.settings_outcome(Outcome::Update(UpdateCheck::Same));
        assert_eq!(app.status(), None, "a check nobody asked for stays off the status line");
        assert_eq!(app.settings_value(Item::CheckUpdates), ("Up to date".to_string(), Tone::Good));
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Up);
        assert_eq!(asked.borrow().iter().filter(|r| **r == Request::CheckUpdate).count(), 1, "once");
        key(&mut app, KeyCode::Enter);
        assert_eq!(asked.borrow().iter().filter(|r| **r == Request::CheckUpdate).count(), 2, "Enter checks again");
        app.settings_outcome(Outcome::Update(UpdateCheck::Newer("0.3.0".into())));
        assert_eq!(app.status(), None, "said once, on the about line");
        assert_eq!(app.settings_value(Item::CheckUpdates).0, "Update 0.3.0 available");
        select(&mut app, Item::CheckUpdates);
        assert_eq!(app.settings_about(), "Version 0.3.0 is out. Copy the update command and run it in PowerShell.");
        select(&mut app, Item::CopyUpdateCommand);
        key(&mut app, KeyCode::Enter);
        assert!(matches!(asked.borrow().last(), Some(Request::Copy { text, .. }) if text == UPDATE_COMMAND));
        select(&mut app, Item::Help);
        key(&mut app, KeyCode::Enter);
        assert!(matches!(asked.borrow().last(), Some(Request::Open { target, .. }) if target == HELP_URL));
        select(&mut app, Item::SoundSettings);
        key(&mut app, KeyCode::Enter);
        assert!(matches!(asked.borrow().last(), Some(Request::Open { target, .. }) if target == SOUND_SETTINGS));
    }

    // ---- the audio output ----

    fn headphones() -> Vec<OutputDevice> {
        vec![
            OutputDevice { id: "{a}".into(), name: "Speakers (Realtek)".into(), default: true },
            OutputDevice { id: "{b}".into(), name: "Headphones (USB)".into(), default: false },
        ]
    }

    fn state_file(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("prestissimo-output-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("state.json")
    }

    /// Settings > Playback lists the outputs Windows has, "System default" first, and says which
    /// is in use. They are asked of the worker when Settings opens, never of Windows here.
    #[test]
    fn playback_lists_the_outputs_with_system_default_first() {
        let (mut app, asked) = with_worker(Saved::default());
        ch(&mut app, ',');
        assert!(asked.borrow().contains(&Request::Outputs), "asked of the worker, off this thread");
        let before = screen(&app, 120, 50).join("\n");
        assert!(before.contains("System default") && !before.contains("Headphones"), "{before}");
        app.settings_outcome(Outcome::Outputs(Ok(headphones())));
        let rows: Vec<Item> = app.settings.rows.iter().filter_map(|r| if let Row::Item(i @ Item::Output(_)) = r { Some(*i) } else { None }).collect();
        assert_eq!(rows, [Item::Output(0), Item::Output(1), Item::Output(2)]);
        let text = screen(&app, 120, 50).join("\n");
        let order = ["System default", "Speakers (Realtek)", "Headphones (USB)"].map(|n| text.find(n).unwrap_or_else(|| panic!("{n}\n{text}")));
        assert!(order[0] < order[1] && order[1] < order[2], "{text}");
        assert_eq!(app.settings_value(Item::Output(0)), ("In use".to_string(), Tone::Good));
        assert_eq!(app.settings_value(Item::Output(2)).0, "");
        assert_eq!(app.settings_label(Item::Output(2)), "Headphones (USB)");
        // A list that could not be read leaves what was known.
        app.settings_outcome(Outcome::Outputs(Err("no".into())));
        assert_eq!(app.settings.rows.iter().filter(|r| matches!(r, Row::Item(Item::Output(_)))).count(), 3);
    }

    /// The choice goes to the engine at once and is remembered. The engine moves the song playing
    /// there itself, from where it was and with no new preparation: the app sends it nothing but the
    /// output.
    #[test]
    fn choosing_an_output_applies_to_apple_music_at_once_and_is_remembered() {
        let path = state_file("choose");
        let (mut app, _asked) = with_worker(Saved { view: View::Songs, ..Saved::default() });
        app.set_output_state(path.clone());
        assert!(app.engine_mut().take_sent().iter().all(|c| !matches!(c, Command::SetOutput { .. })), "the system default is what everything starts on");
        app.settings_outcome(Outcome::Outputs(Ok(headphones())));
        // Something playing at 42 s.
        key(&mut app, KeyCode::Enter);
        let id = app.current_id().unwrap().to_owned();
        app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id.clone(), position: 42.0, duration: 200.0, first_audio_ms: None });
        app.engine_mut().take_sent();

        ch(&mut app, ',');
        let at = app.settings.rows.iter().position(|r| *r == Row::Item(Item::Output(2))).unwrap();
        app.settings.cursor.selected = at;
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: Some("{b}".into()) }], "no Play: the engine moves the song itself");
        assert_eq!((app.player.state, app.current_id()), (PlayState::Playing, Some(id.as_str())), "it plays on");
        assert_eq!(app.status(), Some("Playing on Headphones (USB)"));
        assert_eq!(app.settings_value(Item::Output(2)), ("In use".to_string(), Tone::Good));
        assert_eq!(app.settings_value(Item::Output(0)).0, "");
        assert_eq!(crate::state::load_output(&path).map(|c| c.id), Some("{b}".to_string()), "remembered");

        // Back to the system default.
        app.settings.cursor.selected = app.settings.rows.iter().position(|r| *r == Row::Item(Item::Output(0))).unwrap();
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: None }]);
        assert_eq!(crate::state::load_output(&path), None);
        assert_eq!(app.status(), Some("Playing on the system default output"));
        // Choosing what is in use again does nothing.
        key(&mut app, KeyCode::Enter);
        assert!(app.engine_mut().take_sent().is_empty());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The choice outlives the run, and an output that is gone by the next one falls back to the
    /// system default with a word, and is used again when it is back.
    #[test]
    fn an_output_that_goes_away_falls_back_to_the_default_with_a_note() {
        let path = state_file("gone");
        crate::state::save_output(&path, Some(&crate::output::Choice { id: "{b}".into(), name: "Headphones (USB)".into() })).unwrap();
        let (mut app, asked) = with_worker(Saved::default());
        app.engine_mut().take_sent();
        app.set_output_state(path.clone());
        assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: Some("{b}".into()) }], "applied as the player starts");
        assert!(asked.borrow().contains(&Request::Outputs));
        app.settings_outcome(Outcome::Outputs(Ok(headphones())));
        assert!(app.status().is_none(), "still there: nothing to say");
        // Unplugged since: the next look finds it gone.
        app.settings_outcome(Outcome::Outputs(Ok(headphones()[..1].to_vec())));
        assert_eq!(app.status(), Some("Headphones (USB) is not available: Prestissimo plays on the system default output."));
        assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: None }]);
        assert_eq!(crate::state::load_output(&path).map(|c| c.id), Some("{b}".to_string()), "the choice is kept");
        assert_eq!(app.settings_value(Item::Output(0)).0, "In use");
        assert_eq!(app.settings_value(Item::SoundOutput).1, Tone::Warn, "shown as not available");
        // Said once.
        app.set_status("later");
        app.settings_outcome(Outcome::Outputs(Ok(headphones()[..1].to_vec())));
        assert_eq!(app.status(), Some("later"));
        assert!(app.engine_mut().take_sent().is_empty());

        // Playing again looks at the outputs (not within the last 30 s), as one is missing.
        asked.borrow_mut().clear();
        app.send(Command::Resume);
        assert!(asked.borrow().is_empty(), "asked a moment ago");
        app.outputs_asked = Some(Instant::now() - OUTPUTS_FRESH);
        app.send(Command::Resume);
        assert_eq!(*asked.borrow(), [Request::Outputs]);
        app.engine_mut().take_sent();

        // Switched on a minute later: everything plays on it again, and the choice was never lost.
        app.settings_outcome(Outcome::Outputs(Ok(headphones())));
        assert_eq!(app.status(), Some("Headphones (USB) is available again: Prestissimo plays on it."));
        assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: Some("{b}".into()) }]);
        assert_eq!(app.settings_value(Item::Output(2)), ("In use".to_string(), Tone::Good));
        assert_eq!(app.settings_value(Item::Output(0)).0, "");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// An engine link that plays on the chosen output already (a player that took a song over told
    /// it before the song was prepared) is not told it again as the player reads Settings: the
    /// engine would build that song again. A link that plays on another output is told.
    #[test]
    fn an_engine_link_told_the_output_already_is_not_told_again() {
        use crate::engine::EngineLink;
        struct Told {
            inner: RecordingEngine,
            output: Option<String>,
        }
        impl EngineLink for Told {
            fn send(&mut self, cmd: Command) -> anyhow::Result<()> {
                if let Command::SetOutput { device } = &cmd {
                    self.output = device.clone();
                }
                self.inner.send(cmd)
            }
            fn try_recv(&mut self) -> Option<prestissimo_protocol::Event> {
                self.inner.try_recv()
            }
            fn has_output(&self, device: Option<&str>) -> bool {
                self.output.as_deref() == device
            }
        }
        let path = state_file("told");
        crate::state::save_output(&path, Some(&crate::output::Choice { id: "{b}".into(), name: "Headphones (USB)".into() })).unwrap();
        for (told, sent) in [(Some("{b}"), false), (Some("{a}"), true), (None, true)] {
            let link = Told { inner: RecordingEngine::default(), output: told.map(str::to_owned) };
            let mut app = App::new(FakeCatalog::new((0..12).map(|i| song(i, false)).collect()), link, Saved::default());
            app.engine_mut().inner.take_sent();
            app.set_output_state(path.clone());
            let outputs: Vec<Command> = app.engine_mut().inner.take_sent().into_iter().filter(|c| matches!(c, Command::SetOutput { .. })).collect();
            let want = if sent { vec![Command::SetOutput { device: Some("{b}".into()) }] } else { Vec::new() };
            assert_eq!(outputs, want, "a link told {told:?}");
            assert!(app.engine().has_output(Some("{b}")), "a link told {told:?} plays on the choice");
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Choosing the system default while the chosen output is missing forgets the choice, but a
    /// song already playing on the default goes on: it is not started again.
    #[test]
    fn forgetting_a_missing_output_does_not_start_the_song_again() {
        let path = state_file("forget");
        crate::state::save_output(&path, Some(&crate::output::Choice { id: "{b}".into(), name: "Headphones (USB)".into() })).unwrap();
        let (mut app, _asked) = with_worker(Saved { view: View::Songs, ..Saved::default() });
        app.set_output_state(path.clone());
        app.settings_outcome(Outcome::Outputs(Ok(headphones()[..1].to_vec())));
        key(&mut app, KeyCode::Enter);
        let id = app.current_id().unwrap().to_owned();
        app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id, position: 42.0, duration: 200.0, first_audio_ms: None });
        app.engine_mut().take_sent();

        ch(&mut app, ',');
        app.settings.cursor.selected = app.settings.rows.iter().position(|r| *r == Row::Item(Item::Output(0))).unwrap();
        key(&mut app, KeyCode::Enter);
        let sent = app.engine_mut().take_sent();
        assert!(sent.iter().all(|c| !matches!(c, Command::Play { .. })), "the song went on: {sent:?}");
        assert_eq!(crate::state::load_output(&path), None, "the choice is forgotten");
        assert_eq!(app.status(), Some("Playing on the system default output"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// No output at all, or a failed look, never asks Windows from the UI thread: it asks the
    /// worker, at most once in a while.
    #[test]
    fn the_player_looks_at_the_outputs_when_playback_meets_none_but_not_often() {
        let (mut app, asked) = with_worker(Saved::default());
        app.set_output_state(state_file("look"));
        assert_eq!(*asked.borrow(), [Request::Outputs], "at the start");
        asked.borrow_mut().clear();
        app.outputs_asked = Some(Instant::now() - OUTPUTS_FRESH);
        app.on_engine_event(prestissimo_protocol::Event::NoOutputDevice);
        assert_eq!(*asked.borrow(), [Request::Outputs]);
        app.on_engine_event(prestissimo_protocol::Event::NoOutputDevice);
        assert_eq!(asked.borrow().len(), 1, "not again within {OUTPUTS_FRESH:?}");
    }

    /// Settings' slow jobs never hold the outputs up: the worker hands an ask for them to their own
    /// thread, and every other request to the settings worker, which may be busy for seconds (here
    /// it never answers at all).
    #[test]
    fn the_outputs_are_listed_on_their_own_thread_never_behind_settings_jobs() {
        let (settings, requests) = mpsc::channel();
        let (posted, posts) = mpsc::channel();
        let watch = crate::output::Watch::start_with(
            |_| Ok(()),
            || Ok(headphones()),
            move |list, windows| {
                let _ = posted.send((list, windows));
            },
            |_| {},
        );
        let worker = Worker::new(settings, watch);
        worker.send(Request::CheckUpdate);
        worker.send(Request::Outputs);
        assert_eq!(posts.recv_timeout(Duration::from_secs(5)).expect("listed"), (Ok(headphones()), false));
        assert_eq!(requests.try_iter().collect::<Vec<_>>(), [Request::CheckUpdate], "the rest goes to the settings worker");
    }

    /// The chosen output pulled out mid-song and plugged back in, with no window attached, end to
    /// end from Windows' word (Windows and its lists stood in for): the outputs' thread lists them
    /// on each word and the list reaches the app through the inbox. Pulled out, the engine is told
    /// the system default and nothing more: Windows moves the song there by itself, and the engine
    /// builds what it had ahead there. Plugged back in, the engine is told the chosen output and
    /// nothing more: it moves the song there itself, from where it is then (now, not at the next
    /// song), with no new preparation. Each move is a line for headless.log, by the output's name.
    #[test]
    fn a_chosen_output_that_goes_and_comes_back_mid_song_takes_the_song_with_it() {
        type Word = Box<dyn Fn() + Send + Sync>;
        let path = state_file("mid-song");
        crate::state::save_output(&path, Some(&crate::output::Choice { id: "{b}".into(), name: "Headphones (USB)".into() })).unwrap();
        let mut app = app_with(Saved { view: View::Songs, ..Saved::default() });
        let (n, inbox) = inbox();
        app.set_inbox(inbox);
        let logged: Rc<RefCell<Vec<String>>> = Rc::default();
        let log = logged.clone();
        app.set_log(move |line| log.borrow_mut().push(line.to_owned()));
        let listed = std::sync::Arc::new(std::sync::Mutex::new(headphones()));
        let word: std::sync::Arc<std::sync::Mutex<Option<Word>>> = std::sync::Arc::default();
        let (registered, lists) = (word.clone(), listed.clone());
        let watch = crate::output::Watch::start_with(
            move |said| {
                *registered.lock().unwrap() = Some(said);
                Ok(())
            },
            move || Ok(lists.lock().unwrap().clone()),
            move |list, _windows| n.send(Update::Settings(Outcome::Outputs(list))),
            |_| {},
        );
        let worker = Worker::new(mpsc::channel().0, watch);
        app.set_settings_worker(move |request| worker.send(request));
        // Takes the list the outputs' thread posts next.
        let take_list = |app: &mut TestApp| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while app.inbox_ref().is_some_and(|i| i.queued() == 0) {
                assert!(Instant::now() < deadline, "no list came");
                std::thread::sleep(Duration::from_millis(1));
            }
            app.poll_inbox();
        };
        let windows_says = |app: &mut TestApp, devices: Vec<OutputDevice>| {
            *listed.lock().unwrap() = devices;
            (word.lock().unwrap().as_ref().expect("registered"))();
            take_list(app);
        };
        app.set_output_state(path.clone());
        take_list(&mut app);
        // A song plays on the headphones, 42 s in.
        key(&mut app, KeyCode::Enter);
        let id = app.current_id().unwrap().to_owned();
        app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id.clone(), position: 42.0, duration: 200.0, first_audio_ms: None });
        app.engine_mut().take_sent();
        assert!(logged.borrow().is_empty());

        // Pulled out: the list Windows' word brings has no headphones.
        windows_says(&mut app, headphones()[..1].to_vec());
        assert_eq!(app.status(), Some("Headphones (USB) is not available: Prestissimo plays on the system default output."));
        assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: None }], "no Play: the song plays on");
        assert_eq!(app.player.state, PlayState::Playing);
        assert_eq!(crate::state::load_output(&path).map(|c| c.id), Some("{b}".to_string()), "the choice is kept");
        assert_eq!(*logged.borrow(), ["Headphones (USB) is not listed: Apple Music's song moves to the system default output"]);

        // It plays on the default, and at 50 s the headphones are plugged back in.
        app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id.clone(), position: 50.0, duration: 200.0, first_audio_ms: None });
        app.engine_mut().take_sent();
        windows_says(&mut app, headphones());
        assert_eq!(app.status(), Some("Headphones (USB) is available again: Prestissimo plays on it."));
        assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: Some("{b}".into()) }], "the engine moves the song itself");
        assert_eq!((app.player.state, app.current_id()), (PlayState::Playing, Some(id.as_str())));
        assert_eq!(app.settings_value(Item::Output(2)), ("In use".to_string(), Tone::Good));
        assert_eq!(logged.borrow().last().map(String::as_str), Some("Headphones (USB) is listed again: Apple Music's song moves to it"));
        // Windows' word that changes nothing for the choice moves nothing, and says nothing.
        windows_says(&mut app, headphones());
        assert!(app.engine_mut().take_sent().is_empty());
        assert_eq!(logged.borrow().len(), 2);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// A player whose engine link was not told the output as it started (any link but the one
    /// `main.rs` makes) may have a song playing on the default already when the choice is first
    /// read: the engine is told the choice, and moves the song there itself, from its place, as when
    /// the output comes back. A link told it already (see
    /// [`an_engine_link_told_the_output_already_is_not_told_again`]) is told nothing.
    #[test]
    fn a_song_playing_when_the_choice_is_first_read_moves_to_it() {
        let path = state_file("first-read");
        crate::state::save_output(&path, Some(&crate::output::Choice { id: "{b}".into(), name: "Headphones (USB)".into() })).unwrap();
        let (mut app, _asked) = with_worker(Saved { view: View::Songs, ..Saved::default() });
        key(&mut app, KeyCode::Enter);
        let id = app.current_id().unwrap().to_owned();
        app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id.clone(), position: 42.0, duration: 200.0, first_audio_ms: None });
        app.engine_mut().take_sent();
        app.set_output_state(path.clone());
        assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: Some("{b}".into()) }]);
        assert_eq!((app.player.state, app.current_id()), (PlayState::Playing, Some(id.as_str())));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// A song plays, or loads, as its output goes or comes back, and as the first list comes after
    /// the player started with the chosen output already missing (the engine told the saved output
    /// built the song on the default meanwhile, by its own look): the engine is told the output and
    /// nothing more, never a Play that would prepare the song again. Before, each was a Play at its
    /// place, and seconds of silence.
    #[test]
    fn a_song_that_plays_or_loads_is_never_started_again_for_its_output() {
        for state in [PlayState::Playing, PlayState::Loading] {
            let path = state_file("never-again");
            crate::state::save_output(&path, Some(&crate::output::Choice { id: "{b}".into(), name: "Headphones (USB)".into() })).unwrap();
            let (mut app, _asked) = with_worker(Saved { view: View::Songs, ..Saved::default() });
            app.set_output_state(path.clone());
            key(&mut app, KeyCode::Enter);
            let id = app.current_id().unwrap().to_owned();
            if state == PlayState::Playing {
                app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id.clone(), position: 42.0, duration: 200.0, first_audio_ms: None });
            }
            assert_eq!(app.player.state, state);
            app.engine_mut().take_sent();
            // The first list: the chosen output is not there.
            app.settings_outcome(Outcome::Outputs(Ok(headphones()[..1].to_vec())));
            assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: None }], "{state:?}");
            // Back.
            app.settings_outcome(Outcome::Outputs(Ok(headphones())));
            assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: Some("{b}".into()) }], "{state:?}");
            assert_eq!((app.player.state, app.current_id()), (state, Some(id.as_str())));
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    /// A song paused (the engine holds its pipeline) as its output goes or comes back stays held:
    /// the engine builds it again paused at its place on the new output, so Space is a Resume, warm,
    /// there. Before, the player let the engine's pipeline go, and Space prepared the song again.
    #[test]
    fn a_paused_song_stays_held_as_its_output_goes_and_comes_back_so_space_resumes() {
        let path = state_file("paused");
        crate::state::save_output(&path, Some(&crate::output::Choice { id: "{b}".into(), name: "Headphones (USB)".into() })).unwrap();
        let (mut app, _asked) = with_worker(Saved { view: View::Songs, ..Saved::default() });
        app.set_output_state(path.clone());
        app.settings_outcome(Outcome::Outputs(Ok(headphones())));
        key(&mut app, KeyCode::Enter);
        let id = app.current_id().unwrap().to_owned();
        app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id.clone(), position: 42.0, duration: 200.0, first_audio_ms: None });
        ch(&mut app, ' ');
        app.on_engine_event(prestissimo_protocol::Event::Paused { catalog_id: id.clone(), position: 42.0 });
        app.engine_mut().take_sent();
        for (list, output) in [(headphones()[..1].to_vec(), None), (headphones(), Some("{b}".to_string()))] {
            app.settings_outcome(Outcome::Outputs(Ok(list)));
            assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: output.clone() }], "no Stop, no Play: {output:?}");
            assert_eq!((app.player.state, app.player.hold), (PlayState::Paused, Hold::Held), "{output:?}");
        }
        ch(&mut app, ' ');
        assert_eq!(app.engine_mut().take_sent(), [Command::Resume], "a warm resume");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The engine builds a song whose pipeline lost its output again by itself, and says nothing.
    /// When it could not, the app hears the failure, and the list that follows says the chosen output
    /// went (or came back): the song plays again from its place on the output there is, as it always
    /// did. A list with no failure waiting plays nothing again.
    #[test]
    fn a_song_whose_pipeline_failed_as_its_output_went_plays_again_from_its_place() {
        let path = state_file("failed");
        crate::state::save_output(&path, Some(&crate::output::Choice { id: "{b}".into(), name: "Headphones (USB)".into() })).unwrap();
        let (mut app, asked) = with_worker(Saved { view: View::Songs, ..Saved::default() });
        app.set_output_state(path.clone());
        app.settings_outcome(Outcome::Outputs(Ok(headphones())));
        key(&mut app, KeyCode::Enter);
        let id = app.current_id().unwrap().to_owned();
        app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id.clone(), position: 42.0, duration: 200.0, first_audio_ms: None });
        app.engine_mut().take_sent();
        asked.borrow_mut().clear();
        app.outputs_asked = Some(Instant::now() - OUTPUTS_FRESH);
        app.on_engine_event(prestissimo_protocol::Event::Error { catalog_id: Some(id.clone()), message: "The speakers or headphones were disconnected.".into(), fatal: false });
        assert_eq!(*asked.borrow(), [Request::Outputs], "the outputs are looked at");
        app.settings_outcome(Outcome::Outputs(Ok(headphones()[..1].to_vec())));
        assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: None }, Command::Play { catalog_id: id.clone(), position: Some(42.0) }]);
        // It plays; the output comes back with no failure waiting: the engine moves it.
        app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id.clone(), position: 43.0, duration: 200.0, first_audio_ms: None });
        app.settings_outcome(Outcome::Outputs(Ok(headphones())));
        assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: Some("{b}".into()) }]);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The chosen output pulled out mid-song: the list says so first (the engine is told the system
    /// default, and Windows moves the song there), and then the song's pipeline fails for want of
    /// that output after all, and the engine cannot build it again from what it held (a live
    /// station, or a build that failed). The engine joins it again on the default at its place by
    /// itself, and the app hears it load and play, with no error: it sends nothing of its own, no
    /// failure waits, and playback is never said to have stopped. Before, the engine told the app of
    /// the failure, and the list that followed said nothing new, so nothing played it again.
    #[test]
    fn a_song_the_engine_joins_again_after_the_list_said_its_output_went_plays_on_with_nothing_sent() {
        let path = state_file("joined");
        crate::state::save_output(&path, Some(&crate::output::Choice { id: "{b}".into(), name: "Headphones (USB)".into() })).unwrap();
        let (mut app, _asked) = with_worker(Saved { view: View::Songs, ..Saved::default() });
        app.set_output_state(path.clone());
        app.settings_outcome(Outcome::Outputs(Ok(headphones())));
        key(&mut app, KeyCode::Enter);
        let id = app.current_id().unwrap().to_owned();
        app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id.clone(), position: 42.0, duration: 200.0, first_audio_ms: None });
        app.engine_mut().take_sent();
        app.settings_outcome(Outcome::Outputs(Ok(headphones()[..1].to_vec())));
        assert_eq!(app.engine_mut().take_sent(), [Command::SetOutput { device: None }]);
        // The engine joins the song again on the default: it loads, and plays from its place.
        app.on_engine_event(prestissimo_protocol::Event::Loading { catalog_id: id.clone() });
        assert_eq!(app.player.state, PlayState::Loading);
        app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id.clone(), position: 42.0, duration: 200.0, first_audio_ms: Some(900) });
        assert!(app.engine_mut().take_sent().is_empty(), "the engine did it: nothing sent");
        assert_eq!((app.player.state, app.player.hold, app.player.report_due, app.current_id()), (PlayState::Playing, Hold::Held, None, Some(id.as_str())));
        // The list Windows' word brings next changes nothing, and the song plays on.
        app.settings_outcome(Outcome::Outputs(Ok(headphones()[..1].to_vec())));
        assert!(app.engine_mut().take_sent().is_empty());
        app.on_tick(Instant::now() + crate::app::ERROR_GRACE * 2);
        assert_eq!(app.player.state, PlayState::Playing, "playback was never said to have stopped");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The engine reports an unplugged output as a plain error when another remains.
    #[test]
    fn the_player_looks_at_the_outputs_when_a_song_fails_too() {
        let (mut app, asked) = with_worker(Saved::default());
        app.set_output_state(state_file("look-error"));
        asked.borrow_mut().clear();
        app.outputs_asked = Some(Instant::now() - OUTPUTS_FRESH);
        let error = prestissimo_protocol::Event::Error { catalog_id: None, message: "The speakers or headphones were disconnected.".into(), fatal: false };
        app.on_engine_event(error.clone());
        assert_eq!(*asked.borrow(), [Request::Outputs]);
        app.on_engine_event(error);
        assert_eq!(asked.borrow().len(), 1, "not again within {OUTPUTS_FRESH:?}");
    }

    #[test]
    fn the_worker_lists_the_outputs_through_the_jobs() {
        struct Two;
        impl Jobs for Two {
            fn account(&mut self) -> (bool, Option<Result<(String, String), String>>) {
                (false, None)
            }
            fn assistants(&mut self) -> Vec<(Assistant, Status)> {
                Vec::new()
            }
            fn connect(&mut self, _: Assistant) -> Result<String, String> {
                Err(String::new())
            }
            fn disconnect(&mut self, _: Assistant) -> Result<String, String> {
                Err(String::new())
            }
            fn sign_out(&mut self) -> Result<String, String> {
                Err(String::new())
            }
            fn latest_release(&mut self) -> Result<(u16, String), String> {
                Err(String::new())
            }
            fn copy(&mut self, _: &str) -> crate::clipboard::Outcome {
                crate::clipboard::Outcome::Copied
            }
            fn open(&mut self, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn plugin_index(&mut self, _: bool) -> Result<Fetched, String> {
                Err(String::new())
            }
            fn install_plugin(&mut self, _: &str) -> Result<String, String> {
                Err(String::new())
            }
            fn update_plugin(&mut self, _: &str) -> Result<String, String> {
                Err(String::new())
            }
            fn remove_plugin(&mut self, _: &str) -> Result<String, String> {
                Err(String::new())
            }
            fn plugins_found(&mut self) -> Vec<Found> {
                Vec::new()
            }
            fn outputs(&mut self) -> Result<Vec<OutputDevice>, String> {
                Ok(headphones())
            }
        }
        assert_eq!(answer(&mut Two, Request::Outputs), Outcome::Outputs(Ok(headphones())));
        // The default job says they are not listed, and nothing is dropped from the choice.
        let mut fake = FakeJobs { log: Arc::default() };
        assert!(matches!(answer(&mut fake, Request::Outputs), Outcome::Outputs(Err(_))));
    }

    #[test]
    fn the_keys_overlay_opens_from_anywhere_scrolls_and_closes() {
        let mut app = app();
        app.resize(120, 20); // 13 list rows: the keys need scrolling
        ch(&mut app, '?');
        assert!(app.keys_open());
        let text = screen(&app, 120, 20).join("\n");
        assert!(text.contains("Keys") && text.contains("Anywhere") && text.contains("pause or play"), "{text}");
        key(&mut app, KeyCode::End);
        let end = app.settings.keys.unwrap();
        assert_eq!(end, app.settings.keys_max.get(), "the last start the box allows");
        let text = screen(&app, 120, 20).join("\n");
        assert!(text.contains("work too, also while a game has focus"), "the last line shows at the end: {text}");
        key(&mut app, KeyCode::Down);
        assert_eq!(app.settings.keys, Some(end), "never past the end");
        key(&mut app, KeyCode::PageUp);
        key(&mut app, KeyCode::Home);
        assert_eq!(app.settings.keys, Some(0));
        // It takes every key: q closes it rather than quitting.
        ch(&mut app, 'q');
        assert!(!app.keys_open() && !app.should_quit());
        // While typing, ? is text and Alt+? shows the keys.
        ch(&mut app, '/');
        ch(&mut app, '?');
        assert_eq!(app.search_query(), "?");
        alt(&mut app, '?');
        assert!(app.keys_open());
        key(&mut app, KeyCode::Esc);
        assert!(!app.keys_open() && app.search_focused(), "the box keeps the focus");
        key(&mut app, KeyCode::Esc);
        // From Settings, the Keys item opens it too.
        select(&mut app, Item::Keys);
        key(&mut app, KeyCode::Enter);
        assert!(app.keys_open());
        // Every key the README names is listed.
        let listed: String = KEYS.iter().map(|(k, w)| format!("{k} {w}\n")).collect();
        for k in ["/", "Space", "n  p", "+  -", "a  A", "P  S", "F", "r", "o", "l", ".", "m", "b", "Tab", ",", "?", "x  Delete"] {
            assert!(KEYS.iter().any(|(key, _)| *key == k), "{k} is listed:\n{listed}");
        }
        // The search box's keys say what the README says: Tab leaves the box (a pasted one is a
        // space), Enter acts on the row and leaves it.
        let readme = include_str!("../../../README.md").split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(readme.contains("in the search box `Tab` leaves the box"), "the README's Tab");
        assert!(readme.contains("a Tab inside pasted text stays a space"), "the README's pasted Tab");
        let in_box = |k: &str| {
            let from = KEYS.iter().position(|(key, what)| key.is_empty() && *what == "The search box").expect("the search box's keys");
            KEYS[from + 1..].iter().take_while(|(key, _)| !key.is_empty()).find(|(key, _)| key.split("  ").any(|x| x == k)).map(|(_, w)| *w)
        };
        assert!(in_box("Tab").is_some_and(|w| w.contains("leave the box") && w.contains("pasted Tab stays a space")), "{listed}");
        assert!(in_box("Shift+Tab").is_some_and(|w| w.contains("leave the box")), "{listed}");
        assert!(KEYS.iter().any(|(k, w)| *k == "Enter" && w.contains("leave the box")), "{listed}");
        assert!(KEYS.iter().all(|(_, w)| *w != "a space"), "Tab is no longer a space: {listed}");
    }

    #[test]
    fn the_sidebar_opens_settings_and_marks_it() {
        let mut app = app();
        assert!(app.sidebar_shown());
        key(&mut app, KeyCode::Tab);
        while app.sidebar.entry(app.sidebar.cursor.selected) != Some(crate::sidebar::Entry::Settings) {
            key(&mut app, KeyCode::Down);
        }
        assert_eq!(app.sidebar.entry(app.sidebar.cursor.selected), Some(crate::sidebar::Entry::Settings));
        key(&mut app, KeyCode::Enter);
        assert!(app.settings_open() && !app.sidebar.focused);
        assert_eq!(app.sidebar_current(), app.sidebar.settings_row(), "the sidebar marks Settings");
        // From the sidebar, another place leaves Settings.
        key(&mut app, KeyCode::Tab);
        key(&mut app, KeyCode::Home);
        key(&mut app, KeyCode::Enter);
        assert!(!app.settings_open());
        assert_eq!(app.view(), View::Home);
    }

    #[test]
    fn settings_draws_at_100_and_80_columns() {
        for (w, sidebar) in [(100u16, true), (80, false)] {
            let (mut app, _) = with_worker(Saved::default());
            app.resize(w, 50);
            ch(&mut app, ',');
            app.settings_outcome(Outcome::Account { signed_in: true, storefront: Some(Ok(("au".into(), "Australia".into()))) });
            app.settings.library.last_synced = Some("2026-12-12T00:00:00Z".into());
            let lines = screen(&app, w, 50);
            let text = lines.join("\n");
            for want in ["Settings", "Account", "Signed in", "AU · Australia", "Playback", "Hide songs", "System default", "Library", "2026-12-12 00:00 UTC", "AI assistants", "Claude Code", "claude.ai", "Interface", "Open on", "About and help", VERSION] {
                assert!(text.contains(want), "{want} at {w} columns:\n{text}");
            }
            // The sidebar shows only at 100 columns, with Settings at its bottom.
            assert_eq!(lines.iter().any(|l| l.starts_with("  Home")), sidebar, "{text}");
            assert_eq!(lines.iter().any(|l| l.starts_with("  Settings")), sidebar, "{text}");
            // The selected item is marked, the help bar says Settings' keys, nothing runs over.
            assert!(lines.iter().any(|l| l.contains("› Sign in again")), "{text}");
            assert!(text.contains("esc back"), "{text}");
            for l in &lines {
                assert_eq!(l.chars().count(), w as usize);
            }
            // The last items are reached by scrolling, and the line under the page explains.
            key(&mut app, KeyCode::End);
            let text = screen(&app, w, 50).join("\n");
            assert!(text.contains("Help") && text.contains("Opens Prestissimo's README in your browser"), "{text}");
        }
        // A short window still draws, scrolled to the selection.
        let mut app = app();
        app.resize(80, 12);
        select(&mut app, Item::HideSongs);
        let text = screen(&app, 80, 12).join("\n");
        assert!(text.contains("Hide songs"), "{text}");
        assert!(text.contains("‹ Off ›"), "the choice shows with its arrows while selected:\n{text}");
    }

    #[test]
    fn hide_songs_cycles_through_the_three_choices_and_says_what_each_does() {
        let mut app = app();
        assert_eq!(app.settings_value(Item::HideSongs), ("Off".to_string(), Tone::Choice));
        select(&mut app, Item::HideSongs);
        // Enter and Right go forward, Left back, round: show all, explicit, clean versions.
        key(&mut app, KeyCode::Enter);
        assert_eq!((app.settings.hide, app.settings_value(Item::HideSongs).0.as_str()), (Hide::Explicit, "Explicit songs"));
        assert!(app.status().is_some_and(|s| s.starts_with("Explicit songs are hidden")), "{:?}", app.status());
        key(&mut app, KeyCode::Right);
        assert_eq!((app.settings.hide, app.settings_value(Item::HideSongs).0.as_str()), (Hide::Clean, "Clean versions"));
        assert!(app.status().is_some_and(|s| s.starts_with("Clean versions are hidden") && s.contains("originals")), "{:?}", app.status());
        key(&mut app, KeyCode::Char(' '));
        assert_eq!(app.settings.hide, Hide::Off, "round to the start");
        assert!(app.status().is_some_and(|s| s.contains("shows again")), "{:?}", app.status());
        key(&mut app, KeyCode::Left);
        assert_eq!(app.settings.hide, Hide::Clean, "Left goes back round");
        key(&mut app, KeyCode::Left);
        assert_eq!(app.settings.hide, Hide::Explicit);
        // Only one choice is on at a time, and the saved state keeps it.
        assert_eq!(app.saved().hide, Hide::Explicit);
        let text = screen(&app, 120, 50).join("\n");
        assert!(text.contains("Leaves explicit songs, or the clean versions of them"), "{text}");
        assert_eq!(cycle(&Hide::ALL, Hide::Clean, 1), Hide::Off);
        assert_eq!(cycle(&Hide::ALL, Hide::Off, -1), Hide::Clean);
    }

    #[test]
    fn an_album_opened_from_search_lists_its_songs_again_when_hide_songs_changes() {
        // One library album of four songs: song 1 is explicit, song 2 an edit.
        let songs: Vec<Song> = (0..4)
            .map(|i| Song { album: "Record".into(), artist: "Band".into(), ..rated(i, match i { 1 => ContentRating::Explicit, 2 => ContentRating::Clean, _ => ContentRating::None }) })
            .collect();
        let mut app = App::new(FakeCatalog::new(songs), RecordingEngine::default(), Saved { view: View::Search, ..Saved::default() });
        app.resize(120, 50);
        ch(&mut app, '/');
        for c in "record".chars() {
            ch(&mut app, c);
        }
        key(&mut app, KeyCode::Esc);
        app.open_search_album(Album { name: "Record".into(), artist: "Band".into(), ..Album::default() }, false);
        let names = |app: &TestApp| app.search.album.as_ref().unwrap().open.songs.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&app).len(), 4);
        select(&mut app, Item::HideSongs);
        key(&mut app, KeyCode::Right);
        assert_eq!(names(&app), ["Song 000", "Song 002", "Song 003"], "explicit songs leave the open album");
        key(&mut app, KeyCode::Right);
        assert_eq!(names(&app), ["Song 000", "Song 001", "Song 003"], "the explicit one is back, the edit is gone");
        key(&mut app, KeyCode::Right);
        assert_eq!(names(&app).len(), 4, "and with nothing hidden they all show");
        // An Apple Music album that cannot be asked for again (no album worker, here) only loses
        // what the new choice hides.
        app.search.album.as_mut().unwrap().from_catalog = true;
        key(&mut app, KeyCode::Right);
        assert_eq!(names(&app), ["Song 000", "Song 002", "Song 003"]);
    }

    /// Six songs of one library album, "Record": song 1 is explicit and song 2 an edit.
    fn record_of_six() -> Vec<Song> {
        (0..6)
            .map(|i| Song { album: "Record".into(), artist: "Band".into(), ..rated(i, match i { 1 => ContentRating::Explicit, 2 => ContentRating::Clean, _ => ContentRating::None }) })
            .collect()
    }

    /// The name of the song under the cursor of the album opened from search, and the cursor's row.
    fn under_cursor(app: &TestApp) -> (String, usize) {
        let a = app.search.album.as_ref().expect("an album is open");
        (a.open.songs[a.open.cursor.selected].name.clone(), a.open.cursor.selected)
    }

    #[test]
    fn a_library_album_opened_from_search_keeps_its_cursor_on_the_same_song_when_hide_songs_changes() {
        let mut app = App::new(FakeCatalog::new(record_of_six()), RecordingEngine::default(), Saved { view: View::Search, ..Saved::default() });
        app.resize(120, 50);
        ch(&mut app, '/');
        for c in "record".chars() {
            ch(&mut app, c);
        }
        key(&mut app, KeyCode::Esc);
        app.open_search_album(Album { name: "Record".into(), artist: "Band".into(), ..Album::default() }, false);
        app.search.album.as_mut().unwrap().open.cursor.selected = 4;
        assert_eq!(under_cursor(&app), ("Song 004".to_string(), 4));
        select(&mut app, Item::HideSongs);
        // Explicit songs hidden: song 1 leaves the rows above, so song 4 is a row higher.
        key(&mut app, KeyCode::Right);
        assert_eq!(under_cursor(&app), ("Song 004".to_string(), 3));
        // Clean versions hidden: song 1 is back and song 2 is gone, and the cursor is still on song 4.
        key(&mut app, KeyCode::Right);
        assert_eq!(under_cursor(&app), ("Song 004".to_string(), 3));
        // Nothing hidden: both are back.
        key(&mut app, KeyCode::Right);
        assert_eq!(under_cursor(&app), ("Song 004".to_string(), 4));
        // The song under the cursor is the one the choice hides: the cursor stays on its row.
        app.search.album.as_mut().unwrap().open.cursor.selected = 1;
        assert_eq!(under_cursor(&app).0, "Song 001");
        key(&mut app, KeyCode::Right);
        assert_eq!(under_cursor(&app), ("Song 002".to_string(), 1));
    }

    #[test]
    fn an_apple_music_album_opened_from_search_puts_the_cursor_back_on_its_song_when_its_tracks_come() {
        let (n, inbox) = inbox();
        let mut app = App::new(FakeCatalog::empty(), RecordingEngine::default(), Saved { view: View::Search, ..Saved::default() });
        app.resize(120, 50);
        app.set_inbox(inbox);
        let asked: Rc<RefCell<Vec<String>>> = Rc::default();
        let log = asked.clone();
        app.set_album_fetcher(move |id| log.borrow_mut().push(id));
        let deliver = |app: &mut TestApp, songs: Vec<Song>| {
            n.send(Update::CatalogAlbumTracks { album_id: "alb-1".into(), songs });
            app.poll_inbox();
            app.prepare();
        };
        ch(&mut app, '/');
        for c in "record".chars() {
            ch(&mut app, c);
        }
        key(&mut app, KeyCode::Esc);
        app.open_search_album(Album { catalog_id: Some("alb-1".into()), name: "Record".into(), artist: "Band".into(), ..Album::default() }, true);
        assert_eq!(*asked.borrow(), ["alb-1"]);
        deliver(&mut app, record_of_six());
        app.search.album.as_mut().unwrap().open.cursor.selected = 4;
        assert_eq!(under_cursor(&app), ("Song 004".to_string(), 4));
        // Explicit songs hidden: the album is asked for again and lists nothing until it comes.
        select(&mut app, Item::HideSongs);
        key(&mut app, KeyCode::Right);
        assert_eq!(*asked.borrow(), ["alb-1", "alb-1"]);
        assert!(app.search.album.as_ref().unwrap().open.songs.is_empty(), "loading");
        // Hide songs changes again before the tracks come: the song it waits on is the same.
        key(&mut app, KeyCode::Right);
        assert_eq!(asked.borrow().len(), 3);
        // The tracks come (the ones the choice hides filtered out on the way in): the cursor is
        // on song 4 again, a row higher than it was, and it is not left on the first track.
        deliver(&mut app, record_of_six());
        assert_eq!(under_cursor(&app), ("Song 004".to_string(), 3), "clean versions hidden: song 2 is gone, song 1 stays");
        // Back to everything: song 4 stays under the cursor when the album comes again.
        key(&mut app, KeyCode::Right);
        deliver(&mut app, record_of_six());
        assert_eq!(under_cursor(&app), ("Song 004".to_string(), 4));
        // Tracks of the album that come with no choice made leave the cursor on the first.
        app.open_search_album(Album { catalog_id: Some("alb-1".into()), name: "Record".into(), artist: "Band".into(), ..Album::default() }, true);
        deliver(&mut app, record_of_six());
        assert_eq!(under_cursor(&app), ("Song 000".to_string(), 0));
    }

    #[test]
    fn the_title_of_an_album_opened_from_search_carries_no_mark_as_in_the_albums_view() {
        let catalog = || {
            let songs = (0..3).map(|i| Song { album: "Rough Record".into(), artist: "Band".into(), ..rated(i, ContentRating::Explicit) }).collect();
            FakeCatalog::new(songs).with_album_rating("Rough Record", ContentRating::Explicit)
        };
        let mut app = App::new(catalog(), RecordingEngine::default(), Saved { view: View::Search, ..Saved::default() });
        app.resize(120, 50);
        ch(&mut app, '/');
        for c in "rough".chars() {
            ch(&mut app, c);
        }
        key(&mut app, KeyCode::Esc);
        app.open_search_album(Album { name: "Rough Record".into(), artist: "Band".into(), rating: ContentRating::Explicit, ..Album::default() }, false);
        let lines = screen(&app, 120, 50);
        assert!(lines.iter().any(|l| l.contains("Search › Rough Record · Band")), "the name, plain: {lines:#?}");
        // The Albums view's title says the name the same way.
        let mut app = App::new(catalog(), RecordingEngine::default(), Saved { view: View::Albums, ..Saved::default() });
        app.resize(120, 50);
        key(&mut app, KeyCode::Enter);
        let lines = screen(&app, 120, 50);
        assert!(lines.iter().any(|l| l.contains("Albums › Rough Record  Band")), "{lines:#?}");
    }

    /// Every copy Settings makes (the update command, the claude.ai setup command) ends the same
    /// way: said on the status line when it was copied; when Windows could not take it, asked of the
    /// window attached through its terminal, once, with the status line saying so first; with no
    /// window it says it failed. A copy Windows took but that could not be checked is never also sent
    /// to the window, and the line does not say it was copied.
    #[test]
    fn a_copy_that_did_not_land_goes_to_the_window_once_and_with_no_window_says_it_failed() {
        use crate::clipboard::{Failure, Finished, Outcome as Clip, Reason};
        let busy = || Failure::new(Reason::Busy { holder: Some("Ditto.exe".into()) }, 5);
        let said = "The update command is on the clipboard: paste it into PowerShell";
        let what = "the update command";
        let copy = |outcome| Outcome::Copied(Finished::new(UPDATE_COMMAND.into(), outcome, said, what));
        let mut first = app();
        let sent: Rc<RefCell<Vec<String>>> = Rc::default();
        let kept = sent.clone();
        first.set_window_copier(move |text| {
            kept.borrow_mut().push(text);
            true
        });

        first.settings_outcome(copy(Clip::Copied));
        assert_eq!(first.status(), Some(said));
        assert!(sent.borrow().is_empty(), "it landed: the window is not asked");

        first.settings_outcome(copy(Clip::Failed(busy())));
        assert_eq!(*sent.borrow(), [UPDATE_COMMAND], "asked of the window, once, with the text");
        assert_eq!(first.status(), Some("Asked the terminal to copy the update command (the clipboard is busy: Ditto.exe has it open)"));

        // Windows took it and it could not be read back: not sent again, and not said to be copied.
        first.settings_outcome(copy(Clip::Unverified(busy())));
        assert_eq!(sent.borrow().len(), 1, "Windows took it: nothing more was sent");
        assert_eq!(first.status(), Some("The update command was set on the clipboard but not checked: the clipboard is busy: Ditto.exe has it open"));

        // No window attached: nothing to send to, and the status line says it failed and why.
        first.window_gone();
        first.settings_outcome(copy(Clip::Failed(busy())));
        assert_eq!(sent.borrow().len(), 1, "nothing more was sent");
        assert_eq!(first.status(), Some("Could not copy the update command: the clipboard is busy: Ditto.exe has it open"));

        // A window that would not take it: the same words as with none.
        let mut app = app();
        app.set_window_copier(|_| false);
        app.settings_outcome(copy(Clip::Failed(busy())));
        assert_eq!(app.status(), Some("Could not copy the update command: the clipboard is busy: Ditto.exe has it open"));
    }

    struct FakeJobs {
        log: Arc<Mutex<Vec<String>>>,
    }

    impl Jobs for FakeJobs {
        fn account(&mut self) -> (bool, Option<Result<(String, String), String>>) {
            (true, Some(Ok(("us".into(), "United States".into()))))
        }
        fn assistants(&mut self) -> Vec<(Assistant, Status)> {
            vec![(Assistant::Codex, Status::Connected)]
        }
        fn connect(&mut self, a: Assistant) -> Result<String, String> {
            self.log.lock().unwrap().push(format!("connect {a:?}"));
            Ok(format!("{}: connected", a.name()))
        }
        fn disconnect(&mut self, _a: Assistant) -> Result<String, String> {
            panic!("a bug in a job");
        }
        fn sign_out(&mut self) -> Result<String, String> {
            Ok("Signed out".into())
        }
        fn latest_release(&mut self) -> Result<(u16, String), String> {
            Ok((200, r#"{"tag_name": "v99.0.0"}"#.into()))
        }
        fn copy(&mut self, text: &str) -> crate::clipboard::Outcome {
            self.log.lock().unwrap().push(format!("copy {text}"));
            crate::clipboard::Outcome::Copied
        }
        fn open(&mut self, _target: &str) -> Result<(), String> {
            Err("no shell here".into())
        }
        fn plugin_index(&mut self, _fetch: bool) -> Result<Fetched, String> {
            Err("No plugin list here.".into())
        }
        fn install_plugin(&mut self, id: &str) -> Result<String, String> {
            Err(format!("No plugin {id} here."))
        }
        fn update_plugin(&mut self, id: &str) -> Result<String, String> {
            Err(format!("No plugin {id} here."))
        }
        fn remove_plugin(&mut self, id: &str) -> Result<String, String> {
            Err(format!("No plugin {id} here."))
        }
        fn plugins_found(&mut self) -> Vec<Found> {
            Vec::new()
        }
    }

    #[test]
    fn the_worker_answers_through_the_inbox_and_survives_a_failing_job() {
        let (n, inbox) = inbox();
        let log = Arc::new(Mutex::new(Vec::new()));
        let worker = start_with(FakeJobs { log: log.clone() }, n);
        let requests = [
            Request::Account,
            Request::Connect(Assistant::Codex),
            Request::Disconnect(Assistant::Codex),
            Request::CheckUpdate,
            Request::Copy { text: "x".into(), said: "copied".into(), what: "the thing".into() },
            Request::Open { target: "ms-settings:sound".into(), said: "open".into() },
            Request::SignOut,
        ];
        for r in requests.iter().cloned() {
            worker.send(r).unwrap();
        }
        let mut got = Vec::new();
        let t = Instant::now();
        while got.len() < requests.len() && t.elapsed() < Duration::from_secs(5) {
            match inbox.try_recv() {
                Some(Update::Settings(o)) => got.push(o),
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        assert_eq!(got.len(), requests.len(), "{got:?}");
        assert_eq!(got[0], Outcome::Account { signed_in: true, storefront: Some(Ok(("us".into(), "United States".into()))) });
        assert!(matches!(&got[1], Outcome::Changed { said: Ok(m), statuses, .. } if m == "Codex: connected" && statuses.len() == 1));
        assert!(matches!(&got[2], Outcome::Changed { said: Err(_), .. }), "a panicking job still answers");
        assert_eq!(got[3], Outcome::Update(UpdateCheck::Newer("99.0.0".into())));
        assert_eq!(got[4], Outcome::Copied(crate::clipboard::Finished::new("x".into(), crate::clipboard::Outcome::Copied, "copied", "the thing")));
        assert!(matches!(&got[5], Outcome::Done(Err(m)) if m.contains("no shell here")));
        assert_eq!(got[6], Outcome::SignedOut(Ok("Signed out".into())));
        assert_eq!(*log.lock().unwrap(), ["connect Codex", "copy x"]);
    }
}
