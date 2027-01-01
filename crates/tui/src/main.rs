//! `prestissimo`: the prestissimo terminal player.
//!
//! The window and the player are two processes. `prestissimo` with no subcommand is the window
//! ([`prestissimo_tui::window`]): it attaches to the player serving the control pipe, starting one
//! when none runs, and is only a screen for it. It opens no library, starts no engine and loads
//! no plugin. Closing it stops nothing.
//!
//! `prestissimo --headless` is the player, with no terminal of its own, started by a window or by
//! prestissimo-mcp. It plays, serves remote control and runs the plugins whether or not a window
//! is open, and its one loop (see [`prestissimo_tui::player`]) draws only while a window is
//! attached to it. Startup touches no network: the local library opens (about 2 ms) and the first
//! frame draws. One background thread then connects to Apple Music, syncs the library when it is
//! empty or more than an hour old (progress in the status line), and serves lyrics requests on a
//! thread of its own. The playback engine starts on the first Play. `PRESTISSIMO_DEMO=1` runs a
//! generated 50,000-song demo library instead.
//!
//! The player serves remote control (prestissimo-mcp) on its control pipe. A taken pipe is fatal
//! there, except that the player takes over from a player of another build: that player hands
//! over what it plays and exits, and this one serves the pipe, loads the plugins and plays on from
//! where it was. It takes over like a prepared song: while that player plays on, this one warms its
//! engine and prepares the song at the place it plays at, and only then asks (see
//! [`control::start_player_prepared`]); it prepares
//! only for a player that will hand over, so a refusal comes as fast as ever. With no
//! icon by the clock it exits after 15 minutes with no window, nothing playing and no request. Its
//! failures go to `%LOCALAPPDATA%\prestissimo\headless.log`, since nobody sees its stderr.
//!
//! `--headless --ready <event name> [--open <plugin id>]` is how a window starts a player and waits
//! for it: once the player serves the pipe (before it opens the library) it sets that named event.
//! With `--open`, the window opens in that plugin's mode (`prestissimo <plugin id>`), so the player
//! starts in it too and asks nothing of Apple Music (no sign-in, no library sync) until Apple Music's
//! mode first comes on screen. A player that finds its own build serving the pipe exits with
//! [`control::EXIT_SAME_BUILD`], and one that finds a window of its own holding it (a release from
//! before the window became a view of the player) with [`control::EXIT_OLDER_WINDOW`]; the starter
//! reads those codes, since nobody reads this player's stderr.
//!
//! The player that serves the control pipe runs the plugins in `%LOCALAPPDATA%\prestissimo\plugins`
//! that are on: one player per user runs plugins, so none loads twice. They load after the
//! player's first frame, so plugins watching what plays hear what an AI client plays. Their lines
//! go to `%LOCALAPPDATA%\prestissimo\plugins.log`. The player has no plugin compiled in:
//! Audiobooks is a plugin in that folder like any other.
//!
//! `prestissimo plugin install, update, remove and list` manage that folder (see
//! [`prestissimo_tui::plugin_cli`]).
//!
//! The player that serves the control pipe also runs the claude.ai relay while claude.ai is
//! connected ([`prestissimo_tui::relay`]): on threads of its own, started after its first frame as
//! the plugins are, and stopped as its loop ends. With claude.ai connected, Windows starts the
//! player at sign-in (`prestissimo-start`, which starts `prestissimo --headless --at-sign-in`); such
//! a player starts quietly (see [`control::PlayerFlags::at_sign_in`]).

use prestissimo_protocol::Event;
use prestissimo_tui::control::{self, HandedOver, PlayerStart};
use prestissimo_tui::media_keys::{Balloons, LazyMediaKeys};
use prestissimo_tui::player::{self, Parts};
use prestissimo_tui::plugins_dll::{start_window_plugins, PluginPlaces};
use prestissimo_tui::screen::{WindowBackend, WindowLink};
use prestissimo_tui::signin::{self, Finished, Kept, Trigger};
use prestissimo_tui::{inbox, App, Catalog, EngineLink, Notifier, ProcessEngine, Update};
use ratatui::Terminal;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Songs in the demo library.
const DEMO_SONGS: usize = 50_000;
/// A library synced more recently than this is not synced again at launch.
const RESYNC_AFTER: Duration = Duration::from_secs(60 * 60);

