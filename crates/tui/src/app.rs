//! The app state: views, the play queue, the player as the engine reports it, and every key
//! binding. No terminal and no clock reads beyond stamping engine events, so all of it runs under
//! unit tests with a fake catalogue and a recording engine.

use crate::catalog::Catalog;
use crate::engine::EngineLink;
use crate::queue::{Queue, Repeat};
use crate::rng::Rng;
use crate::state::Saved;
use prestissimo_apple::{Album, LyricLine, Playlist, Song};
use prestissimo_protocol::{Command, Event};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::volume::Volume;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The "more" menus (PARITY ACTIONS track): a child module, so it works on the app's own state;
/// re-exported as `crate::actions`.
#[path = "actions.rs"]
pub mod actions;

/// The web app's pages, stations and the sidebar's keys (PARITY UI track): a child module, so it
/// works on the app's own state; re-exported as `crate::pages`.
#[path = "pages.rs"]
pub mod pages;

/// The search view (SEARCH track): its sections, the catalogue answer, the browse categories and
/// an artist page's Play, Shuffle and Favourite: a child module, so it works on the app's own
/// state.
#[path = "search.rs"]
pub mod search;
pub use search::{CatalogSection, CatalogState, SearchAlbum, SearchRow, SearchState};

/// Settings, the keys overlay and Hide songs (SETTINGS track): a child module, so it
/// works on the app's own state; re-exported as `crate::settings`.
#[path = "settings.rs"]
pub mod settings;

/// Plugins (see crate::inproc): their modes, their messages and the speakers.
#[path = "plugins.rs"]
pub mod plugins;

/// Building blocks: the screens a DLL plugin publishes (lists, pages, forms and text), their
/// cursor, search, typing and questions. Drawn by [`blocks_ui`].
#[path = "blocks.rs"]
pub mod blocks;

/// Drawing building blocks in the player's look.
#[path = "blocks_ui.rs"]
pub mod blocks_ui;

/// The one yes or no question every mode asks through (see [`question`]).
#[path = "question.rs"]
pub mod question;

/// Sources, the play bar's feed and the one transport key map (see [`source`]).
#[path = "source.rs"]
pub mod source;

/// A player taking over from a headless player of another build, both sides: the older player's
/// answer and the new player's playing on.
#[path = "hand_over.rs"]
mod hand_over;

/// Keeping Apple Music's queue between runs: the stamp the player's loop compares, the snapshot it
/// takes, and the restore as the player starts.
#[path = "queue_keep.rs"]
mod queue_keep;
pub use queue_keep::QueueStamp;

/// Telling the user of a failure that nobody may be looking at: the player's icon by the clock and
/// `headless.log`, besides the status line a window reads it on.
#[path = "failures.rs"]
mod failures;

/// Most search results shown for one query.
pub const SEARCH_LIMIT: usize = 500;
/// Most library albums the search view's "Albums" section shows for one query.
pub const ALBUM_RESULTS: usize = 25;
pub const SEEK_STEP: f64 = 5.0;
/// What the status line asks after a first Ctrl+C.
const QUIT_PROMPT: &str = "Press Ctrl+C again to quit";

/// A second Ctrl+C within this long of the first quits; any other key cancels the first.
pub const QUIT_CONFIRM: Duration = Duration::from_secs(2);
/// Previous restarts the song instead once it has played this long (seconds).
pub const RESTART_AFTER: f64 = 3.0;
/// How many upcoming songs the engine warms.
pub const PREFETCH_AHEAD: usize = 2;
/// Rows an opened album or playlist gives to its action line ("▶ Play (P)   ⤮ Shuffle (S)"),
/// above its column headings: it shows this many fewer songs than other lists.
pub const ACTION_ROWS: usize = 1;
/// Rows kept around the visible part of the songs list, each side.
const WINDOW_MARGIN: usize = 256;
const ALBUM_PAGE: usize = 2000;
const MAX_ALBUMS: usize = 1_000_000;
/// The progress bar never runs further than this past the engine's last position report.
const MAX_INTERPOLATION: f64 = 1.0;
/// After an error about the playing song, the engine still reports positions (four a second) if
/// the song survived; silence this long means it dropped the song.
pub const ERROR_GRACE: Duration = Duration::from_secs(1);
/// After a Resume, the engine reports Playing at once if it still holds the song.
pub const RESUME_GRACE: Duration = Duration::from_secs(2);
/// An engine that exits mid-song is restarted only if it reported this recently: after a long
/// silence the song was already gone, and starting it again would surprise the listener.
pub const RETRY_WINDOW: Duration = Duration::from_secs(2);
/// What a player that runs no claude.ai relay (the demo) answers a request to start one.
pub const NO_RELAY: &str = "This player runs no claude.ai relay.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// Apple Music's pages (see [`pages`]): Home, New, Radio, and the library's Recently Added,
    /// Made for You and Artists.
    Home,
    New,
    Radio,
    Search,
    RecentlyAdded,
    Artists,
    Albums,
    Songs,
    MadeForYou,
    Playlists,
    Queue,
}

impl View {
    /// In tab order: keys 1 to 9.
    pub const ALL: [View; 9] =
        [View::Home, View::New, View::Radio, View::Search, View::Songs, View::Albums, View::Artists, View::Playlists, View::Queue];

    /// Every view (the two without a key are in the sidebar).
    pub const EVERY: [View; 11] = [
        View::Home,
        View::New,
        View::Radio,
        View::Search,
        View::RecentlyAdded,
        View::Artists,
        View::Albums,
        View::Songs,
        View::MadeForYou,
        View::Playlists,
        View::Queue,
    ];

    /// The persisted name.
    pub fn name(self) -> &'static str {
        match self {
            View::Home => "home",
            View::New => "new",
            View::Radio => "radio",
            View::Search => "search",
            View::RecentlyAdded => "recently-added",
            View::Artists => "artists",
            View::Albums => "albums",
            View::Songs => "songs",
            View::MadeForYou => "made-for-you",
            View::Playlists => "playlists",
            View::Queue => "queue",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            View::Home => "Home",
            View::New => "New",
            View::Radio => "Radio",
            View::Search => "Search",
            View::RecentlyAdded => "Recently Added",
            View::Artists => "Artists",
            View::Albums => "Albums",
            View::Songs => "Songs",
            View::MadeForYou => "Made for You",
            View::Playlists => "Playlists",
            View::Queue => "Queue",
        }
    }

    pub fn from_name(name: &str) -> Option<View> {
        View::EVERY.into_iter().find(|v| v.name() == name)
    }

    /// Whether it shows one of Apple Music's pages (see [`pages`]).
    pub fn is_page(self) -> bool {
        pages::root_key(self).is_some()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayState {
    #[default]
    Stopped,
    Loading,
    Playing,
    Paused,
}

/// Selection and scroll position of a list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub selected: usize,
    /// First visible row.
    pub top: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
    Bottom,
}

impl Cursor {
    /// Clamps to a list of `len` rows and scrolls so the selection is visible in `rows` rows.
    pub fn fit(&mut self, len: usize, rows: usize) {
        if len == 0 {
            *self = Cursor::default();
            return;
        }
        let rows = rows.max(1);
        self.selected = self.selected.min(len - 1);
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + rows {
            self.top = self.selected + 1 - rows;
        }
        self.top = self.top.min(len.saturating_sub(rows));
    }

    pub fn step(&mut self, nav: Nav, len: usize, rows: usize) {
        let rows = rows.max(1);
        match nav {
            Nav::Up => self.selected = self.selected.saturating_sub(1),
            Nav::Down => self.selected = self.selected.saturating_add(1),
            Nav::PageUp => {
                self.selected = self.selected.saturating_sub(rows);
                self.top = self.top.saturating_sub(rows);
            }
            Nav::PageDown => {
                self.selected = self.selected.saturating_add(rows);
                self.top = self.top.saturating_add(rows);
            }
            Nav::Top => self.selected = 0,
            Nav::Bottom => self.selected = len.saturating_sub(1),
        }
        self.fit(len, rows);
    }
}

/// Which of Apple Music's `albums` the library holds ([`Catalog::owned_albums`]); empty when
/// that cannot be told, and then only the album results shown are left out.
fn owned_albums<C: Catalog>(catalog: &C, albums: &[Album]) -> Vec<bool> {
    if albums.is_empty() {
        return Vec::new();
    }
    catalog.owned_albums(albums).unwrap_or_default()
}

/// Only songs with a catalogue id can be played.
pub fn playable(song: &Song) -> bool {
    song.catalog_id.is_some()
}

/// Copies of the playable songs of `v` from row `i` on (short lists: search results, a window).
fn copied_from(v: &[Song], i: usize) -> Vec<Arc<Song>> {
    v.get(i..).unwrap_or_default().iter().filter(|s| playable(s)).cloned().map(Arc::new).collect()
}

/// The playable songs of an opened list from row `i` on, shared rather than copied.
fn shared_from<T>(open: Option<&Opened<T>>, i: usize) -> Vec<Arc<Song>> {
    let Some(o) = open else { return Vec::new() };
    o.songs.get(i..).unwrap_or_default().iter().filter(|s| playable(s)).cloned().collect()
}

/// All library songs, by name: only a window around the visible rows is held.
#[derive(Debug, Default)]
pub struct SongsState {
    pub total: usize,
    pub offset: usize,
    pub window: Vec<Song>,
    pub cursor: Cursor,
    loaded: bool,
}

impl SongsState {
    pub fn row(&self, i: usize) -> Option<&Song> {
        i.checked_sub(self.offset).and_then(|j| self.window.get(j))
    }
}

/// An album or playlist opened to its songs (shared with the queue when played, never copied).
#[derive(Debug)]
pub struct Opened<T> {
    pub item: T,
    pub songs: Vec<Arc<Song>>,
    pub cursor: Cursor,
}

impl<T> Opened<T> {
    fn new(item: T, songs: Vec<Song>) -> Self {
        Opened { item, songs: songs.into_iter().map(Arc::new).collect(), cursor: Cursor::default() }
    }

    pub fn song(&self, i: usize) -> Option<&Song> {
        self.songs.get(i).map(|s| &**s)
    }
}

#[derive(Debug)]
pub struct Collection<T> {
    pub items: Vec<T>,
    pub cursor: Cursor,
    pub open: Option<Opened<T>>,
    loaded: bool,
}

impl<T> Default for Collection<T> {
    fn default() -> Self {
        Collection { items: Vec::new(), cursor: Cursor::default(), open: None, loaded: false }
    }
}

/// Whether the engine still holds a track for the current song.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hold {
    #[default]
    Held,
    /// We stopped it (a pause before it started): reports still in flight about it are stale,
    /// and resuming means playing it again from the paused position.
    Released,
    /// It went quiet after an error or a resume, so the engine dropped it: resuming plays it again.
    /// A later report about it means it survived after all.
    Lost,
}

/// Playback as the engine reports it (plus optimistic updates for our own commands).
#[derive(Clone, Debug, Default)]
pub struct Player {
    pub state: PlayState,
    /// Seconds, as last reported or requested.
    pub position: f64,
    pub duration: f64,
    /// What the progress bar shows: `position` moved on by the 4 Hz tick while playing.
    pub shown: f64,
    /// When `position` was last reported (or set by our own seek or resume).
    at: Option<Instant>,
    /// A Play waits for an output: the engine said there are no active speakers or headphones
    /// (`Event::NoOutputDevice`). It lasts only as long as that wait: the song playing, an error
    /// that ends its Play, a Stop the app sends (Space while it loads, say) and the engine exiting
    /// each take it down.
    pub no_output: bool,
    /// The engine process is up (false after it exits when idle or crashes).
    pub engine_alive: bool,
    /// One automatic restart per play when the engine dies mid-song.
    retried: bool,
    pub hold: Hold,
    /// While playing after an error or a resume: unless the engine reports the song by then, it
    /// has dropped it (checked by the tick).
    report_due: Option<Instant>,
    /// The last error the engine reported about the current song, until it reports the song
    /// playing again (it survived the error).
    last_error: Option<String>,
    /// The engine reported that no song can play (a fatal error): until the user plays
    /// something, nothing is sent by the app on its own (no warm-up, prefetch or restart), so a
    /// refused token cannot turn into a restart loop or repeated requests to Apple.
    halted: bool,
    /// The lasting problem the engine reported (a fatal error: no song can play, sign-in
    /// refused, PlayReady missing), in the words the status line shows in the warning colour.
    /// Ordinary keys never clear it; the user's play that starts, finishing the sign-in, or
    /// signing out does. Beside `no_output`, the other lasting problem.
    pub(crate) fatal: Option<String>,
}

/// The first line of the lyrics of song `id` the user scrolled the pane to.
#[derive(Clone, Debug)]
struct LyricsScroll {
    id: String,
    first: usize,
}

#[derive(Clone, Debug)]
pub struct Lyrics {
    pub catalog_id: String,
    /// Empty when the song has none.
    pub lines: Vec<LyricLine>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListRef {
    /// The search view's library results.
    Search,
    /// The search view's Apple Music section.
    Catalog,
    /// The search view's Top Results (their songs).
    SearchTop,
    /// The album opened from the search view's results.
    SearchAlbum,
    Songs,
    Album,
    Playlist,
    /// The track list of the page shown (an album's, a playlist's, an artist's library songs).
    Page,
    /// The songs of the shelf selected on the page shown.
    Shelf,
}

/// A Warm is not re-sent sooner than this (the engine takes a few seconds to come up).
pub const WARM_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

/// How many engines in a row that crashed (or were killed as hung) are warmed again at once, with no
/// Play or window in between ([`App::on_engine_event`]): an engine that keeps crashing a while after
/// its warm-up (a driver fault under a held pipeline, say) is then left for the person's next key,
/// rather than started again, protected path and licences and all, for as long as the player runs.
const CRASH_WARMS: u32 = 3;

/// A library song as the control protocol carries it.
pub fn song_info(s: &Song) -> prestissimo_protocol::control::SongInfo {
    use prestissimo_protocol::control::SongRating;
    prestissimo_protocol::control::SongInfo {
        catalog_id: s.catalog_id.clone(),
        name: s.name.clone(),
        artist: s.artist.clone(),
        album: s.album.clone(),
        duration_ms: s.duration_ms,
        // A song with no rating carries none: its answer is what it was before ratings.
        rating: match s.rating {
            prestissimo_apple::ContentRating::Explicit => Some(SongRating::Explicit),
            prestissimo_apple::ContentRating::Clean => Some(SongRating::Clean),
            prestissimo_apple::ContentRating::None => None,
        },
    }
}

pub struct App<C, E> {
    catalog: C,
    engine: E,
    pub(crate) view: View,
    /// The plugins (see [`plugins`]), in mode order after Apple Music.
    pub(crate) plugins: Vec<Box<dyn crate::inproc::Plugin>>,
    /// The plugin whose mode is on screen; None is Apple Music's.
    pub(crate) plugin: Option<usize>,
    /// The plugins playing (or about to) after the last call into the plugins: one, or none, once
    /// the player has had its say (see [`plugins`]).
    pub(crate) plugin_sounding: Vec<usize>,
    /// The plugin that last started playing, which has the transport while it holds the
    /// speakers; None while Apple Music has it.
    pub(crate) transport_plugin: Option<usize>,
    /// The DLL plugins' host, once they run here: what Apple Music plays reaches the plugins that
    /// watch through it ([`App::publish_playing`]).
    pub(crate) plugin_host: Option<plugins::PluginHost>,
    pub(crate) search: SearchState,
    pub(crate) songs: SongsState,
    pub(crate) albums: Collection<Album>,
    pub(crate) playlists: Collection<Playlist>,
    pub(crate) queue: Queue,
    pub(crate) queue_cursor: Cursor,
    pub(crate) player: Player,
    /// The one volume and mute of every source (see [`crate::volume`]).
    pub(crate) volume: Volume,
    /// The audio output every source plays on, and the outputs last found (see [`crate::output`]).
    pub(crate) output: crate::output::Output,
    /// The state file the output is kept in, once known ([`App::set_output_state`]).
    output_state: Option<std::path::PathBuf>,
    /// When the outputs were last asked for, so that playback does not ask often.
    outputs_asked: Option<Instant>,
    /// A book moved to the system default output by itself, and the outputs asked for in answer
    /// have not come yet: that listing says whether the chosen one is there again.
    output_fallback: bool,
    /// Where a line goes for `headless.log` (see [`App::set_log`]): what the player did by itself
    /// that a person may want to look up later, such as moving what plays to another output.
    log: Option<Box<dyn FnMut(&str)>>,
    pub(crate) show_lyrics: bool,
    pub(crate) lyrics: Option<Lyrics>,
    /// Where the user scrolled unsynced lyrics to, for one song: the pane follows the song again
    /// on a new one (see [`App::scroll_lyrics`]).
    lyrics_scroll: Option<LyricsScroll>,
    /// What the pane last drew: its first line, its rows and its width. A scroll starts from
    /// it. Set while drawing.
    lyrics_drawn: std::cell::Cell<(usize, usize, usize)>,
    pub(crate) status: Option<String>,
    /// Visible list rows (from the terminal height).
    rows: usize,
    dirty: bool,
    quit: bool,
    /// The first Ctrl+C was pressed: a second one before this instant quits ([`QUIT_CONFIRM`]).
    quit_armed: Option<Instant>,
    /// A window has the screen. It is true from the start (the tests always have one); the
    /// player ([`App::set_headless`]) has none until one attaches ([`App::window_attached`]).
    /// With none, no question can be answered, so a plugin's is answered no at once.
    window: bool,
    /// The Windows session the window attached runs in, when it said ([`App::window_attached_from`]):
    /// each session has a clipboard of its own, so a window in another session than the player's
    /// cannot paste what the player puts on its own.
    window_session: Option<u32>,
    /// Says a failure out loud for a player nobody may be looking at ([`App::set_failure_notice`]).
    failure_notice: Option<Box<dyn FnMut(&str, bool)>>,
    /// The last failure told while no window was attached that the status line does not keep (the
    /// engine's fatal error has its own place, [`App::problem`]): the window that attaches next
    /// shows it on its status line, once, whatever other notes came in between
    /// ([`App::tell_failure_kept`]).
    unseen_failure: Option<String>,
    /// The plugin mode a window asked to start in, kept until that plugin has loaded (the plugins
    /// load after the first frame).
    open_wanted: Option<String>,
    /// The plugins have loaded ([`App::open_wanted_plugin`]): a plugin a window names after that
    /// either has its mode or is not there, and is not waited for.
    plugins_loaded: bool,
    /// What a player of another build handed over is waiting to be taken in
    /// ([`App::hold_warm_up_for_hand_over`]).
    hand_over_waiting: bool,
    /// The engine was sent the song handed over to play already ([`crate::control::HandedOver::started`]), before
    /// this app was built: what the engine says of it waits until the song is in the queue
    /// ([`App::hold_engine_events_for_started_play`]), or it would be taken for a stale report.
    engine_events_held: bool,
    /// The queue was restored and nothing has played since: it asks for nothing (no Autoplay songs,
    /// no more of a station's) and the media overlay leaves it out ([`queue_keep`]).
    queue_idle: bool,
    /// The queue as it was when it was last kept ([`App::queue_stamp`]).
    queue_kept: QueueStamp,
    /// This player keeps the queue in a file ([`App::set_keeps_queue_file`]): a hand-over says so,
    /// as it writes the file's last state before it answers.
    keeps_queue_file: bool,
    /// A restored queue's songs that the engine cannot play may be skipped until one of them plays
    /// ([`queue_keep`]): the queue's revision they are counted at, and how many more may be.
    restored_skips: (u64, u8),
    /// A window is on its way: one started this player and has not attached yet
    /// ([`App::expect_window`]), or one was answered `Ok` to its `Attach` and the connection's
    /// thread attaches the link a moment after ([`App::attach_pending`]).
    attach_pending: bool,
    /// The songs are generated ([`App::set_demo`]): Apple Music has none of them.
    demo: bool,
    /// The icon by the clock shows ([`App::set_icon_shown`]): nobody can see or quit a player
    /// without one, so only a player without it exits when idle.
    icon_shown: bool,
    /// This player's build (see [`crate::build::id`]): a hand-over is refused to an asker of the
    /// same one. None until [`App::set_build`]: no asker has the same build then.
    build: Option<String>,
    /// It handed over to a player of another build: until when it waits for the answer to reach it.
    handing_over: Option<Instant>,
    /// The answer to the hand-over has reached the asking player.
    hand_over_sent: bool,
    /// The last Prefetch sent: its songs, and the place in the first one it named.
    last_prefetch: Option<(Vec<String>, Option<f64>)>,
    /// The link's process generation when we last played: a change means a fresh engine process
    /// that has not seen our prefetch.
    engine_generation: u64,
    /// After Enter on the songs list the queue starts with the rows in memory; the rest of the
    /// library, from this offset, is appended once the frame is on screen.
    pending_fill: Option<usize>,
    rng: Rng,
    /// Background results (library sync, lyrics), drained by [`App::poll_inbox`].
    inbox: Option<crate::inbox::Inbox>,
    /// Starts a lyrics fetch off the UI thread; the result comes back through the inbox.
    lyrics_fetcher: Option<Box<dyn FnMut(String)>>,
    /// Asks for an Apple Music catalogue search (answered with Update::CatalogResults).
    catalog_search: Option<Box<dyn FnMut(String)>>,
    /// Asks for the tracks of an Apple Music album opened from search, by its catalogue id
    /// (answered with Update::CatalogAlbumTracks).
    album_fetcher: Option<Box<dyn FnMut(String)>>,
    /// Opens Apple's sign-in window (answered with Update::SignInFinished).
    sign_in: Option<Box<dyn FnMut()>>,
    /// Opens a window for the icon by the clock ([`App::set_window_opener`]).
    window_opener: Option<Box<dyn FnMut()>>,
    /// Starts the claude.ai relay ([`App::set_relay_starter`]).
    relay_starter: Option<Box<dyn FnMut()>>,
    /// Whether the claude.ai relay runs ([`App::set_relay_running`]).
    relay_running: Option<Box<dyn Fn() -> bool>>,
    /// Asks the window attached to put a text on the clipboard through its terminal, and says
    /// whether it took the request ([`App::set_window_copier`]).
    window_copier: Option<Box<dyn FnMut(String) -> bool>>,
    /// A sign-in window this app asked for is open.
    sign_in_open: bool,
    /// The user closed the sign-in window unsigned: not opened again until their next play.
    sign_in_declined: bool,
    /// A player started at sign-in ([`App::hold_sign_in_window`]): an engine's refused sign-in opens
    /// no window until something plays or a window shows Apple Music's mode.
    sign_in_quiet: bool,
    lyrics_requested: Option<String>,
    /// Keep the engine warm: Warm it at startup and again on a key after it exited (off in tests,
    /// where command sequences are asserted exactly; `main` turns it on).
    auto_warm: bool,
    last_warm: Option<Instant>,
    /// Engines warmed again at once after a crash since the last Play or window (see
    /// [`CRASH_WARMS`]).
    crash_warms: u32,
    /// Also prefetch the song under the cursor (on in `main`, off in tests).
    prefetch_highlight: bool,
    /// Autoplay (key `o`, saved): when the queue is about to run out, songs like its last one
    /// follow it.
    autoplay: bool,
    /// Asks for Autoplay songs off this thread (answered with Update::AutoplaySongs).
    autoplay_source: Option<Box<dyn FnMut(crate::autoplay::Request)>>,
    /// The seed (catalogue id) Autoplay was last asked about: never asked twice in a row.
    autoplay_seed: Option<String>,
    /// The answer for `autoplay_seed` has not come yet.
    autoplay_pending: bool,
    /// The queue ended while that answer was on its way: it starts playback when it comes.
    autoplay_resume: bool,
    /// Catalogue ids played this session: Autoplay never brings them back.
    played: std::collections::HashSet<String>,
    /// The same songs as recordings ([`crate::autoplay::recording_key`]): nor another release of
    /// them under another catalogue id.
    played_recordings: std::collections::HashSet<(String, String)>,
    /// The actions menu and its dialogs, the ratings cache and mute ([`actions`]).
    pub(crate) actions: actions::Actions,
    /// Apple Music's pages: the section pages, the navigation stack, the station playing
    /// ([`pages`]).
    pub(crate) pages: pages::Pages,
    /// The sidebar (shown on a wide enough terminal unless turned off with `b`).
    pub(crate) sidebar: crate::sidebar::Sidebar,
    /// Terminal columns (from the last resize; 0 before one).
    pub(crate) width: u16,
    /// Asks for pages and station songs off this thread ([`App::set_browse_source`]).
    browse: Option<Box<dyn FnMut(pages::BrowseRequest)>>,
    /// Settings (`,`), the keys overlay (`?`) and the choices made there ([`settings`]).
    pub(crate) settings: settings::Settings,
}

/// Quitting: every plugin hears it first ([`crate::inproc::Plugin::quitting`]), then the
/// fields drop, the plugins with them, so their waits to finish run side by side.
impl<C, E> Drop for App<C, E> {
    fn drop(&mut self) {
        for plugin in &mut self.plugins {
            plugin.quitting();
        }
    }
}

impl<C: Catalog, E: EngineLink> App<C, E> {
    pub fn new(catalog: C, engine: E, saved: Saved) -> Self {
        let volume = Volume::new((saved.volume.clamp(0.0, 1.0) * 100.0).round() as u8);
        let engine_generation = engine.generation();
        let mut app = App {
            catalog,
            engine,
            view: View::Search,
            plugins: Vec::new(),
            plugin: None,
            plugin_sounding: Vec::new(),
            transport_plugin: None,
            plugin_host: None,
            search: SearchState::default(),
            songs: SongsState::default(),
            albums: Collection::default(),
            playlists: Collection::default(),
            queue: Queue::default(),
            queue_cursor: Cursor::default(),
            player: Player::default(),
            volume,
            output: crate::output::Output::default(),
            output_state: None,
            outputs_asked: None,
            output_fallback: false,
            log: None,
            show_lyrics: saved.lyrics,
            lyrics: None,
            lyrics_scroll: None,
            lyrics_drawn: std::cell::Cell::new((0, 0, 0)),
            status: None,
            rows: 20,
            dirty: true,
            quit: false,
            quit_armed: None,
            window: true,
            window_session: None,
            failure_notice: None,
            unseen_failure: None,
            open_wanted: None,
            plugins_loaded: false,
            hand_over_waiting: false,
            queue_idle: false,
            queue_kept: (0, 0),
            keeps_queue_file: false,
            restored_skips: (0, 0),
            engine_events_held: false,
            attach_pending: false,
            demo: false,
            icon_shown: false,
            build: None,
            handing_over: None,
            hand_over_sent: false,
            last_prefetch: None,
            engine_generation,
            pending_fill: None,
            rng: Rng::from_clock(),
            inbox: None,
            lyrics_fetcher: None,
            catalog_search: None,
            album_fetcher: None,
            sign_in: None,
            window_opener: None,
            relay_starter: None,
            relay_running: None,
            window_copier: None,
            sign_in_open: false,
            sign_in_declined: false,
            sign_in_quiet: false,
            lyrics_requested: None,
            auto_warm: false,
            last_warm: None,
            crash_warms: 0,
            prefetch_highlight: false,
            autoplay: saved.autoplay,
            autoplay_source: None,
            autoplay_seed: None,
            autoplay_pending: false,
            autoplay_resume: false,
            played: std::collections::HashSet::new(),
            played_recordings: std::collections::HashSet::new(),
            actions: actions::Actions::default(),
            pages: pages::Pages::default(),
            sidebar: crate::sidebar::Sidebar::new(saved.sidebar),
            width: 0,
            browse: None,
            settings: settings::Settings::new(&saved),
        };
        // A stopped engine remembers this and applies it when it next starts.
        app.send(Command::SetVolume { volume: volume.effective() as f64 / 100.0 });
        app.reload_sidebar_playlists();
        app.switch_view(saved.view);
        // Starts on the lists, as the tab bar and the hint say: 1 to 5 switch views at once, and
        // `/` starts a search.
        app.search.focused = false;
        app
    }

    /// Started at sign-in (issue #115): nobody asked for music yet, so an engine's refused sign-in
    /// (found by the warm-up, say) opens no Apple sign-in window until something plays or a window
    /// shows Apple Music's mode. The status line says to play something to sign in meanwhile.
    pub fn hold_sign_in_window(&mut self) {
        self.sign_in_quiet = true;
    }

    /// Keeps the engine warm from now on: warms it at once (Windows' protected-path warm-up takes
    /// seconds and is paid once per engine process, silently, at volume 0), and again on the next
    /// key after the engine exited, and at once after one that crashed.
    pub fn enable_auto_warm(&mut self) {
        self.auto_warm = true;
        self.maybe_warm();
    }

    /// The songs are generated, as in the demo: Apple Music has none of them, so nothing warms
    /// the engine or prepares the song under the cursor for them. The engine starts on Play.
    pub fn set_demo(&mut self) {
        self.demo = true;
    }

    /// Prefetches the song under the cursor too, so Enter on it plays like a skip to the next
    /// track. The engine waits until a song has stayed under the cursor a moment before
    /// preparing it, so scrolling costs nothing.
    pub fn enable_highlight_prefetch(&mut self) {
        self.prefetch_highlight = true;
        self.update_prefetch();
    }

    /// The playable song under the cursor in a song list (not the album or playlist pickers,
    /// and not the queue, whose upcoming songs are prefetched anyway).
    fn highlighted_id(&self) -> Option<String> {
        // A page: the track or the song card under the cursor.
        if let Some(p) = self.shown_page() {
            return p.song().filter(|s| playable(s)).and_then(|s| s.catalog_id.clone());
        }
        let (list, i) = match self.view {
            View::Search => match &self.search.album {
                Some(a) => (ListRef::SearchAlbum, a.open.cursor.selected),
                // Catalogue songs too: Enter on one starts like a library song. An album row
                // (or a header) has no song: nothing is prefetched for it.
                None => self.search.target(self.search.cursor.selected)?,
            },
            View::Songs => (ListRef::Songs, self.songs.cursor.selected),
            View::Albums => (ListRef::Album, self.albums.open.as_ref()?.cursor.selected),
            View::Playlists => (ListRef::Playlist, self.playlists.open.as_ref()?.cursor.selected),
            View::Queue => return None,
            View::Home | View::New | View::Radio | View::RecentlyAdded | View::MadeForYou | View::Artists => return None,
        };
        self.list_song(list, i)?.catalog_id.clone()
    }

