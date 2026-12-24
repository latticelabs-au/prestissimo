//! `prestissimo`: the prestissimo terminal player.
//!
//! Startup touches no network: the local library opens (about 2 ms) and the first frame draws.
//! One background thread then connects to Apple Music, syncs the library when it is empty or
//! more than an hour old (progress in the status line), and serves lyrics requests on a thread
//! of its own. The playback engine starts on the first Play. `PRESTISSIMO_DEMO=1` runs a generated
//! 50,000-song demo library instead.
//!
//! Either way the player serves remote control (prestissimo-mcp) on its control pipe. When a
//! headless player of another build holds the pipe, this player takes over from it: the headless
//! player hands over what it plays and exits, and this player serves the pipe, loads the plugins
//! and plays on from where it was. When another player holds the pipe and does not hand over (one
//! with a window, or an older one), the TUI says so on its status line and runs without the pipe
//! and plugins.
//!
//! `prestissimo --headless` is the player without a terminal of its own, started by prestissimo-mcp
//! when no player is running: it plays, serves remote control and runs the plugins whether or not
//! a window is open, and its one loop (see [`prestissimo_tui::player`]) draws only while a window is
//! attached to it. A taken pipe is fatal there, and it takes over from a player of another build
//! the way the TUI does. With no icon by the clock it exits after 15 minutes with no window,
//! nothing playing and no request. Its failures go to `%LOCALAPPDATA%\prestissimo\headless.log`,
//! since nobody sees its stderr.
//!
//! Until the window is only a screen for that player, `prestissimo` is a player too, with its own
//! terminal as the one window, attached for good ([`run_in_window`]).
//!
//! `--headless --ready <event name>` is how a window starts a player and waits for it: once the
//! player serves the pipe (before it opens the library) it sets that named event. A player that
//! finds its own build serving the pipe exits with [`control::EXIT_SAME_BUILD`], and one that
//! finds a window of its own holding it with [`control::EXIT_OLDER_WINDOW`]; the starter reads
//! those codes, since nobody reads this player's stderr.
//!
//! The player that serves the control pipe runs the plugins in `%LOCALAPPDATA%\prestissimo\plugins`
//! that are on: one player per user runs plugins, so none loads twice. That is the player on
//! screen or a headless one, so plugins watching what plays hear what an AI client plays. A
//! window loads them only once it serves the pipe, so after a headless player's plugins have
//! quit. Their lines go to `%LOCALAPPDATA%\prestissimo\plugins.log`. The player has no plugin
//! compiled in: Audiobooks is a plugin in that folder like any other.
//!
//! `prestissimo plugin install, update, remove and list` manage that folder (see
//! [`prestissimo_tui::plugin_cli`]).

use crossterm::event::{Event as TermEvent, KeyCode as TermKeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use prestissimo_protocol::window::{Key, KeyCode, KeyKind, WindowInput};
use prestissimo_tui::control::{self, HandedOver, PlayerStart, TakeOver};
use prestissimo_tui::media_keys::LazyMediaKeys;
use prestissimo_tui::player::{self, Parts};
use prestissimo_tui::plugins_dll::{start_window_plugins, PluginPlaces, Runs};
use prestissimo_tui::screen::{WindowBackend, WindowLink};
use prestissimo_tui::signin::{Finished, Kept, Trigger};
use prestissimo_tui::{inbox, App, Catalog, EngineLink, Notifier, ProcessEngine, Update};
use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use ratatui::Terminal;
use std::io::{self, Stdout};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Songs in the demo library.
const DEMO_SONGS: usize = 50_000;
/// A library synced more recently than this is not synced again at launch.
const RESYNC_AFTER: Duration = Duration::from_secs(60 * 60);

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    if matches!(args.first().map(String::as_str), Some("setup" | "connect")) {
        return prestissimo_tui::setup::run(&args);
    }
    if args.first().map(String::as_str) == Some("signin") {
        // Apple's sign-in window alone, started by the player when it is not signed in.
        std::process::exit(prestissimo_tui::signin::signin_command(&args[1..]));
    }
    if args.first().map(String::as_str) == Some("plugin") {
        // Installing, updating, removing and listing plugins, in the console it was typed in.
        std::process::exit(prestissimo_tui::plugin_cli::run(&args[1..]));
    }
    let headless = args.iter().any(|a| a == "--headless");
    if headless && std::env::var_os("TERM").is_none() {
        // A headless player has no usable console, so crossterm would call console functions that
        // fail there. With TERM set it falls back to writing ANSI, which is what a window attached
        // to this player is sent. Before any thread starts: setting the environment is not safe
        // beside threads that read it.
        std::env::set_var("TERM", "xterm-256color");
    }
    // The named event a window waits on for this player to serve the pipe (`--ready <name>`).
    let ready = headless.then(|| args.windows(2).find(|w| w[0] == "--ready").map(|w| w[1].clone())).flatten();
    // A double-click from Explorer lands in a bare console: Prestissimo belongs in Windows Terminal.
    if !headless && prestissimo_tui::launch::hand_over_to_windows_terminal(&args) {
        return Ok(());
    }
    // `prestissimo <plugin id>` starts in that plugin's mode, without Apple Music's sign-in: one
    // with a mode in the plugins folder.
    let start_on = args.first().filter(|a| !headless && dll_modes().any(|id| id == **a)).cloned();
    let result = run(headless, ready, start_on);
    if let (true, Err(e)) = (headless, &result) {
        let log = prestissimo_tui::state::local_dir().join("headless.log");
        if let Some(dir) = log.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        prestissimo_tui::engine::log_line(&log, &format!("{} prestissimo --headless (pid {}) failed: {e:#}", now_unix(), std::process::id()));
    }
    result
}