fn main() -> anyhow::Result<()> {
    // First of all: a program this one starts (the player, the engine, the sign-in window) that
    // cannot load a DLL then ends at once with its exit code, which says why, instead of waiting
    // behind a box of the system's for someone to press OK.
    prestissimo_protocol::spawn::fail_critical_errors();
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
    if !args.iter().any(|a| a == "--headless") {
        // A double-click from Explorer lands in a bare console: Prestissimo belongs in Windows Terminal.
        if prestissimo_tui::launch::hand_over_to_windows_terminal(&args) {
            return Ok(());
        }
        // `prestissimo <plugin id>` opens that plugin's mode: one with a mode in the plugins
        // folder. The window only names it; the player opens it.
        let start_on = args.first().filter(|a| dll_modes().any(|id| id == **a)).cloned();
        std::process::exit(prestissimo_tui::window::run(start_on));
    }
    // The player. It has no usable console, so crossterm would call console functions that fail
    // there. With TERM set it falls back to writing ANSI, which is what a window attached to this
    // player is sent. Before any thread starts: setting the environment is not safe beside
    // threads that read it.
    if std::env::var_os("TERM").is_none() {
        std::env::set_var("TERM", "xterm-256color");
    }
    // What the window that started this player told it: the named event it waits on for the pipe
    // to be served (`--ready <name>`), and the plugin mode it opens in (`--open <id>`).
    let result = run(control::PlayerFlags::parse(&args));
    if let Err(e) = &result {
        log_headless(&format!("failed: {e:#}"));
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
    PluginPlaces {
        folder: prestissimo_pluginhost::plugins_dir(),
        state: state_path.to_path_buf(),
        log: prestissimo_tui::state::local_dir().join("plugins.log"),
        data: prestissimo_pluginhost::data_root(),
    }
}

/// What starts the app before it runs: it is the player, which has no window until one attaches and
/// pairs only with a window of its own build. A player of another build handed songs over when
/// `handed` is given: a window that attaches before the first pass must not warm the engine with the
/// library's first song, as the song handed over is what the warm-up starts with. The plugins load
/// after the first frame ([`launch`]), so what was handed over comes back for the player to take in
/// then. A song the engine was sent to play already ([`HandedOver::started`]) keeps what the engine
/// says of it in the link until it is taken in, or it would be taken for a stale report. The icon
/// by the clock opens a window: found and started off the loop's thread, and a failure is logged,
/// since nobody may be attached to read a status line, and shown too.
///
/// `prepared` is what the engine said as this player prepared the song it takes over (see
/// [`control::start_player_prepared`]): the app hears it now, as it would have heard it from its
/// loop, so it knows its engine is up and has nothing to warm again.
///
/// A failure that nobody may be looking at (the engine failing, a sign-in Apple refuses, a plugin
/// that stops) is written to `headless.log` and said by a balloon from the icon by the clock, once
/// per cause and only while no window is attached; a window shows it on its status line.
fn begin<C: Catalog, E: EngineLink>(app: &mut App<C, E>, handed: Option<&HandedOver>, notifier: &Notifier, prepared: Vec<Event>, balloons: Balloons) {
    app.set_headless();
    app.set_build(prestissimo_tui::build::id());
    // What the player does by itself that a person may look up later (a move to another output).
    app.set_log(log_headless);
    app.set_failure_notice(move |text, window| {
        log_headless(&format!("failed: {text}"));
        balloons.notify(text, window);
    });
    let n = notifier.clone();
    app.set_window_opener(move || {
        let n = n.clone();
        prestissimo_tui::launch::open_window_in_background(move |e| {
            let what = format!("Could not open a window: {e}");
            log_headless(&what);
            n.send(Update::Status(what));
        });
    });
    if let Some(handed) = handed {
        app.hold_warm_up_for_hand_over();
        if handed.started {
            app.hold_engine_events_for_started_play();
        }
    }
    for event in prepared {
        app.on_engine_event(event);
    }
}

/// The player: serves the pipe, opens the library, builds the app and runs its one loop, which
/// draws for whichever window attaches to the link. `flags.ready` is the named event to set once
/// the pipe is served, and `flags.open` the plugin whose mode the window that started this player
/// opens in.
fn run(flags: control::PlayerFlags) -> anyhow::Result<()> {
    let control::PlayerFlags { ready, open, at_sign_in } = flags;
    // A window started this player, and attaches as soon as the pipe is served: its first frame is
    // the player's first frame (see [`App::expect_window`]).
    let window_started_it = ready.is_some();
    let (notifier, inbox) = inbox();
    // Remote control first: a player that cannot have it stops before starting anything. A player
    // takes it over from a player of another build that has it, so its plugins load only after
    // that player's have quit. Requests that arrive before the loop runs wait in the inbox.
    // Served, the pipe stays served until the process ends.
    let pipe = prestissimo_protocol::control::pipe_name();
    // What a window attaches to: the player's one loop draws into it while one is attached.
    let link = WindowLink::new();
    // The link to the playback engine starts nothing until a command needs it. It is made first
    // because a player that takes over from one that plays warms it and prepares that song before
    // it asks: [`control::start_player_prepared`] hands back what it said. The app itself is built
    // after the start, not before it: the library opens only once the pipe is served and the ready
    // signal is out, so no start waits on it. What the engine said comes to the app in [`begin`].
    // The demo's songs are not Apple Music's, so nothing is prepared for them. The audio output
    // chosen in Settings is read from the state file now, before anything can start an engine, and
    // the link tells it to every engine it starts before anything else: a Play that comes before
    // the first frame (an AI client's, a media key's) or a take-over's song is built on it too.
    let state_path = prestissimo_tui::state::state_path();
    // With Settings' warm-up on (the default) every engine stays up with nothing playing, so a
    // song paused for any length of time resumes at once (issue #116). The file is read once here,
    // for both.
    let (early, output) = prestissimo_tui::state::load_with_output(&state_path);
    let mut engine = ProcessEngine::new()?.with_output(output).staying_warm(early.warm_up);
    let demo = cfg!(feature = "demo") || std::env::var_os("PRESTISSIMO_DEMO").is_some_and(|v| v == "1");
    let build = prestissimo_tui::build::id();
    let (started, prepared) = if demo {
        (control::start_player(&pipe, &notifier, build, link.clone()), Vec::new())
    } else {
        control::start_player_prepared(&pipe, &notifier, build, link.clone(), &mut engine, &state_path)
    };
    let handed = match started {
        PlayerStart::Serving { handed, .. } => {
            // The pipe is served: a window that started this player may attach now, while the
            // library opens and the plugins load.
            if let Some(event) = ready {
                if let Err(e) = control::signal_ready(&event) {
                    log_headless(&format!("could not tell the window that this player is ready: {e}"));
                }
            }
            handed
        }
        // Another player of this build serves the pipe, or a window of its own holds it: a
        // starter that waits on this process reads why from the exit code. An engine that was
        // warmed for a take-over that did not come is shut down first.
        PlayerStart::SameBuild => {
            drop(engine);
            std::process::exit(control::EXIT_SAME_BUILD)
        }
        PlayerStart::OlderWindow => {
            drop(engine);
            std::process::exit(control::EXIT_OLDER_WINDOW)
        }
        PlayerStart::Failed(why) => return Err(anyhow::anyhow!(why)),
    };
    // Apple Music's queue as the last run kept it is read now, on a thread of its own, while the
    // library opens and the app is built: it reaches the app through the inbox, in the first frame
    // if it is read by then, and holds nothing up. A player that took over from another keeps the
    // queue it was handed. The demo's songs are not Apple Music's: it keeps and restores nothing.
    let queue = prestissimo_tui::queue_file::plan(demo, handed.is_some(), prestissimo_tui::state::queue_path());
    if let Some(path) = queue.restore {
        let n = notifier.clone();
        prestissimo_tui::queue_file::restore_in_background(path, log_headless, move |found| n.send(Update::QueueRestored(found.map(Box::new))));
    }
    let queue_path = queue.keep;
    // The message window, with the media keys and the Windows media overlay: the player has no
    // terminal of its own, so the keyboard's play/pause and next keys are the only local control
    // when no window is open. SMTC comes up with the first song, not now: a prestissimo media
    // session with nothing in it could take the play/pause key from the app the user paused
    // (prestissimo-mcp starts a player to answer a player request such as what is playing or the
    // queue, with nothing playing). Nobody reads a player's status line, so a failure goes to
    // headless.log.
    //
    // The player's message window starts now, off this thread, and the icon by the clock is added
    // as it is up: the pipe is served and the ready signal is out, so a window may attach already.
    // The loop learns that the icon shows from the inbox (`Update::TrayShown`).
    let media_keys = LazyMediaKeys::logging(notifier.clone(), log_headless);
    media_keys.add_tray();
    // What says a failure by the icon, for the app (the keys themselves go to the loop).
    let balloons = media_keys.balloons();
    if demo {
        // The demo has no Apple Music, so no Home: it starts on its songs.
        let saved = prestissimo_tui::Saved { view: prestissimo_tui::View::Songs, ..start_state(&state_path) };
        let mut app = App::new(prestissimo_tui::FakeCatalog::demo(DEMO_SONGS), engine, saved);
        // The state is read again once the pipe is served (a player that quit as this one started
        // may have saved it meanwhile): the link's engines stay warm as it says now.
        let warm_up = app.saved().warm_up;
        app.engine_mut().stay_warm(warm_up);
        app.set_inbox(inbox);
        app.set_output_state(state_path.clone());
        // The demo's songs are not Apple Music's: no warm-up and no prefetch for them.
        app.set_demo();
        begin(&mut app, handed.as_ref(), &notifier, prepared, balloons);
        if window_started_it {
            app.expect_window();
        }
        // The demo runs no claude.ai relay: its songs are not Apple Music's.
        return launch(app, Launch { state_path, queue_path, media_keys, link, notifier, handed, start_on: open, relay: None });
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
    // A song the engine plays already was handed over at its volume, and the engine has it: the app
    // starts at that volume, and tells the engine the volume it has.
    let saved = match &handed {
        Some(handed) if handed.started => prestissimo_tui::Saved { volume: f64::from(handed.volume) / 100.0, ..saved },
        _ => saved,
    };
    let mut app = App::new(library, engine, saved);
    // The state is read again once the pipe is served (a player that quit as this one started may
    // have saved it meanwhile): the link's engines stay warm as it says now.
    let warm_up = app.saved().warm_up;
    app.engine_mut().stay_warm(warm_up);
    app.set_inbox(inbox);
    // The audio output chosen, from the first: the engine link has it already, and the player
    // service gets it as it is made. The outputs' thread lists them once it runs (below), which
    // marks a choice that is gone since the last run, and hears Windows say they changed from then
    // on, with a window or not.
    app.set_output_state(state_path.clone());
    // The player loads its plugins after its first frame, and takes in what a player of another
    // build handed over then.
    begin(&mut app, handed.as_ref(), &notifier, prepared, balloons);
    if window_started_it {
        app.expect_window();
    }
    // Started for a window that opens in a plugin's mode: Apple Music's sign-in and library sync
    // wait for its own mode. The plugin loads after the first frame ([`launch`]); should it not,
    // Apple Music's mode is what is on screen, and the sync is let go then. A player started at
    // sign-in for claude.ai opens no sign-in window as it starts either (nobody asked for music
    // yet), but its library syncs at launch and by the clock (Auto sync) as any player's does:
    // claude.ai's library tools read it, and that player may run for days with no window.
    let plugin_start = open.is_some();
    let quiet = plugin_start || at_sign_in;
    // Warm the engine right away, silently: Windows' protected playback path takes seconds to
    // warm up the first time, and this pays that before the first Play instead of on it (unless
    // Settings turned the warm-up off). With a song handed over, it waits for that song
    // (see launch), so it never starts the engine for nothing. A window that attaches warms a
    // stopped engine too. A player started at sign-in warms it after its first pass (see launch),
    // as any player does, so the first Play after sign-in is warm too; it opens no sign-in window
    // for it, should Apple refuse the sign-in, until something plays or a window shows Apple
    // Music's mode.
    if warms_at_start(saved.warm_up, handed.is_some(), at_sign_in) {
        app.enable_auto_warm();
    }
    if at_sign_in {
        app.hold_sign_in_window();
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
    // Windows' settings, off the UI thread; and the audio outputs, on a thread of their own that
    // hears Windows say they changed. The app holds them, and lets go of them as it is dropped.
    let settings = prestissimo_tui::settings::start(notifier.clone());
    app.set_settings_worker(move |request| {
        let _ = settings.send(request);
    });
    let plan = prestissimo_tui::settings::launch_sync(plugin_start, at_sign_in, empty || stale);
    let sync = plan.now;
    if plan.deferred {
        // Apple Music's library sync (at launch and by the clock) waits until Apple Music's mode
        // first comes on screen: a start straight into a plugin asks nothing of Apple Music.
        app.defer_library_sync(empty || stale);
    }
    if empty && sync {
        app.set_status("Syncing your Apple Music library...");
    }
    // A player started at sign-in syncs with the saved sign-in only: a sync whose sign-in Apple
    // refuses opens no sign-in window until a window shows Apple Music's mode, and is asked for
    // again then (see below).
    let sign_in_hold = prestissimo_tui::signin::Hold::new(plan.sign_in_held);
    let (lyrics, resync) = start_background(notifier.clone(), lib_path, sync, quiet, sign_in_hold.clone());
    if plan.sign_in_held {
        let again = resync.clone();
        app.on_apple_music_shown(move || {
            if sign_in_hold.let_go() {
                let _ = again.send(());
            }
        });
    }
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
    // The claude.ai relay: nothing runs until it starts after the first frame ([`launch`]), and
    // then only while claude.ai is connected. `prestissimo connect claude-web` asks for it too.
    let relay = prestissimo_tui::relay::host(notifier.clone());
    {
        let relay = relay.clone();
        app.set_relay_starter(move || {
            relay.start();
        });
    }
    {
        // A player that runs the relay is there for claude.ai: it never exits idle.
        let relay = relay.clone();
        app.set_relay_running(move || relay.running());
    }
    launch(app, Launch { state_path, queue_path, media_keys, link, notifier, handed, start_on: open, relay: Some(relay) })
}

/// Whether a player warms its engine as it starts, before its first frame: with Settings' warm-up
/// on (`warm_up`), unless a player of another build handed songs over (`handed`: the warm-up waits
/// for the song handed over) or it was started at sign-in (`at_sign_in`). Those warm it after their
/// first frame ([`warm_after_first_frame`]).
fn warms_at_start(warm_up: bool, handed: bool, at_sign_in: bool) -> bool {
    warm_up && !handed && !at_sign_in
}

/// What the player does for its engine after its first frame: with Settings' warm-up on it warms
/// it, whatever started the player (a window, an AI client, a take-over, or the sign-in: that
/// player's engine stays warm too, issue #116, so the first Play after sign-in is warm). A player
/// that warmed as it started has its engine up, and nothing more is sent.
fn warm_after_first_frame<C: Catalog, E: EngineLink>(app: &mut App<C, E>) {
    if app.saved().warm_up {
        app.enable_auto_warm();
    }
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
    /// Where Apple Music's queue is kept; None for the demo.
    queue_path: Option<PathBuf>,
    media_keys: LazyMediaKeys,
    link: WindowLink,
    notifier: Notifier,
    /// What a player of another build handed over, for the player to take in after its first frame.
    handed: Option<HandedOver>,
    /// The plugin whose mode the player starts in (`--open`), once its plugins have loaded.
    start_on: Option<String>,
    /// The claude.ai relay: started after the first frame, stopped as the loop ends. None for the
    /// demo.
    relay: Option<prestissimo_mcp::relay::host::Host>,
}

/// Runs the built app as the player: its one loop draws for whichever window attaches to its link.
fn launch<C: Catalog + 'static, E: EngineLink + 'static>(mut app: App<C, E>, start: Launch) -> anyhow::Result<()> {
    let Launch { state_path, queue_path, media_keys, link, notifier, handed, start_on, relay } = start;
    // A copy the player could not make on the clipboard (or that went to another Windows session's
    // clipboard than the window's) goes to the window's terminal (OSC 52): the link queues it for
    // the window's writer, and never waits.
    {
        let link = link.clone();
        app.set_window_copier(move |text| link.send_copy(text));
    }
    // The first frame comes first. Then the plugins load, and what a player of another build
    // handed over plays on, with the plugins that hear it. The warm-up, held back for a song
    // handed over, follows it, and so does that of a player started at sign-in (issue #116: its
    // engine stays warm too, so the first Play after sign-in is warm). What could not load goes to
    // headless.log, which Settings shows too, once a window opens.
    let places = plugin_places(&state_path);
    let stopping = relay.clone();
    let parts = Parts {
        link: link.clone(),
        state_path: Some(state_path),
        queue_path,
        // Media keys that fail (to start, or SMTC afterwards) are not fatal there: it is logged.
        media_keys: Some(media_keys),
        after_first_pass: Some(Box::new(move |app: &mut App<C, E>| {
            for line in start_window_plugins(app, &notifier, &places, start_on.as_deref(), handed) {
                log_headless(&line);
            }
            warm_after_first_frame(app);
            // The relay starts on a thread of its own, and reads relay.json there: with claude.ai
            // not connected it ends at once.
            if let Some(relay) = relay {
                relay.start();
            }
        })),
        // It stops as the loop ends (the player quits or hands over), without being waited for: the
        // player that takes over starts its own.
        on_loop_end: stopping.map(|relay| Box::new(move || relay.stop()) as Box<dyn FnOnce()>),
    };
    let terminal = Terminal::new(WindowBackend::new(link))?;
    player::run(app, terminal, parts).map(|_| ())
}

/// Appends a line about this headless player to `%LOCALAPPDATA%\prestissimo\headless.log`.
fn log_headless(what: &str) {
    prestissimo_tui::state::log_headless(what);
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
///
/// `quiet`: a start in a plugin's mode or at sign-in, which opens no sign-in window as it starts.
/// `hold`: whether a sync whose sign-in Apple refuses may open the sign-in window now (a player
/// started at sign-in waits for a window that shows Apple Music's mode).
fn start_background(n: Notifier, lib_path: PathBuf, sync: bool, quiet: bool, hold: signin::Hold) -> (mpsc::Sender<String>, mpsc::Sender<()>) {
    let (tx, requests) = mpsc::channel::<String>();
    let (resync, resyncs) = mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("apple".into())
        .spawn(move || {
            let mut client: Kept<prestissimo_apple::Client> = Kept::default();
            // Not signed in, or Apple refused the sign-in: wait for Apple's sign-in window, then go on.
            let first = loop {
                // A start in a plugin's mode, or at sign-in, needs no Apple Music sign-in. A
                // later library sync or lyrics request can open its own client.
                if quiet {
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
            match first {
                Some((c, stamp)) => {
                    client.keep(c, stamp);
                    if sync {
                        sync_library(&n, &lib_path, &mut client, true, &hold);
                    }
                }
                // A player started at sign-in made no client above, so as to open no sign-in
                // window: its sync at launch makes one from the saved sign-in (none saved: it says
                // so, and that is all), and shows no progress, as nobody looks.
                None if sync && quiet => sync_library(&n, &lib_path, &mut client, false, &hold),
                None => {}
            }
            // An action changed the library, the clock or Settings asked: synced again. Requests
            // that piled up during a sync count once.
            for () in resyncs.iter() {
                while resyncs.try_recv().is_ok() {}
                sync_library(&n, &lib_path, &mut client, false, &hold);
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
/// While `hold` holds the sign-in window back (a player started at sign-in, before a window shows
/// Apple Music's mode), a sign-in Apple refuses fails the sync quietly instead.
fn sync_library(n: &Notifier, lib_path: &Path, kept: &mut Kept<prestissimo_apple::Client>, progress: bool, hold: &signin::Hold) {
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
            // client made from the new token (the refused one is dropped). A player started at
            // sign-in opens no sign-in window until a window shows Apple Music's mode: the sync is
            // asked for again then.
            drop(client);
            if hold.holds_back() {
                n.send(Update::SyncFailed(sync_failure(&e)));
            } else if sign_in_and_wait(n, Trigger::Background) {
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

    /// A player started at sign-in warms nothing before its first frame, and warms its engine after
    /// it as any player does, with Settings' warm-up on (issue #116); with it off it warms nothing.
    /// A player started any other way warms at once, and one that took songs over after its first
    /// frame.
    #[test]
    fn a_player_started_at_sign_in_warms_its_engine_after_its_first_frame() {
        use prestissimo_protocol::Command;
        for warm_up in [true, false] {
            let saved = prestissimo_tui::Saved { warm_up, ..prestissimo_tui::Saved::default() };
            let mut app = App::new(prestissimo_tui::FakeCatalog::demo(30), prestissimo_tui::RecordingEngine::default(), saved);
            // The volume, as every app starts.
            app.engine_mut().take_sent();
            app.hold_sign_in_window();
            if warms_at_start(app.saved().warm_up, false, true) {
                app.enable_auto_warm();
            }
            assert!(app.engine_mut().take_sent().is_empty(), "nothing before its first frame: warm-up {warm_up}");
            warm_after_first_frame(&mut app);
            let warms = app.engine_mut().take_sent().iter().filter(|c| matches!(c, Command::Warm { .. })).count();
            assert_eq!(warms, usize::from(warm_up), "after it: warm-up {warm_up}");
        }
        assert!(warms_at_start(true, false, false), "any other start warms at once");
        assert!(!warms_at_start(true, true, false), "a take-over warms after its first frame");
        assert!(!warms_at_start(false, false, false), "warm-up off");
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