    /// Warms a stopped engine, at most once per [`WARM_RETRY`], unless it reported that no song
    /// can play. Not while a hand-over waits to be taken in (the song handed over is what to
    /// warm with), and never for the demo's songs. A kept queue that is being read does not hold
    /// it: the warm-up starts at once, as it does with none kept ([`queue_keep`]). Whether it asked
    /// for a warm-up.
    fn maybe_warm(&mut self) -> bool {
        if !self.auto_warm || self.player.engine_alive || self.player.halted || self.plugin_open() || self.hand_over_waiting || self.demo {
            return false;
        }
        if self.last_warm.is_some_and(|t| t.elapsed() < WARM_RETRY) {
            return false;
        }
        let Some(id) = self.warm_candidate() else { return false };
        self.last_warm = Some(Instant::now());
        if self.send(Command::Warm { catalog_id: id }) {
            let generation = self.engine.generation();
            if generation != self.engine_generation {
                // A fresh engine process: it has had no prefetch yet.
                self.engine_generation = generation;
                self.last_prefetch = None;
            }
        }
        true
    }

    /// The song to warm with: the current one, else the first playable song in the library.
    /// Never radio (a live station or an episode): warming one would license and start its
    /// stream, muted, without the user asking.
    fn warm_candidate(&self) -> Option<String> {
        if let Some(id) = self.current_id().filter(|id| !prestissimo_apple::radio::is_radio_id(id)) {
            return Some(id.to_string());
        }
        self.catalog.songs(0, 200).ok()?.into_iter().filter_map(|s| s.catalog_id).find(|id| !prestissimo_apple::radio::is_radio_id(id))
    }

    /// Background results arrive here (see [`crate::inbox`]).
    pub fn set_inbox(&mut self, inbox: crate::inbox::Inbox) {
        self.inbox = Some(inbox);
    }

    /// This player's build (see [`crate::build::id`]). A headless player hands over only to a
    /// player of another build ([`hand_over`]).
    pub fn set_build(&mut self, build: &str) {
        self.build = Some(build.to_owned());
    }

    /// What the window attached sent: a key, or its new size. A key that came inside a paste is
    /// taken as one (see [`App::handle_pasted_key`]). Once the app is quitting, keys are let go, as
    /// the loop let go of the rest of a batch.
    pub fn window_input(&mut self, input: prestissimo_protocol::window::WindowInput) {
        use prestissimo_protocol::window::WindowInput;
        match input {
            WindowInput::Key(_) if self.quit => {}
            WindowInput::Key(key) if key.pasted => self.handle_pasted_key(crate::screen::key_event(key)),
            WindowInput::Key(key) => self.handle_key(crate::screen::key_event(key)),
            WindowInput::Resize { width, height } => self.resize(width, height),
            WindowInput::Focused => self.person_back(),
        }
    }

    /// The person is back at the PC: the session was unlocked or connected to, the PC woke from
    /// sleep, the display came on, or the window gained focus.
    ///
    /// A running engine hears it ([`EngineLink::person_back`]): with Settings' warm-up on it lives
    /// through the PC's sleep, holding the paused song and the songs built ahead, whose licences
    /// may have run out meanwhile, and it renews them at once (issue #116). Not after a fatal error:
    /// no song can play until the person acts.
    ///
    /// A song paused with no engine (it ended, or exited after its idle limit with warm-up off) is
    /// warmed for, so the engine comes up and builds the song at its place ([`App::send_prefetch`]
    /// on its Ready), and Space starts it at once (issue #101). Only for a paused song (never while
    /// it or a plugin plays, never radio), and only as any warm-up is ([`App::maybe_warm`]): at most
    /// once per [`WARM_RETRY`], never while halted, in the demo or while a plugin's mode is open,
    /// and not with Settings' warm-up off.
    pub fn person_back(&mut self) {
        if self.player.engine_alive && !self.player.halted {
            self.engine.person_back();
        }
        if self.paused_without_track().is_some() && !self.plugin_heard() {
            self.maybe_warm();
        }
    }

    /// A window attached that said which Windows session it runs in (None: it did not), which the
    /// copy to the clipboard needs ([`crate::clipboard::window_for`]) and the log of a copy that did
    /// not work reads. Then as [`App::window_attached`].
    pub fn window_attached_from(&mut self, open: Option<String>, session: Option<u32>) {
        self.window_session = session;
        crate::clipboard::note_window_session(session);
        self.window_attached(open);
    }

    /// A window attached and has the screen: the whole screen is drawn for it, in the mode it is
    /// in, or in the mode of plugin `open` (`prestissimo <plugin id>`). A plugin that has not
    /// loaded yet is waited for: its mode opens once it has. One named after the plugins have
    /// loaded either opens at once or is not there, and is not waited for.
    ///
    /// Opening a window says playing is likely next, so a stopped engine starts warming now (when
    /// Settings has the warm-up on), as it does as the player starts. The song under the cursor is
    /// prepared too, while someone looks at the lists. Nothing the last window left is dropped:
    /// pages, search results and the clients behind them are all still here.
    pub fn window_attached(&mut self, open: Option<String>) {
        self.attach_pending = false;
        self.window = true;
        self.dirty = true;
        // Someone is there: an engine that crashes from here on is warmed again at once (see
        // CRASH_WARMS).
        self.crash_warms = 0;
        // What failed while nobody looked is the first thing this window says, once.
        if let Some(failure) = self.unseen_failure.take() {
            self.status = Some(failure);
        }
        let opened = open.as_deref().is_some_and(|id| self.open_plugin_by_id(id));
        let waiting = open.is_some() && !opened && !self.plugins_loaded;
        // Opened by [`App::open_wanted_plugin`] once the plugins have loaded.
        self.open_wanted = open.filter(|_| waiting);
        // A start in a plugin's mode asks nothing of Apple Music (as at the start of a window).
        if !waiting && self.settings.warm_up {
            self.auto_warm = true;
            self.maybe_warm();
        }
        // A start straight into a plugin's mode held Apple Music's library sync back until Apple
        // Music's mode comes on screen, and a player started at sign-in held Apple's sign-in
        // window back for its syncs: a window that shows Apple Music's mode lets them go.
        if !waiting && self.plugin.is_none() {
            self.release_deferred_sync();
        }
        if !self.demo {
            self.enable_highlight_prefetch();
        }
    }

    /// A window started this player and will attach: it has not yet (it sets the player's ready
    /// event, and attaches as it hears it). Its first frame is the player's first frame, and what
    /// comes after it waits for the window (see [`App::attach_pending`]).
    pub fn expect_window(&mut self) {
        self.attach_pending = true;
    }

    /// Whether a window is on its way: one that started this player ([`App::expect_window`]) or one
    /// that was answered `Ok` to its `Attach` and has not attached yet. The connection's thread
    /// attaches the link right after it has written the answer, and tells the loop
    /// ([`App::window_attached`]); the loop draws that window's first frame at the pass that hears
    /// of it, so what comes after the first frame waits for it (see [`crate::player`]).
    pub fn attach_pending(&self) -> bool {
        self.attach_pending
    }

    /// The window that had the screen is gone, for any reason but another window taking the
    /// screen. Nothing it left is dropped, and what plays plays on, unless Settings says closing
    /// the window quits Prestissimo ([`App::keep_playing`]).
    pub fn window_gone(&mut self) {
        self.window = false;
        self.window_session = None;
        crate::clipboard::note_window_session(None);
        self.open_wanted = None;
        // Nobody looks at the lists: nothing prepares the song under the cursor.
        self.prefetch_highlight = false;
        if !self.keep_playing() {
            self.quit();
        }
    }

    /// The icon by the clock shows, or has gone: a player shows it from the start and runs until
    /// Quit, so the idle exit applies only while this is false.
    pub fn set_icon_shown(&mut self, shown: bool) {
        self.icon_shown = shown;
    }

    /// Whether the icon by the clock shows (see [`App::set_icon_shown`]).
    pub fn icon_shown(&self) -> bool {
        self.icon_shown
    }

    /// What says whether the claude.ai relay runs: a player that runs it is there for claude.ai, so
    /// it never exits idle (only a player whose icon could not be added would). Asked once a pass,
    /// and it never waits.
    pub fn set_relay_running(&mut self, running: impl Fn() -> bool + 'static) {
        self.relay_running = Some(Box::new(running));
    }

    /// Whether the claude.ai relay runs in this player (see [`App::set_relay_running`]).
    pub fn relay_runs(&self) -> bool {
        self.relay_running.as_ref().is_some_and(|running| running())
    }

    /// Called with a catalogue id whenever the lyrics pane needs lyrics it does not have; the
    /// fetch runs elsewhere and answers with [`crate::inbox::Update::Lyrics`].
    pub fn set_lyrics_fetcher(&mut self, fetch: impl FnMut(String) + 'static) {
        self.lyrics_fetcher = Some(Box::new(fetch));
    }

    /// Where catalogue searches go: the search runs elsewhere (off this thread) and answers with
    /// [`crate::inbox::Update::CatalogResults`] or `CatalogFailed`. Without it, search covers the
    /// library only.
    /// What opens Apple's sign-in window when the engine says the player is not signed in (no
    /// token, or Apple refused it). The window runs elsewhere and answers with
    /// [`crate::inbox::Update::SignInFinished`]. Without it the engine's message is shown instead.
    pub fn set_sign_in(&mut self, open: impl FnMut() + 'static) {
        self.sign_in = Some(Box::new(open));
    }

    /// What opens a window of Prestissimo when the icon by the clock asks (Open, or a click on it):
    /// it starts the window off the loop's thread and tells a failure by itself, since the loop
    /// never waits on the file system or on Windows. Only a player with an icon has one: without
    /// it Open does nothing.
    pub fn set_window_opener(&mut self, open: impl FnMut() + 'static) {
        self.window_opener = Some(Box::new(open));
    }

    /// What starts the claude.ai relay when `prestissimo connect claude-web` asks
    /// ([`prestissimo_protocol::control::ControlRequest::StartRelay`]): it starts the relay's thread,
    /// unless it runs, and never waits (see [`crate::relay`]). A player without one (the demo)
    /// answers that it runs no relay.
    pub fn set_relay_starter(&mut self, start: impl FnMut() + 'static) {
        self.relay_starter = Some(Box::new(start));
    }

    /// What asks the window attached to put a text on the clipboard through its terminal (OSC 52),
    /// for a copy the player could not make itself ([`crate::clipboard::finish`]). It hands the text
    /// over and never waits, and says whether the window took it: the player has it send
    /// [`prestissimo_protocol::window::WindowOutput::Copy`] through the window link.
    pub fn set_window_copier(&mut self, copy: impl FnMut(String) -> bool + 'static) {
        self.window_copier = Some(Box::new(copy));
    }

    /// Whether a sign-in window this app asked for is open.
    pub fn sign_in_open(&self) -> bool {
        self.sign_in_open
    }

    /// Where Autoplay's requests go: the songs are found elsewhere (off this thread) and come back
    /// as [`crate::inbox::Update::AutoplaySongs`]. Without it the queue simply ends.
    pub fn set_autoplay_source(&mut self, ask: impl FnMut(crate::autoplay::Request) + 'static) {
        self.autoplay_source = Some(Box::new(ask));
        self.maybe_autoplay();
    }

    /// Whether Autoplay is on (key `o`).
    pub fn autoplay_on(&self) -> bool {
        self.autoplay
    }

    /// Asks for Autoplay songs once the queue is about to run out: its last song has started
    /// (loading, playing or paused), repeat is off, Autoplay is on and a source is hooked up. Asked
    /// at most once per seed (the last song) for one queue, so a song's reports never ask again;
    /// a queue the user replaces starts afresh ([`App::restart_autoplay`]). Cheap when there is
    /// nothing to ask, so every entry point can call it. Not while a long list is still being
    /// queued (the queue is not complete) or while no song can play.
    fn maybe_autoplay(&mut self) {
        // A queue restored from the last run asks for nothing until a song of it plays.
        if self.plugin_heard() || self.queue_idle {
            return;
        }
        // A station plays on by itself (see [`pages`]): Autoplay stays out of its way.
        if self.pages.station.is_some() {
            self.maybe_station_refill();
            return;
        }
        if !self.autoplay || self.autoplay_source.is_none() || self.pending_fill.is_some() || self.player.halted {
            return;
        }
        if self.player.state == PlayState::Stopped || self.queue.repeat() != Repeat::Off {
            return;
        }
        if self.queue.pos().is_none_or(|p| p + 1 != self.queue.len()) {
            return;
        }
        let Some(seed) = self.current_id().map(str::to_owned) else { return };
        // Radio (a live station, an episode) is no seed for similar songs.
        if prestissimo_apple::radio::is_radio_id(&seed) {
            return;
        }
        if self.autoplay_seed.as_deref() == Some(seed.as_str()) {
            return;
        }
        let mut exclude = self.played.clone();
        exclude.extend(self.queue.entries().iter().filter_map(|e| e.song.catalog_id.clone()));
        let mut exclude_recordings = self.played_recordings.clone();
        exclude_recordings.extend(self.queue.entries().iter().filter_map(|e| crate::autoplay::recording_key(&e.song.name, &e.song.artist)));
        if let Some(ask) = self.autoplay_source.as_mut() {
            ask(crate::autoplay::Request { seed: seed.clone(), exclude, exclude_recordings });
        }
        self.autoplay_seed = Some(seed);
        self.autoplay_pending = true;
    }

    /// Autoplay's songs for `seed` arrived. Only the answer to the latest request counts, once,
    /// and only while the queue still ends with its seed (with repeat off and Autoplay on): the
    /// user may have played something else meanwhile. Songs already in the queue or played this
    /// session are dropped, by catalogue id or as recordings (another release of one under
    /// another id); the rest follow the queue as Autoplay songs, prefetched like any queued song.
    /// When the queue ran out before the answer came, the first one plays (unless no song can
    /// play now: then they wait in the queue for the user). An empty answer (or a failure) leaves
    /// the queue to end.
    fn set_autoplay_songs(&mut self, seed: String, songs: Vec<Song>) {
        if !self.autoplay_pending || self.autoplay_seed.as_deref() != Some(seed.as_str()) {
            // Stale (for an earlier seed) or the same answer again.
            return;
        }
        self.autoplay_pending = false;
        let resume = std::mem::take(&mut self.autoplay_resume);
        // A long list still being queued is completed first, so its songs come before these.
        self.run_deferred();
        let ends_with_seed = self.queue.entries().last().and_then(|e| e.song.catalog_id.as_deref()) == Some(seed.as_str());
        if !self.autoplay || self.queue.repeat() != Repeat::Off || !ends_with_seed || self.queue.pos().is_none() {
            return;
        }
        let mut known: std::collections::HashSet<&str> = self.queue.entries().iter().filter_map(|e| e.song.catalog_id.as_deref()).collect();
        known.extend(self.played.iter().map(String::as_str));
        let mut recordings: std::collections::HashSet<(String, String)> =
            self.queue.entries().iter().filter_map(|e| crate::autoplay::recording_key(&e.song.name, &e.song.artist)).collect();
        let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut fresh: Vec<Arc<Song>> = Vec::with_capacity(songs.len());
        for s in songs {
            let Some(id) = s.catalog_id.as_deref() else { continue };
            if known.contains(id) || !taken.insert(id.to_string()) {
                continue;
            }
            if let Some(key) = crate::autoplay::recording_key(&s.name, &s.artist) {
                if self.played_recordings.contains(&key) || !recordings.insert(key) {
                    continue;
                }
            }
            fresh.push(Arc::new(s));
        }
        if fresh.is_empty() {
            return;
        }
        self.queue.add_autoplay(fresh);
        self.queue_cursor.fit(self.queue.len(), self.rows);
        self.dirty = true;
        // Never while halted (a fatal error since): nothing goes to the engine by itself then.
        if resume && !self.player.halted && self.player.state == PlayState::Stopped && self.queue.advance(false) {
            self.start_current(None, true);
        }
        self.update_prefetch();
    }

    /// The user replaced the queue (Enter on a song, `P` or `S`, a remote Play): Autoplay starts
    /// afresh for it, so its last song is asked about even when an earlier queue ended on the
    /// same song, and an answer still on its way for the old queue is no longer wanted.
    fn restart_autoplay(&mut self) {
        self.autoplay_seed = None;
        self.autoplay_pending = false;
        self.autoplay_resume = false;
        // A station playing (or starting) is over too: the user chose something else.
        self.pages.station = None;
    }

    /// Key `o`: Autoplay on or off. Off drops the Autoplay songs still to come and forgets a
    /// request in flight; on asks at once when the queue is already on its last song.
    fn toggle_autoplay(&mut self) {
        self.autoplay = !self.autoplay;
        self.autoplay_seed = None;
        self.autoplay_pending = false;
        self.autoplay_resume = false;
        if self.autoplay {
            self.status = Some("Autoplay on: when the queue ends, similar songs play".into());
        } else {
            if self.queue.remove_upcoming_autoplay() > 0 {
                self.queue_cursor.fit(self.queue.len(), self.rows);
                self.update_prefetch();
            }
            self.status = Some("Autoplay off: playback stops when the queue ends".into());
        }
        self.dirty = true;
    }

    /// Opens a page by its key ("home", "new", "radio", "charts", "artist:<catalogue id>",
    /// "album:<catalogue id>", "library:recently-added", "library:artists",
    /// "library:made-for-you"), pushing it on the navigation stack so Esc returns (see
    /// [`pages`]; the ACTIONS track calls it for Go to Artist and Go to Album). It says
    /// "Loading..." until the page comes from the browse source.
    pub(crate) fn open_page(&mut self, key: &str) {
        self.open_page_labelled(key, "");
    }

    /// Plays an algorithmic station endlessly, or says plainly that a live one cannot be played
    /// (see [`pages`]; the ACTIONS track calls it for Create Station).
    pub(crate) fn play_station(&mut self, station: prestissimo_apple::browse::Station) {
        self.start_station(station);
    }

    /// A page of shelves arrived: the pages waiting for it show it (see [`pages`]).
    fn set_page(&mut self, key: String, page: Result<prestissimo_apple::browse::Page, String>) {
        // The search view's browse categories come as a page too (see [`search`]).
        if key == search::LANDING {
            return self.landing_arrived(page);
        }
        self.page_arrived(key, page);
    }

    /// More songs for the playing station arrived (see [`pages`]).
    fn set_station_tracks(&mut self, station_id: String, songs: Vec<Song>) {
        self.station_songs(station_id, songs);
    }

    /// An action finished: the data the actions worker sent ahead of it (credits, a page, a
    /// station, songs to queue) is taken in, the message goes to the status line, and a changed
    /// library is synced again in the background (see [`actions`]).
    fn action_done(&mut self, message: String, library_changed: bool) {
        self.finish_action(message, library_changed);
    }

    /// A copy to the clipboard finished on a worker: the status line says how it went. One Windows
    /// did not take, or that went to the clipboard of another Windows session than the window's, is
    /// asked of the window attached, through its terminal, once ([`crate::clipboard::finish`]);
    /// with no window the status line says it failed. Nothing here waits: the write was made on the
    /// worker, and the window is handed the text.
    pub(crate) fn copy_finished(&mut self, done: crate::clipboard::Finished) {
        let window = crate::clipboard::window_for(self.window, self.window_session);
        let mut copier = self.window_copier.as_mut();
        let status = crate::clipboard::finish(done, window, |text| copier.as_mut().is_some_and(|copy| copy(text)));
        self.background_status(status);
    }

    /// A song's rating arrived: cached (hearts on screen, the open menu's Favourite entry).
    fn set_song_rating(&mut self, song_id: String, rating: prestissimo_apple::browse::Rating) {
        self.rating_arrived(song_id, rating);
    }

    /// Apple's sign-in window closed: signed in, the song that stopped for it plays on.
    fn sign_in_finished(&mut self, finished: crate::signin::Finished) {
        use crate::signin::Finished;
        self.sign_in_open = false;
        self.dirty = true;
        match finished {
            Finished::SignedIn => {
                self.sign_in_declined = false;
                self.status = Some("Signed in to Apple Music.".into());
                self.player.fatal = None;
                if self.player.halted {
                    if self.player.state == PlayState::Paused && self.queue.current().is_some() && !self.plugin_heard() {
                        // Space's path: plays the song on from where the sign-in stopped it.
                        self.toggle_pause();
                    } else {
                        self.player.halted = false;
                    }
                }
            }
            Finished::Declined => {
                self.sign_in_declined = true;
                self.player.fatal = Some("Not signed in to Apple Music: play something to sign in.".into());
            }
            Finished::Quiet => {}
            Finished::Failed(why) => {
                self.tell_failure(&why);
                self.player.fatal = Some(why);
            }
        }
    }

    pub(crate) fn inbox_ref(&self) -> Option<&crate::inbox::Inbox> {
        self.inbox.as_ref()
    }

    /// The player is going and takes nothing more from its inbox: what waits there is let go,
    /// and so is what comes after. A request is then told at once that the player is shutting
    /// down, rather than waiting for an answer that would never come.
    pub fn close_inbox(&mut self) {
        self.inbox = None;
    }

    /// Applies background results and asks for lyrics the pane is waiting for. Cheap when
    /// nothing is queued; called once per loop pass.
    ///
    /// It takes what was queued as it started, and no more. A plugin that publishes without a
    /// pause queues again as soon as its last update is taken; that one waits for the next pass,
    /// which its wake brings, so keys and frames always come between.
    pub fn poll_inbox(&mut self) {
        let mut left = self.inbox.as_ref().map_or(0, |i| i.queued());
        while left > 0 {
            let Some(u) = self.inbox.as_ref().and_then(|i| i.try_recv()) else { break };
            left -= 1;
            // Hide songs: the ones it hides never reach search, pages, Autoplay or stations.
            let u = self.hide_in(u);
            match u {
                crate::inbox::Update::LibraryChanged(msg) => {
                    self.invalidate_library();
                    self.background_status(msg);
                    self.library_synced();
                }
                crate::inbox::Update::Lyrics { catalog_id, lines } => self.set_lyrics(catalog_id, lines),
                crate::inbox::Update::Status(msg) => self.background_status(msg),
                crate::inbox::Update::SyncFailed(msg) => {
                    self.background_status(msg);
                    self.library_sync_failed();
                }
                crate::inbox::Update::CatalogResults { query, found } => self.set_catalog_results(query, found),
                crate::inbox::Update::CatalogFailed { query, message } => self.catalog_search_failed(query, message),
                crate::inbox::Update::SignInFinished(f) => {
                    self.sign_in_finished(f);
                    self.account_changed();
                }
                crate::inbox::Update::CatalogAlbumTracks { album_id, songs } => self.set_catalog_album_tracks(album_id, songs),
                crate::inbox::Update::AutoplaySongs { seed, songs } => self.set_autoplay_songs(seed, songs),
                crate::inbox::Update::Page { key, page } => self.set_page(key, page),
                crate::inbox::Update::StationTracks { station_id, songs } => self.set_station_tracks(station_id, songs),
                crate::inbox::Update::ActionDone { message, library_changed } => self.action_done(message, library_changed),
                crate::inbox::Update::SongRating { song_id, rating } => self.set_song_rating(song_id, rating),
                crate::inbox::Update::Copied(done) => self.copy_finished(done),
                crate::inbox::Update::MediaKey(key) => self.handle_media_key(key),
                crate::inbox::Update::Tray(action) => self.handle_tray(action),
                crate::inbox::Update::TrayShown(shown) => self.set_icon_shown(shown),
                crate::inbox::Update::PersonBack => self.person_back(),
                crate::inbox::Update::Control { request, reply } => {
                    let answer = self.handle_control(request);
                    let _ = reply.send(answer);
                }
                crate::inbox::Update::HandOver { claim, build, reply } => {
                    let answer = self.hand_over_asked(&claim, build);
                    let _ = reply.send(answer);
                }
                crate::inbox::Update::HandOverSent => self.hand_over_sent = true,
                crate::inbox::Update::QueueRestored(restored) => self.queue_restored(restored),
                crate::inbox::Update::WindowAttached { open, session } => self.window_attached_from(open, session),
                crate::inbox::Update::WindowInput(input) => self.window_input(input),
                crate::inbox::Update::WindowGone => self.window_gone(),
                crate::inbox::Update::Settings(outcome) => self.settings_outcome(outcome),
                crate::inbox::Update::Plugin { plugin, message } => self.plugin_message(plugin, message),
                u @ (crate::inbox::Update::PluginScreen { .. }
                | crate::inbox::Update::PluginNotice { .. }
                | crate::inbox::Update::PluginAsk { .. }
                | crate::inbox::Update::PluginStopped { .. }
                | crate::inbox::Update::PluginAct { .. }
                | crate::inbox::Update::PluginAudio { .. }
                | crate::inbox::Update::PluginSettingsForm { .. }) => self.dll_plugin_update(u),
            }
        }
        let wanted = self.lyrics_wanted().map(str::to_owned);
        if wanted.is_some() && wanted != self.lyrics_requested {
            if let (Some(id), Some(fetch)) = (wanted.clone(), self.lyrics_fetcher.as_mut()) {
                fetch(id);
            }
            self.lyrics_requested = wanted;
        }
        self.maybe_autoplay();
    }

    /// What is playing, for remote control and the Windows media overlay.
    pub fn now_playing(&self) -> Option<prestissimo_protocol::control::NowPlaying> {
        if self.plugin_has_transport() {
            return self.plugin_now_playing();
        }
        self.apple_music_now_playing()
    }

    /// What Apple Music plays, whichever source has the transport.
    pub(crate) fn apple_music_now_playing(&self) -> Option<prestissimo_protocol::control::NowPlaying> {
        let song = self.queue.current()?;
        let state = match self.player.state {
            PlayState::Playing => "playing",
            PlayState::Paused => "paused",
            PlayState::Loading => "loading",
            PlayState::Stopped => "stopped",
        };
        Some(prestissimo_protocol::control::NowPlaying {
            song: song_info(song),
            state: state.into(),
            position: self.player.shown,
            duration: self.player.duration,
            volume_percent: self.volume.effective(),
        })
    }

    /// A media key or the Windows media overlay asked for this: PlayPause is Space (it also stops a
    /// load), Play and Pause never do each other's job, Stop keeps the queue, Next and Previous are
    /// n and p.
    pub fn handle_media_key(&mut self, key: crate::inbox::MediaKey) {
        use crate::inbox::MediaKey;
        if self.plugin_has_transport() {
            self.plugin_media_key(key);
            return;
        }
        // Like a key press: a long list still being queued is finished first, and the status
        // line makes way for whatever this key has to say.
        self.run_deferred();
        if self.status.take().is_some() {
            self.dirty = true;
        }
        let state = self.player.state;
        match key {
            // Exactly Space, Loading and Stopped included.
            MediaKey::PlayPause => self.toggle_pause(),
            // Windows sends Play or Pause for the one play/pause key, by what the overlay shows
            // (it shows a loading song as playing), so neither ever does the other's job: Play
            // never pauses, Pause never resumes or starts anything.
            MediaKey::Play => {
                if matches!(state, PlayState::Paused | PlayState::Stopped) {
                    self.toggle_pause();
                }
            }
            MediaKey::Pause => {
                // A loading song is about to play: pausing it stops the load, as Space does.
                if matches!(state, PlayState::Playing | PlayState::Loading) {
                    self.toggle_pause();
                }
            }
            MediaKey::Stop => {
                // As at the end of the queue: the queue stays, and Play starts the current song
                // again from the start.
                if state != PlayState::Stopped && self.send(Command::Stop) {
                    let p = &mut self.player;
                    p.state = PlayState::Stopped;
                    p.position = 0.0;
                    p.shown = 0.0;
                    p.at = None;
                    p.report_due = None;
                    p.last_error = None;
                    // Reports still in flight about the song are stale: an Ended must not
                    // advance the queue, a Playing must not bring it back.
                    p.hold = Hold::Released;
                    self.dirty = true;
                }
            }
            MediaKey::Next => self.next(),
            MediaKey::Previous => self.previous(),
        }
        self.maybe_warm();
        if self.prefetch_highlight {
            self.update_prefetch();
        }
        self.maybe_autoplay();
    }

    /// The icon by the clock was used (see [`crate::tray`]): Open starts a window the way the Start
    /// menu entry does (through [`App::set_window_opener`]), Play or Pause, Next and Previous are
    /// the media keys' (so they act on the source that last started playing), and Quit quits the
    /// player.
    pub fn handle_tray(&mut self, action: crate::tray::TrayAction) {
        use crate::inbox::MediaKey;
        use crate::tray::TrayAction;
        match action {
            TrayAction::Open => {
                if let Some(open) = self.window_opener.as_mut() {
                    open();
                }
            }
            TrayAction::PlayPause => self.handle_media_key(MediaKey::PlayPause),
            TrayAction::Next => self.handle_media_key(MediaKey::Next),
            TrayAction::Previous => self.handle_media_key(MediaKey::Previous),
            TrayAction::Quit => self.quit(),
        }
    }