/// The ids of the plugins in the plugins folder that have a mode, from their manifests.
fn dll_modes() -> impl Iterator<Item = String> {
    let found = prestissimo_pluginhost::plugins_dir().map(|root| prestissimo_pluginhost::discover(&root)).unwrap_or_default();
    found.into_iter().filter_map(|f| f.manifest.ok()).filter(|m| m.mode).map(|m| m.id)
}

/// The plugins folder, the state file with the plugins turned off, and the plugins' log.
fn plugin_places(state_path: &Path) -> PluginPlaces {
    PluginPlaces { folder: prestissimo_pluginhost::plugins_dir(), state: state_path.to_path_buf(), log: prestissimo_tui::state::local_dir().join("plugins.log") }
}

/// The plugins folder's plugins, what a headless player handed over, and the mode the player
/// starts in (see [`start_window_plugins`]). A plugin that did not load leaves the player in Apple
/// Music's mode. What the player says about plugins goes to the mode it starts in.
fn add_all_plugins<C: Catalog, E: EngineLink>(app: &mut App<C, E>, notifier: &Notifier, state_path: &Path, serving: bool, start_on: Option<&str>, handed: Option<HandedOver>) {
    // Without the pipe, the mode on screen says why plugins are off (see launch).
    let runs = if serving { Runs::Window } else { Runs::Elsewhere };
    start_window_plugins(app, notifier, &plugin_places(state_path), runs, start_on, handed);
}

/// What starts the app before it runs. The player (`--headless`) is a headless one: a player of
/// another build that starts may take over from it, and it has no window until one attaches. Its
/// plugins load after its first frame ([`launch`]), so what was handed over comes back, for it to
/// take in then. The window of this process, until it is only a screen for the player, is no such
/// thing: it loads its plugins now, as it always has, and has no hand-over to take in later.
fn begin<C: Catalog, E: EngineLink>(
    app: &mut App<C, E>,
    headless: bool,
    notifier: &Notifier,
    state_path: &Path,
    serving: bool,
    start_on: Option<&str>,
    handed: Option<HandedOver>,
) -> Option<HandedOver> {
    if headless {
        app.set_headless();
        app.set_build(prestissimo_tui::build::id());
        // The icon by the clock opens a window: found and started off the loop's thread, and a
        // failure is logged, since nobody may be attached to read a status line, and shown too.
        let n = notifier.clone();
        app.set_window_opener(move || {
            let n = n.clone();
            prestissimo_tui::launch::open_window_in_background(move |e| {
                let what = format!("Could not open a window: {e}");
                log_headless(&what);
                n.send(Update::Status(what));
            });
        });
        if handed.is_some() {
            // A window that attaches before the first pass must not warm the engine with the
            // library's first song: the song handed over is what the warm-up starts with.
            app.hold_warm_up_for_hand_over();
        }
        handed
    } else {
        add_all_plugins(app, notifier, state_path, serving, start_on, handed);
        None
    }
}

fn run(headless: bool, ready: Option<String>, start_on: Option<String>) -> anyhow::Result<()> {
    let (notifier, inbox) = inbox();
    // Remote control first: a headless player that cannot have it stops before starting anything.
    // A player takes it over from a player of another build that has it, so its plugins load
    // only after that player's have quit. Requests that arrive before the loop runs wait in the
    // inbox. Served, the pipe stays served until the process ends.
    let pipe = prestissimo_protocol::control::pipe_name();
    // What a window attaches to: the player's one loop draws into it while one is attached.
    let link = WindowLink::new();
    let (remote_off, handed) = if headless {
        match control::start_player(&pipe, &notifier, prestissimo_tui::build::id(), link.clone()) {
            PlayerStart::Serving { handed, .. } => {
                // The pipe is served: a window that started this player may attach now, while the
                // library opens and the plugins load.
                if let Some(event) = ready {
                    if let Err(e) = control::signal_ready(&event) {
                        log_headless(&format!("could not tell the window that this player is ready: {e}"));
                    }
                }
                (None, handed)
            }
            // Another player of this build serves the pipe, or a window of its own holds it: a
            // starter that waits on this process reads why from the exit code.
            PlayerStart::SameBuild => std::process::exit(control::EXIT_SAME_BUILD),
            PlayerStart::OlderWindow => std::process::exit(control::EXIT_OLDER_WINDOW),
            PlayerStart::Failed(why) => return Err(anyhow::anyhow!(why)),
        }
    } else {
        // This window draws for itself and refuses an attach, so nothing ever attaches to its link.
        let TakeOver { off, handed, .. } = TakeOver::from(control::start_player(&pipe, &notifier, prestissimo_tui::build::id(), WindowLink::new()));
        (off, handed)
    };
    // The message window, with the media keys and the Windows media overlay, in both modes: the
    // player has no terminal of its own, so the keyboard's play/pause and next keys are the only
    // local control when no window is open. SMTC comes up with the first song, not now: a
    // prestissimo media session with nothing in it could take the play/pause key from the app the
    // user paused (prestissimo-mcp starts a headless player to answer a player request such as
    // what is playing or the queue, with nothing playing). The window of this process shows a
    // failure on its status line: a failed start, or SMTC not coming up on the thread afterwards.
    // Nobody reads a headless player's status line, so its failures go to headless.log.
    //
    // The player's message window starts now, off this thread, and the icon by the clock is added
    // as it is up: the pipe is served and the ready signal is out, so a window may attach already.
    // The loop learns that the icon shows from the inbox (`Update::TrayShown`).
    let media_keys = if headless {
        let keys = LazyMediaKeys::logging(notifier.clone(), log_headless);
        keys.add_tray();
        keys
    } else {
        LazyMediaKeys::on(notifier.clone())
    };
    let engine = ProcessEngine::new()?;
    let state_path = prestissimo_tui::state::state_path();
    let demo = cfg!(feature = "demo") || std::env::var_os("PRESTISSIMO_DEMO").is_some_and(|v| v == "1");
    if demo {
        // The demo has no Apple Music, so no Home: it starts on its songs.
        let saved = prestissimo_tui::Saved { view: prestissimo_tui::View::Songs, ..start_state(&state_path) };
        let mut app = App::new(prestissimo_tui::FakeCatalog::demo(DEMO_SONGS), engine, saved);
        app.set_inbox(inbox);
        // The demo's songs are not Apple Music's: no warm-up and no prefetch for them.
        app.set_demo();
        let handed = begin(&mut app, headless, &notifier, &state_path, remote_off.is_none(), start_on.as_deref(), handed);
        return launch(app, Launch { state_path, headless, remote_off, media_keys, link, notifier, handed });
    }

    let lib_path = prestissimo_library::default_path();
    let library = prestissimo_library::open(&lib_path)?;
    let empty = library.song_count().unwrap_or(0) == 0;
    let stale = library
        .last_synced()
        .ok()
        .flatten()
        .and_then(|t| iso8601_to_unix(&t))
        .is_none_or(|t| now_unix().saturating_sub(t) > RESYNC_AFTER.as_secs());

    let saved = start_state(&state_path);
    let mut app = App::new(library, engine, saved);
    app.set_inbox(inbox);
    // The player loads its plugins after its first frame, and takes in what a player of another
    // build handed over then. The window of this process loads them now, with what was handed
    // over, before the mode it starts in opens.
    let handed = begin(&mut app, headless, &notifier, &state_path, remote_off.is_none(), start_on.as_deref(), handed);
    // Started in a plugin's mode: Apple Music's sign-in and library sync wait for its own mode.
    let plugin_start = app.open_plugin_screen().is_some();
    // Warm the engine right away, silently: Windows' protected playback path takes seconds to
    // warm up the first time, and this pays that before the first Play instead of on it (unless
    // Settings turned the warm-up off). With a song handed over, it waits for that song
    // (see launch), so it never starts the engine for nothing. A window that attaches warms a
    // stopped engine too.
    if saved.warm_up && handed.is_none() {
        app.enable_auto_warm();
    }
    // The song under the cursor is prepared too, so Enter on it starts like a skip to the next
    // track: while a window is attached, which says so (see App::window_attached).
    // Search covers Apple Music's catalogue too, off the UI thread.
    let online = prestissimo_tui::online::start(notifier.clone());
    app.set_catalog_search(move |query| {
        let _ = online.send(query);
    });
    // An Apple Music album opened from search gets its tracks off the UI thread too.
    let albums = prestissimo_tui::online::start_albums(notifier.clone());
    app.set_album_fetcher(move |album_id| {
        let _ = albums.send(album_id);
    });
    // Home, New, Radio, artist and album pages, the library's lists and stations' songs, off
    // the UI thread with an Apple Music client of its own, made on the first page asked for.
    let browse = prestissimo_tui::browse_worker::start(notifier.clone());
    app.set_browse_source(move |request| {
        let _ = browse.send(request);
    });
    {
        // Not signed in, or Apple refused the sign-in: Apple's sign-in window opens by itself.
        let n = notifier.clone();
        app.set_sign_in(move || {
            let n = n.clone();
            prestissimo_tui::signin::request(Trigger::User, move |f| n.send(Update::SignInFinished(f)));
        });
    }
    {
        // Autoplay: when the queue is about to run out, songs like its last one are found off the
        // UI thread (no network until the first time that happens).
        let autoplay = prestissimo_tui::autoplay::start(notifier.clone());
        app.set_autoplay_source(move |request| {
            let _ = autoplay.send(request);
        });
    }
    // The actions menu (`.`): ratings for the Favourite hearts, Favourite, library and playlist
    // edits, credits, links and stations, off the UI thread with an Apple Music client of its
    // own, made the first time it is needed.
    let (actions, outcomes) = prestissimo_tui::actions::start(notifier.clone());
    app.set_actions(
        move |request| {
            let _ = actions.send(request);
        },
        outcomes,
    );
    // Settings (`,`): the account, the AI assistants, the update check, the clipboard and
    // Windows' settings, off the UI thread.
    let settings = prestissimo_tui::settings::start(notifier.clone());
    app.set_settings_worker(move |request| {
        let _ = settings.send(request);
    });
    let sync = !plugin_start && (empty || stale);
    if plugin_start {
        // Apple Music's library sync (at launch and by the clock) waits until Apple Music's mode
        // first comes on screen: a start straight into a plugin asks nothing of Apple Music.
        app.defer_library_sync(empty || stale);
    }
    if empty && sync {
        app.set_status("Syncing your Apple Music library...");
    }
    let (lyrics, resync) = start_background(notifier.clone(), lib_path, sync, plugin_start);
    // Settings' Sync now and Auto sync take the same path; the timer sleeps until a sync is due.
    // The one player syncs by the clock: it is the one that has the library.
    let (now, timed) = (resync.clone(), resync.clone());
    let timer = prestissimo_tui::settings::start_auto_sync(move || {
        let _ = timed.send(());
    });
    app.set_settings_sync(
        move || now.send(()).is_ok(),
        move |schedule| {
            let _ = timer.send(schedule);
        },
        sync,
    );
    // An action that changed the library (added or deleted something, edited a playlist) syncs
    // it again in the background, on the same path as the sync at launch.
    app.set_library_sync(move || {
        let _ = resync.send(());
    });
    app.set_lyrics_fetcher(move |id| {
        let _ = lyrics.send(id);
    });
    launch(app, Launch { state_path, headless, remote_off, media_keys, link, notifier, handed })
}