    /// Answers a remote-control request (prestissimo-mcp over the control pipe, see [`crate::control`]).
    /// Each command does what its key does; what it cannot do comes back as a short message.
    ///
    /// `Play { songs, start }` follows the protocol to the letter: the queue becomes every
    /// playable song of `songs`, in their order, and `songs[start]` plays (the next playable one
    /// when it cannot), started the way Enter starts a song. The songs before it stay in the
    /// queue, so Previous goes back to them. (Enter on a list differs only there: its queue starts
    /// at the chosen row.) With shuffle on, the rest of the queue is shuffled behind the playing
    /// song, as the shuffle key does; turning shuffle off restores the list's order.
    pub fn handle_control(&mut self, request: prestissimo_protocol::control::ControlRequest) -> prestissimo_protocol::control::ControlResponse {
        use prestissimo_protocol::control::{ControlRequest as Req, ControlResponse as Resp};
        // Once it handed over to a player of another build, a headless player takes no more requests.
        if self.handing_over.is_some() {
            return Resp::Error { message: crate::control::HANDING_OVER.into() };
        }
        // As before a key: a long list queued by Enter is completed first.
        self.run_deferred();
        match request {
            Req::NowPlaying => return Resp::NowPlaying { now: self.now_playing(), build: self.build.clone() },
            Req::Queue { limit } => return self.control_queue(limit),
            Req::HandOver { build } => return self.hand_over(build.as_deref()),
            Req::Attach { build, .. } => return self.attach_answer(&build),
            Req::StartRelay => {
                return match self.relay_starter.as_mut() {
                    Some(start) => {
                        start();
                        Resp::Ok
                    }
                    None => Resp::Error { message: NO_RELAY.into() },
                }
            }
            _ if self.plugin_takes(&request) => return self.plugin_control(request),
            _ => {}
        }
        // A command clears the status line, as a key does, so an engine failure it causes is the
        // only "Engine:" message there afterwards.
        if self.status.take().is_some() {
            self.dirty = true;
        }
        let done = match request {
            Req::Play { songs, start } => self.control_play(songs, start),
            Req::Enqueue { songs, next } => self.control_enqueue(songs, next),
            Req::Pause => match self.player.state {
                PlayState::Playing | PlayState::Loading => {
                    self.toggle_pause();
                    Ok(())
                }
                PlayState::Paused => Ok(()),
                PlayState::Stopped => Err("nothing playing".to_string()),
            },
            Req::Resume => match self.player.state {
                PlayState::Paused | PlayState::Stopped => self.control_toggle(),
                PlayState::Playing | PlayState::Loading => Ok(()),
            },
            Req::TogglePause => self.control_toggle(),
            Req::Next => match self.queue.next_index(false) {
                Some(_) => {
                    self.next();
                    Ok(())
                }
                None if self.queue.is_empty() => Err("the queue is empty".to_string()),
                None => Err("end of the queue".to_string()),
            },
            Req::Previous => {
                if self.queue.current().is_none() {
                    Err("nothing playing".to_string())
                } else {
                    self.previous();
                    Ok(())
                }
            }
            Req::Seek { seconds } => self.control_seek(seconds),
            Req::SetVolume { percent } => {
                if percent > 100 {
                    Err("volume must be 0 to 100 percent".to_string())
                } else {
                    self.change_volume(percent as i16 - self.volume.percent() as i16);
                    Ok(())
                }
            }
            Req::NowPlaying | Req::Queue { .. } | Req::HandOver { .. } | Req::Attach { .. } | Req::StartRelay => Ok(()),
        };
        self.maybe_autoplay();
        match done {
            Err(message) => Resp::Error { message },
            Ok(()) => match self.status.as_deref() {
                Some(s) if s.starts_with("Engine: ") => Resp::Error { message: s.to_string() },
                _ => Resp::Ok,
            },
        }
    }

    /// What this player answers a window that asks to attach (see
    /// [`prestissimo_protocol::control::ControlRequest::Attach`]), whose build is `build`: `Ok`
    /// when it is of this player's build, and an error otherwise. A window of another build is
    /// answered [`crate::screen::OTHER_BUILD`], and starts a player of its own, as does one that
    /// asks as this player quits (a `q` or the icon's Quit came earlier in the same batch): it would
    /// be told goodbye at once, or attach after the goodbye and wait for the process to end.
    fn attach_answer(&mut self, build: &str) -> prestissimo_protocol::control::ControlResponse {
        use prestissimo_protocol::control::ControlResponse as Resp;
        if self.build.as_deref() != Some(build) {
            return Resp::Error { message: crate::screen::OTHER_BUILD.into() };
        }
        if self.quit {
            return Resp::Error { message: crate::control::SHUTTING_DOWN.into() };
        }
        self.attach_pending = true;
        Resp::Ok
    }

    /// A control-protocol song as the queue holds it; None when it has no catalogue id to play.
    fn control_song(info: prestissimo_protocol::control::SongInfo) -> Option<Arc<Song>> {
        use prestissimo_protocol::control::SongRating;
        let catalog_id = info.catalog_id.filter(|id| !id.trim().is_empty())?;
        Some(Arc::new(Song {
            catalog_id: Some(catalog_id),
            name: info.name,
            artist: info.artist,
            album: info.album,
            duration_ms: info.duration_ms,
            // The queue marks an explicit song, so a hand-over and an AI client's queue keep it.
            rating: match info.rating {
                Some(SongRating::Explicit) => prestissimo_apple::ContentRating::Explicit,
                Some(SongRating::Clean) => prestissimo_apple::ContentRating::Clean,
                None => prestissimo_apple::ContentRating::None,
            },
            ..Song::default()
        }))
    }

    /// Play (see [`App::handle_control`]): the queue becomes every playable song given, in order,
    /// and `songs[start]` (or the next playable song after it) plays.
    fn control_play(&mut self, songs: Vec<prestissimo_protocol::control::SongInfo>, start: usize) -> Result<(), String> {
        if start >= songs.len() && !songs.is_empty() {
            return Err(format!("start {start} is past the end of the list ({} songs)", songs.len()));
        }
        let playable = |s: &prestissimo_protocol::control::SongInfo| s.catalog_id.as_deref().is_some_and(|id| !id.trim().is_empty());
        // The playing song's place in the queue: the playable songs before it.
        let before = songs[..start.min(songs.len())].iter().filter(|s| playable(s)).count();
        let Some(first) = songs.iter().skip(start).find(|s| playable(s)) else {
            return Err(if before == 0 { "no playable songs".to_string() } else { format!("no playable song from start {start} on") });
        };
        let (id, duration_ms) = (first.catalog_id.clone().unwrap_or_default(), first.duration_ms);
        self.played_recordings.extend(crate::autoplay::recording_key(&first.name, &first.artist));
        self.pending_fill = None;
        self.restart_autoplay();
        // Start the audio before building the queue, as Enter does.
        self.begin_play(id, duration_ms, None, true);
        // `control_song` keeps exactly the songs `playable` counts, so `before` indexes the queue.
        let queue: Vec<Arc<Song>> = songs.into_iter().filter_map(Self::control_song).collect();
        if before > 0 && self.queue.shuffle() {
            // Built in list order first, so that turning shuffle off restores it; then shuffled
            // around the playing song exactly as the shuffle key does.
            self.queue.replace(Vec::<Arc<Song>>::new(), &mut self.rng);
            self.queue.set_shuffle(false, &mut self.rng);
            self.queue.replace(queue, &mut self.rng);
            self.queue.jump(before);
            self.queue.set_shuffle(true, &mut self.rng);
        } else {
            // With `before` 0 this is Enter's queue exactly (shuffle keeps the first song first).
            self.queue.replace(queue, &mut self.rng);
            self.queue.jump(before);
        }
        self.queue_cursor.fit(self.queue.len(), self.rows);
        self.update_prefetch();
        self.dirty = true;
        Ok(())
    }

    /// Enqueue: like `A` (after the current song) or `a` (at the end) on these songs.
    fn control_enqueue(&mut self, songs: Vec<prestissimo_protocol::control::SongInfo>, next: bool) -> Result<(), String> {
        let songs: Vec<Arc<Song>> = songs.into_iter().filter_map(Self::control_song).collect();
        let what = match songs.as_slice() {
            [] => return Err("no playable songs".to_string()),
            [one] => format!("\"{}\"", one.name),
            many => format!("{} songs", many.len()),
        };
        if next {
            self.queue.insert_next(songs);
            self.status = Some(format!("Playing next: {what}"));
        } else {
            self.queue.add(songs);
            self.status = Some(format!("Added to the queue: {what}"));
        }
        self.queue_cursor.fit(self.queue.len(), self.rows);
        self.update_prefetch();
        self.dirty = true;
        Ok(())
    }

    /// Space, except that an empty queue is an error rather than a hint on the status line.
    fn control_toggle(&mut self) -> Result<(), String> {
        if self.player.state == PlayState::Stopped && self.queue.is_empty() {
            return Err("the queue is empty".to_string());
        }
        self.toggle_pause();
        Ok(())
    }

    /// Seek to an absolute position (clamped to the song), like the arrow keys do.
    fn control_seek(&mut self, seconds: f64) -> Result<(), String> {
        if !seconds.is_finite() {
            return Err("seconds must be a number".to_string());
        }
        match self.player.state {
            PlayState::Stopped => Err("nothing playing".to_string()),
            PlayState::Loading => Err("the song is still loading".to_string()),
            PlayState::Playing | PlayState::Paused => {
                self.seek_to(seconds);
                Ok(())
            }
        }
    }

    /// The queue from the current song on (from the start when nothing is current), at most `limit`.
    fn control_queue(&self, limit: usize) -> prestissimo_protocol::control::ControlResponse {
        let pos = self.queue.pos();
        let songs: Vec<prestissimo_protocol::control::SongInfo> =
            self.queue.entries().get(pos.unwrap_or(0)..).unwrap_or_default().iter().take(limit).map(|e| song_info(&e.song)).collect();
        let current = (pos.is_some() && !songs.is_empty()).then_some(0);
        prestissimo_protocol::control::ControlResponse::Queue { current, songs }
    }

    /// Pins the shuffle order (tests).
    pub fn with_seed(mut self, seed: u64) -> Self {
        self.rng = Rng::new(seed);
        self
    }

    // ---- accessors ----