/// The saved state the player starts with: the volume, Autoplay, the sidebar and Settings' choices
/// as they were, on the screen Settings' "Open on" names (Home, as the web app starts, unless
/// changed).
fn start_state(path: &Path) -> prestissimo_tui::Saved {
    let saved = prestissimo_tui::state::load(path);
    prestissimo_tui::Saved { view: saved.start_view(), ..saved }
}

/// What [`launch`] runs the app with.
struct Launch {
    state_path: PathBuf,
    headless: bool,
    /// Why remote control, and so plugins, are off in the window of this process, if they are.
    remote_off: Option<String>,
    media_keys: LazyMediaKeys,
    link: WindowLink,
    notifier: Notifier,
    /// What a player of another build handed over, for the player to take in after its first frame.
    handed: Option<HandedOver>,
}

/// Runs the built app: as the player, drawing for whichever window attaches to its link, or, until
/// the window is only a screen for the player, as the window of this process.
fn launch<C: Catalog + 'static, E: EngineLink + 'static>(mut app: App<C, E>, start: Launch) -> anyhow::Result<()> {
    let Launch { state_path, headless, remote_off, media_keys, link, notifier, handed } = start;
    if headless {
        // The first frame comes first. Then the plugins load, and what a player of another build
        // handed over plays on, with the plugins that hear it. The warm-up, held back for a song
        // handed over, follows it. What could not load goes to headless.log, which Settings
        // shows too, once a window opens.
        let places = plugin_places(&state_path);
        let warm = app.saved().warm_up;
        let parts = Parts {
            link: link.clone(),
            state_path: Some(state_path),
            // Media keys that fail (to start, or SMTC afterwards) are not fatal there: it is logged.
            media_keys: Some(media_keys),
            after_first_pass: Some(Box::new(move |app: &mut App<C, E>| {
                for line in start_window_plugins(app, &notifier, &places, Runs::Window, None, handed) {
                    log_headless(&line);
                }
                if warm {
                    app.enable_auto_warm();
                }
            })),
        };
        let terminal = Terminal::new(WindowBackend::new(link))?;
        return player::run(app, terminal, parts).map(|_| ());
    }
    if let Some(note) = remote_off {
        // Remote control, and so plugins, are off here: the note says why. Said in the mode the
        // player starts in.
        app.note(note);
    }
    run_in_window(app, &state_path, notifier, media_keys)
}

/// This process's console as the loop's terminal: ratatui's crossterm backend, which gives the
/// console back as it drops. The loop drops its terminal before the app, so the console is
/// restored at once as the player quits, not after the plugins have quit and the engine has
/// exited (which can take a few seconds), and on every way out after it was taken.
struct Console(CrosstermBackend<Stdout>);

impl Console {
    /// Takes the console: raw mode and the alternate screen, with ratatui's panic hook that gives
    /// them back.
    fn take() -> io::Result<Terminal<Console>> {
        // Its own terminal is dropped at once: that only shows the cursor again. Raw mode, the
        // alternate screen and the hook stay, and this one's backend gives them back.
        drop(ratatui::try_init()?);
        Terminal::new(Console(CrosstermBackend::new(io::stdout())))
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        ratatui::restore();
    }
}

impl Backend for Console {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.0.draw(content)
    }
    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.0.append_lines(n)
    }
    fn hide_cursor(&mut self) -> io::Result<()> {
        self.0.hide_cursor()
    }
    fn show_cursor(&mut self) -> io::Result<()> {
        self.0.show_cursor()
    }
    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.0.get_cursor_position()
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.0.set_cursor_position(position)
    }
    fn clear(&mut self) -> io::Result<()> {
        self.0.clear()
    }
    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.0.clear_region(clear_type)
    }
    fn size(&self) -> io::Result<Size> {
        self.0.size()
    }
    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.0.window_size()
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Runs the app in this process's own terminal, the one window, attached for good. Until the
/// window is only a screen for a player of its own, this process is the player: the terminal's
/// events reach the loop as the window's input does, through the inbox.
///
/// Task 8 removes all of this with the in-process path: this function, the [`Console`], the input
/// thread and the link made by `attached_for_tests`.
fn run_in_window<C: Catalog, E: EngineLink>(app: App<C, E>, state_path: &Path, notifier: Notifier, media_keys: LazyMediaKeys) -> anyhow::Result<()> {
    // The console is given back as the terminal drops, on every way out from here, and before the
    // app drops (see [`Console`]).
    let terminal = Console::take()?;
    let size = terminal.size()?;
    // The terminal draws for itself: the link only says a window is attached, at its size, and
    // discards what is sent through it.
    let link = WindowLink::attached_for_tests(size.width, size.height);
    notifier.send(Update::WindowAttached { open: None });
    std::thread::Builder::new().name("input".into()).spawn(move || read_input(&notifier))?;
    let parts = Parts { link, state_path: Some(state_path.to_path_buf()), media_keys: Some(media_keys), after_first_pass: None };
    player::run(app, terminal, parts).map(|_| ())
}

/// Sends the terminal's events to the loop as a window's input.
fn read_input(notifier: &Notifier) {
    loop {
        match crossterm::event::read() {
            Ok(ev) => {
                if let Some(input) = to_input(ev, || crossterm::event::poll(Duration::ZERO).unwrap_or(false)) {
                    notifier.send(Update::WindowInput(input));
                }
            }
            Err(_) => {
                // The console is gone and nothing can quit this window now: Ctrl+C twice does.
                let ctrl_c = WindowInput::Key(Key { code: KeyCode::Char('c'), modifiers: KeyModifiers::CONTROL.bits(), kind: KeyKind::Press, pasted: false });
                notifier.send(Update::WindowInput(ctrl_c));
                notifier.send(Update::WindowInput(ctrl_c));
                return;
            }
        }
    }
}