    pub fn view(&self) -> View {
        self.view
    }
    pub fn search_query(&self) -> &str {
        &self.search.query
    }
    pub fn search_focused(&self) -> bool {
        !self.plugin_open() && self.view == View::Search && self.search.focused
    }
    pub fn search_results(&self) -> &[Song] {
        &self.search.results
    }
    pub fn queue(&self) -> &Queue {
        &self.queue
    }
    pub fn player(&self) -> &Player {
        &self.player
    }
    pub fn volume_percent(&self) -> u8 {
        self.volume.percent()
    }
    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }
    pub fn lyrics_shown(&self) -> bool {
        self.show_lyrics
    }
    pub fn engine(&self) -> &E {
        &self.engine
    }
    pub fn engine_mut(&mut self) -> &mut E {
        &mut self.engine
    }
    pub fn catalog(&self) -> &C {
        &self.catalog
    }
    pub fn rows(&self) -> usize {
        self.rows
    }
    /// Lines the search list shows: its rows take the column heading row's place too.
    pub(crate) fn search_rows(&self) -> usize {
        self.rows + 1
    }
    pub fn should_quit(&self) -> bool {
        self.quit
    }
    /// True while playing: the loop then ticks at 4 Hz for the progress bar.
    pub fn wants_tick(&self) -> bool {
        self.player.state == PlayState::Playing || self.plugin_wants_tick()
    }
    pub fn engine_alive(&self) -> bool {
        self.player.engine_alive
    }
    /// Whether anything visible changed since the last call.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }
    pub fn saved(&self) -> Saved {
        // With Settings' choices (see [`settings`]).
        self.settings_saved(Saved { volume: self.volume.percent() as f64 / 100.0, view: self.view, autoplay: self.autoplay, sidebar: self.sidebar.on, ..Saved::default() })
    }

    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.status = Some(msg.into());
        self.dirty = true;
    }

    /// A message from a background job: a passing one, like any other. A lasting problem has
    /// its own place ([`App::problem`]), so a message never hides it for good.
    fn background_status(&mut self, msg: String) {
        self.status = Some(msg);
        self.dirty = true;
    }

    /// The lasting problem to show on the status line: the engine's fatal error, until the user
    /// resolves it. None when there is none (a missing audio output is `player().no_output`).
    pub fn problem(&self) -> Option<&str> {
        self.player.fatal.as_deref().filter(|s| !s.is_empty())
    }

    /// The library changed (a sync finished): reload lists when next shown.
    pub fn invalidate_library(&mut self) {
        self.songs.loaded = false;
        self.albums.loaded = false;
        self.playlists.loaded = false;
        // The sidebar lists the library's playlists too.
        self.reload_sidebar_playlists();
        let view = self.view;
        let focused = self.search.focused;
        self.switch_view(view);
        self.search.focused = focused;
        self.search.dirty = !self.search.query.is_empty();
    }

    /// The catalogue id whose lyrics the pane waits for, if any: the integration fetches them
    /// off the UI thread and hands them over with [`App::set_lyrics`].
    pub fn lyrics_wanted(&self) -> Option<&str> {
        if !self.show_lyrics {
            return None;
        }
        let id = self.current_id()?;
        match &self.lyrics {
            Some(l) if l.catalog_id == id => None,
            _ => Some(id),
        }
    }

    /// Lyrics for a song (empty `lines` when it has none); shown while it is the current song.
    pub fn set_lyrics(&mut self, catalog_id: String, lines: Vec<LyricLine>) {
        self.lyrics = Some(Lyrics { catalog_id, lines });
        self.dirty = true;
    }

    /// Scrolls the lyrics pane by `by` lines (a page is the pane's rows), when it shows unsynced
    /// lyrics of the song playing: they follow the song until the user scrolls, and follow it
    /// again on the next song. False when there is nothing to scroll (the pane is closed, the lyrics
    /// are synced or missing, or a plugin's mode is on screen), so the key is left to others.
    pub(crate) fn scroll_lyrics(&mut self, by: isize) -> bool {
        self.scroll_lyrics_with(|_, base, _| (base as isize + by).max(0) as usize)
    }

    /// A page: the lines the pane shows (as wrapped), not a count of lines, so none is skipped.
    pub(crate) fn scroll_lyrics_page(&mut self, down: bool) -> bool {
        self.scroll_lyrics_with(|lines, base, (rows, w)| {
            if down {
                crate::ui::lyrics_page_down(lines, base, rows.max(1), w.max(1))
            } else {
                crate::ui::lyrics_page_up(lines, base, rows.max(1), w.max(1))
            }
        })
    }

    fn scroll_lyrics_with(&mut self, to: impl FnOnce(&[LyricLine], usize, (usize, usize)) -> usize) -> bool {
        if self.plugin.is_some() || !self.show_lyrics || self.settings_shown() {
            return false;
        }
        let Some(l) = self.current_lyrics().filter(|l| l.lines.first().is_some_and(|x| x.start_ms.is_none())) else { return false };
        let (id, len) = (l.catalog_id.clone(), l.lines.len());
        let (drawn_first, rows, w) = self.lyrics_drawn.get();
        let base = match &self.lyrics_scroll {
            Some(s) if s.id == id => s.first,
            _ => drawn_first,
        };
        let first = to(&l.lines, base, (rows, w)).min(len - 1);
        self.lyrics_scroll = Some(LyricsScroll { id, first });
        self.dirty = true;
        true
    }

    /// Where the user scrolled the lyrics of the song playing to, if they did.
    pub(crate) fn lyrics_scrolled(&self) -> Option<usize> {
        let id = self.current_id()?;
        self.lyrics_scroll.as_ref().filter(|s| s.id == id).map(|s| s.first)
    }

    /// What the lyrics pane drew: its first line, rows and width (what a scroll starts from).
    pub(crate) fn note_lyrics_drawn(&self, first: usize, rows: usize, w: usize) {
        self.lyrics_drawn.set((first, rows, w));
    }

    pub fn current_lyrics(&self) -> Option<&Lyrics> {
        let id = self.current_id()?;
        self.lyrics.as_ref().filter(|l| l.catalog_id == id)
    }

    fn current_id(&self) -> Option<&str> {
        self.queue.current().and_then(|s| s.catalog_id.as_deref())
    }

    /// Sizes lists for a terminal of this size.
    pub fn resize(&mut self, width: u16, height: u16) {
        // The width decides whether the sidebar shows and how many cards a shelf shows.
        self.width = width;
        self.set_rows(crate::ui::list_rows(height));
    }

    pub fn set_rows(&mut self, rows: usize) {
        self.rows = rows.max(1);
        let search_rows = self.search_rows();
        self.search.cursor.fit(self.search.row_count(), search_rows);
        // An opened album shows its action line too.
        let album_rows = self.open_rows();
        if let Some(a) = &mut self.search.album {
            a.open.cursor.fit(a.open.songs.len(), album_rows);
        }
        self.songs.cursor.fit(self.songs.total, rows);
        let open_rows = self.open_rows();
        self.albums.cursor.fit(self.albums.items.len(), rows);
        if let Some(o) = &mut self.albums.open {
            o.cursor.fit(o.songs.len(), open_rows);
        }
        self.playlists.cursor.fit(self.playlists.items.len(), rows);
        if let Some(o) = &mut self.playlists.open {
            o.cursor.fit(o.songs.len(), open_rows);
        }
        self.queue_cursor.fit(self.queue.len(), rows);
        self.ensure_window();
        // Pages and the sidebar too.
        self.fit_pages();
        self.dirty = true;
    }

    /// Work deferred to once per batch of input, before drawing: the live search, and asking for
    /// the ratings of songs the next frame shows (for their hearts).
    pub fn prepare(&mut self) {
        if self.plugin_open() {
            return;
        }
        if self.search.dirty {
            self.run_search();
            if self.prefetch_highlight {
                self.update_prefetch();
            }
        }
        // The search view with an empty box shows the browse categories: asked the first time.
        if self.view == View::Search {
            self.ensure_landing(false);
        }
        if self.dirty {
            self.request_visible_ratings();
        }
    }

    /// Whether [`App::run_deferred`] has work: the loop runs it right after drawing.
    pub fn has_deferred(&self) -> bool {
        self.pending_fill.is_some()
    }

    /// Work that waits until the frame is on screen: the rest of a long list after Enter. Any key
    /// or engine event finishes it first, so it is never observable as a partial queue.
    pub fn run_deferred(&mut self) {
        let Some(from) = self.pending_fill.take() else { return };
        match self.catalog.songs(from, self.songs.total.saturating_sub(from)) {
            Ok(rest) => self.queue.extend_list(rest.into_iter().filter(playable).map(Arc::new), &mut self.rng),
            Err(e) => self.status = Some(format!("Loading songs failed: {e:#}")),
        }
        self.queue_cursor.fit(self.queue.len(), self.rows);
        self.update_prefetch();
        self.dirty = true;
        // The queue is complete now: its last song may be the one playing.
        self.maybe_autoplay();
    }

    // ---- input ----

    /// A key that came inside a paste (see [`App::handle_paste`]): a Tab in the search box is a
    /// space then, never a way out of the box. Anything else is the key as typed.
    pub fn handle_pasted_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Tab && self.search_focused() {
            self.handle_key(KeyEvent::new_with_kind(KeyCode::Char(' '), KeyModifiers::NONE, key.kind));
        } else {
            self.handle_key(key);
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        self.handle_key_inner(key);
        if self.plugin_open() || self.quit {
            return;
        }
        // Decided after the key: a key that started playback has woken the engine itself, so a
        // warm-up never precedes (or competes with) the user's choice.
        self.maybe_warm();
        if self.prefetch_highlight {
            self.update_prefetch();
        }
        // After the key too: one that started the queue's last song (or turned repeat off, or
        // Autoplay on) asks for Autoplay songs now, while that song plays.
        self.maybe_autoplay();
    }

    fn handle_key_inner(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        self.run_deferred();
        if self.status.take().is_some() {
            self.dirty = true;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && !alt && matches!(key.code, KeyCode::Char('c' | 'C')) {
            self.ctrl_c(key.kind);
            return;
        }
        self.quit_armed = None;
        // An open question takes its keys before any other (see [`question`]).
        if self.question_key(key) {
            return;
        }
        // A plugin's mode takes every key (see [`plugins`]).
        if self.plugin_open() {
            self.plugin_key(key);
            return;
        }
        // An open actions menu or dialog takes every key until it closes.
        if self.actions_key(key.code, ctrl, alt) {
            return;
        }
        // A plugin's page in Settings takes every key but Settings' own Ctrl or Alt character keys
        // (see [`settings`]).
        if self.plugin_page_key(key) {
            return;
        }
        // Settings (`,`), the keys overlay (`?`) and their questions (see [`settings`]).
        if self.settings_key(key.code, ctrl, alt) {
            return;
        }
        // 0 moves to the next mode, the first plugin's (Alt+0 also while typing a search).
        if key.code == KeyCode::Char('0') && !ctrl && (alt || !self.search_focused()) && self.has_modes() {
            if key.kind != KeyEventKind::Repeat {
                self.next_mode();
            }
            return;
        }
        // Alt+1 to Alt+9 switch views from anywhere, even while typing a search (where plain digits
        // are text: "1999", "2 Chainz").
        if alt && !ctrl {
            if let KeyCode::Char(c @ '1'..='9') = key.code {
                self.go_to(View::ALL[(c as u8 - b'1') as usize]);
                return;
            }
        }
        if self.search_focused() && self.edit_query(key.code, ctrl, alt) {
            self.dirty = true;
            return;
        }
        // Ctrl or Alt combinations are not bindings; both together is AltGr on Windows, which
        // some layouts need for `/`, `+` or `-`, so those count as plain characters.
        if ctrl != alt && matches!(key.code, KeyCode::Char(_)) {
            return;
        }
        // The keys below act on the result list as it stands: a query edited earlier in the same
        // batch of input (a paste, or typing ahead of a busy frame) is searched first, so Enter
        // never plays a result of the previous query.
        if self.search.dirty {
            self.run_search();
        }
        // Shift with an arrow or a page key scrolls unsynced lyrics: the shared key map has it
        // (see [`source`]), ahead of the views, which take those keys as plain arrows.
        if key.modifiers.contains(KeyModifiers::SHIFT) && matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown) && self.playback_key(key) {
            return;
        }
        // The sidebar (b, Tab, and its keys while it has the focus) and the page shown (moving
        // along shelves, Enter, Esc back): see [`pages`].
        if self.browse_key(key.code) {
            return;
        }
        match key.code {
            KeyCode::Char('/') => self.focus_search(),
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('h') => self.back(),
            KeyCode::Enter => {
                // Enter that plays (or opens) from the search box also leaves it, like a launcher:
                // the next keys (Space, n, p) control playback at once, and `/` returns to the
                // query.
                let leaves_box = self.search_focused() && self.enter_leaves_box();
                self.activate();
                if leaves_box {
                    self.search.focused = false;
                }
            }
            // Space, n, p, Left, Right, +, - and m: the one key map every mode shares (see
            // [`source`]).
            _ if self.playback_key(key) => {}
            KeyCode::Char('a') => self.enqueue(false),
            KeyCode::Char('A') => self.enqueue(true),
            KeyCode::Char('s') => self.toggle_shuffle(),
            KeyCode::Char('P') => self.play_opened(false),
            KeyCode::Char('S') => self.play_opened(true),
            KeyCode::Char('o') => self.toggle_autoplay(),
            // The browse categories could not be loaded: `r` asks again (see [`search`]).
            KeyCode::Char('r') if self.retry_landing() => {}
            KeyCode::Char('r') => self.cycle_repeat(),
            KeyCode::Char('.') => self.open_actions(),
            KeyCode::Char(c @ '1'..='9') => self.go_to(View::ALL[(c as u8 - b'1') as usize]),
            KeyCode::Char('j') | KeyCode::Down => self.nav(Nav::Down),
            KeyCode::Char('k') | KeyCode::Up => self.nav(Nav::Up),
            KeyCode::PageDown => self.nav(Nav::PageDown),
            KeyCode::PageUp => self.nav(Nav::PageUp),
            KeyCode::Char('g') | KeyCode::Home => self.nav(Nav::Top),
            KeyCode::Char('G') | KeyCode::End => self.nav(Nav::Bottom),
            KeyCode::Char('l') => {
                self.show_lyrics = !self.show_lyrics;
                self.dirty = true;
            }
            KeyCode::Char('x') | KeyCode::Delete => self.remove_from_queue(),
            KeyCode::Char('q') => self.quit(),
            _ => {}
        }
    }

    /// Pasted text goes into the search box when it has focus. Only a terminal with bracketed paste
    /// delivers a paste as one event (the loop enables it outside Windows); the Windows console
    /// delivers a paste as key events. Those are typed into the box like keys, and a Tab among
    /// them (told apart by the input loop: more input was already waiting behind it) comes to
    /// [`App::handle_pasted_key`], where it is a space: a lone Tab leaves the box, a pasted one
    /// never does, so the rest of a pasted row stays text instead of running as keys.
    pub fn handle_paste(&mut self, text: &str) {
        // An open dialog takes it (the new-playlist name), or ignores it.
        if self.actions_paste(text) {
            return;
        }
        if !self.search_focused() {
            return;
        }
        let clean: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        self.search.query.insert_str(self.search.caret, &clean);
        self.search.caret += clean.len();
        self.search.dirty = true;
        self.dirty = true;
    }

    /// Keys for the focused search box; false when the key is not an editing key.
    fn edit_query(&mut self, code: KeyCode, ctrl: bool, alt: bool) -> bool {
        let s = &mut self.search;
        let prev = |s: &SearchState| s.query[..s.caret].chars().next_back().map_or(0, char::len_utf8);
        let next = |s: &SearchState| s.query[s.caret..].chars().next().map_or(0, char::len_utf8);
        match code {
            KeyCode::Esc => s.focused = false,
            KeyCode::Char('u' | 'U') if ctrl && !alt => {
                s.query.clear();
                s.caret = 0;
                s.dirty = true;
            }
            KeyCode::Char('w' | 'W') if ctrl && !alt => {
                let head = s.query[..s.caret].trim_end();
                // The cut starts after the last whitespace character, which may be several bytes
                // (an ideographic or no-break space).
                let cut = head.char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8());
                s.query.replace_range(cut..s.caret, "");
                s.caret = cut;
                s.dirty = true;
            }
            // Plain characters, and AltGr ones (reported as Ctrl+Alt on Windows).
            KeyCode::Char(c) if ctrl == alt => s.insert(c),
            // Tab leaves the box for the results (as Esc does), like moving on from a form field.
            // A Tab inside a paste never comes here: it is a space (App::handle_pasted_key).
            KeyCode::Tab | KeyCode::BackTab => s.focused = false,
            KeyCode::Backspace => {
                let n = prev(s);
                if n > 0 {
                    s.caret -= n;
                    s.query.replace_range(s.caret..s.caret + n, "");
                    s.dirty = true;
                }
            }
            KeyCode::Delete => {
                let n = next(s);
                if n > 0 {
                    s.query.replace_range(s.caret..s.caret + n, "");
                    s.dirty = true;
                }
            }
            KeyCode::Left => s.caret -= prev(s),
            KeyCode::Right => s.caret += next(s),
            KeyCode::Home => s.caret = 0,
            KeyCode::End => s.caret = s.query.len(),
            _ => return false,
        }
        true
    }

    fn focus_search(&mut self) {
        self.view = View::Search;
        // A new search starts afresh: pages opened on top close.
        self.pages.stack.clear();
        self.sidebar.focused = false;
        self.search.focused = true;
        self.search.caret = self.search.query.len();
        // Back to the query means back to its results: an album opened from them closes.
        self.search.album = None;
        self.dirty = true;
    }

    fn switch_view(&mut self, view: View) {
        self.view = view;
        self.search.focused = false;
        match view {
            // Its browse categories, when the box is empty (asked again if they failed).
            View::Search => self.ensure_landing(true),
            View::Songs if !self.songs.loaded => self.load_songs(),
            View::Albums if !self.albums.loaded => self.load_albums(),
            View::Playlists if !self.playlists.loaded => self.load_playlists(),
            View::Queue => {
                if let Some(p) = self.queue.pos() {
                    self.queue_cursor.selected = p;
                }
                self.queue_cursor.fit(self.queue.len(), self.rows);
            }
            _ => {}
        }
        // A page view's page (asked for when missing or stale), and the sidebar's cursor.
        self.show_root(view);
        self.dirty = true;
    }

    fn load_songs(&mut self) {
        match self.catalog.song_count() {
            Ok(n) => {
                let s = &mut self.songs;
                s.total = n;
                s.loaded = true;
                s.window.clear();
                s.offset = 0;
                s.cursor.fit(n, self.rows);
                self.ensure_window();
            }
            Err(e) => self.status = Some(format!("Loading songs failed: {e:#}")),
        }
    }

    /// Makes sure the visible rows of the songs list are in memory.
    fn ensure_window(&mut self) {
        let s = &mut self.songs;
        if s.total == 0 {
            s.window.clear();
            s.offset = 0;
            return;
        }
        let start = s.cursor.top.min(s.total);
        let end = (start + self.rows).min(s.total);
        if start >= s.offset && end <= s.offset + s.window.len() {
            return;
        }
        let from = start.saturating_sub(WINDOW_MARGIN);
        let to = end.saturating_add(WINDOW_MARGIN).min(s.total);
        match self.catalog.songs(from, to - from) {
            Ok(rows) => {
                s.offset = from;
                s.window = rows;
            }
            Err(e) => self.status = Some(format!("Loading songs failed: {e:#}")),
        }
    }

    fn load_albums(&mut self) {
        let mut all: Vec<Album> = Vec::new();
        loop {
            match self.catalog.albums(all.len(), ALBUM_PAGE) {
                Ok(page) => {
                    let n = page.len();
                    all.extend(page);
                    if n < ALBUM_PAGE || all.len() >= MAX_ALBUMS {
                        break;
                    }
                }
                Err(e) => {
                    self.status = Some(format!("Loading albums failed: {e:#}"));
                    break;
                }
            }
        }
        self.albums.items = all;
        self.albums.loaded = true;
        self.albums.open = None;
        self.albums.cursor.fit(self.albums.items.len(), self.rows);
    }

    fn load_playlists(&mut self) {
        match self.catalog.playlists() {
            Ok(p) => self.playlists.items = p,
            Err(e) => self.status = Some(format!("Loading playlists failed: {e:#}")),
        }
        self.playlists.loaded = true;
        self.playlists.open = None;
        self.playlists.cursor.fit(self.playlists.items.len(), self.rows);
    }

    fn back(&mut self) {
        let closed = match self.view {
            // Back to the results, the cursor where it was (off a header, should the rows have
            // changed meanwhile).
            View::Search => {
                let rows = self.search_rows();
                let s = &mut self.search;
                let closed = s.album.take().is_some();
                if closed {
                    s.cursor.fit(s.row_count(), rows);
                    s.step_off_header(true, rows);
                }
                closed
            }
            View::Albums => self.albums.open.take().is_some(),
            View::Playlists => self.playlists.open.take().is_some(),
            _ => false,
        };
        self.dirty |= closed;
    }

    fn nav(&mut self, nav: Nav) {
        let rows = self.rows;
        let search_rows = self.search_rows();
        let open_rows = self.open_rows();
        match self.view {
            View::Search => {
                let s = &mut self.search;
                if let Some(a) = &mut s.album {
                    // An opened album's tracks.
                    a.open.cursor.step(nav, a.open.songs.len(), open_rows);
                } else {
                    // One list across every section; section headers are stepped over in the
                    // direction of travel.
                    s.cursor.step(nav, s.row_count(), search_rows);
                    s.step_off_header(matches!(nav, Nav::Down | Nav::PageDown | Nav::Top), search_rows);
                }
            }
            View::Songs => {
                self.songs.cursor.step(nav, self.songs.total, rows);
                self.ensure_window();
            }
            View::Albums => match &mut self.albums.open {
                Some(o) => o.cursor.step(nav, o.songs.len(), open_rows),
                None => self.albums.cursor.step(nav, self.albums.items.len(), rows),
            },
            View::Playlists => match &mut self.playlists.open {
                Some(o) => o.cursor.step(nav, o.songs.len(), open_rows),
                None => self.playlists.cursor.step(nav, self.playlists.items.len(), rows),
            },
            View::Queue => self.queue_cursor.step(nav, self.queue.len(), rows),
            // Pages move with their own keys (see [`pages`]).
            View::Home | View::New | View::Radio | View::RecentlyAdded | View::MadeForYou | View::Artists => {}
        }
        self.dirty = true;
    }

    /// Song rows an opened album or playlist shows: its action line takes one (see
    /// [`ACTION_ROWS`]). For any opened list's cursor (the search view's opened album too).
    pub(crate) fn open_rows(&self) -> usize {
        self.rows.saturating_sub(ACTION_ROWS).max(1)
    }

    /// The opened album or playlist this view shows, which `P` and `S` play. (An album opened
    /// from the search view belongs here too, once it has tracks to list: while an Apple Music
    /// album's are loading, or when they could not be loaded, the screen shows a word on that
    /// instead of its action line, so `P` and `S` are not offered.)
    fn opened_list(&self) -> Option<ListRef> {
        // A page with a track list (an album's, a playlist's, an artist's library songs).
        if let Some(p) = self.shown_page() {
            return p.has_tracks().then_some(ListRef::Page);
        }
        match self.view {
            View::Search if self.search.album.as_ref().is_some_and(|a| !a.open.songs.is_empty()) => Some(ListRef::SearchAlbum),
            View::Albums if self.albums.open.is_some() => Some(ListRef::Album),
            View::Playlists if self.playlists.open.is_some() => Some(ListRef::Playlist),
            _ => None,
        }
    }

    /// Whether this view shows an opened album or playlist (its action line, and the help bar's
    /// `P` and `S`).
    pub fn list_open(&self) -> bool {
        // An artist's page plays its top songs with `P` and `S` too (see [`search`]).
        self.opened_list().is_some() || self.artist_page_shown()
    }

    /// `P` (`shuffled` false) and `S` (true) on the opened album or playlist: all of it plays.
    fn play_opened(&mut self, shuffled: bool) {
        let Some(list) = self.opened_list() else { return };
        let songs = self.playable_from(list, 0);
        self.play_all(songs, shuffled);
    }

    /// Plays a whole list (its playable songs, in list order). Not `shuffled`: shuffle goes off
    /// and the first song plays, the rest in order. `shuffled`: shuffle goes on and a random song
    /// plays first, everything else shuffled behind it. Either way the queue keeps the list's
    /// order underneath, so `s` (shuffle off) later restores it, still on the playing song.
    pub(crate) fn play_all(&mut self, songs: Vec<Arc<Song>>, shuffled: bool) {
        if songs.is_empty() {
            self.status = Some("Nothing here is available to play".into());
            self.dirty = true;
            return;
        }
        let start = if shuffled { self.rng.below(songs.len()) } else { 0 };
        let (id, duration_ms) = (songs[start].catalog_id.clone().unwrap_or_default(), songs[start].duration_ms);
        self.played_recordings.extend(crate::autoplay::recording_key(&songs[start].name, &songs[start].artist));
        self.pending_fill = None;
        self.restart_autoplay();
        // Start the audio before building the queue, as Enter does.
        self.begin_play(id, duration_ms, None, true);
        // Built in list order (shuffle off, the old queue gone first so nothing is reordered for
        // nothing), then shuffled around the chosen song exactly as the shuffle key does.
        self.queue.replace(Vec::<Arc<Song>>::new(), &mut self.rng);
        self.queue.set_shuffle(false, &mut self.rng);
        self.queue.replace(songs, &mut self.rng);
        if shuffled {
            self.queue.jump(start);
            self.queue.set_shuffle(true, &mut self.rng);
        }
        self.queue_cursor.selected = self.queue.pos().unwrap_or(0);
        self.queue_cursor.fit(self.queue.len(), self.rows);
        self.update_prefetch();
        self.dirty = true;
    }

    fn activate(&mut self) {
        match self.view {
            View::Search => self.activate_search(),
            View::Songs => self.play_list(ListRef::Songs, self.songs.cursor.selected),
            View::Albums => match &self.albums.open {
                Some(o) => self.play_list(ListRef::Album, o.cursor.selected),
                None => self.open_album(),
            },
            View::Playlists => match &self.playlists.open {
                Some(o) => self.play_list(ListRef::Playlist, o.cursor.selected),
                None => self.open_playlist(),
            },
            View::Queue => {
                if self.queue.jump(self.queue_cursor.selected) {
                    self.start_current(None, true);
                    self.update_prefetch();
                }
            }
            // Enter on a page is the page's (see [`pages`]).
            View::Home | View::New | View::Radio | View::RecentlyAdded | View::MadeForYou | View::Artists => {}
        }
    }

    fn open_album(&mut self) {
        let Some(album) = self.albums.items.get(self.albums.cursor.selected).cloned() else { return };
        match self.catalog.album_songs(&album) {
            Ok(songs) => self.albums.open = Some(Opened::new(album, songs)),
            Err(e) => self.status = Some(format!("Loading the album failed: {e:#}")),
        }
        self.dirty = true;
    }

    fn open_playlist(&mut self) {
        let Some(pl) = self.playlists.items.get(self.playlists.cursor.selected).cloned() else { return };
        match self.catalog.playlist_songs(&pl) {
            Ok(songs) => self.playlists.open = Some(Opened::new(pl, songs)),
            Err(e) => self.status = Some(format!("Loading the playlist failed: {e:#}")),
        }
        self.dirty = true;
    }

    fn list_song(&self, list: ListRef, i: usize) -> Option<&Song> {
        match list {
            ListRef::Search => self.search.results.get(i),
            ListRef::Catalog => self.search.catalog.songs.get(i),
            ListRef::SearchTop => match self.search.catalog.top.get(i)? {
                prestissimo_apple::browse::Item::Song(s) => Some(s),
                _ => None,
            },
            ListRef::SearchAlbum => self.search.album.as_ref()?.open.song(i),
            ListRef::Songs => self.songs.row(i),
            ListRef::Album => self.albums.open.as_ref()?.song(i),
            ListRef::Playlist => self.playlists.open.as_ref()?.song(i),
            ListRef::Page => self.shown_page()?.tracks.get(i).map(|s| &**s),
            ListRef::Shelf => self.shown_page()?.shelf_song(i),
        }
    }

    /// The playable songs of a list from row `i` on (row `i` itself is playable). For the songs
    /// list that is the rows in memory; the rest of the library is queued by
    /// [`App::run_deferred`]. Opened albums and playlists share their songs: queueing a 50,000-song
    /// playlist copies pointers.
    fn playable_from(&mut self, list: ListRef, i: usize) -> Vec<Arc<Song>> {
        match list {
            ListRef::Search => copied_from(&self.search.results, i),
            // Its own section only: Enter on an Apple Music song queues the Apple Music songs.
            ListRef::Catalog => copied_from(&self.search.catalog.songs, i),
            ListRef::SearchTop => search::top_songs_from(&self.search.catalog.top, i),
            ListRef::SearchAlbum => shared_from(self.search.album.as_ref().map(|a| &a.open), i),
            ListRef::Album => shared_from(self.albums.open.as_ref(), i),
            ListRef::Playlist => shared_from(self.playlists.open.as_ref(), i),
            // A page's track list is shared; a shelf's songs are copied (a shelf is short).
            ListRef::Page => self.shown_page().map_or_else(Vec::new, |p| p.tracks.get(i..).unwrap_or_default().iter().filter(|s| playable(s)).cloned().collect()),
            ListRef::Shelf => self.shown_page().map_or_else(Vec::new, |p| p.shelf_songs_from(i)),
            ListRef::Songs => {
                let s = &self.songs;
                let end = s.offset + s.window.len();
                if end < s.total {
                    self.pending_fill = Some(end);
                }
                copied_from(&s.window, i.saturating_sub(s.offset))
            }
        }
    }

    /// Enter on a song: it plays now and the queue becomes the list from that song on.
    fn play_list(&mut self, list: ListRef, i: usize) {
        let Some(song) = self.list_song(list, i) else { return };
        let Some(id) = song.catalog_id.clone() else {
            self.status = Some(format!("\"{}\" is not available to play", song.name));
            self.dirty = true;
            return;
        };
        let duration_ms = song.duration_ms;
        let recording = crate::autoplay::recording_key(&song.name, &song.artist);
        self.played_recordings.extend(recording);
        self.pending_fill = None;
        self.restart_autoplay();
        // Start the audio before building the queue: the engine works while we gather the rest.
        self.begin_play(id.clone(), duration_ms, None, true);
        let mut songs = self.playable_from(list, i);
        if songs.first().and_then(|s| s.catalog_id.as_deref()) != Some(id.as_str()) {
            if let Some(s) = self.list_song(list, i).cloned() {
                songs.insert(0, Arc::new(s));
            }
        }
        self.queue.replace(songs, &mut self.rng);
        self.queue_cursor.fit(self.queue.len(), self.rows);
        self.update_prefetch();
        self.dirty = true;
    }

    // ---- playback ----

    fn send(&mut self, cmd: Command) -> bool {
        // A Stop ends the Play that waits for an output, if one does (the engine drops it without a
        // word): the warning goes with it.
        if matches!(cmd, Command::Stop | Command::Shutdown) {
            self.player.no_output = false;
        }
        // Apple Music is about to play: a plugin playing pauses first.
        if matches!(cmd, Command::Play { .. } | Command::Resume) {
            self.reclaim_audio();
            // A chosen output that is missing may be back: look, off this thread (at most once in
            // a while, and only while one is missing).
            if self.output.is_absent() {
                self.ask_outputs_soon();
            }
        }
        match self.engine.send(cmd) {
            Ok(()) => true,
            Err(e) => {
                self.status = Some(format!("Engine: {e:#}"));
                self.dirty = true;
                false
            }
        }
    }

    fn begin_play(&mut self, catalog_id: String, duration_ms: u32, from: Option<f64>, fresh: bool) {
        self.begin_play_as(catalog_id, duration_ms, from, fresh, true);
    }

    /// [`App::begin_play`], sending the engine the Play only when `send` (false when the engine was
    /// sent it already, before this app was built: see [`crate::control::HandedOver::started`]).
    fn begin_play_as(&mut self, catalog_id: String, duration_ms: u32, from: Option<f64>, fresh: bool, send: bool) {
        let p = &mut self.player;
        p.state = PlayState::Loading;
        p.position = from.unwrap_or(0.0);
        p.shown = p.position;
        p.duration = duration_ms as f64 / 1000.0;
        p.at = None;
        p.hold = Hold::Held;
        p.report_due = None;
        p.last_error = None;
        if fresh {
            p.retried = false;
            // A new song's lyrics follow it from the top, wherever the last ones were scrolled.
            self.lyrics_scroll = None;
        }
        // A Play while halted is the user's (the app makes no restart or advance of its own then,
        // and the halted song's reports are stale): the app may act on its own again.
        p.halted = false;
        // The user's play may open the sign-in window again after they closed one, or after a
        // player started at sign-in held it back.
        self.sign_in_declined = false;
        self.sign_in_quiet = false;
        // An engine that crashes from here on is warmed again at once (see CRASH_WARMS).
        self.crash_warms = 0;
        // Something plays: an Autoplay answer still on its way no longer starts playback, and
        // never brings this song back.
        self.autoplay_resume = false;
        // A queue restored from the last run is the player's own from here on ([`queue_keep`]).
        self.queue_idle = false;
        if !self.played.contains(&catalog_id) {
            self.played.insert(catalog_id.clone());
        }
        if !send || self.send(Command::Play { catalog_id, position: from }) {
            self.player.engine_alive = true;
            let generation = self.engine.generation();
            if generation != self.engine_generation {
                // A fresh engine process (the old one may have exited unseen): it has had no
                // prefetch yet, so the next update_prefetch sends one whatever we sent before.
                self.engine_generation = generation;
                self.last_prefetch = None;
            }
        } else {
            self.player.state = PlayState::Stopped;
            self.player.engine_alive = false;
        }
        self.dirty = true;
    }

    /// Plays the queue's current song from `from` seconds (the start when None).
    fn start_current(&mut self, from: Option<f64>, fresh: bool) {
        self.start_current_as(from, fresh, true);
    }

    /// [`App::start_current`], sending the engine the Play only when `send` (see
    /// [`App::begin_play_as`]).
    fn start_current_as(&mut self, from: Option<f64>, fresh: bool, send: bool) {
        let Some(song) = self.queue.current() else { return };
        let (Some(id), ms) = (song.catalog_id.clone(), song.duration_ms) else { return };
        // A live broadcast is joined where it is, never from a position (see [`pages`]).
        let from = from.filter(|_| !self.is_live(song));
        let recording = crate::autoplay::recording_key(&song.name, &song.artist);
        self.played_recordings.extend(recording);
        self.begin_play_as(id, ms, from, fresh, send);
    }

    /// Tells the engine which songs come next, when that set changed.
    fn update_prefetch(&mut self) {
        self.send_prefetch(true);
    }

    /// [`App::update_prefetch`], and `empty_too` says whether an empty set is sent as well (an
    /// engine that just came up has none to drop, so the Ready that finds the set empty sends
    /// nothing).
    fn send_prefetch(&mut self, empty_too: bool) {
        if !self.player.engine_alive || self.player.halted {
            // A stopped engine would drop it; sent after the next Play instead. A halted one
            // cannot prepare anything (and would ask Apple in vain).
            return;
        }
        if self.hand_over_waiting {
            // The engine has the song handed over built, at the place it plays at, for the Play that
            // [`App::take_handed_over`] sends. A set that does not start with that song (the queue is
            // empty yet, a window attaches and shows another) would make the engine drop the song, and
            // the Play would prepare it from nothing. The set goes once the Play has, as the engine then
            // plays the song and has nothing built to lose.
            return;
        }
        // A paused song the engine holds no track for (it exited under the song, say) goes first, at
        // its place, and the queue's next songs after it, and the set says the song is held with
        // nothing playing: the engine builds the paused song there and the next one from its start,
        // so Space starts the one and Next the other at once (issue #101). The place is named even
        // at 0:00, so a held set always has one.
        let paused = self.paused_without_track();
        let from = paused.as_ref().map(|(_, place)| *place);
        let mut ids = self.queue.upcoming_ids(PREFETCH_AHEAD);
        if let Some((id, _)) = paused {
            ids.retain(|next| *next != id);
            ids.insert(0, id);
        }
        if self.prefetch_highlight {
            if let Some(h) = self.highlighted_id() {
                if !ids.contains(&h) && self.current_id() != Some(h.as_str()) {
                    // Nothing playing: the highlighted song is what Enter will play, so it goes
                    // first (the engine pre-builds the first one). Otherwise the queue's next
                    // song stays first, for the gapless hand-over.
                    if self.player.state == PlayState::Stopped {
                        ids.insert(0, h);
                    } else {
                        ids.push(h);
                    }
                }
            }
        }
        let set = (ids, from);
        if (!empty_too && set.0.is_empty()) || self.last_prefetch.as_ref() == Some(&set) {
            return;
        }
        if self.send(Command::Prefetch { catalog_ids: set.0.clone(), from: set.1, held: set.1.is_some() }) {
            self.last_prefetch = Some(set);
        }
    }

    /// The paused song the engine holds no track for, and its place: the engine exited under it,
    /// or it was stopped while it loaded, or lost after an error. Space plays it at that place
    /// (see [`App::toggle_pause`]). Never radio: a live broadcast is joined live, and the engine
    /// prepares no radio ahead.
    fn paused_without_track(&self) -> Option<(String, f64)> {
        let p = &self.player;
        if p.state != PlayState::Paused || p.hold == Hold::Held {
            return None;
        }
        let song = self.queue.current()?;
        let id = song.catalog_id.clone()?;
        if prestissimo_apple::radio::is_radio_id(&id) || self.is_live(song) {
            return None;
        }
        Some((id, p.position))
    }

    /// Keep the queue and resume point, but let go of the engine's stream.
    /// Ignore reports still in flight for that stream until an explicit resume.
    fn release_track(&mut self) {
        if self.send(Command::Stop) {
            let p = &mut self.player;
            p.position = p.shown;
            p.at = None;
            p.state = PlayState::Paused;
            p.hold = Hold::Released;
            p.report_due = None;
        }
        self.dirty = true;
    }

    fn toggle_pause(&mut self) {
        match self.player.state {
            // A live broadcast stops instead, so playing it again joins it live (see [`pages`]).
            PlayState::Playing if self.playing_live() => self.release_track(),
            PlayState::Playing => {
                if self.send(Command::Pause) {
                    let p = &mut self.player;
                    p.position = p.shown;
                    p.at = None;
                    p.state = PlayState::Paused;
                    p.report_due = None;
                }
            }
            PlayState::Loading => {
                // Stop the load rather than pause it: the song is held here with no track in the
                // engine (see [`App::paused_without_track`]), and Space plays it from here.
                self.release_track();
            }
            PlayState::Paused if self.player.engine_alive && self.player.hold == Hold::Held => {
                if self.send(Command::Resume) {
                    let now = Instant::now();
                    let p = &mut self.player;
                    p.state = PlayState::Playing;
                    p.at = Some(now);
                    // An engine that lost the song ignores Resume: the tick notices the silence.
                    p.report_due = Some(now + RESUME_GRACE);
                }
            }
            PlayState::Paused => {
                // The engine exited while paused (it does when idle), or holds no track for the
                // song (stopped while loading, or lost): start it where we were.
                let pos = self.player.position;
                self.start_current((pos > 0.0).then_some(pos), true);
                self.update_prefetch();
            }
            PlayState::Stopped => {
                if self.queue.current().is_none() && !self.queue.advance(false) {
                    self.status = Some("The queue is empty: pick a song and press Enter".into());
                } else {
                    self.start_current(None, true);
                    self.update_prefetch();
                }
            }
        }
        self.dirty = true;
    }

    fn next(&mut self) {
        if self.queue.advance(false) {
            self.start_current(None, true);
            self.update_prefetch();
        } else if !self.queue.is_empty() {
            self.status = Some("End of the queue".into());
        }
        self.dirty = true;
    }

    fn previous(&mut self) {
        let active = matches!(self.player.state, PlayState::Playing | PlayState::Paused | PlayState::Loading);
        if active && self.player.shown > RESTART_AFTER {
            self.restart_current();
        } else if self.queue.retreat() {
            self.start_current(None, true);
            self.update_prefetch();
        } else if active {
            self.restart_current();
        } else if self.queue.current().is_some() {
            self.start_current(None, true);
            self.update_prefetch();
        }
        self.dirty = true;
    }

    /// Back to the start of the current song.
    fn restart_current(&mut self) {
        if self.player.state == PlayState::Loading {
            // Nothing to seek in yet (a resume from later in the song, say): ask for it from 0.
            self.start_current(None, true);
            self.update_prefetch();
        } else {
            self.seek_to(0.0);
        }
    }

    fn seek_to(&mut self, target: f64) {
        let p = &self.player;
        if !matches!(p.state, PlayState::Playing | PlayState::Paused) {
            return;
        }
        if self.playing_live() {
            self.status = Some(pages::LIVE_SEEK.into());
            self.dirty = true;
            return;
        }
        let max = if p.duration > 0.0 { p.duration } else { f64::MAX };
        let target = target.clamp(0.0, max);
        // Without a track in the engine the position is just remembered: resuming plays from it.
        if p.engine_alive && p.hold == Hold::Held && !self.send(Command::Seek { position: target }) {
            return;
        }
        let p = &mut self.player;
        p.position = target;
        p.shown = target;
        if p.state == PlayState::Playing {
            p.at = Some(Instant::now());
        }
        self.dirty = true;
    }

    /// `+` and `-`, and AI clients: moves the one volume (which unmutes, as on the web) and
    /// applies it to every output.
    pub(crate) fn change_volume(&mut self, delta: i16) {
        if self.volume.step(delta) {
            self.apply_volume();
        }
    }

    /// Plays every output at the volume as it stands (0 while muted): the engine, and the player
    /// service for the plugins' books. Nothing waits: a command is queued and a lock held for
    /// moments.
    pub(crate) fn apply_volume(&mut self) {
        let percent = self.volume.effective();
        self.send(Command::SetVolume { volume: percent as f64 / 100.0 });
        if let Some(host) = &self.plugin_host {
            host.services.player().set_volume(percent);
        }
        self.dirty = true;
    }

    /// What `a` and `A` act on: the playable songs of the selection (the selected song, or every
    /// song of the selected album or playlist); None when there is no selection.
    fn selection_for_queue(&mut self) -> Option<Vec<Arc<Song>>> {
        let one = |s: Option<&Song>| s.map(|s| if playable(s) { vec![Arc::new(s.clone())] } else { Vec::new() });
        let shared = |s: Option<&Arc<Song>>| s.map(|s| if playable(s) { vec![s.clone()] } else { Vec::new() });
        let all = |songs: Vec<Song>| -> Vec<Arc<Song>> { songs.into_iter().filter(playable).map(Arc::new).collect() };
        // A page: its song under the cursor, or the album or playlist on a shelf (see [`pages`]).
        if self.shown_page().is_some() {
            return self.page_selection_for_queue();
        }
        match self.view {
            // A song, every song of a library album or playlist (see [`search`]).
            View::Search => self.search_selection_for_queue(),
            View::Songs => one(self.songs.row(self.songs.cursor.selected)),
            View::Albums => match &self.albums.open {
                Some(o) => shared(o.songs.get(o.cursor.selected)),
                None => {
                    let album = self.albums.items.get(self.albums.cursor.selected)?;
                    self.catalog.album_songs(album).map(all).map_err(|e| self.status = Some(format!("{e:#}"))).ok()
                }
            },
            View::Playlists => match &self.playlists.open {
                Some(o) => shared(o.songs.get(o.cursor.selected)),
                None => {
                    let pl = self.playlists.items.get(self.playlists.cursor.selected)?;
                    self.catalog.playlist_songs(pl).map(all).map_err(|e| self.status = Some(format!("{e:#}"))).ok()
                }
            },
            View::Queue => None,
            View::Home | View::New | View::Radio | View::RecentlyAdded | View::MadeForYou | View::Artists => None,
        }
    }

    fn enqueue(&mut self, next: bool) {
        let Some(songs) = self.selection_for_queue() else { return };
        self.dirty = true;
        if songs.is_empty() {
            self.status = Some("Not available to play".into());
            return;
        }
        let what = match songs.as_slice() {
            [one] => format!("\"{}\"", one.name),
            many => format!("{} songs", many.len()),
        };
        if next {
            self.queue.insert_next(songs);
            self.status = Some(format!("Playing next: {what}"));
        } else {
            self.queue.add(songs);
            self.status = Some(format!("Added to the queue: {what}"));
        }
        self.queue_cursor.fit(self.queue.len(), self.rows);
        self.update_prefetch();
    }

    fn remove_from_queue(&mut self) {
        // Not while a page covers the queue view.
        if self.view != View::Queue || self.queue.is_empty() || !self.pages.stack.is_empty() {
            return;
        }
        if self.queue.remove(self.queue_cursor.selected) {
            self.queue_cursor.fit(self.queue.len(), self.rows);
            self.update_prefetch();
        } else {
            self.status = Some("The playing song stays in the queue".into());
        }
        self.dirty = true;
    }

    /// `s`: shuffle for the queue (what plays next), on or off. Playing a whole list shuffled is `S`.
    fn toggle_shuffle(&mut self) {
        let on = !self.queue.shuffle();
        self.queue.set_shuffle(on, &mut self.rng);
        if let Some(p) = self.queue.pos() {
            self.queue_cursor.selected = p;
        }
        self.queue_cursor.fit(self.queue.len(), self.rows);
        self.update_prefetch();
        self.status = Some(if on { "Shuffle on: the queue plays in random order" } else { "Shuffle off" }.into());
        self.dirty = true;
    }

    fn cycle_repeat(&mut self) {
        self.queue.cycle_repeat();
        self.update_prefetch();
        self.dirty = true;
    }

    /// Ctrl+C, in every mode: the first asks on the status line, a second within
    /// [`QUIT_CONFIRM`] quits, and any other key in between cancels (see [`App::handle_key`]).
    /// A held key's repeats are neither: the first one is the user's.
    fn ctrl_c(&mut self, kind: KeyEventKind) {
        let now = Instant::now();
        if self.quit_armed.is_some_and(|until| now < until) {
            if kind != KeyEventKind::Repeat {
                self.quit();
            }
            return;
        }
        self.quit_armed = Some(now + QUIT_CONFIRM);
        self.status = Some(QUIT_PROMPT.into());
        self.dirty = true;
    }

    /// When the Ctrl+C question closes, while it is open: the loop wakes once then (no timer
    /// before or after) and calls [`App::expire_quit_prompt`].
    pub fn quit_prompt_due(&self) -> Option<Instant> {
        self.quit_armed
    }

    /// The window of the Ctrl+C question closed (`now` is at or past [`App::quit_prompt_due`]):
    /// the question leaves the status line, so a press after that is a first one again, as the
    /// screen says.
    pub fn expire_quit_prompt(&mut self, now: Instant) {
        if !self.quit_armed.is_some_and(|until| now >= until) {
            return;
        }
        self.quit_armed = None;
        if self.status.as_deref() == Some(QUIT_PROMPT) {
            self.status = None;
            self.dirty = true;
        }
    }

    fn quit(&mut self) {
        if !self.quit {
            self.send(Command::Shutdown);
            self.quit = true;
        }
    }

    // ---- engine events ----

    /// Applies every event the engine has sent; true if there were any.
    pub fn poll_engine(&mut self) -> bool {
        if self.engine_events_held {
            return false;
        }
        let mut any = false;
        while let Some(ev) = self.engine.try_recv() {
            self.on_engine_event(ev);
            any = true;
        }
        any
    }

    fn is_current(&self, id: &str) -> bool {
        self.current_id() == Some(id)
    }

    /// Whether a report about this song is news: it is the current song and we did not stop it
    /// (reports still in flight from before a Stop are stale).
    fn reports_for(&self, id: &str) -> bool {
        !self.plugin_heard() && self.is_current(id) && self.player.hold != Hold::Released
    }

    pub fn on_engine_event(&mut self, ev: Event) {
        self.on_engine_event_at(ev, Instant::now());
    }

    /// [`App::on_engine_event`] as of `now` (tests pin the clock with it).
    pub fn on_engine_event_at(&mut self, ev: Event, now: Instant) {
        self.run_deferred();
        match ev {
            Event::Ready { .. } => {
                self.player.engine_alive = true;
                // What came before the engine was ready (the song under the cursor, the queue's
                // next songs) was held back: it goes now, so Enter finds the song prepared. A fresh
                // engine with nothing to prepare is sent nothing.
                self.send_prefetch(false);
                return;
            }
            Event::Prefetched { .. } => return,
            Event::Warmed { .. } => {
                self.player.engine_alive = true;
                return;
            }
            // Events about a song we already moved away from are stale.
            Event::Loading { catalog_id } => {
                if !self.reports_for(&catalog_id) {
                    return;
                }
                if self.player.state != PlayState::Paused {
                    self.player.state = PlayState::Loading;
                }
            }
            Event::Playing { catalog_id, position, duration, .. } => {
                if !self.reports_for(&catalog_id) {
                    return;
                }
                // A song of a restored queue plays: the rest of it is the person's own now.
                self.restored_skips.1 = 0;
                let p = &mut self.player;
                p.state = PlayState::Playing;
                // Something plays: the lasting problem is resolved.
                p.fatal = None;
                p.position = position;
                p.shown = position;
                if duration > 0.0 {
                    p.duration = duration;
                }
                p.at = Some(now);
                p.no_output = false;
                p.engine_alive = true;
                p.hold = Hold::Held;
                p.report_due = None;
                p.last_error = None;
            }
            Event::Paused { catalog_id, position } => {
                if !self.reports_for(&catalog_id) {
                    return;
                }
                let p = &mut self.player;
                p.state = PlayState::Paused;
                p.position = position;
                p.shown = position;
                p.at = None;
                p.hold = Hold::Held;
                p.report_due = None;
                // A paused song waits for no output. One paused before it was built (the engine
                // prepared it again for a seek, and the Pause went before its Loading came) may have
                // been said to wait: that wait is over, and a Resume that waits is told again.
                p.no_output = false;
            }
            Event::Position { catalog_id, position, duration } => {
                if !self.reports_for(&catalog_id) {
                    return;
                }
                let p = &mut self.player;
                p.position = position;
                p.shown = position;
                if duration > 0.0 {
                    p.duration = duration;
                }
                p.at = Some(now);
                p.no_output = false;
                p.report_due = None;
                p.last_error = None;
                if p.hold == Hold::Lost {
                    // Taken for lost, but it is still playing (positions come only while it plays).
                    p.hold = Hold::Held;
                    p.state = PlayState::Playing;
                    self.status = None;
                }
            }
            Event::Ended { catalog_id } => {
                if !self.reports_for(&catalog_id) {
                    return;
                }
                if self.queue.advance(true) {
                    self.start_current(None, true);
                    self.update_prefetch();
                } else {
                    let p = &mut self.player;
                    p.state = PlayState::Stopped;
                    p.position = 0.0;
                    p.shown = 0.0;
                    p.at = None;
                    p.report_due = None;
                    // Autoplay's answer for this song is late: it plays on when it comes (unless
                    // the user plays something first).
                    self.autoplay_resume = self.autoplay_pending && self.autoplay_seed.as_deref() == Some(catalog_id.as_str());
                    // A station's next songs, likewise (see [`pages`]).
                    self.station_ran_out();
                }
            }
            Event::NoOutputDevice => {
                self.player.no_output = true;
                // An output that went away may be the one chosen: look at what there is now.
                self.ask_outputs_soon();
            }
            Event::Error { message, fatal: true, .. } => {
                // No song can play (Apple refused the sign-in token, or PlayReady is missing),
                // whichever song the engine found it out on. Playback stops where it is, the
                // engine's words stay on the status line until the user acts, and nothing more
                // goes to the engine by itself until the user plays something (see `halted`).
                // Not signed in (no token, or Apple refused it): Apple's sign-in window opens by
                // itself, once, unless the user just closed one (then their next play opens it).
                let sign_in = prestissimo_protocol::needs_sign_in(&message) && self.sign_in.is_some();
                // Said out loud (see `tell_failure`) unless it is only a sign-in the user is
                // already being asked for, or declined.
                if !sign_in {
                    self.tell_failure(&message);
                }
                self.player.fatal = Some(if !sign_in {
                    message
                } else if self.sign_in_open {
                    "Apple Music needs you to sign in: Apple's sign-in window is open.".into()
                } else if self.sign_in_declined || self.sign_in_quiet {
                    "Not signed in to Apple Music: play something to sign in.".into()
                } else {
                    self.sign_in_open = true;
                    if let Some(open) = self.sign_in.as_mut() {
                        open();
                    }
                    "Apple Music needs you to sign in: Apple's sign-in window is open.".into()
                });
                self.last_prefetch = None;
                // An Autoplay answer still on its way no longer starts playback by itself.
                self.autoplay_resume = false;
                let p = &mut self.player;
                p.halted = true;
                if matches!(p.state, PlayState::Loading | PlayState::Playing) {
                    p.state = PlayState::Paused;
                    p.position = p.shown;
                }
                p.at = None;
                p.report_due = None;
                p.last_error = None;
                // The engine is going: its reports still in flight are stale (an Ended must not
                // advance the queue), and Space plays the song again from where it stopped.
                p.hold = Hold::Released;
            }
            Event::Error { catalog_id, message, .. } => {
                // A song that failed may have met an output that went away while another
                // remains (the engine says only that the speakers were disconnected): look at
                // what there is now, so a chosen output that is gone is dropped for the default.
                self.ask_outputs_soon();
                if catalog_id.as_deref().is_some_and(|id| !self.is_current(id)) {
                    // A failed prefetch: the song gets another chance when it plays.
                    return;
                }
                // A song of the queue restored from the last run that the engine cannot play is
                // passed over, with nothing said for a song nobody chose ([`queue_keep`]).
                if catalog_id.is_some() && self.skip_unplayable_restored(&message) {
                    return;
                }
                self.status = Some(format!("Playback error: {message}"));
                let p = &mut self.player;
                match p.state {
                    PlayState::Loading => {
                        p.state = PlayState::Stopped;
                        // Its Play is over, and with it any wait for an output.
                        p.no_output = false;
                    }
                    PlayState::Playing if p.hold == Hold::Held => {
                        // The protocol does not say whether the song survived (a failed seek is
                        // harmless; a media error drops the song): positions keep coming if it
                        // did. The tick checks.
                        p.report_due = Some(now + ERROR_GRACE);
                        p.last_error = Some(message);
                    }
                    _ => {}
                }
            }
            Event::Exiting { reason } => {
                self.player.engine_alive = false;
                self.last_prefetch = None;
                let p = &mut self.player;
                // No engine, so no Play waits for an output: a Play sent again hears for itself.
                p.no_output = false;
                // Restart a song the engine was busy with when it went away (or that was idling
                // out as we sent Play), but not one it fell silent on long ago: that song was
                // already gone, and starting it now would surprise the listener. An engine the
                // link killed as hung went silent only a watchdog limit ago, mid-song: restarted
                // too. Never after a fatal error: no song can play until the user acts.
                let busy = match p.state {
                    PlayState::Loading => true,
                    PlayState::Playing => {
                        reason == crate::engine::HUNG || p.at.is_some_and(|at| now.saturating_duration_since(at) < RETRY_WINDOW)
                    }
                    _ => false,
                };
                // An engine that crashed or was killed as hung is warmed again at once, as the person
                // left it (Settings' warm-up on), not only on their next key: the next Play, or the
                // paused song's resume, is then warm too. An engine that exited by itself (idle,
                // shut down, a fatal error) is not, and after CRASH_WARMS crashes in a row with no
                // Play or window in between, neither is one that crashed: the next key warms it.
                let crashed = reason == crate::engine::HUNG || reason == crate::engine::ENDED;
                if busy && !p.retried && !p.halted {
                    let pos = p.shown;
                    p.retried = true;
                    self.start_current((pos > 0.5).then_some(pos), false);
                    self.update_prefetch();
                } else {
                    // No engine holds a track for the song now. A new one (warmed by another key, a
                    // media key or a window attaching) is sent a Play at the place on Space, never a
                    // Resume it would ignore (issue #101).
                    p.hold = Hold::Released;
                    if matches!(p.state, PlayState::Loading | PlayState::Playing) {
                        p.state = PlayState::Paused;
                        p.position = p.shown;
                        p.at = None;
                        p.report_due = None;
                        let stopped = self.tell_engine_stopped(&reason);
                        self.status = Some(stopped);
                    }
                }
                if crashed && self.crash_warms < CRASH_WARMS && self.maybe_warm() {
                    self.crash_warms += 1;
                }
            }
        }
        self.dirty = true;
        // The song that ended may have handed over to the queue's last one.
        self.maybe_autoplay();
    }

    /// The 4 Hz tick while playing: moves the progress bar between engine reports, and notices
    /// an engine that went quiet about the song after an error or a resume.
    pub fn on_tick(&mut self, now: Instant) {
        self.dirty |= self.plugin_wants_tick();
        let p = &mut self.player;
        if p.state != PlayState::Playing {
            return;
        }
        if p.report_due.is_some_and(|due| now >= due) {
            // The engine dropped the song (a media error, or a resume it could not honour): stay
            // where the engine last had it (the bar may have run up to a second past that), and
            // stop ticking. Space plays it again from there.
            p.report_due = None;
            p.state = PlayState::Paused;
            p.shown = p.position;
            p.at = None;
            p.hold = Hold::Lost;
            self.status = Some(match p.last_error.take() {
                Some(e) => format!("Playback stopped ({e}): press space to play from here"),
                None => "Playback stopped: press space to play from here".into(),
            });
            self.dirty = true;
            return;
        }
        let Some(at) = p.at else { return };
        let ahead = now.saturating_duration_since(at).as_secs_f64().min(MAX_INTERPOLATION);
        let mut shown = p.position + ahead;
        if p.duration > 0.0 {
            shown = shown.min(p.duration);
        }
        if shown != p.shown {
            p.shown = shown;
            // Apple Music's bar shows whenever it is the source heard, in any mode.
            self.dirty |= self.heard().is_none();
        }
    }

    pub fn repeat(&self) -> Repeat {
        self.queue.repeat()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::FakeCatalog;
    use crate::engine::RecordingEngine;
    use std::time::Duration;

    type TestApp = App<FakeCatalog, RecordingEngine>;

    fn song(i: usize, playable: bool) -> Song {
        Song {
            catalog_id: playable.then(|| format!("c{i}")),
            library_id: Some(format!("i.{i}")),
            name: format!("Song {i:03}"),
            artist: format!("Artist {}", i % 3),
            album: format!("Album {}", i / 4),
            album_artist: Some(format!("Artist {}", i / 4)),
            duration_ms: 200_000,
            track_number: Some((i % 4) as u32 + 1),
            ..Song::default()
        }
    }

    fn app_with(songs: Vec<Song>) -> TestApp {
        let mut app = App::new(FakeCatalog::new(songs), RecordingEngine::default(), Saved::default()).with_seed(11);
        app.set_rows(10);
        app.engine_mut().take_sent();
        // Into the search box, as a user starting a search does (the app starts on the lists).
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        app.prepare();
        app
    }

    fn app(n: usize) -> TestApp {
        app_with((0..n).map(|i| song(i, true)).collect())
    }

    fn key(app: &mut TestApp, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        app.prepare();
    }

    fn ch(app: &mut TestApp, c: char) {
        key(app, KeyCode::Char(c));
    }

    fn typed(app: &mut TestApp, s: &str) {
        for c in s.chars() {
            ch(app, c);
        }
    }

    fn sent(app: &mut TestApp) -> Vec<Command> {
        app.engine_mut().take_sent()
    }

    fn cur(app: &TestApp) -> String {
        app.queue().current().and_then(|s| s.catalog_id.clone()).unwrap_or_default()
    }

    fn play(id: &str) -> Command {
        Command::Play { catalog_id: id.into(), position: None }
    }

    fn prefetch(ids: &[&str]) -> Command {
        Command::Prefetch { catalog_ids: ids.iter().map(|s| s.to_string()).collect(), from: None, held: false }
    }

    fn playing(app: &mut TestApp, id: &str, pos: f64) {
        app.on_engine_event(Event::Playing { catalog_id: id.into(), position: pos, duration: 200.0, first_audio_ms: Some(80) });
    }

    /// Leaves the search box, which has focus at startup.
    fn unfocus(app: &mut TestApp) {
        if app.search_focused() {
            key(app, KeyCode::Esc);
        }
    }

    /// Songs view, Enter on row `i`.
    fn play_songs_from(app: &mut TestApp, i: usize) {
        unfocus(app);
        ch(app, '5');
        ch(app, 'g');
        for _ in 0..i {
            ch(app, 'j');
        }
        key(app, KeyCode::Enter);
    }

    fn ctrl_c(app: &mut TestApp) {
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        app.prepare();
    }

    #[test]
    fn a_song_keeps_its_rating_through_the_control_protocol() {
        use prestissimo_apple::ContentRating;
        use prestissimo_protocol::control::SongRating;
        // Explicit and clean go over as a word; no rating goes over as none, so the answer is the
        // bytes it was before ratings.
        for (rating, wire) in [(ContentRating::Explicit, Some(SongRating::Explicit)), (ContentRating::Clean, Some(SongRating::Clean)), (ContentRating::None, None)] {
            let info = song_info(&Song { rating, ..song(1, true) });
            assert_eq!(info.rating, wire);
            assert_eq!(TestApp::control_song(info).expect("a playable song").rating, rating);
        }
        // A song from a player that sends no rating has none.
        let older = prestissimo_protocol::control::SongInfo { catalog_id: Some("c1".into()), name: "Song".into(), ..Default::default() };
        assert_eq!(TestApp::control_song(older).expect("a playable song").rating, ContentRating::None);
    }

    #[test]
    fn the_first_ctrl_c_asks_and_a_second_within_two_seconds_quits() {
        let mut a = app(3);
        ctrl_c(&mut a);
        assert!(!a.should_quit());
        assert_eq!(a.status(), Some("Press Ctrl+C again to quit"));
        ctrl_c(&mut a);
        assert!(a.should_quit());
    }

    #[test]
    fn any_other_key_cancels_the_first_ctrl_c() {
        let mut a = app(3);
        ctrl_c(&mut a);
        ch(&mut a, 'x');
        ctrl_c(&mut a);
        assert!(!a.should_quit(), "the second one is a first again");
        assert_eq!(a.status(), Some("Press Ctrl+C again to quit"));
    }

    #[test]
    fn a_second_ctrl_c_after_two_seconds_only_asks_again() {
        let mut a = app(3);
        ctrl_c(&mut a);
        a.quit_armed = Some(Instant::now() - Duration::from_millis(1));
        ctrl_c(&mut a);
        assert!(!a.should_quit());
        assert_eq!(a.status(), Some("Press Ctrl+C again to quit"));
        ctrl_c(&mut a);
        assert!(a.should_quit());
    }

    #[test]
    fn the_question_leaves_the_status_line_when_its_window_closes() {
        let mut a = app(3);
        assert_eq!(a.quit_prompt_due(), None, "no deadline while nothing is asked");
        ctrl_c(&mut a);
        let due = a.quit_prompt_due().expect("a deadline while it is asked");
        a.expire_quit_prompt(due - Duration::from_millis(1));
        assert_eq!(a.status(), Some("Press Ctrl+C again to quit"), "still open");
        a.expire_quit_prompt(due);
        assert_eq!(a.status(), None, "closed with its window");
        assert_eq!(a.quit_prompt_due(), None, "and no wake after it");
        // What the screen says is what happens: this is a first press again.
        ctrl_c(&mut a);
        assert!(!a.should_quit());
        assert_eq!(a.status(), Some("Press Ctrl+C again to quit"));
    }

    #[test]
    fn a_message_that_replaced_the_question_stays_when_its_window_closes() {
        let mut a = app(3);
        ctrl_c(&mut a);
        a.set_status("Synced");
        let due = a.quit_prompt_due().unwrap();
        a.expire_quit_prompt(due);
        assert_eq!(a.status(), Some("Synced"));
        assert_eq!(a.quit_prompt_due(), None);
    }

    #[test]
    fn q_still_quits_at_once() {
        let mut a = app(3);
        unfocus(&mut a);
        ch(&mut a, 'q');
        assert!(a.should_quit());
    }

    #[test]
    fn starts_in_search_with_focus_and_sends_the_saved_volume() {
        let mut a = App::new(
            FakeCatalog::empty(),
            RecordingEngine::default(),
            Saved { volume: 0.3, view: View::Search, ..Saved::default() },
        );
        assert_eq!(a.view(), View::Search);
        assert!(!a.search_focused(), "starts on the lists: digits switch views, / starts a search");
        assert_eq!(a.engine_mut().take_sent(), vec![Command::SetVolume { volume: 0.3 }]);
    }

    #[test]
    fn digits_switch_views_at_once_and_alt_digits_switch_even_while_typing() {
        let mut a = App::new(FakeCatalog::new((0..30).map(|i| song(i, true)).collect()), RecordingEngine::default(), Saved::default());
        a.set_rows(10);
        // Straight after the start, as the tab bar says.
        for (c, v) in [
            ('5', View::Songs),
            ('6', View::Albums),
            ('8', View::Playlists),
            ('9', View::Queue),
            ('1', View::Home),
            ('2', View::New),
            ('3', View::Radio),
            ('7', View::Artists),
            ('4', View::Search),
        ] {
            a.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
            a.prepare();
            assert_eq!(a.view(), v, "{c}");
        }
        assert_eq!(a.search_query(), "", "no digit went into the search box");
        // `/` starts a search; digits are text there.
        a.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for c in "2 song".chars() {
            a.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        a.prepare();
        assert_eq!(a.search_query(), "2 song");
        // Alt+digit switches views from inside the box, and the query stays.
        a.handle_key(KeyEvent::new(KeyCode::Char('6'), KeyModifiers::ALT));
        a.prepare();
        assert_eq!(a.view(), View::Albums);
        a.handle_key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::ALT));
        a.prepare();
        assert_eq!(a.view(), View::Search);
        assert_eq!(a.search_query(), "2 song");
    }

    #[test]
    fn search_is_live_and_esc_leaves_the_box() {
        let mut a = app(30);
        typed(&mut a, "song 01");
        assert_eq!(a.search_query(), "song 01");
        let names: Vec<_> = a.search_results().iter().map(|s| s.name.clone()).collect();
        let want: Vec<_> = [1].into_iter().chain(10..20).map(|i| format!("Song {i:03}")).collect();
        assert_eq!(names, want, "every word matches somewhere, as a substring");
        // Keys that are bindings elsewhere are text while the box has focus.
        typed(&mut a, "q2");
        assert!(!a.should_quit());
        assert_eq!(a.view(), View::Search);
        assert!(a.search_results().is_empty());
        key(&mut a, KeyCode::Backspace);
        key(&mut a, KeyCode::Backspace);
        assert_eq!(a.search_results().len(), 11);
        key(&mut a, KeyCode::Esc);
        assert!(!a.search_focused());
        assert_eq!(a.search_query(), "song 01", "Esc keeps the query and results");
        ch(&mut a, 'j');
        assert_eq!(a.search.cursor.selected, 1, "j navigates once the box lost focus");
        ch(&mut a, '/');
        assert!(a.search_focused());
        ch(&mut a, 'x');
        assert_eq!(a.search_query(), "song 01x");
        ch(&mut a, '3');
        assert_eq!(a.search_query(), "song 01x3");
        key(&mut a, KeyCode::Esc);
        ch(&mut a, '6');
        assert_eq!(a.view(), View::Albums);
        ch(&mut a, '4');
        assert_eq!(a.view(), View::Search);
        assert!(!a.search_focused(), "switching with a digit does not grab the keyboard");
    }

    #[test]
    fn search_box_edits_at_the_caret() {
        let mut a = app(3);
        typed(&mut a, "sóng");
        key(&mut a, KeyCode::Left);
        key(&mut a, KeyCode::Left);
        key(&mut a, KeyCode::Backspace);
        assert_eq!(a.search_query(), "sng");
        key(&mut a, KeyCode::Delete);
        assert_eq!(a.search_query(), "sg");
        key(&mut a, KeyCode::End);
        ch(&mut a, ' ');
        ch(&mut a, 'x');
        a.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(a.search_query(), "sg ");
        a.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(a.search_query(), "");
        a.handle_paste("song\n001");
        a.prepare();
        assert_eq!(a.search_query(), "song 001");
        assert_eq!(a.search_results().len(), 1);
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    /// Keys of one input batch: no search runs between them (the loop runs it once per batch).
    fn batch(app: &mut TestApp, codes: impl IntoIterator<Item = KeyCode>) {
        for code in codes {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        }
    }

    #[test]
    fn ctrl_w_cuts_after_a_multibyte_space_without_panicking() {
        let mut a = app(3);
        // U+3000 is what a Japanese IME types for Space; U+00A0 comes with text copied from the web.
        for (text, want) in [
            ("foo\u{3000}bar", "foo\u{3000}"),
            ("foo\u{a0}bar", "foo\u{a0}"),
            ("ab\u{3000}\u{3000}", ""),
            ("\u{3000}x", "\u{3000}"),
            ("x\u{2003}y \u{a0}z", "x\u{2003}y \u{a0}"),
        ] {
            a.handle_key(ctrl('u'));
            typed(&mut a, text);
            a.handle_key(ctrl('w'));
            assert_eq!(a.search_query(), want, "{text:?}");
            assert_eq!(a.search.caret, want.len());
        }
        // With the caret just after the wide space, the word before it goes.
        a.handle_key(ctrl('u'));
        typed(&mut a, "foo\u{3000}bar");
        for _ in 0..3 {
            key(&mut a, KeyCode::Left);
        }
        a.handle_key(ctrl('w'));
        assert_eq!(a.search_query(), "bar");
        assert_eq!(a.search.caret, 0);
    }

    #[test]
    fn enter_and_arrows_in_the_same_batch_as_typing_act_on_the_new_results() {
        let mut a = app(30);
        batch(&mut a, "song 01".chars().map(KeyCode::Char).chain([KeyCode::Down, KeyCode::Enter]));
        a.prepare();
        assert_eq!(cur(&a), "c10", "Down then Enter on the results of the query typed in the batch");
        assert_eq!(a.search.cursor.selected, 1);

        // Results of an earlier query are on screen; the batch edits it and presses Enter.
        let mut b = app(30);
        typed(&mut b, "song 00");
        assert_eq!(b.search_results()[0].name, "Song 000");
        batch(&mut b, [KeyCode::Backspace, KeyCode::Char('2'), KeyCode::Enter]);
        b.prepare();
        assert_eq!(b.search_query(), "song 02");
        assert_eq!(cur(&b), "c2", "never a result of the previous query");
        assert_eq!(sent(&mut b)[0], play("c2"));
    }

    #[test]
    fn enter_that_plays_from_the_search_box_leaves_it_so_playback_keys_work_at_once() {
        let mut a = app(30);
        typed(&mut a, "song");
        assert!(a.search_focused());
        key(&mut a, KeyCode::Enter);
        assert!(!a.search_focused(), "playing a result leaves the box");
        let first = a.queue().current().and_then(|s| s.catalog_id.clone());
        assert!(first.is_some());
        let _ = sent(&mut a);
        // n is the next song now, not a letter for the query.
        key(&mut a, KeyCode::Char('n'));
        assert_eq!(a.search_query(), "song");
        assert_ne!(a.queue().current().and_then(|s| s.catalog_id.clone()), first);
        assert!(sent(&mut a).iter().any(|c| matches!(c, Command::Play { .. })));
        // `/` goes back to the query as it was.
        key(&mut a, KeyCode::Char('/'));
        assert!(a.search_focused());
        assert_eq!(a.search_query(), "song");
        // Enter with no results stays in the box (nothing played).
        typed(&mut a, " zzqx");
        assert!(a.search_results().is_empty());
        key(&mut a, KeyCode::Enter);
        assert!(a.search_focused(), "nothing played: still typing");
    }

    #[test]
    fn tab_in_the_search_box_leaves_it_for_the_results() {
        let mut a = app(30);
        typed(&mut a, "song 01");
        assert!(a.search_focused());
        key(&mut a, KeyCode::Tab);
        assert!(!a.search_focused(), "Tab leaves the box");
        assert_eq!(a.search_query(), "song 01", "and types nothing");
        // The keys act on the results now: j moves, Enter plays.
        ch(&mut a, 'j');
        assert_eq!(a.search.cursor.selected, 1);
        key(&mut a, KeyCode::Enter);
        assert_eq!(cur(&a), "c10");
        // `/` goes back to the query; Shift+Tab leaves it too.
        ch(&mut a, '/');
        assert!(a.search_focused());
        a.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        assert!(!a.search_focused());
        assert_eq!(a.search_query(), "song 01");
        assert!(!a.should_quit());
        assert_eq!(a.repeat(), Repeat::Off);
    }

    #[test]
    fn enter_plays_and_queues_the_rest_of_the_list_then_prefetches() {
        let mut a = app(10);
        play_songs_from(&mut a, 3);
        assert_eq!(cur(&a), "c3");
        assert_eq!(a.queue().len(), 7);
        assert_eq!(a.player().state, PlayState::Loading);
        assert_eq!(sent(&mut a), vec![play("c3"), prefetch(&["c4", "c5"])]);
    }

    #[test]
    fn unplayable_songs_never_play_and_are_skipped_in_the_queue() {
        let songs: Vec<Song> = (0..6).map(|i| song(i, i != 1 && i != 3)).collect();
        let mut a = app_with(songs);
        play_songs_from(&mut a, 1);
        assert!(sent(&mut a).is_empty(), "Enter on an unplayable song sends nothing");
        assert!(a.queue().is_empty());
        assert_eq!(a.player().state, PlayState::Stopped);
        assert!(a.status().unwrap().contains("not available"));
        ch(&mut a, 'a');
        ch(&mut a, 'A');
        assert!(a.queue().is_empty(), "nor can it be queued");
        ch(&mut a, 'k');
        key(&mut a, KeyCode::Enter);
        let ids: Vec<_> = a.queue().entries().iter().map(|e| e.song.catalog_id.clone().unwrap()).collect();
        assert_eq!(ids, ["c0", "c2", "c4", "c5"]);
    }

    #[test]
    fn next_previous_and_restart_after_three_seconds() {
        let mut a = app(5);
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 0.0);
        sent(&mut a);
        ch(&mut a, 'n');
        assert_eq!(cur(&a), "c1");
        assert_eq!(sent(&mut a), vec![play("c1"), prefetch(&["c2", "c3"])]);
        playing(&mut a, "c1", 1.0);
        ch(&mut a, 'p');
        assert_eq!(cur(&a), "c0", "early in a song, previous goes back");
        assert_eq!(sent(&mut a), vec![play("c0"), prefetch(&["c1", "c2"])]);
        playing(&mut a, "c0", 0.0);
        a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 42.0, duration: 200.0 });
        ch(&mut a, 'p');
        assert_eq!(cur(&a), "c0", "past 3 s, previous restarts the song");
        assert_eq!(sent(&mut a), vec![Command::Seek { position: 0.0 }]);
        assert_eq!(a.player().shown, 0.0);
    }

    #[test]
    fn ended_auto_advances_and_stops_at_the_end() {
        let mut a = app(3);
        play_songs_from(&mut a, 1);
        playing(&mut a, "c1", 0.0);
        sent(&mut a);
        a.on_engine_event(Event::Ended { catalog_id: "c0".into() });
        assert_eq!(cur(&a), "c1", "a stale Ended is ignored");
        assert!(sent(&mut a).is_empty());
        a.on_engine_event(Event::Ended { catalog_id: "c1".into() });
        assert_eq!(cur(&a), "c2");
        assert_eq!(sent(&mut a), vec![play("c2"), prefetch(&[])]);
        playing(&mut a, "c2", 0.0);
        a.on_engine_event(Event::Ended { catalog_id: "c2".into() });
        assert_eq!(a.player().state, PlayState::Stopped);
        assert!(sent(&mut a).is_empty());
        assert!(!a.wants_tick(), "no timers once stopped");
    }

    #[test]
    fn repeat_cycles_and_changes_what_ended_does() {
        let mut a = app(2);
        play_songs_from(&mut a, 0);
        sent(&mut a);
        ch(&mut a, 'r');
        assert_eq!(a.repeat(), Repeat::All);
        assert!(sent(&mut a).is_empty(), "the next songs did not change (c0 is playing, never prefetched)");
        a.on_engine_event(Event::Ended { catalog_id: "c0".into() });
        a.on_engine_event(Event::Ended { catalog_id: "c1".into() });
        assert_eq!(cur(&a), "c0", "repeat all wraps");
        ch(&mut a, 'r');
        assert_eq!(a.repeat(), Repeat::One);
        sent(&mut a);
        a.on_engine_event(Event::Ended { catalog_id: "c0".into() });
        assert_eq!(cur(&a), "c0");
        assert_eq!(sent(&mut a), vec![play("c0")], "repeat one replays");
        ch(&mut a, 'n');
        assert_eq!(cur(&a), "c1", "but n still skips");
        ch(&mut a, 'r');
        assert_eq!(a.repeat(), Repeat::Off);
    }

    #[test]
    fn shuffle_keeps_the_playing_song_first_and_prefetches_the_new_next() {
        let mut a = app(40);
        play_songs_from(&mut a, 5);
        sent(&mut a);
        ch(&mut a, 's');
        assert!(a.queue().shuffle());
        assert_eq!(a.queue().pos(), Some(0));
        assert_eq!(cur(&a), "c5");
        let next2 = a.queue().upcoming_ids(2);
        assert_ne!(next2, ["c6", "c7"]);
        assert_eq!(sent(&mut a), vec![Command::Prefetch { catalog_ids: next2, from: None, held: false }]);
        ch(&mut a, 's');
        assert!(!a.queue().shuffle());
        assert_eq!(cur(&a), "c5");
        assert_eq!(sent(&mut a), vec![prefetch(&["c6", "c7"])]);
    }

    #[test]
    fn add_and_play_next_change_the_queue_and_prefetch() {
        let mut a = app(10);
        play_songs_from(&mut a, 8);
        sent(&mut a);
        ch(&mut a, 'g');
        ch(&mut a, 'a');
        assert!(a.status().unwrap().contains("Added"));
        assert_eq!(a.queue().len(), 3);
        assert_eq!(sent(&mut a), vec![prefetch(&["c9", "c0"])]);
        ch(&mut a, 'j');
        ch(&mut a, 'A');
        assert_eq!(a.queue().get(1).unwrap().catalog_id.as_deref(), Some("c1"));
        assert_eq!(sent(&mut a), vec![prefetch(&["c1", "c9"])]);
        // Adding at the end changes nothing the engine needs to know.
        ch(&mut a, 'a');
        assert!(sent(&mut a).is_empty());
        assert_eq!(a.queue().len(), 5);
    }

    #[test]
    fn pause_resume_and_resume_after_the_engine_idled_out() {
        let mut a = app(3);
        unfocus(&mut a);
        ch(&mut a, ' ');
        assert!(a.status().unwrap().contains("empty"));
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 10.0);
        sent(&mut a);
        assert!(a.wants_tick());
        ch(&mut a, ' ');
        assert_eq!(a.player().state, PlayState::Paused);
        assert!(!a.wants_tick(), "no timer while paused");
        a.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 12.5 });
        ch(&mut a, ' ');
        assert_eq!(a.player().state, PlayState::Playing);
        assert_eq!(sent(&mut a), vec![Command::Pause, Command::Resume]);
        ch(&mut a, ' ');
        a.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 12.5 });
        a.on_engine_event(Event::Exiting { reason: "idle".into() });
        assert_eq!(a.player().state, PlayState::Paused);
        assert!(!a.engine_alive());
        sent(&mut a);
        ch(&mut a, ' ');
        assert_eq!(
            sent(&mut a),
            vec![Command::Play { catalog_id: "c0".into(), position: Some(12.5) }, prefetch(&["c1", "c2"])],
            "resuming a stopped engine replays from the paused position and re-sends the prefetch"
        );
    }

    /// The engine idles out under a paused song, and something else warms a new engine before Space
    /// (another key, a media key, a window attaching). The new engine holds no track for the song,
    /// so Space plays it at its place: a Resume would go unanswered, and two seconds later the
    /// status line would ask for Space again (issue #101).
    #[test]
    fn space_after_a_new_engine_warmed_plays_the_paused_song_at_its_place() {
        let mut a = app(3);
        unfocus(&mut a);
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 0.0);
        a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 83.0, duration: 200.0 });
        ch(&mut a, ' ');
        a.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 83.0 });
        a.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
        sent(&mut a);
        // A key warms a new engine, which comes up.
        a.enable_auto_warm();
        key(&mut a, KeyCode::Down);
        assert!(sent(&mut a).contains(&warm("c0")));
        a.on_engine_event(Event::Ready { startup_ms: 900 });
        a.on_engine_event(Event::Warmed { catalog_id: "c0".into(), ms: 1200 });
        assert!(a.engine_alive());
        sent(&mut a);
        ch(&mut a, ' ');
        assert_eq!(sent(&mut a), vec![Command::Play { catalog_id: "c0".into(), position: Some(83.0) }, prefetch(&["c1", "c2"])]);
        assert_eq!(a.player().state, PlayState::Loading);
        // A seek while paused with no engine track is remembered, not sent to an engine that would
        // ignore it.
        let mut b = app(3);
        unfocus(&mut b);
        play_songs_from(&mut b, 0);
        playing(&mut b, "c0", 20.0);
        ch(&mut b, ' ');
        b.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 20.0 });
        b.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
        b.on_engine_event(Event::Ready { startup_ms: 900 });
        sent(&mut b);
        b.seek_to(40.0);
        assert!(sent(&mut b).iter().all(|c| !matches!(c, Command::Seek { .. })));
        assert_eq!(b.player().position, 40.0);
    }

    /// While a paused song has no engine track (the engine exited under it), the engine is told to
    /// build that song at its place, first, with the queue's next songs after it: an engine that
    /// comes up has the song ready and the next one too, so Space starts the one and Next the other
    /// at once (issue #101). The song under the cursor comes after them.
    #[test]
    fn a_paused_song_with_no_engine_track_is_prefetched_first_at_its_place() {
        let mut a = app(5);
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 0.0);
        a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 83.0, duration: 200.0 });
        ch(&mut a, ' ');
        a.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 83.0 });
        a.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
        sent(&mut a);
        a.on_engine_event(Event::Ready { startup_ms: 900 });
        assert_eq!(sent(&mut a), vec![held_prefetch(&["c0", "c1", "c2"], 83.0)]);
        a.on_engine_event(Event::Ready { startup_ms: 900 });
        assert!(sent(&mut a).is_empty(), "the same set, at the same place, is not sent again");
        // The cursor moves over the next songs, named already, and on to another song: that one
        // follows them, and the paused song stays first at its place.
        a.enable_highlight_prefetch();
        key(&mut a, KeyCode::Down);
        key(&mut a, KeyCode::Down);
        assert!(sent(&mut a).is_empty());
        key(&mut a, KeyCode::Down);
        assert_eq!(sent(&mut a), vec![held_prefetch(&["c0", "c1", "c2", "c3"], 83.0)]);
        // Space plays it at the place; the queue's next songs and the cursor's follow the Play.
        ch(&mut a, ' ');
        assert_eq!(sent(&mut a), vec![Command::Play { catalog_id: "c0".into(), position: Some(83.0) }, prefetch(&["c1", "c2", "c3"])]);
    }

    /// The Prefetch for a song held paused with no engine track: its songs, the held one first, its
    /// place, and that it is held.
    fn held_prefetch(ids: &[&str], place: f64) -> Command {
        Command::Prefetch { catalog_ids: ids.iter().map(|s| s.to_string()).collect(), from: Some(place), held: true }
    }

    /// After the engine idled out under a paused song and a key warmed a new one, the engine is told
    /// the queue's next songs too, after the paused one, so it has the next song ready as ever, and
    /// Next plays it (issue #101). A song paused at its start is named at 0:00, and held all the
    /// same.
    #[test]
    fn next_after_the_engine_idled_out_and_a_key_warmed_a_new_one_finds_the_next_song_prefetched() {
        let mut a = app(5);
        unfocus(&mut a);
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 0.0);
        a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 83.0, duration: 200.0 });
        ch(&mut a, ' ');
        a.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 83.0 });
        a.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
        sent(&mut a);
        a.enable_auto_warm();
        key(&mut a, KeyCode::Down);
        assert!(sent(&mut a).contains(&warm("c0")));
        a.on_engine_event(Event::Ready { startup_ms: 900 });
        assert_eq!(sent(&mut a), vec![held_prefetch(&["c0", "c1", "c2"], 83.0)]);
        ch(&mut a, 'n');
        assert_eq!(sent(&mut a), vec![play("c1"), prefetch(&["c2", "c3"])]);

        // Stopped as it loaded from its start (Space while loading): held at 0:00, with the next
        // songs after it, so the engine keeps the next song it built.
        let mut b = app(5);
        unfocus(&mut b);
        b.enable_highlight_prefetch();
        play_songs_from(&mut b, 0);
        assert_eq!(sent(&mut b), vec![play("c0"), prefetch(&["c1", "c2"])]);
        ch(&mut b, ' ');
        assert_eq!(sent(&mut b), vec![Command::Stop, held_prefetch(&["c0", "c1", "c2"], 0.0)]);
    }

    /// A paused song the engine still holds keeps the queue's next songs prefetched, as ever: the
    /// engine has the song, and Space resumes it.
    #[test]
    fn a_paused_song_the_engine_holds_keeps_the_next_songs_prefetched() {
        let mut a = app(5);
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 0.0);
        ch(&mut a, ' ');
        a.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 12.0 });
        sent(&mut a);
        a.enable_highlight_prefetch();
        key(&mut a, KeyCode::Down);
        let cmds = sent(&mut a);
        assert!(cmds.iter().all(|c| !matches!(c, Command::Prefetch { from: Some(_), .. } | Command::Prefetch { held: true, .. })), "{cmds:?}");
        ch(&mut a, ' ');
        assert_eq!(sent(&mut a), vec![Command::Resume]);
    }

    /// A song paused at 83 s whose engine idled out, with a window attached as when the person last
    /// looked (which turns the warm-up on when Settings has it on, as `main` runs the player).
    fn paused_after_the_engine_idled_out(warm_up: bool) -> TestApp {
        let songs = (0..5).map(|i| song(i, true)).collect();
        let mut a = App::new(FakeCatalog::new(songs), RecordingEngine::default(), Saved { warm_up, ..Saved::default() }).with_seed(11);
        a.set_rows(10);
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 0.0);
        a.window_attached(None);
        a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 83.0, duration: 200.0 });
        ch(&mut a, ' ');
        a.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 83.0 });
        a.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
        assert!(!a.engine_alive());
        sent(&mut a);
        a
    }

    /// The person comes back to the PC while a song waits paused and its engine has idled out: the
    /// engine is warmed, once; as it comes up it is told to build the paused song at its place; and
    /// Space then plays it there, which the engine starts from what it built (issue #101).
    #[test]
    fn the_person_coming_back_warms_for_the_paused_song_and_space_plays_it_at_its_place() {
        let mut a = paused_after_the_engine_idled_out(true);
        a.person_back();
        assert_eq!(sent(&mut a), vec![warm("c0")]);
        a.person_back();
        assert!(sent(&mut a).is_empty(), "not again within WARM_RETRY");
        a.on_engine_event(Event::Ready { startup_ms: 900 });
        assert_eq!(sent(&mut a), vec![held_prefetch(&["c0", "c1", "c2"], 83.0)]);
        a.on_engine_event(Event::Warmed { catalog_id: "c0".into(), ms: 1200 });
        a.on_engine_event(Event::Prefetched { catalog_id: "c0".into() });
        a.person_back();
        assert!(sent(&mut a).is_empty(), "the engine is up");
        // The cursor moves while it waits: the paused song stays first, at its place, and the song
        // under the cursor comes after the next songs.
        for _ in 0..3 {
            key(&mut a, KeyCode::Down);
        }
        assert_eq!(sent(&mut a), vec![held_prefetch(&["c0", "c1", "c2", "c3"], 83.0)]);
        ch(&mut a, ' ');
        assert_eq!(sent(&mut a), vec![Command::Play { catalog_id: "c0".into(), position: Some(83.0) }, prefetch(&["c1", "c2", "c3"])]);
    }

    /// Windows' word (through the inbox: an unlock, a resume, the display on) and the window gaining
    /// focus each say the person is back.
    #[test]
    fn windows_word_and_the_window_gaining_focus_each_say_the_person_is_back() {
        let mut a = paused_after_the_engine_idled_out(true);
        let (n, inbox) = crate::inbox::inbox();
        a.set_inbox(inbox);
        n.send(crate::Update::PersonBack);
        a.poll_inbox();
        assert_eq!(sent(&mut a), vec![warm("c0")]);
        let mut b = paused_after_the_engine_idled_out(true);
        b.window_input(prestissimo_protocol::window::WindowInput::Focused);
        assert_eq!(sent(&mut b), vec![warm("c0")]);
    }

    /// The person coming back warms nothing unless a song waits paused with no engine: not while it
    /// plays, not while the engine holds the paused song or is up already, not with no song, not
    /// after a fatal error, not in the demo, and not with Settings' warm-up off.
    #[test]
    fn the_person_coming_back_warms_nothing_unless_a_song_waits_paused_with_no_engine() {
        let mut a = app(5);
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 10.0);
        a.enable_auto_warm();
        sent(&mut a);
        a.person_back();
        assert!(sent(&mut a).is_empty(), "playing");
        ch(&mut a, ' ');
        a.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 10.0 });
        sent(&mut a);
        a.person_back();
        assert!(sent(&mut a).is_empty(), "the engine holds the paused song");
        a.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
        a.on_engine_event(Event::Ready { startup_ms: 900 });
        sent(&mut a);
        a.person_back();
        assert!(sent(&mut a).is_empty(), "an engine is up already");

        let mut none = app(5);
        none.enable_auto_warm();
        sent(&mut none);
        none.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
        none.last_warm = None;
        none.person_back();
        assert!(sent(&mut none).is_empty(), "no song waits paused");

        let mut halted = paused_after_the_engine_idled_out(true);
        halted.on_engine_event(Event::Error { catalog_id: None, message: "PlayReady is not available on this PC".into(), fatal: true });
        sent(&mut halted);
        halted.person_back();
        assert!(sent(&mut halted).is_empty(), "no song can play");

        let mut demo = paused_after_the_engine_idled_out(true);
        demo.set_demo();
        demo.person_back();
        assert!(sent(&mut demo).is_empty(), "the demo's songs");

        let mut off = paused_after_the_engine_idled_out(false);
        off.person_back();
        assert!(sent(&mut off).is_empty(), "Settings' warm-up is off");
    }

    /// The person coming back tells a running engine (it may have lived through the PC's sleep, its
    /// licences run out meanwhile), whatever plays, and nothing else goes with it. An engine that is
    /// not running, or that said no song can play, is told nothing (issue #116).
    #[test]
    fn the_person_coming_back_tells_a_running_engine_so_it_renews_what_ran_out() {
        let mut a = app(5);
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 10.0);
        sent(&mut a);
        a.person_back();
        assert_eq!(a.engine().persons_back, 1, "playing");
        assert!(sent(&mut a).is_empty(), "no command goes with it");
        ch(&mut a, ' ');
        a.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 10.0 });
        a.window_input(prestissimo_protocol::window::WindowInput::Focused);
        assert_eq!(a.engine().persons_back, 2, "paused, and the window gained focus");
        a.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
        a.person_back();
        assert_eq!(a.engine().persons_back, 2, "no engine runs");

        let mut halted = app(5);
        play_songs_from(&mut halted, 0);
        halted.on_engine_event(Event::Error { catalog_id: None, message: "PlayReady is not available on this PC".into(), fatal: true });
        halted.person_back();
        assert_eq!(halted.engine().persons_back, 0, "no song can play");
    }

    /// An engine that crashed, or that the link killed as hung, is warmed again at once with
    /// Settings' warm-up on, as the person left it: not only on their next key. One that exited by
    /// itself (idle, shut down) is not, and the warm-up's once per WARM_RETRY still holds.
    #[test]
    fn an_engine_that_crashed_or_hung_is_warmed_again_at_once() {
        for (reason, warms) in [(crate::engine::ENDED, true), (crate::engine::HUNG, true), ("idle for 600 s", false), ("shutdown", false)] {
            let mut a = app(5);
            a.enable_auto_warm();
            a.on_engine_event(Event::Ready { startup_ms: 1 });
            a.last_warm = None;
            sent(&mut a);
            a.on_engine_event(Event::Exiting { reason: reason.into() });
            assert_eq!(sent(&mut a).contains(&warm("c0")), warms, "{reason}");
        }
        // Once per WARM_RETRY: an engine that ends again at once is not warmed again at once.
        let mut a = app(5);
        a.enable_auto_warm();
        a.on_engine_event(Event::Ready { startup_ms: 1 });
        a.on_engine_event(Event::Exiting { reason: crate::engine::ENDED.into() });
        assert!(sent(&mut a).iter().filter(|c| matches!(c, Command::Warm { .. })).count() == 1, "the start's own warm-up only");
        // Without the warm-up, nothing.
        let mut off = app(5);
        sent(&mut off);
        off.on_engine_event(Event::Exiting { reason: crate::engine::ENDED.into() });
        assert!(sent(&mut off).is_empty());
        // Engines that keep crashing, each more than WARM_RETRY after the last warm-up (a fault that
        // comes a minute in, say): warmed again at once CRASH_WARMS times in a row, then left for
        // the person's next key. A window, or a Play, starts the count again.
        fn crash(a: &mut TestApp) -> bool {
            a.on_engine_event(Event::Ready { startup_ms: 1 });
            a.last_warm = None; // as if WARM_RETRY had passed
            sent(a);
            a.on_engine_event(Event::Exiting { reason: crate::engine::ENDED.into() });
            sent(a).contains(&warm("c0"))
        }
        let mut a = app(5);
        a.enable_auto_warm();
        let warmed: Vec<bool> = (0..CRASH_WARMS + 2).map(|_| crash(&mut a)).collect();
        assert_eq!(warmed, [true, true, true, false, false]);
        ch(&mut a, 'j');
        assert!(sent(&mut a).contains(&warm("c0")), "the next key warms it");
        assert!(!crash(&mut a), "and a key does not start the count again");
        a.window_attached(None);
        assert!(crash(&mut a), "a window does");
        let mut a = app(5);
        a.enable_auto_warm();
        while crash(&mut a) {}
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 1.0);
        a.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 1.0 });
        assert!(crash(&mut a), "so does a Play");
    }

    #[test]
    fn an_engine_that_dies_mid_song_is_restarted_once() {
        let mut a = app(3);
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 0.0);
        a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 30.0, duration: 200.0 });
        sent(&mut a);
        a.on_engine_event(Event::Exiting { reason: "crash".into() });
        assert_eq!(
            sent(&mut a),
            vec![Command::Play { catalog_id: "c0".into(), position: Some(30.0) }, prefetch(&["c1", "c2"])]
        );
        a.on_engine_event(Event::Exiting { reason: "crash".into() });
        assert!(sent(&mut a).is_empty(), "only one automatic restart");
        assert_eq!(a.player().state, PlayState::Paused);
        assert!(a.status().unwrap().contains("press space"));
    }

    #[test]
    fn pause_while_loading_stops_the_load_and_space_plays_from_there() {
        let mut a = app(3);
        play_songs_from(&mut a, 0);
        sent(&mut a);
        assert_eq!(a.player().state, PlayState::Loading);
        ch(&mut a, ' ');
        assert_eq!(sent(&mut a), vec![Command::Stop], "the load is stopped, not paused");
        assert_eq!(a.player().state, PlayState::Paused);
        assert!(!a.wants_tick());
        // Reports the engine sent before it took the Stop are stale: no audio, no flip to Playing.
        a.on_engine_event(Event::Loading { catalog_id: "c0".into() });
        playing(&mut a, "c0", 0.2);
        a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 0.4, duration: 200.0 });
        assert_eq!(a.player().state, PlayState::Paused);
        assert_eq!(a.player().shown, 0.0);
        ch(&mut a, ' ');
        assert_eq!(sent(&mut a), vec![play("c0")], "resuming plays it again (the next songs did not change)");
        assert_eq!(a.player().state, PlayState::Loading);
        playing(&mut a, "c0", 0.0);
        assert_eq!(a.player().state, PlayState::Playing);

        // A resume from later in the song, paused before it starts, resumes from there again.
        a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 12.5, duration: 200.0 });
        a.on_engine_event(Event::Exiting { reason: "crash".into() });
        assert_eq!(sent(&mut a)[0], Command::Play { catalog_id: "c0".into(), position: Some(12.5) });
        ch(&mut a, ' ');
        ch(&mut a, ' ');
        assert_eq!(
            sent(&mut a),
            vec![Command::Stop, Command::Play { catalog_id: "c0".into(), position: Some(12.5) }]
        );
    }

    #[test]
    fn previous_while_loading_later_in_a_song_asks_for_it_from_the_start() {
        let mut a = app(3);
        play_songs_from(&mut a, 1);
        playing(&mut a, "c1", 0.0);
        a.on_engine_event(Event::Position { catalog_id: "c1".into(), position: 30.0, duration: 200.0 });
        ch(&mut a, ' ');
        a.on_engine_event(Event::Exiting { reason: "idle".into() });
        ch(&mut a, ' ');
        assert_eq!(a.player().state, PlayState::Loading);
        assert_eq!(a.player().shown, 30.0);
        sent(&mut a);
        ch(&mut a, 'p');
        assert_eq!(cur(&a), "c1", "past 3 s, previous restarts the song");
        assert_eq!(sent(&mut a), vec![play("c1")], "a Play from the start, not a Seek the engine would ignore");
        assert_eq!(a.player().shown, 0.0);
    }

    #[test]
    fn a_song_the_engine_drops_after_an_error_stops_and_never_restarts_by_itself() {
        let mut a = app(3);
        play_songs_from(&mut a, 0);
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        a.on_engine_event_at(Event::Playing { catalog_id: "c0".into(), position: 0.0, duration: 200.0, first_audio_ms: None }, t0);
        a.on_engine_event_at(Event::Position { catalog_id: "c0".into(), position: 42.0, duration: 200.0 }, t0);
        sent(&mut a);

        // A harmless error (a failed seek): positions keep coming, so it keeps playing.
        a.on_engine_event_at(Event::Error { catalog_id: Some("c0".into()), message: "seek: busy".into(), fatal: false }, t0);
        a.on_engine_event_at(Event::Position { catalog_id: "c0".into(), position: 42.25, duration: 200.0 }, at(250));
        a.on_tick(at(2000));
        assert_eq!(a.player().state, PlayState::Playing);
        a.on_engine_event_at(Event::Position { catalog_id: "c0".into(), position: 44.0, duration: 200.0 }, at(2000));

        // A media error drops the song: no Ended, no more positions.
        a.on_engine_event_at(Event::Error { catalog_id: Some("c0".into()), message: "media engine error code 3".into(), fatal: false }, at(2000));
        a.on_tick(at(2500));
        assert_eq!(a.player().state, PlayState::Playing, "not yet known whether it survived");
        a.on_tick(at(2000) + ERROR_GRACE);
        assert_eq!(a.player().state, PlayState::Paused);
        assert_eq!(a.player().hold, Hold::Lost);
        assert_eq!(a.player().shown, 44.0, "where the engine last reported it, not where the bar drifted to");
        assert!(!a.wants_tick(), "no 4 Hz timer for a song that is not playing");
        let status = a.status().unwrap();
        assert!(status.contains("media engine error") && status.contains("space"), "{status}");
        assert!(sent(&mut a).is_empty(), "no advance and no retry");

        // The engine idles out a minute later: the song does not start again by itself.
        a.on_engine_event_at(Event::Exiting { reason: "idle for 60 s".into() }, at(62_000));
        assert!(sent(&mut a).is_empty());
        assert_eq!(a.player().state, PlayState::Paused);
        // Space plays it again from where it stopped.
        ch(&mut a, ' ');
        assert_eq!(
            sent(&mut a),
            vec![Command::Play { catalog_id: "c0".into(), position: Some(44.0) }, prefetch(&["c1", "c2"])]
        );
    }

    #[test]
    fn a_song_taken_for_lost_that_reports_again_is_playing_after_all() {
        let mut a = app(3);
        play_songs_from(&mut a, 0);
        let t0 = Instant::now();
        a.on_engine_event_at(Event::Position { catalog_id: "c0".into(), position: 5.0, duration: 200.0 }, t0);
        a.on_engine_event_at(Event::Playing { catalog_id: "c0".into(), position: 5.0, duration: 200.0, first_audio_ms: None }, t0);
        a.on_engine_event_at(Event::Error { catalog_id: None, message: "slow".into(), fatal: false }, t0);
        a.on_tick(t0 + ERROR_GRACE);
        assert_eq!(a.player().hold, Hold::Lost);
        a.on_engine_event_at(Event::Position { catalog_id: "c0".into(), position: 6.5, duration: 200.0 }, t0 + ERROR_GRACE);
        assert_eq!(a.player().state, PlayState::Playing);
        assert_eq!(a.player().hold, Hold::Held);
        assert_eq!(a.status(), None);
    }

    #[test]
    fn a_resume_the_engine_cannot_honour_is_noticed_and_space_plays_again() {
        let mut a = app(3);
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 0.0);
        a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 20.0, duration: 200.0 });
        ch(&mut a, ' ');
        a.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 20.0 });
        sent(&mut a);
        ch(&mut a, ' ');
        assert_eq!(sent(&mut a), vec![Command::Resume]);
        assert_eq!(a.player().state, PlayState::Playing);
        // The engine no longer holds the song: Resume goes unanswered.
        a.on_tick(Instant::now() + RESUME_GRACE + Duration::from_millis(10));
        assert_eq!(a.player().state, PlayState::Paused);
        assert!(!a.wants_tick());
        ch(&mut a, ' ');
        assert_eq!(sent(&mut a), vec![Command::Play { catalog_id: "c0".into(), position: Some(20.0) }]);

        // A resume the engine honours clears the check.
        let mut b = app(3);
        play_songs_from(&mut b, 0);
        playing(&mut b, "c0", 3.0);
        ch(&mut b, ' ');
        ch(&mut b, ' ');
        playing(&mut b, "c0", 3.0);
        b.on_tick(Instant::now() + RESUME_GRACE + Duration::from_millis(10));
        assert_eq!(b.player().state, PlayState::Playing);
    }

    #[test]
    fn an_engine_exiting_long_after_its_last_report_is_not_restarted() {
        let mut a = app(3);
        play_songs_from(&mut a, 0);
        let t0 = Instant::now();
        a.on_engine_event_at(Event::Playing { catalog_id: "c0".into(), position: 10.0, duration: 200.0, first_audio_ms: None }, t0);
        sent(&mut a);
        a.on_engine_event_at(Event::Exiting { reason: "idle for 60 s".into() }, t0 + RETRY_WINDOW + Duration::from_secs(58));
        assert!(sent(&mut a).is_empty(), "the song had long gone quiet: no surprise restart");
        assert_eq!(a.player().state, PlayState::Paused);
        assert!(a.status().unwrap().contains("press space"));
    }

    #[test]
    fn a_fresh_engine_process_gets_the_prefetch_again() {
        let mut a = app(5);
        play_songs_from(&mut a, 0);
        assert_eq!(sent(&mut a), vec![play("c0"), prefetch(&["c1", "c2"])]);
        key(&mut a, KeyCode::Enter);
        assert_eq!(sent(&mut a), vec![play("c0")], "same process, same next songs: no prefetch");
        // The old process exited and the Play started a new one before its Exiting arrived (the
        // link drops events from a replaced process).
        a.engine_mut().generation += 1;
        key(&mut a, KeyCode::Enter);
        assert_eq!(sent(&mut a), vec![play("c0"), prefetch(&["c1", "c2"])], "the new process gets it too");
    }

    #[test]
    fn enter_on_a_50k_playlist_shares_its_songs_with_the_queue() {
        let songs: Vec<Song> = (0..50_000).map(|i| song(i, i % 23 != 22)).collect();
        let catalog = FakeCatalog::new(songs).with_playlist(Playlist { name: "All".into(), ..Playlist::default() }, (0..50_000).collect());
        let mut a = App::new(catalog, RecordingEngine::default(), Saved { volume: 0.5, view: View::Playlists, ..Saved::default() }).with_seed(3);
        a.set_rows(50);
        key(&mut a, KeyCode::Enter);
        let open = a.playlists.open.as_ref().unwrap();
        assert_eq!(open.songs.len(), 50_000);
        let first = open.songs[0].clone();
        let _budget = crate::budget_lock();
        let t = Instant::now();
        key(&mut a, KeyCode::Enter);
        let took = t.elapsed();
        assert_eq!(a.queue().len(), 50_000 - 50_000 / 23);
        assert!(!a.has_deferred(), "nothing left for later");
        assert!(Arc::ptr_eq(&a.queue().entries()[0].song, &first), "the queue holds the playlist's songs, not copies");
        assert!(took < Duration::from_millis(16), "Enter on a 50,000-song playlist took {took:?}");
    }

    #[test]
    fn seek_and_volume_clamp() {
        let mut a = app(2);
        unfocus(&mut a);
        key(&mut a, KeyCode::Left);
        assert!(sent(&mut a).is_empty(), "nothing to seek when stopped");
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 2.0);
        sent(&mut a);
        key(&mut a, KeyCode::Left);
        assert_eq!(sent(&mut a), vec![Command::Seek { position: 0.0 }]);
        key(&mut a, KeyCode::Right);
        key(&mut a, KeyCode::Right);
        assert_eq!(sent(&mut a), vec![Command::Seek { position: 5.0 }, Command::Seek { position: 10.0 }]);
        a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 198.0, duration: 200.0 });
        key(&mut a, KeyCode::Right);
        assert_eq!(sent(&mut a), vec![Command::Seek { position: 200.0 }]);

        for _ in 0..30 {
            ch(&mut a, '+');
        }
        assert_eq!(a.volume_percent(), 100);
        let ups = sent(&mut a);
        assert_eq!(ups.len(), 10, "no commands once at the top");
        assert_eq!(ups.last(), Some(&Command::SetVolume { volume: 1.0 }));
        for _ in 0..40 {
            ch(&mut a, '-');
        }
        assert_eq!(a.volume_percent(), 0);
        assert_eq!(sent(&mut a).last(), Some(&Command::SetVolume { volume: 0.0 }));
        ch(&mut a, '=');
        assert_eq!(a.volume_percent(), 5);
        assert_eq!(a.saved().volume, 0.05);
    }

    /// The no-output warning lasts only while a Play waits for an output: Space while the song loads
    /// stops it, and the warning goes with it, even before any output comes back. So do the Stop
    /// media key, an error that ends the Play, and the engine exiting.
    #[test]
    fn the_no_output_warning_goes_when_the_play_that_waits_for_an_output_ends() {
        let waiting = || {
            let mut a = app(3);
            play_songs_from(&mut a, 0);
            a.on_engine_event(Event::Loading { catalog_id: "c0".into() });
            a.on_engine_event(Event::NoOutputDevice);
            assert!(a.player().no_output);
            assert_eq!(a.player().state, PlayState::Loading);
            sent(&mut a);
            a
        };
        let mut a = waiting();
        ch(&mut a, ' ');
        assert_eq!(sent(&mut a), vec![Command::Stop], "the load is stopped");
        assert_eq!(a.player().state, PlayState::Paused);
        assert!(!a.player().no_output, "nothing waits for an output any more");

        let mut b = waiting();
        media(&mut b, Mk::Stop);
        assert_eq!(sent(&mut b), vec![Command::Stop]);
        assert!(!b.player().no_output);

        let mut c = waiting();
        c.on_engine_event(Event::Error { catalog_id: Some("c0".into()), message: "license denied".into(), fatal: false });
        assert_eq!(c.player().state, PlayState::Stopped);
        assert!(!c.player().no_output);

        let mut d = waiting();
        d.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
        assert!(!d.player().no_output, "a Play sent again is told again if it waits");
    }

    /// Previous past 3 s seeks to 0:00, and the engine prepares the song again there when it was built
    /// later in the song (issue #81). Space before the app hears it load is a Pause, which the engine
    /// answers with Paused after it may have said the song waits for an output: the song stays paused
    /// at 0:00, the warning goes, and Space then sends Resume.
    #[test]
    fn a_pause_answered_before_the_song_a_seek_prepares_again_is_built_keeps_it_paused() {
        let mut a = app(3);
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 83.0);
        sent(&mut a);
        ch(&mut a, 'p');
        assert_eq!(sent(&mut a), vec![Command::Seek { position: 0.0 }]);
        ch(&mut a, ' ');
        assert_eq!(sent(&mut a), vec![Command::Pause]);
        a.on_engine_event(Event::Loading { catalog_id: "c0".into() });
        a.on_engine_event(Event::NoOutputDevice);
        a.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 0.0 });
        assert_eq!(a.player().state, PlayState::Paused);
        assert_eq!(a.player().shown, 0.0);
        assert!(!a.player().no_output, "nothing waits for an output while it is paused");
        assert!(!a.wants_tick());
        ch(&mut a, ' ');
        assert_eq!(sent(&mut a), vec![Command::Resume]);
    }

    #[test]
    fn engine_events_drive_the_now_playing_state() {
        let mut a = app(3);
        play_songs_from(&mut a, 0);
        a.on_engine_event(Event::Loading { catalog_id: "c0".into() });
        assert_eq!(a.player().state, PlayState::Loading);
        a.on_engine_event(Event::NoOutputDevice);
        assert!(a.player().no_output);
        a.on_engine_event(Event::Playing { catalog_id: "c0".into(), position: 0.0, duration: 180.0, first_audio_ms: None });
        assert!(!a.player().no_output);
        assert_eq!(a.player().duration, 180.0);
        // Position reports for another song are stale and ignored.
        a.on_engine_event(Event::Position { catalog_id: "c9".into(), position: 99.0, duration: 300.0 });
        assert_eq!(a.player().shown, 0.0);
        // A failed prefetch of another song does not disturb playback.
        a.on_engine_event(Event::Error { catalog_id: Some("c2".into()), message: "nope".into(), fatal: false });
        assert_eq!(a.status(), None);
        a.on_engine_event(Event::Error { catalog_id: Some("c0".into()), message: "license denied".into(), fatal: false });
        assert!(a.status().unwrap().contains("license denied"));
    }

    #[test]
    fn the_tick_moves_the_bar_but_never_far_past_the_last_report() {
        let mut a = app(2);
        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 10.0);
        let at = a.player.at.unwrap();
        a.take_dirty();
        a.on_tick(at + Duration::from_millis(250));
        assert!((a.player().shown - 10.25).abs() < 1e-9);
        assert!(a.take_dirty());
        a.on_tick(at + Duration::from_secs(30));
        assert!((a.player().shown - 11.0).abs() < 1e-9, "a stalled engine freezes the bar after a second");
    }

    #[test]
    fn views_switch_load_and_drill_down() {
        let mut a = app(12);
        unfocus(&mut a);
        ch(&mut a, '6');
        assert_eq!(a.view(), View::Albums);
        assert_eq!(a.albums.items.len(), 3);
        key(&mut a, KeyCode::Enter);
        let open = a.albums.open.as_ref().unwrap();
        assert_eq!(open.songs.len(), 4);
        key(&mut a, KeyCode::Enter);
        assert_eq!(cur(&a), "c0");
        assert_eq!(a.queue().len(), 4, "the album from that song on");
        key(&mut a, KeyCode::Esc);
        assert!(a.albums.open.is_none());
        ch(&mut a, 'j');
        sent(&mut a);
        ch(&mut a, 'a');
        assert_eq!(a.queue().len(), 8, "a on an album queues all of it");
        ch(&mut a, '9');
        assert_eq!(a.view(), View::Queue);
        assert_eq!(a.queue_cursor.selected, 0);
        ch(&mut a, 'G');
        ch(&mut a, 'x');
        assert_eq!(a.queue().len(), 7);
        ch(&mut a, 'g');
        ch(&mut a, 'x');
        assert_eq!(a.queue().len(), 7, "the playing song stays");
        ch(&mut a, 'j');
        key(&mut a, KeyCode::Enter);
        assert_eq!(cur(&a), "c1");
        ch(&mut a, 'l');
        assert!(a.lyrics_shown());
        assert_eq!(a.lyrics_wanted(), Some("c1"));
        a.set_lyrics("c1".into(), vec![]);
        assert_eq!(a.lyrics_wanted(), None);
        ch(&mut a, 'q');
        assert!(a.should_quit());
        assert_eq!(sent(&mut a).last(), Some(&Command::Shutdown));
    }

    #[test]
    fn paging_keeps_only_a_window_of_the_songs_list() {
        let mut a = app(5000);
        unfocus(&mut a);
        ch(&mut a, '5');
        assert!(a.songs.window.len() < 600);
        for _ in 0..100 {
            key(&mut a, KeyCode::PageDown);
        }
        assert_eq!(a.songs.cursor.selected, 1000);
        assert!(a.songs.row(1000).is_some());
        ch(&mut a, 'G');
        assert_eq!(a.songs.cursor.selected, 4999);
        assert_eq!(a.songs.row(4999), a.catalog().all_songs().last());
        assert!(a.songs.window.len() < 600);
    }

    #[test]
    fn enter_on_a_long_list_queues_the_rest_after_the_frame_and_before_the_next_key() {
        let mut a = app(5000);
        play_songs_from(&mut a, 2);
        assert!(a.has_deferred());
        assert!(a.queue().len() < 600, "only the rows in memory so far");
        assert_eq!(sent(&mut a), vec![play("c2"), prefetch(&["c3", "c4"])]);
        ch(&mut a, '9');
        assert!(!a.has_deferred(), "the next key finished it first");
        assert_eq!(a.queue().len(), 4998);
        assert_eq!(a.queue().entries().last().unwrap().song.name, a.catalog().all_songs().last().unwrap().name);
        assert!(sent(&mut a).is_empty(), "the next two did not change");

        // With shuffle on, the rest is shuffled in behind the playing song.
        let mut b = app(5000);
        unfocus(&mut b);
        ch(&mut b, 's');
        play_songs_from(&mut b, 0);
        b.run_deferred();
        assert_eq!(b.queue().len(), 5000);
        assert_eq!(b.queue().pos(), Some(0));
        let tail_in_order = b.queue().entries()[1..].windows(2).all(|w| w[0].seq < w[1].seq);
        assert!(!tail_in_order, "the whole rest is shuffled");
    }

    #[test]
    fn key_releases_are_ignored_and_altgr_characters_count_as_plain() {
        let mut a = app(2);
        a.handle_key(KeyEvent::new_with_kind(KeyCode::Char('x'), KeyModifiers::NONE, KeyEventKind::Release));
        assert_eq!(a.search_query(), "");
        unfocus(&mut a);
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        a.handle_key(KeyEvent::new(KeyCode::Char('+'), altgr));
        assert_eq!(a.volume_percent(), 55);
        a.handle_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::CONTROL));
        assert_eq!(a.volume_percent(), 55, "Ctrl+key is not a binding");
        a.handle_key(KeyEvent::new(KeyCode::Char('/'), altgr));
        assert!(a.search_focused());
        a.handle_key(KeyEvent::new(KeyCode::Char('@'), altgr));
        assert_eq!(a.search_query(), "@");
    }

    fn warm(id: &str) -> Command {
        Command::Warm { catalog_id: id.into() }
    }

    #[test]
    fn auto_warm_is_off_unless_enabled() {
        let mut a = app(5);
        ch(&mut a, 'x');
        key(&mut a, KeyCode::Down);
        assert!(sent(&mut a).iter().all(|c| !matches!(c, Command::Warm { .. })));
    }

    #[test]
    fn auto_warm_warms_at_once_with_the_first_playable_song() {
        let songs = vec![song(0, false), song(1, true), song(2, true)];
        let mut a = app_with(songs);
        a.enable_auto_warm();
        // Song 000 is not playable: the warm-up uses the first playable one.
        assert_eq!(sent(&mut a), vec![warm("c1")]);
        // Keys while the engine comes up do not warm it again.
        ch(&mut a, 's');
        key(&mut a, KeyCode::Down);
        assert!(sent(&mut a).iter().all(|c| !matches!(c, Command::Warm { .. })));
    }

    #[test]
    fn a_warmed_engine_is_alive_and_a_departed_one_is_warmed_again_on_the_next_key() {
        let mut a = app(3);
        a.enable_auto_warm();
        assert_eq!(sent(&mut a), vec![warm("c0")]);
        a.on_engine_event(Event::Ready { startup_ms: 1 });
        a.on_engine_event(Event::Warmed { catalog_id: "c0".into(), ms: 3000 });
        assert!(a.engine_alive());
        ch(&mut a, 'x');
        assert!(sent(&mut a).iter().all(|c| !matches!(c, Command::Warm { .. })), "alive and warm: nothing to do");
        // The engine leaves after its idle time; long after the last warm, a key warms anew.
        a.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
        a.last_warm = Some(Instant::now() - WARM_RETRY - Duration::from_secs(1));
        ch(&mut a, 'y');
        assert!(sent(&mut a).contains(&warm("c0")));
    }

    #[test]
    fn warming_prefers_the_current_song() {
        let mut a = app(5);
        key(&mut a, KeyCode::Char('2')); // the songs view
        key(&mut a, KeyCode::Down);
        key(&mut a, KeyCode::Enter); // plays song 001
        let current = cur(&a);
        a.on_engine_event(Event::Playing { catalog_id: current.clone(), position: 0.0, duration: 200.0, first_audio_ms: Some(12) });
        key(&mut a, KeyCode::Char(' ')); // pause
        a.on_engine_event(Event::Paused { catalog_id: current.clone(), position: 1.0 });
        // A paused song's engine idles out (the app does not restart it for a paused song).
        a.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
        assert!(!a.engine_alive());
        sent(&mut a);
        a.enable_auto_warm();
        assert_eq!(sent(&mut a), vec![warm(&current)]);
    }

    #[test]
    fn enter_on_a_stopped_engine_sends_only_the_play_never_a_warm_up_first() {
        let mut a = app(5);
        a.enable_auto_warm();
        sent(&mut a); // the launch warm-up
        a.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
        a.last_warm = None;
        key(&mut a, KeyCode::Char('2'));
        sent(&mut a); // switching views on a stopped engine warms it: fine, not a play
        a.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
        a.last_warm = None;
        key(&mut a, KeyCode::Enter);
        let cmds = sent(&mut a);
        assert!(cmds.iter().any(|c| matches!(c, Command::Play { .. })), "{cmds:?}");
        assert!(cmds.iter().all(|c| !matches!(c, Command::Warm { .. })), "the user's choice is never preceded by a warm-up: {cmds:?}");
    }

    #[test]
    fn the_song_under_the_cursor_is_prefetched_first_when_idle_and_after_the_queue_when_playing() {
        let mut a = app(6);
        a.on_engine_event(Event::Ready { startup_ms: 1 });
        a.enable_highlight_prefetch();
        key(&mut a, KeyCode::Esc); // leave the search box (focused at start)
        key(&mut a, KeyCode::Char('5')); // songs view, cursor on song 000
        assert_eq!(a.view(), View::Songs);
        sent(&mut a);
        key(&mut a, KeyCode::Down);
        assert_eq!(sent(&mut a), vec![Command::Prefetch { catalog_ids: vec!["c1".into()], from: None, held: false }]);
        key(&mut a, KeyCode::Enter); // plays song 001; queue next: 002, 003
        a.on_engine_event(Event::Playing { catalog_id: "c1".into(), position: 0.0, duration: 200.0, first_audio_ms: Some(10) });
        sent(&mut a);
        key(&mut a, KeyCode::Down);
        key(&mut a, KeyCode::Down);
        key(&mut a, KeyCode::Down); // cursor on song 004
        let last = sent(&mut a).into_iter().filter(|c| matches!(c, Command::Prefetch { .. })).last();
        assert_eq!(last, Some(Command::Prefetch { catalog_ids: vec!["c2".into(), "c3".into(), "c4".into()], from: None, held: false }));
    }

    /// The cursor comes to rest on a song while the engine is still coming up (a launch warms it
    /// and the first keys follow at once): the engine drops the set then, so it is sent when the
    /// engine says it is ready, and Enter finds the song prepared.
    #[test]
    fn the_song_under_the_cursor_is_prefetched_when_the_engine_becomes_ready() {
        let mut a = app(6);
        a.enable_auto_warm();
        a.enable_highlight_prefetch();
        key(&mut a, KeyCode::Esc); // leave the search box (focused at start)
        key(&mut a, KeyCode::Char('5')); // songs view, cursor on song 000
        key(&mut a, KeyCode::Down); // song 001, before any Ready
        assert_eq!(a.view(), View::Songs);
        assert!(!a.engine_alive());
        let before = sent(&mut a);
        assert!(before.iter().all(|c| !matches!(c, Command::Prefetch { .. })), "a stopped engine is sent no prefetch: {before:?}");
        a.on_engine_event(Event::Ready { startup_ms: 1500 });
        assert!(a.engine_alive());
        assert_eq!(sent(&mut a), vec![Command::Prefetch { catalog_ids: vec!["c1".into()], from: None, held: false }]);
        // Told once: the same set is not sent again by the keys that follow, nor by a second Ready.
        a.on_engine_event(Event::Ready { startup_ms: 1500 });
        assert!(sent(&mut a).is_empty());
    }

    /// A fresh engine with nothing to prepare is sent nothing as it becomes ready.
    #[test]
    fn a_ready_engine_with_nothing_to_prepare_is_sent_no_prefetch() {
        let mut a = app(6);
        a.enable_auto_warm();
        sent(&mut a);
        a.on_engine_event(Event::Ready { startup_ms: 1500 });
        assert!(sent(&mut a).is_empty());
    }

    #[test]
    fn an_unplayable_song_under_the_cursor_is_not_prefetched() {
        let mut a = app_with(vec![song(0, true), song(1, false), song(2, true)]);
        a.on_engine_event(Event::Ready { startup_ms: 1 });
        a.enable_highlight_prefetch();
        key(&mut a, KeyCode::Esc);
        key(&mut a, KeyCode::Char('5'));
        assert_eq!(a.view(), View::Songs);
        sent(&mut a);
        key(&mut a, KeyCode::Down); // song 001: not playable
        assert!(sent(&mut a).iter().all(|c| match c {
            Command::Prefetch { catalog_ids, .. } => !catalog_ids.iter().any(|id| id == "c1"),
            _ => true,
        }));
    }

    /// A window names a plugin's mode as it attaches. Before the plugins have loaded the mode is
    /// waited for (and nothing warms: a start in a plugin's mode asks nothing of Apple Music).
    /// Once they have, a plugin that is not among them is not waited for, so the window warms the
    /// engine as any window does and nothing is kept for a plugin that never comes.
    #[test]
    fn a_window_naming_a_plugin_that_is_not_there_once_the_plugins_have_loaded_is_not_waited_for() {
        let mut a = app(3);
        a.set_headless();
        a.window_attached(Some("nope".into()));
        assert_eq!(a.open_wanted.as_deref(), Some("nope"), "the plugins have not loaded: it is waited for");
        assert!(sent(&mut a).iter().all(|c| !matches!(c, Command::Warm { .. })), "nothing warms while a mode is waited for");
        // The plugins load, and it is not among them.
        assert!(!a.open_wanted_plugin());
        assert_eq!(a.open_wanted, None);
        a.window_gone();
        a.window_attached(Some("nope".into()));
        assert_eq!(a.open_wanted, None, "not kept for a plugin that never comes");
        assert_eq!(sent(&mut a), vec![warm("c0")], "warmed as any window warms it");
    }

    /// A player of another build handed songs over, and a window attaches before they are taken
    /// in: nothing warms the engine with the library's first song. The warm-up that follows the
    /// hand-over uses the song handed over.
    #[test]
    fn a_window_attaching_before_a_hand_over_is_taken_in_warms_nothing_until_it_is() {
        use crate::control::HandedOver;
        use prestissimo_protocol::control::SongInfo;
        let mut a = app(5);
        a.set_headless();
        a.hold_warm_up_for_hand_over();
        a.window_attached(None);
        ch(&mut a, 'x');
        assert!(sent(&mut a).iter().all(|c| !matches!(c, Command::Warm { .. })), "held while a hand-over waits");
        let handed = HandedOver {
            songs: vec![SongInfo { catalog_id: Some("c4".into()), name: "Song 004".into(), duration_ms: 200_000, ..Default::default() }],
            current: Some(0),
            position: 0.0,
            playing: false,
            volume: 50,
            plugin: None,
            queue_kept: false,
            started: false,
        };
        a.take_handed_over(handed);
        a.enable_auto_warm();
        let warms: Vec<Command> = sent(&mut a).into_iter().filter(|c| matches!(c, Command::Warm { .. })).collect();
        assert_eq!(warms, vec![warm("c4")], "one warm-up, with the song handed over");
    }

    /// The demo's songs are generated: nothing warms the engine or prepares the song under the
    /// cursor for them, as before a window could attach to the player (the engine starts on Play).
    #[test]
    fn the_demos_songs_are_never_warmed_or_prefetched() {
        for (demo, warms) in [(false, true), (true, false)] {
            let mut a = app(5);
            if demo {
                a.set_demo();
            }
            a.window_attached(None);
            a.enable_auto_warm();
            let cmds = sent(&mut a);
            assert_eq!(cmds.contains(&warm("c0")), warms, "demo {demo}: {cmds:?}");
        }
        for (demo, prefetches) in [(false, true), (true, false)] {
            let mut a = app(5);
            if demo {
                a.set_demo();
            }
            a.on_engine_event(Event::Ready { startup_ms: 1 });
            key(&mut a, KeyCode::Esc);
            key(&mut a, KeyCode::Char('5')); // the songs view, cursor on song 000
            sent(&mut a);
            a.window_attached(None);
            let cmds = sent(&mut a);
            assert_eq!(cmds.iter().any(|c| matches!(c, Command::Prefetch { .. })), prefetches, "demo {demo}: {cmds:?}");
        }
    }

    // ---- remote control (handle_control) ----

    mod remote_control {
        use super::*;
        use prestissimo_protocol::control::{ControlRequest as Req, ControlResponse as Resp, SongInfo};

        fn info(i: usize, playable: bool) -> SongInfo {
            SongInfo {
                catalog_id: playable.then(|| format!("c{i}")),
                name: format!("Song {i:03}"),
                artist: format!("Artist {}", i % 3),
                album: format!("Album {}", i / 4),
                duration_ms: 200_000,
                rating: None,
            }
        }

        fn infos(range: std::ops::Range<usize>) -> Vec<SongInfo> {
            range.map(|i| info(i, true)).collect()
        }

        fn err(message: &str) -> Resp {
            Resp::Error { message: message.into() }
        }

        fn queue_ids(a: &TestApp) -> Vec<String> {
            a.queue().entries().iter().map(|e| e.song.catalog_id.clone().unwrap()).collect()
        }

        #[test]
        fn play_replaces_the_queue_with_the_list_and_starts_songs_start_like_enter() {
            let mut a = app(5);
            a.set_status("an old message");
            let list: Vec<SongInfo> = (10..16).map(|i| info(i, i != 12)).collect();
            assert_eq!(a.handle_control(Req::Play { songs: list.clone(), start: 1 }), Resp::Ok);
            assert_eq!(cur(&a), "c11");
            assert_eq!(queue_ids(&a), ["c10", "c11", "c13", "c14", "c15"], "the whole list, unplayable songs left out");
            assert_eq!(a.queue().pos(), Some(1), "songs[start] is current");
            assert_eq!(sent(&mut a), vec![play("c11"), prefetch(&["c13", "c14"])]);
            assert_eq!(a.player().state, PlayState::Loading);
            assert_eq!(a.player().duration, 200.0);
            assert_eq!(a.status(), None, "a command clears the status line, as a key does");
            let np = a.now_playing().unwrap();
            assert_eq!((np.song.name.as_str(), np.song.artist.as_str(), np.state.as_str()), ("Song 011", "Artist 2", "loading"));

            // Starting on an unplayable song plays the next playable one.
            assert_eq!(a.handle_control(Req::Play { songs: list.clone(), start: 2 }), Resp::Ok);
            assert_eq!(cur(&a), "c13");
            assert_eq!(queue_ids(&a), ["c10", "c11", "c13", "c14", "c15"]);
            assert_eq!(a.queue().pos(), Some(2));
            sent(&mut a);

            assert_eq!(a.handle_control(Req::Play { songs: Vec::new(), start: 0 }), err("no playable songs"));
            assert_eq!(a.handle_control(Req::Play { songs: list.clone(), start: 6 }), err("start 6 is past the end of the list (6 songs)"));
            let none = vec![info(1, false), SongInfo { catalog_id: Some(" ".into()), ..info(2, true) }];
            assert_eq!(a.handle_control(Req::Play { songs: none, start: 0 }), err("no playable songs"));
            let only_before = vec![info(1, true), info(2, false)];
            assert_eq!(a.handle_control(Req::Play { songs: only_before, start: 1 }), err("no playable song from start 1 on"));
            assert!(sent(&mut a).is_empty(), "a refused Play sends nothing");
            assert_eq!(cur(&a), "c13", "and leaves the queue alone");
        }

        #[test]
        fn previous_after_play_with_a_later_start_goes_back_into_the_list() {
            let mut a = app(3);
            assert_eq!(a.handle_control(Req::Play { songs: infos(20..25), start: 3 }), Resp::Ok);
            assert_eq!(cur(&a), "c23");
            assert_eq!(sent(&mut a), vec![play("c23"), prefetch(&["c24"])]);
            match a.handle_control(Req::Queue { limit: 10 }) {
                Resp::Queue { current: Some(0), songs } => assert_eq!(songs.len(), 2, "from the current song on: c23, c24"),
                other => panic!("{other:?}"),
            }
            assert_eq!(a.handle_control(Req::Previous), Resp::Ok);
            assert_eq!(cur(&a), "c22");
            assert_eq!(sent(&mut a)[0], play("c22"));
            assert_eq!(a.handle_control(Req::Previous), Resp::Ok);
            assert_eq!(a.handle_control(Req::Previous), Resp::Ok);
            assert_eq!(cur(&a), "c20", "back to the first song given");
        }

        #[test]
        fn play_with_shuffle_on_plays_songs_start_and_keeps_the_list_order_for_shuffle_off() {
            let mut a = app(3);
            unfocus(&mut a);
            ch(&mut a, 's');
            assert!(a.queue().shuffle());
            sent(&mut a);
            assert_eq!(a.handle_control(Req::Play { songs: infos(30..40), start: 4 }), Resp::Ok);
            assert_eq!(cur(&a), "c34");
            assert_eq!(a.queue().pos(), Some(0), "the playing song leads, as the shuffle key makes it");
            let mut ids = queue_ids(&a);
            assert_ne!(ids[1..], ["c30", "c31", "c32", "c33", "c35", "c36", "c37", "c38", "c39"], "the rest is shuffled");
            ids.sort();
            assert_eq!(ids, (30..40).map(|i| format!("c{i}")).collect::<Vec<_>>(), "every song given is queued");
            assert_eq!(sent(&mut a)[0], play("c34"));
            ch(&mut a, 's');
            assert!(!a.queue().shuffle());
            assert_eq!(queue_ids(&a), (30..40).map(|i| format!("c{i}")).collect::<Vec<_>>(), "shuffle off: the list's order");
            assert_eq!(cur(&a), "c34");
            assert_eq!(a.queue().pos(), Some(4));
        }

        #[test]
        fn play_finishes_a_pending_long_list_first_so_none_of_it_leaks_into_the_new_queue() {
            let mut a = app(2_000);
            play_songs_from(&mut a, 0);
            assert!(a.has_deferred(), "the rest of the library is queued after the frame");
            assert_eq!(a.handle_control(Req::Play { songs: infos(5_000..5_003), start: 0 }), Resp::Ok);
            assert!(!a.has_deferred());
            assert_eq!(queue_ids(&a), ["c5000", "c5001", "c5002"]);
        }

        #[test]
        fn enqueue_adds_next_or_at_the_end_and_prefetches() {
            let mut a = app(10);
            play_songs_from(&mut a, 8); // queue: c8, c9
            sent(&mut a);
            assert_eq!(a.handle_control(Req::Enqueue { songs: vec![info(20, true), info(21, false)], next: false }), Resp::Ok);
            assert_eq!(queue_ids(&a), ["c8", "c9", "c20"]);
            assert_eq!(a.status(), Some("Added to the queue: \"Song 020\""));
            assert_eq!(sent(&mut a), vec![prefetch(&["c9", "c20"])]);
            assert_eq!(a.handle_control(Req::Enqueue { songs: infos(30..32), next: true }), Resp::Ok);
            assert_eq!(queue_ids(&a), ["c8", "c30", "c31", "c9", "c20"]);
            assert_eq!(a.status(), Some("Playing next: 2 songs"));
            assert_eq!(sent(&mut a), vec![prefetch(&["c30", "c31"])]);
            assert_eq!(cur(&a), "c8", "the playing song stays");
            assert_eq!(a.handle_control(Req::Enqueue { songs: vec![info(40, false)], next: true }), err("no playable songs"));
            assert_eq!(a.handle_control(Req::Enqueue { songs: Vec::new(), next: false }), err("no playable songs"));
            assert_eq!(a.queue().len(), 5);
        }

        #[test]
        fn songs_queued_on_an_empty_queue_wait_until_resume_plays_the_first() {
            let mut a = app(3);
            assert_eq!(a.handle_control(Req::Enqueue { songs: infos(40..42), next: false }), Resp::Ok);
            assert_eq!(a.player().state, PlayState::Stopped);
            assert!(a.now_playing().is_none());
            assert!(sent(&mut a).is_empty(), "queueing alone plays nothing");
            assert_eq!(a.handle_control(Req::Resume), Resp::Ok);
            assert_eq!(cur(&a), "c40");
            assert_eq!(sent(&mut a)[0], play("c40"));
        }

        #[test]
        fn pause_resume_and_toggle_act_like_space() {
            let mut a = app(3);
            assert_eq!(a.handle_control(Req::Pause), err("nothing playing"));
            assert_eq!(a.handle_control(Req::Resume), err("the queue is empty"));
            assert_eq!(a.handle_control(Req::TogglePause), err("the queue is empty"));
            assert_eq!(a.status(), None, "errors go to the caller, not the status line");
            play_songs_from(&mut a, 0);
            playing(&mut a, "c0", 10.0);
            sent(&mut a);
            assert_eq!(a.handle_control(Req::Resume), Resp::Ok);
            assert!(sent(&mut a).is_empty(), "resuming what plays is a no-op");
            assert_eq!(a.handle_control(Req::Pause), Resp::Ok);
            assert_eq!(a.player().state, PlayState::Paused);
            assert_eq!(a.handle_control(Req::Pause), Resp::Ok);
            assert_eq!(sent(&mut a), vec![Command::Pause], "pausing twice pauses once");
            assert_eq!(a.handle_control(Req::Resume), Resp::Ok);
            assert_eq!(a.player().state, PlayState::Playing);
            assert_eq!(a.handle_control(Req::TogglePause), Resp::Ok);
            assert_eq!(a.handle_control(Req::TogglePause), Resp::Ok);
            assert_eq!(sent(&mut a), vec![Command::Resume, Command::Pause, Command::Resume]);
            // Pausing a song still loading stops the load, as space does.
            assert_eq!(a.handle_control(Req::Next), Resp::Ok);
            sent(&mut a);
            assert_eq!(a.handle_control(Req::Pause), Resp::Ok);
            assert_eq!(sent(&mut a), vec![Command::Stop]);
            assert_eq!(a.player().state, PlayState::Paused);
        }

        #[test]
        fn next_and_previous_move_through_the_queue_and_say_why_they_cannot() {
            let mut a = app(3);
            assert_eq!(a.handle_control(Req::Next), err("the queue is empty"));
            assert_eq!(a.handle_control(Req::Previous), err("nothing playing"));
            play_songs_from(&mut a, 0);
            playing(&mut a, "c0", 0.0);
            sent(&mut a);
            assert_eq!(a.handle_control(Req::Next), Resp::Ok);
            assert_eq!(cur(&a), "c1");
            assert_eq!(sent(&mut a), vec![play("c1"), prefetch(&["c2"])]);
            assert_eq!(a.handle_control(Req::Next), Resp::Ok);
            assert_eq!(a.handle_control(Req::Next), err("end of the queue"));
            assert_eq!(cur(&a), "c2");
            sent(&mut a);
            assert_eq!(a.handle_control(Req::Previous), Resp::Ok);
            assert_eq!(cur(&a), "c1");
            assert_eq!(sent(&mut a)[0], play("c1"));
            // Late in a song, previous restarts it.
            playing(&mut a, "c1", 0.0);
            a.on_engine_event(Event::Position { catalog_id: "c1".into(), position: 42.0, duration: 200.0 });
            sent(&mut a);
            assert_eq!(a.handle_control(Req::Previous), Resp::Ok);
            assert_eq!(cur(&a), "c1");
            assert_eq!(sent(&mut a), vec![Command::Seek { position: 0.0 }]);
        }

        #[test]
        fn seek_is_absolute_and_clamped_and_set_volume_is_checked() {
            let mut a = app(3);
            assert_eq!(a.handle_control(Req::Seek { seconds: 10.0 }), err("nothing playing"));
            play_songs_from(&mut a, 0);
            assert_eq!(a.handle_control(Req::Seek { seconds: 10.0 }), err("the song is still loading"));
            playing(&mut a, "c0", 0.0);
            sent(&mut a);
            assert_eq!(a.handle_control(Req::Seek { seconds: 42.5 }), Resp::Ok);
            assert_eq!(a.player().shown, 42.5);
            assert_eq!(a.handle_control(Req::Seek { seconds: 1e9 }), Resp::Ok);
            assert_eq!(a.handle_control(Req::Seek { seconds: -5.0 }), Resp::Ok);
            for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                assert_eq!(a.handle_control(Req::Seek { seconds: bad }), err("seconds must be a number"));
            }
            assert_eq!(
                sent(&mut a),
                vec![Command::Seek { position: 42.5 }, Command::Seek { position: 200.0 }, Command::Seek { position: 0.0 }]
            );

            assert_eq!(a.handle_control(Req::SetVolume { percent: 30 }), Resp::Ok);
            assert_eq!(a.handle_control(Req::SetVolume { percent: 30 }), Resp::Ok);
            assert_eq!(a.handle_control(Req::SetVolume { percent: 101 }), err("volume must be 0 to 100 percent"));
            assert_eq!(a.handle_control(Req::SetVolume { percent: 0 }), Resp::Ok);
            assert_eq!(sent(&mut a), vec![Command::SetVolume { volume: 0.3 }, Command::SetVolume { volume: 0.0 }]);
            assert_eq!(a.volume_percent(), 0);
            assert_eq!(a.now_playing().unwrap().volume_percent, 0);
        }

        #[test]
        fn now_playing_and_queue_report_without_touching_anything() {
            let mut a = app(10);
            assert_eq!(a.handle_control(Req::NowPlaying), Resp::NowPlaying { now: None, build: None });
            assert_eq!(a.handle_control(Req::Queue { limit: 10 }), Resp::Queue { current: None, songs: Vec::new() });
            play_songs_from(&mut a, 2);
            a.handle_control(Req::Next);
            a.set_status("keep me");
            sent(&mut a);
            match a.handle_control(Req::NowPlaying) {
                Resp::NowPlaying { now: Some(np), .. } => {
                    assert_eq!(np.song.catalog_id.as_deref(), Some("c3"));
                    assert_eq!(np.state, "loading");
                }
                other => panic!("{other:?}"),
            }
            match a.handle_control(Req::Queue { limit: 3 }) {
                Resp::Queue { current: Some(0), songs } => {
                    let ids: Vec<_> = songs.iter().map(|s| s.catalog_id.clone().unwrap()).collect();
                    assert_eq!(ids, ["c3", "c4", "c5"]);
                    assert_eq!(songs[0].name, "Song 003");
                    assert_eq!(songs[0].duration_ms, 200_000);
                }
                other => panic!("{other:?}"),
            }
            assert_eq!(a.handle_control(Req::Queue { limit: 0 }), Resp::Queue { current: None, songs: Vec::new() });
            match a.handle_control(Req::Queue { limit: 100 }) {
                Resp::Queue { songs, .. } => assert_eq!(songs.len(), 7, "c3 to c9"),
                other => panic!("{other:?}"),
            }
            assert!(sent(&mut a).is_empty());
            assert_eq!(a.status(), Some("keep me"), "queries leave the status line alone");
        }

        #[test]
        fn an_engine_that_cannot_start_makes_the_command_an_error() {
            let mut a = app(3);
            a.engine_mut().fail_with = Some("no engine here".into());
            assert_eq!(a.handle_control(Req::Play { songs: infos(0..2), start: 0 }), err("Engine: no engine here"));
            assert_eq!(a.player().state, PlayState::Stopped);
            a.engine_mut().fail_with = None;
            assert_eq!(a.handle_control(Req::Resume), Resp::Ok);
            assert_eq!(a.player().state, PlayState::Loading);
        }

        #[test]
        fn the_largest_plausible_requests_stay_within_budget() {
            let mut a = app(10);
            // A whole 50,000-song library played from the top, a 10,000-song playlist queued at
            // the end, and a thousand status polls.
            let all = infos(0..50_000);
            let more = infos(50_000..60_000);
            let t = Instant::now();
            assert_eq!(a.handle_control(Req::Play { songs: all, start: 0 }), Resp::Ok);
            let play_took = t.elapsed();
            let t = Instant::now();
            assert_eq!(a.handle_control(Req::Enqueue { songs: more, next: false }), Resp::Ok);
            for _ in 0..1_000 {
                assert!(matches!(a.handle_control(Req::NowPlaying), Resp::NowPlaying { now: Some(_), .. }));
            }
            match a.handle_control(Req::Queue { limit: 500 }) {
                Resp::Queue { songs, .. } => assert_eq!(songs.len(), 500),
                other => panic!("{other:?}"),
            }
            let rest_took = t.elapsed();
            assert_eq!(a.queue().len(), 60_000);
            eprintln!("Play of 50,000 songs: {play_took:?}; 10,000 queued, 1,000 polls and a 500-song queue: {rest_took:?}");
            assert!(play_took < Duration::from_millis(150), "a 50,000-song Play took {play_took:?}");
            assert!(rest_took < Duration::from_millis(150), "the rest took {rest_took:?}");
        }
    }

    // ---- media keys and the Windows media overlay ----

    use crate::inbox::MediaKey as Mk;

    fn media(app: &mut TestApp, k: Mk) {
        app.handle_media_key(k);
        app.prepare();
    }

    /// `a` got a key and `b` the matching media key, after the same history: both must have sent
    /// the same commands and ended up in the same place. Returns the commands.
    fn same_as_key(a: &mut TestApp, b: &mut TestApp, step: &str) -> Vec<Command> {
        let cmds = sent(a);
        assert_eq!(cmds, sent(b), "{step}: commands");
        assert_eq!(a.player().state, b.player().state, "{step}: state");
        assert_eq!(a.player().shown, b.player().shown, "{step}: position");
        assert_eq!(a.player().hold, b.player().hold, "{step}: hold");
        assert_eq!(cur(a), cur(b), "{step}: current song");
        assert_eq!(a.queue().pos(), b.queue().pos(), "{step}: queue position");
        assert_eq!(a.queue().len(), b.queue().len(), "{step}: queue length");
        assert_eq!(a.status(), b.status(), "{step}: status");
        cmds
    }

    /// The same engine event for both apps.
    fn both(a: &mut TestApp, b: &mut TestApp, ev: Event) {
        let step = format!("{ev:?}");
        a.on_engine_event(ev.clone());
        b.on_engine_event(ev);
        same_as_key(a, b, &step);
    }

    fn space_and_play_pause(a: &mut TestApp, b: &mut TestApp, step: &str) -> Vec<Command> {
        ch(a, ' ');
        media(b, Mk::PlayPause);
        same_as_key(a, b, step)
    }

    #[test]
    fn media_play_pause_toggles_exactly_like_space() {
        let (mut a, mut b) = (app(3), app(3));
        unfocus(&mut a);
        unfocus(&mut b);
        let cmds = space_and_play_pause(&mut a, &mut b, "nothing queued");
        assert!(cmds.is_empty());
        assert!(b.status().unwrap().contains("queue is empty"), "{:?}", b.status());

        play_songs_from(&mut a, 0);
        play_songs_from(&mut b, 0);
        same_as_key(&mut a, &mut b, "enter");
        assert_eq!(b.player().state, PlayState::Loading);
        let cmds = space_and_play_pause(&mut a, &mut b, "while loading");
        assert_eq!(cmds, vec![Command::Stop], "the load is stopped, not paused");
        assert_eq!(b.player().state, PlayState::Paused);
        let cmds = space_and_play_pause(&mut a, &mut b, "paused before it started");
        assert_eq!(cmds, vec![play("c0")]);

        both(&mut a, &mut b, Event::Playing { catalog_id: "c0".into(), position: 0.0, duration: 200.0, first_audio_ms: None });
        both(&mut a, &mut b, Event::Position { catalog_id: "c0".into(), position: 12.5, duration: 200.0 });
        assert_eq!(space_and_play_pause(&mut a, &mut b, "playing"), vec![Command::Pause]);
        assert_eq!(space_and_play_pause(&mut a, &mut b, "paused"), vec![Command::Resume]);
        assert_eq!(b.player().state, PlayState::Playing);

        // Paused, then the engine idles out: it plays again from where it was.
        assert_eq!(space_and_play_pause(&mut a, &mut b, "pause again"), vec![Command::Pause]);
        both(&mut a, &mut b, Event::Paused { catalog_id: "c0".into(), position: 12.5 });
        both(&mut a, &mut b, Event::Exiting { reason: "idle".into() });
        let cmds = space_and_play_pause(&mut a, &mut b, "paused on a stopped engine");
        assert_eq!(cmds, vec![Command::Play { catalog_id: "c0".into(), position: Some(12.5) }, prefetch(&["c1", "c2"])]);

        // Played to the end of the queue: Stopped, with the last song still current.
        for id in ["c0", "c1", "c2"] {
            both(&mut a, &mut b, Event::Playing { catalog_id: id.into(), position: 0.0, duration: 200.0, first_audio_ms: None });
            both(&mut a, &mut b, Event::Ended { catalog_id: id.into() });
        }
        assert_eq!(b.player().state, PlayState::Stopped);
        assert_eq!(cur(&b), "c2");
        let cmds = space_and_play_pause(&mut a, &mut b, "stopped with a current song");
        assert_eq!(cmds.first(), Some(&play("c2")), "it plays the current song: {cmds:?}");
        assert_eq!(b.player().state, PlayState::Loading);
    }

    #[test]
    fn media_play_and_pause_never_do_each_others_job() {
        let mut a = app(3);
        unfocus(&mut a);
        media(&mut a, Mk::Pause);
        assert!(sent(&mut a).is_empty());
        assert_eq!(a.status(), None, "nothing to pause, nothing to say");
        media(&mut a, Mk::Play);
        assert!(sent(&mut a).is_empty());
        assert!(a.status().unwrap().contains("queue is empty"));

        play_songs_from(&mut a, 0);
        sent(&mut a);
        media(&mut a, Mk::Play);
        assert!(sent(&mut a).is_empty(), "already starting");
        assert_eq!(a.player().state, PlayState::Loading);
        media(&mut a, Mk::Pause);
        assert_eq!(sent(&mut a), vec![Command::Stop], "a loading song is stopped, as Space does");
        assert_eq!(a.player().state, PlayState::Paused);
        media(&mut a, Mk::Pause);
        assert!(sent(&mut a).is_empty(), "Pause never resumes");
        media(&mut a, Mk::Play);
        assert_eq!(sent(&mut a), vec![play("c0")]);
        playing(&mut a, "c0", 0.0);
        media(&mut a, Mk::Play);
        assert!(sent(&mut a).is_empty(), "Play never pauses");
        assert_eq!(a.player().state, PlayState::Playing);
        media(&mut a, Mk::Pause);
        assert_eq!(sent(&mut a), vec![Command::Pause]);
        assert_eq!(a.player().state, PlayState::Paused);
        media(&mut a, Mk::Pause);
        assert!(sent(&mut a).is_empty());
        assert_eq!(a.player().state, PlayState::Paused);
        media(&mut a, Mk::Play);
        assert_eq!(sent(&mut a), vec![Command::Resume]);
        assert_eq!(a.player().state, PlayState::Playing);
    }

    #[test]
    fn media_stop_stops_keeps_the_queue_and_ignores_stale_reports() {
        let mut a = app(3);
        media(&mut a, Mk::Stop);
        assert!(sent(&mut a).is_empty(), "nothing to stop");

        play_songs_from(&mut a, 0);
        playing(&mut a, "c0", 0.0);
        a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 30.0, duration: 200.0 });
        sent(&mut a);
        media(&mut a, Mk::Stop);
        assert_eq!(sent(&mut a), vec![Command::Stop]);
        assert_eq!(a.player().state, PlayState::Stopped);
        assert_eq!(a.player().shown, 0.0);
        assert!(!a.wants_tick(), "no 4 Hz timer once stopped");
        assert_eq!((cur(&a), a.queue().len()), ("c0".to_string(), 3), "the queue stays");
        assert_eq!(a.now_playing().unwrap().state, "stopped");

        // Reports the engine sent before it took the Stop are stale: no advance, no comeback.
        a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 30.25, duration: 200.0 });
        a.on_engine_event(Event::Ended { catalog_id: "c0".into() });
        playing(&mut a, "c0", 30.5);
        assert!(sent(&mut a).is_empty());
        assert_eq!(cur(&a), "c0");
        assert_eq!(a.player().state, PlayState::Stopped);
        assert_eq!(a.player().shown, 0.0);
        media(&mut a, Mk::Stop);
        assert!(sent(&mut a).is_empty(), "already stopped");

        // Play starts the current song again from the start (the next songs did not change).
        media(&mut a, Mk::PlayPause);
        assert_eq!(sent(&mut a), vec![play("c0")]);
        assert_eq!(a.player().state, PlayState::Loading);
        media(&mut a, Mk::Stop);
        assert_eq!(sent(&mut a), vec![Command::Stop], "a load is stopped too");
        assert_eq!(a.player().state, PlayState::Stopped);
        media(&mut a, Mk::Play);
        assert_eq!(sent(&mut a), vec![play("c0")]);

        // Paused on an engine that idled out: stopping just forgets the position.
        playing(&mut a, "c0", 0.0);
        a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 40.0, duration: 200.0 });
        media(&mut a, Mk::Pause);
        a.on_engine_event(Event::Exiting { reason: "idle".into() });
        sent(&mut a);
        media(&mut a, Mk::Stop);
        assert_eq!(a.player().state, PlayState::Stopped);
        sent(&mut a);
        media(&mut a, Mk::Play);
        assert_eq!(sent(&mut a), vec![play("c0"), prefetch(&["c1", "c2"])], "from the start, on a fresh engine");

        // An engine that cannot take the Stop leaves playback as it was, and says so.
        playing(&mut a, "c0", 1.0);
        a.engine_mut().fail_with = Some("pipe closed".into());
        media(&mut a, Mk::Stop);
        assert_eq!(a.player().state, PlayState::Playing);
        assert!(a.status().unwrap().contains("pipe closed"), "{:?}", a.status());
    }

    #[test]
    fn media_next_and_previous_do_exactly_what_n_and_p_do() {
        let (mut a, mut b) = (app(4), app(4));
        unfocus(&mut a);
        unfocus(&mut b);
        let step = |a: &mut TestApp, b: &mut TestApp, c: char, what: &str| {
            ch(a, c);
            media(b, if c == 'n' { Mk::Next } else { Mk::Previous });
            same_as_key(a, b, what)
        };
        assert!(step(&mut a, &mut b, 'n', "next, nothing queued").is_empty());
        assert!(step(&mut a, &mut b, 'p', "previous, nothing queued").is_empty());

        play_songs_from(&mut a, 0);
        play_songs_from(&mut b, 0);
        same_as_key(&mut a, &mut b, "enter");
        assert_eq!(step(&mut a, &mut b, 'n', "next")[0], play("c1"));
        both(&mut a, &mut b, Event::Playing { catalog_id: "c1".into(), position: 0.0, duration: 200.0, first_audio_ms: None });
        both(&mut a, &mut b, Event::Position { catalog_id: "c1".into(), position: 10.0, duration: 200.0 });
        assert_eq!(step(&mut a, &mut b, 'p', "previous past 3 s"), vec![Command::Seek { position: 0.0 }]);
        assert_eq!(step(&mut a, &mut b, 'p', "previous at the start")[0], play("c0"));
        assert_eq!(cur(&b), "c0");
        for i in 1..4 {
            assert_eq!(step(&mut a, &mut b, 'n', "next again")[0], play(&format!("c{i}")));
        }
        assert!(step(&mut a, &mut b, 'n', "next at the end").is_empty());
        assert_eq!(b.status(), Some("End of the queue"));

        // Stopped at the end of the queue: previous plays the song before.
        both(&mut a, &mut b, Event::Playing { catalog_id: "c3".into(), position: 0.0, duration: 200.0, first_audio_ms: None });
        both(&mut a, &mut b, Event::Ended { catalog_id: "c3".into() });
        assert_eq!(b.player().state, PlayState::Stopped);
        assert_eq!(step(&mut a, &mut b, 'p', "previous while stopped")[0], play("c2"));
    }

    #[test]
    fn a_media_key_storm_on_a_50000_song_queue_stays_fast() {
        // Largest plausible input: the whole 50,000-song library queued from the songs list
        // (the rest of it queued by the first key), then 10,000 presses as fast as a held key
        // or a scripted headset can send them.
        let mut a = app(50_000);
        play_songs_from(&mut a, 0);
        assert!(a.has_deferred(), "the rest of the library is queued once the frame is up");
        let t = Instant::now();
        media(&mut a, Mk::Next);
        assert_eq!(a.queue().len(), 50_000, "a media key finishes the deferred queue first");
        for _ in 1..5_000 {
            media(&mut a, Mk::Next);
        }
        for _ in 0..2_500 {
            media(&mut a, Mk::Previous);
        }
        for _ in 0..2_500 {
            media(&mut a, Mk::PlayPause);
        }
        let took = t.elapsed();
        assert_eq!(a.queue().pos(), Some(2_500));
        let id = cur(&a);
        let last_play = a.engine().sent.iter().rev().find(|c| matches!(c, Command::Play { .. }));
        assert_eq!(last_play, Some(&play(&id)), "the last Play is for the current song");
        assert!(took < Duration::from_millis(500), "10,000 media keys took {took:?}");
    }

    // The search view's own tests (the catalogue search, its sections, albums in search, the
    // browse categories) are in search_tests.rs.

    // ---- engine failures: fatal errors and hung engines ----

    mod engine_failures {
        use super::*;
        use crate::engine::{HUNG, POSITION_LIMIT};

        const REFUSED: &str = prestissimo_protocol::SIGN_IN_REFUSED;

        /// A player started at sign-in holds Apple's sign-in window back when its engine finds the
        /// sign-in refused (its warm-up, with nobody there): the status line says to play something
        /// to sign in. A play lets the window open again, and so does a window that shows Apple
        /// Music's mode.
        #[test]
        fn a_player_started_at_sign_in_opens_no_sign_in_window_for_its_warm_up() {
            use std::cell::Cell;
            use std::rc::Rc;
            for lets_go in ["a play", "a window"] {
                let opened = Rc::new(Cell::new(0));
                let mut a = live_app(10);
                {
                    let opened = opened.clone();
                    a.set_sign_in(move || opened.set(opened.get() + 1));
                }
                a.hold_sign_in_window();
                a.on_engine_event(fatal(REFUSED));
                a.on_engine_event(Event::Exiting { reason: "Apple Music refused the sign-in token (HTTP 403)".into() });
                assert_eq!(opened.get(), 0, "no window opens by itself: {lets_go}");
                assert!(!a.sign_in_open());
                assert!(a.problem().is_some_and(|p| p.contains("play something to sign in")), "{lets_go}");
                if lets_go == "a play" {
                    play_songs_from(&mut a, 0);
                } else {
                    a.window_attached(None);
                }
                a.on_engine_event(fatal(REFUSED));
                assert_eq!(opened.get(), 1, "{lets_go} lets it open");
            }
        }

        #[test]
        fn not_signed_in_opens_apples_window_once_and_a_sign_in_plays_the_song_on() {
            use std::cell::Cell;
            use std::rc::Rc;
            let opened = Rc::new(Cell::new(0));
            let mut a = live_app(10);
            {
                let opened = opened.clone();
                a.set_sign_in(move || opened.set(opened.get() + 1));
            }
            play_songs_from(&mut a, 0);
            sent(&mut a);
            a.on_engine_event(Event::Loading { catalog_id: "c0".into() });
            a.on_engine_event(fatal(REFUSED));
            // The engine always exits after a fatal error.
            a.on_engine_event(Event::Exiting { reason: "Apple Music refused the sign-in token (HTTP 401)".into() });
            assert_eq!(opened.get(), 1, "the window opens by itself");
            assert!(a.sign_in_open());
            assert!(a.problem().unwrap().contains("sign-in window is open"));
            // The warm-up or a second failure while it is open does not open another.
            a.on_engine_event(fatal(prestissimo_protocol::SIGN_IN_MISSING));
            assert_eq!(opened.get(), 1);
            let _ = sent(&mut a);
            // Signed in: the song that stopped for it plays on.
            a.sign_in_finished(crate::signin::Finished::SignedIn);
            assert!(!a.sign_in_open());
            assert_eq!(a.status(), Some("Signed in to Apple Music."));
            assert_eq!(a.problem(), None, "signing in resolves the problem");
            assert!(sent(&mut a).iter().any(|c| matches!(c, Command::Play { .. })), "the song plays on");
        }

        #[test]
        fn a_closed_sign_in_window_opens_again_only_on_the_users_next_play() {
            use std::cell::Cell;
            use std::rc::Rc;
            let opened = Rc::new(Cell::new(0));
            let mut a = live_app(10);
            {
                let opened = opened.clone();
                a.set_sign_in(move || opened.set(opened.get() + 1));
            }
            a.on_engine_event(fatal(prestissimo_protocol::SIGN_IN_MISSING));
            assert_eq!(opened.get(), 1);
            a.sign_in_finished(crate::signin::Finished::Declined);
            assert!(a.problem().unwrap().contains("play something to sign in"));
            // Another refusal (a background warm-up, say) stays quiet.
            a.on_engine_event(fatal(REFUSED));
            assert_eq!(opened.get(), 1, "no window storm after a decline");
            // The user plays: the next refusal opens it again.
            play_songs_from(&mut a, 0);
            a.on_engine_event(fatal(REFUSED));
            assert_eq!(opened.get(), 2);
        }

        #[test]
        fn other_fatal_errors_never_open_the_sign_in_window() {
            use std::cell::Cell;
            use std::rc::Rc;
            let opened = Rc::new(Cell::new(0));
            let mut a = live_app(10);
            {
                let opened = opened.clone();
                a.set_sign_in(move || opened.set(opened.get() + 1));
            }
            a.on_engine_event(fatal("PlayReady is not available on this PC"));
            assert_eq!(opened.get(), 0);
            assert_eq!(a.problem(), Some("PlayReady is not available on this PC"));
        }

        fn fatal(message: &str) -> Event {
            Event::Error { catalog_id: None, message: message.into(), fatal: true }
        }

        #[test]
        fn a_fatal_error_is_a_lasting_problem_that_background_messages_show_over_and_keys_never_clear() {
            let (n, inbox) = crate::inbox::inbox();
            let mut a = live_app(10);
            a.set_inbox(inbox);
            a.on_engine_event(fatal(REFUSED));
            assert_eq!(a.problem(), Some(REFUSED));
            // A background message is a passing one: it shows over the problem until the next key.
            n.send(crate::Update::LibraryChanged("Library up to date".into()));
            a.poll_inbox();
            assert_eq!(a.status(), Some("Library up to date"));
            assert_eq!(a.problem(), Some(REFUSED), "the problem is still there under it");
            // Ordinary keys never clear the problem.
            for c in ['j', '1', 'a'] {
                ch(&mut a, c);
                assert_eq!(a.status(), None);
                assert_eq!(a.problem(), Some(REFUSED), "after {c}");
            }
        }

        /// An app as `main` runs it: warming the engine and prefetching the song under the
        /// cursor, with the engine up.
        fn live_app(n: usize) -> TestApp {
            let mut a = app(n);
            a.enable_auto_warm();
            a.on_engine_event(Event::Ready { startup_ms: 1 });
            a.enable_highlight_prefetch();
            sent(&mut a);
            a
        }

        /// What an app sends by itself while the user does nothing but look around: views,
        /// cursor moves, ticks, a search, and long after the warm-up pause.
        fn look_around(a: &mut TestApp) -> Vec<Command> {
            let mut out = Vec::new();
            for _ in 0..3 {
                a.last_warm = None; // as if WARM_RETRY had passed
                unfocus(a);
                for code in [KeyCode::Char('5'), KeyCode::Char('j'), KeyCode::Char('j'), KeyCode::Char('6'), KeyCode::Char('8'), KeyCode::Char('5'), KeyCode::Char('k')] {
                    key(a, code);
                }
                a.on_tick(Instant::now() + Duration::from_secs(60));
                key(a, KeyCode::Char('/'));
                typed(a, "song");
                out.extend(sent(a));
            }
            out
        }

        #[test]
        fn a_refused_token_stops_the_load_and_nothing_is_sent_until_the_user_plays() {
            let mut a = live_app(5);
            play_songs_from(&mut a, 0);
            sent(&mut a);
            a.on_engine_event(Event::Loading { catalog_id: "c0".into() });
            a.on_engine_event(fatal(REFUSED));
            assert_eq!(a.problem(), Some(REFUSED));
            assert_eq!(a.player().state, PlayState::Paused, "playback stops");
            assert_eq!(a.player().shown, 0.0);
            // The engine exits right after: no restart, though the song was loading.
            a.on_engine_event(Event::Exiting { reason: "Apple Music refused the sign-in token (HTTP 401)".into() });
            assert!(sent(&mut a).is_empty(), "a refused token must not restart the engine");
            assert!(!a.engine_alive());
            assert_eq!(a.problem(), Some(REFUSED), "the message stays until the user acts");
            // Stale reports about the song change nothing either (no advance on an Ended).
            a.on_engine_event(Event::Ended { catalog_id: "c0".into() });
            a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 3.0, duration: 200.0 });
            assert_eq!(cur(&a), "c0");
            assert_eq!(a.player().state, PlayState::Paused);
            assert_eq!(a.problem(), Some(REFUSED));
            assert!(sent(&mut a).is_empty());

            // No warm-up, no prefetch of the song under the cursor, whatever the user looks at.
            assert_eq!(look_around(&mut a), Vec::<Command>::new());

            // The user plays: that Play goes out (a fresh engine reads the token again), and the
            // app may act on its own again afterwards.
            unfocus(&mut a);
            ch(&mut a, '9');
            key(&mut a, KeyCode::Char('g'));
            sent(&mut a);
            ch(&mut a, ' ');
            let cmds = sent(&mut a);
            assert_eq!(cmds.first(), Some(&play("c0")), "{cmds:?}");
            assert_eq!(a.player().state, PlayState::Loading);
            // The app acts on its own again: an engine lost while loading is restarted.
            a.on_engine_event(Event::Exiting { reason: "crash".into() });
            assert_eq!(sent(&mut a).first(), Some(&play("c0")), "automatic restarts work again after the user's Play");
        }

        #[test]
        fn a_fatal_error_while_playing_stops_there_and_space_plays_on_from_there() {
            let mut a = live_app(5);
            play_songs_from(&mut a, 0);
            playing(&mut a, "c0", 40.0);
            a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: 42.0, duration: 200.0 });
            sent(&mut a);
            // Found out on another song's preparation: it still stops everything.
            a.on_engine_event(Event::Error { catalog_id: Some("c2".into()), message: REFUSED.into(), fatal: true });
            a.on_engine_event(Event::Exiting { reason: "Apple Music refused the sign-in token (HTTP 403)".into() });
            assert_eq!(a.player().state, PlayState::Paused);
            assert_eq!(a.player().shown, 42.0);
            assert!(!a.wants_tick(), "no 4 Hz timer once stopped");
            assert_eq!(a.problem(), Some(REFUSED));
            a.on_tick(Instant::now() + Duration::from_secs(5));
            assert_eq!(a.problem(), Some(REFUSED), "the tick does not replace it");
            assert_eq!(look_around(&mut a), Vec::<Command>::new());
            // A media key is the user too: Play goes out, from where it stopped.
            a.handle_media_key(crate::inbox::MediaKey::Play);
            let cmds = sent(&mut a);
            assert_eq!(cmds.first(), Some(&Command::Play { catalog_id: "c0".into(), position: Some(42.0) }), "{cmds:?}");
        }

        #[test]
        fn a_refused_token_found_by_the_warm_up_never_warms_again_by_itself() {
            let mut a = app(5);
            a.enable_auto_warm();
            assert_eq!(sent(&mut a), vec![warm("c0")]);
            // A fresh engine reports the refused token at start-up, and exits.
            a.on_engine_event(fatal(REFUSED));
            a.on_engine_event(Event::Exiting { reason: "Apple Music refused the sign-in token (HTTP 401)".into() });
            assert_eq!(a.player().state, PlayState::Stopped);
            assert_eq!(a.problem(), Some(REFUSED));
            assert!(look_around(&mut a).is_empty(), "every warm-up would start an engine that asks Apple again");
            // The link could not even start the engine: the same (prestissimo-engine missing, say).
            let mut b = app(5);
            b.enable_auto_warm();
            sent(&mut b);
            b.on_engine_event(fatal("starting the engine C:\\x\\prestissimo-engine.exe: program not found"));
            b.on_engine_event(Event::Exiting { reason: "the engine did not start".into() });
            assert!(look_around(&mut b).is_empty());
        }

        #[test]
        fn an_error_about_one_song_halts_nothing() {
            let mut a = live_app(5);
            play_songs_from(&mut a, 0);
            sent(&mut a);
            a.on_engine_event(Event::Error { catalog_id: Some("c0".into()), message: "license HTTP 500: busy".into(), fatal: false });
            assert_eq!(a.player().state, PlayState::Stopped);
            assert!(a.status().unwrap().starts_with("Playback error: "));
            a.on_engine_event(Event::Exiting { reason: "idle for 600 s".into() });
            let cmds = look_around(&mut a);
            assert!(cmds.iter().any(|c| matches!(c, Command::Warm { .. })), "warming goes on after a per-song error: {cmds:?}");
        }

        #[test]
        fn an_engine_killed_as_hung_mid_song_is_restarted_once_from_where_it_was() {
            let mut a = app(3);
            play_songs_from(&mut a, 0);
            let t0 = Instant::now();
            a.on_engine_event_at(Event::Playing { catalog_id: "c0".into(), position: 0.0, duration: 200.0, first_audio_ms: None }, t0);
            a.on_engine_event_at(Event::Position { catalog_id: "c0".into(), position: 30.0, duration: 200.0 }, t0);
            sent(&mut a);
            // The watchdog kills it a position limit after its last report: far past the window
            // in which an engine's own exit counts as mid-song, but a hang is mid-song.
            let killed = t0 + POSITION_LIMIT;
            a.on_engine_event_at(Event::Exiting { reason: HUNG.into() }, killed);
            assert_eq!(sent(&mut a), vec![Command::Play { catalog_id: "c0".into(), position: Some(30.0) }, prefetch(&["c1", "c2"])]);
            // Hung again: once is enough.
            a.on_engine_event_at(Event::Playing { catalog_id: "c0".into(), position: 30.0, duration: 200.0, first_audio_ms: None }, killed);
            a.on_engine_event_at(Event::Exiting { reason: HUNG.into() }, killed + POSITION_LIMIT);
            assert!(sent(&mut a).is_empty(), "only one automatic restart");
            assert_eq!(a.player().state, PlayState::Paused);
            let status = a.status().unwrap();
            assert!(status.contains("hung") && status.contains("press space"), "{status}");

            // An engine that ends by itself as long after its last report is still not restarted.
            let mut b = app(3);
            play_songs_from(&mut b, 0);
            b.on_engine_event_at(Event::Playing { catalog_id: "c0".into(), position: 30.0, duration: 200.0, first_audio_ms: None }, t0);
            sent(&mut b);
            b.on_engine_event_at(Event::Exiting { reason: "engine process ended".into() }, killed);
            assert!(sent(&mut b).is_empty());
        }

        #[test]
        fn a_play_the_engine_never_answered_is_restarted_once() {
            let mut a = app(3);
            play_songs_from(&mut a, 1);
            sent(&mut a);
            a.on_engine_event(Event::Exiting { reason: HUNG.into() });
            assert_eq!(sent(&mut a), vec![play("c1"), prefetch(&["c2"])]);
            a.on_engine_event(Event::Exiting { reason: HUNG.into() });
            assert!(sent(&mut a).is_empty());
            assert_eq!(a.player().state, PlayState::Paused);
        }

        #[test]
        fn budget_a_halted_player_over_50000_songs_stays_silent_and_fast() {
            // Largest plausible input: a 50,000-song library, the token refused, then a long
            // session of looking around (5,000 cursor moves with highlight prefetch on, view
            // switches, ticks) and 5,000 stale reports from the departed engine.
            let mut a = live_app(50_000);
            play_songs_from(&mut a, 0);
            a.run_deferred();
            sent(&mut a);
            a.on_engine_event(fatal(REFUSED));
            a.on_engine_event(Event::Exiting { reason: "Apple Music refused the sign-in token (HTTP 401)".into() });
            let t = Instant::now();
            for i in 0..5_000 {
                a.last_warm = None;
                key(&mut a, if i % 1000 < 500 { KeyCode::Char('j') } else { KeyCode::Char('k') });
                if i % 500 == 0 {
                    key(&mut a, KeyCode::Char('6'));
                    key(&mut a, KeyCode::Char('5'));
                }
                a.on_tick(Instant::now());
                a.on_engine_event(Event::Position { catalog_id: "c0".into(), position: i as f64, duration: 200.0 });
            }
            let took = t.elapsed();
            assert!(sent(&mut a).is_empty(), "a halted player sent commands by itself");
            assert_eq!(a.player().state, PlayState::Paused);
            assert!(took < Duration::from_secs(2), "5,000 keys over 50,000 songs took {took:?}");
        }
    }
}