/// A terminal event as the loop takes it, as a window's input. The Windows console delivers a
/// paste as key events, all at once: a Tab with more input already waiting right behind it
/// (`more_waiting`, asked only for a Tab) is part of a paste, not the user leaving the search box.
/// A Tab typed alone has nothing behind it yet (not even its own key release).
fn to_input(ev: TermEvent, more_waiting: impl FnOnce() -> bool) -> Option<WindowInput> {
    match ev {
        TermEvent::Key(k) => {
            let pasted = k.code == TermKeyCode::Tab && k.kind != KeyEventKind::Release && more_waiting();
            Some(WindowInput::Key(key(k, pasted)))
        }
        TermEvent::Resize(width, height) => Some(WindowInput::Resize { width, height }),
        // Mouse, focus and the like were never the player's.
        _ => None,
    }
}

fn key(k: KeyEvent, pasted: bool) -> Key {
    let code = match k.code {
        TermKeyCode::Backspace => KeyCode::Backspace,
        TermKeyCode::Enter => KeyCode::Enter,
        TermKeyCode::Left => KeyCode::Left,
        TermKeyCode::Right => KeyCode::Right,
        TermKeyCode::Up => KeyCode::Up,
        TermKeyCode::Down => KeyCode::Down,
        TermKeyCode::Home => KeyCode::Home,
        TermKeyCode::End => KeyCode::End,
        TermKeyCode::PageUp => KeyCode::PageUp,
        TermKeyCode::PageDown => KeyCode::PageDown,
        TermKeyCode::Tab => KeyCode::Tab,
        TermKeyCode::BackTab => KeyCode::BackTab,
        TermKeyCode::Delete => KeyCode::Delete,
        TermKeyCode::Insert => KeyCode::Insert,
        TermKeyCode::F(n) => KeyCode::F(n),
        TermKeyCode::Char(c) => KeyCode::Char(c),
        TermKeyCode::Esc => KeyCode::Esc,
        TermKeyCode::CapsLock => KeyCode::CapsLock,
        TermKeyCode::ScrollLock => KeyCode::ScrollLock,
        TermKeyCode::NumLock => KeyCode::NumLock,
        TermKeyCode::PrintScreen => KeyCode::PrintScreen,
        TermKeyCode::Pause => KeyCode::Pause,
        TermKeyCode::Menu => KeyCode::Menu,
        TermKeyCode::KeypadBegin => KeyCode::KeypadBegin,
        // Media and modifier keys alone mean nothing to the player.
        _ => KeyCode::Null,
    };
    let kind = match k.kind {
        KeyEventKind::Press => KeyKind::Press,
        KeyEventKind::Repeat => KeyKind::Repeat,
        KeyEventKind::Release => KeyKind::Release,
    };
    Key { code, modifiers: k.modifiers.bits(), kind, pasted }
}

/// Appends a line about this headless player to `%LOCALAPPDATA%\prestissimo\headless.log`.
fn log_headless(what: &str) {
    let log = prestissimo_tui::state::local_dir().join("headless.log");
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    prestissimo_tui::engine::log_line(&log, &format!("{} prestissimo --headless (pid {}): {what}", now_unix(), std::process::id()));
}

/// Connects to Apple Music off the UI thread; syncs the library when asked (at once when `sync`,
/// and again for each message on the second sender returned, quietly: no progress on the status
/// line); serves lyrics. Returns where lyrics requests and those resyncs go. Asleep on the
/// resync channel when there is nothing to do.
///
/// It stays for the whole session, even when the first connection fails (not signed in and the
/// sign-in window closed, or offline): a later resync (Sync now after Sign in again, say) connects
/// then. Its clients are made afresh once the sign-in changed ([`Kept`]), so a sync after a
/// sign-out never syncs the old account.
fn start_background(n: Notifier, lib_path: PathBuf, sync: bool, plugin_start: bool) -> (mpsc::Sender<String>, mpsc::Sender<()>) {
    let (tx, requests) = mpsc::channel::<String>();
    let (resync, resyncs) = mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("apple".into())
        .spawn(move || {
            let mut client: Kept<prestissimo_apple::Client> = Kept::default();
            // Not signed in, or Apple refused the sign-in: wait for Apple's sign-in window, then go on.
            let first = loop {
                // A start in a plugin's mode needs no Apple Music sign-in. A later
                // library sync or lyrics request can open its own client.
                if plugin_start {
                    break None;
                }
                match client.take_or(prestissimo_apple::Client::new) {
                    Ok(c) => break Some(c),
                    Err(e) if needs_sign_in(&e) => {
                        if !sign_in_and_wait(&n, Trigger::User) {
                            break None;
                        }
                    }
                    Err(e) => {
                        n.send(Update::Status(format!("Apple Music unavailable: {e:#}")));
                        break None;
                    }
                }
            };
            {
                let mut lyrics_client: Kept<prestissimo_apple::Client> = Kept::default();
                if let Some((c, stamp)) = &first {
                    lyrics_client.keep(c.clone(), *stamp);
                }
                let n = n.clone();
                let _ = std::thread::Builder::new().name("lyrics".into()).spawn(move || {
                    for id in requests {
                        let lines = lyrics(&mut lyrics_client, &id).unwrap_or_default();
                        n.send(Update::Lyrics { catalog_id: id, lines });
                    }
                });
            }
            if let Some((c, stamp)) = first {
                client.keep(c, stamp);
                if sync {
                    sync_library(&n, &lib_path, &mut client, true);
                }
            }
            // An action changed the library, or Settings asked: synced again. Requests that piled
            // up during a sync count once.
            for () in resyncs.iter() {
                while resyncs.try_recv().is_ok() {}
                sync_library(&n, &lib_path, &mut client, false);
            }
        })
        .expect("spawning the background thread");
    (tx, resync)
}

/// A song's lyrics with the kept client (made afresh after a sign-in change). A refused sign-in
/// renewed meanwhile: a fresh client reads the new token and asks once more.
fn lyrics(kept: &mut Kept<prestissimo_apple::Client>, id: &str) -> anyhow::Result<Vec<prestissimo_apple::LyricLine>> {
    let (client, stamp) = kept.take_or(prestissimo_apple::Client::new)?;
    let (client, stamp, lines) = match client.lyrics(id) {
        Err(e) if needs_sign_in(&e) => {
            let (client, stamp) = kept.take_or(prestissimo_apple::Client::new)?;
            let lines = client.lyrics(id);
            (client, stamp, lines)
        }
        lines => (client, stamp, lines),
    };
    kept.keep(client, stamp);
    lines
}

/// Why a sync could not start: no saved sign-in (or Apple refused it), or another failure.
fn sync_failure(e: &anyhow::Error) -> String {
    if needs_sign_in(e) {
        "Library sync failed: not signed in to Apple Music (Settings: Sign in again)".into()
    } else {
        format!("Library sync failed: {e:#}")
    }
}

/// One library sync with the kept client (made afresh after a sign-in change, and again should
/// Apple refuse the sign-in and the user sign in again). `progress` shows its stages on the status
/// line; either way the app hears when it is done and reloads its lists, or hears why it failed.
fn sync_library(n: &Notifier, lib_path: &Path, kept: &mut Kept<prestissimo_apple::Client>, progress: bool) {
    let (client, stamp) = match kept.take_or(prestissimo_apple::Client::new) {
        Ok(c) => c,
        Err(e) => {
            n.send(Update::SyncFailed(sync_failure(&e)));
            return;
        }
    };
    let mut lib = match prestissimo_library::open(lib_path) {
        Ok(l) => l,
        Err(e) => {
            kept.keep(client, stamp);
            n.send(Update::SyncFailed(format!("Library sync failed: {e:#}")));
            return;
        }
    };
    let mut last = Instant::now() - Duration::from_secs(1);
    let result = lib.sync(&client, &mut |p| {
        // Throttled: the status line changes at most four times a second.
        if progress && last.elapsed() >= Duration::from_millis(250) {
            let total = p.total.map(|t| format!(" of {t}")).unwrap_or_default();
            n.send(Update::Status(format!("Syncing library: {} {}{total}", p.stage, p.done)));
            last = Instant::now();
        }
    });
    match result {
        Ok(s) => {
            kept.keep(client, stamp);
            n.send(Update::LibraryChanged(format!(
                "Library synced: {} songs, {} albums, {} playlists in {:.1} s",
                s.songs,
                s.albums,
                s.playlists,
                s.millis as f64 / 1000.0
            )))
        }
        Err(e) if needs_sign_in(&e) => {
            // Apple refused the sign-in during the sync: sign in, then sync once more with a
            // client made from the new token (the refused one is dropped).
            drop(client);
            if sign_in_and_wait(n, Trigger::Background) {
                let retried = kept.take_or(prestissimo_apple::Client::new).and_then(|(c, stamp)| {
                    let s = lib.sync(&c, &mut |_| {})?;
                    Ok((c, stamp, s))
                });
                match retried {
                    Ok((c, stamp, s)) => {
                        kept.keep(c, stamp);
                        n.send(Update::LibraryChanged(format!("Library synced: {} songs", s.songs)))
                    }
                    Err(e) => n.send(Update::SyncFailed(format!("Library sync failed: {e:#}"))),
                }
            } else {
                n.send(Update::SyncFailed(sync_failure(&e)));
            }
        }
        Err(e) => {
            kept.keep(client, stamp);
            n.send(Update::SyncFailed(format!("Library sync failed: {e:#}")));
        }
    }
}

/// Whether an Apple Music failure means "sign in": no token at all, or Apple refused it (HTTP 401
/// or 403, as prestissimo-apple words its errors).
fn needs_sign_in(e: &anyhow::Error) -> bool {
    if !prestissimo_apple::has_user_token() {
        return true;
    }
    let text = format!("{e:#}");
    text.contains("HTTP 401") || text.contains("HTTP 403")
}

/// Opens Apple's sign-in window (or waits for the one already open) and blocks this background
/// thread until it closes; the app hears the outcome too. True when signed in.
fn sign_in_and_wait(n: &Notifier, trigger: Trigger) -> bool {
    let (tx, rx) = mpsc::channel();
    prestissimo_tui::signin::request(trigger, move |f| {
        let _ = tx.send(f);
    });
    let finished = rx.recv().unwrap_or(Finished::Failed("the sign-in window did not answer".into()));
    let signed_in = finished == Finished::SignedIn;
    n.send(Update::SignInFinished(finished));
    signed_in
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Seconds since the epoch for "YYYY-MM-DDTHH:MM:SS..." (UTC); None when malformed.
fn iso8601_to_unix(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Days from civil (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Tab with more input waiting right behind it is part of a paste (so a space in the search
    /// box); one typed alone has nothing behind it yet, not even its own key release.
    #[test]
    fn a_tab_with_more_input_waiting_is_a_pasted_one_and_any_other_key_is_not() {
        let tab = || TermEvent::Key(KeyEvent::new(TermKeyCode::Tab, KeyModifiers::NONE));
        assert!(matches!(to_input(tab(), || true), Some(WindowInput::Key(k)) if k.code == KeyCode::Tab && k.pasted));
        assert!(matches!(to_input(tab(), || false), Some(WindowInput::Key(k)) if k.code == KeyCode::Tab && !k.pasted));
        let letter = TermEvent::Key(KeyEvent::new(TermKeyCode::Char('q'), KeyModifiers::NONE));
        assert!(matches!(to_input(letter, || panic!("only a Tab asks")), Some(WindowInput::Key(k)) if k.code == KeyCode::Char('q') && !k.pasted));
        let release = TermEvent::Key(KeyEvent::new_with_kind(TermKeyCode::Tab, KeyModifiers::NONE, KeyEventKind::Release));
        assert!(matches!(to_input(release, || panic!("a release is no Tab typed")), Some(WindowInput::Key(k)) if !k.pasted));
    }

    /// Ctrl+C is a key like any other for the player, and a resize says the new size. What the
    /// player never took (the mouse, say) is let go.
    #[test]
    fn the_terminals_keys_and_size_reach_the_loop_as_a_windows_input() {
        let ctrl_c = TermEvent::Key(KeyEvent::new(TermKeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(to_input(ctrl_c, || false), Some(WindowInput::Key(Key { code: KeyCode::Char('c'), modifiers: KeyModifiers::CONTROL.bits(), kind: KeyKind::Press, pasted: false })));
        assert_eq!(to_input(TermEvent::Resize(120, 40), || false), Some(WindowInput::Resize { width: 120, height: 40 }));
        assert_eq!(to_input(TermEvent::FocusGained, || false), None);
        let media = TermEvent::Key(KeyEvent::new(TermKeyCode::Media(crossterm::event::MediaKeyCode::Play), KeyModifiers::NONE));
        assert!(matches!(to_input(media, || false), Some(WindowInput::Key(k)) if k.code == KeyCode::Null));
    }

    #[test]
    fn iso8601_parses_utc_timestamps() {
        assert_eq!(iso8601_to_unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(iso8601_to_unix("2026-12-12T00:00:00Z"), Some(1_797_033_600));
        assert_eq!(iso8601_to_unix("2000-03-01T12:34:56.789Z"), Some(951_914_096));
        assert_eq!(iso8601_to_unix("not a date"), None);
        assert_eq!(iso8601_to_unix("2026-12-12"), None);
    }
}
