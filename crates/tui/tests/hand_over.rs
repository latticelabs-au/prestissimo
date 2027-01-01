//! A player taking over from a player of another build. One player per user runs plugins: the one
//! that serves the control pipe. A player that starts while another has the pipe asks it to hand
//! over, with its own build: a headless player of another build answers with what it plays, goes
//! quiet, lets its plugins quit and exits, and the starting player takes the pipe, loads the
//! plugins and plays on from where the other was. A player of the same build says so (the starter
//! exits at once), a player with a window of its own refuses, and a player too old to know the
//! request is left alone.
//!
//! The headless player here is the real one's loop ([`player::run`]) on a thread of the test, with a
//! `FakeCatalog`, a `RecordingEngine` and the stand-in plugin's DLL, serving a pipe name of the
//! test's own, and no window attached. When its loop ends, it lets the pipe go, as its process
//! would by exiting.

use prestissimo_plugin::{HostAnswer, HostCall, PlaybackState, Playing};
use prestissimo_pluginhost::{AudioOutput, NullOutput, Services};
use prestissimo_apple::ContentRating;
use prestissimo_protocol::control::{ControlRequest, ControlResponse, NowPlaying, SongInfo, SongRating};
use prestissimo_protocol::{Command, Event as EngineEvent};
use prestissimo_tui::control::{self, HandedOver, PlayerStart, Serving, COULD_NOT_HAND_OVER, HANDING_OVER, HAS_A_WINDOW, SAME_BUILD};
use prestissimo_tui::engine::Waker;
use prestissimo_tui::plugin_bridge::TuiBridge;
use prestissimo_tui::player::{self, Parts};
use prestissimo_tui::plugins_dll::{add_dll_plugins, load_plugins, start_window_plugins, PluginLog, PluginPlaces};
use prestissimo_tui::screen::{WindowBackend, WindowLink, OTHER_BUILD};
use prestissimo_tui::{inbox, App, EngineLink, FakeCatalog, Inbox, Notifier, RecordingEngine, Saved, Update, View};
use ratatui::Terminal;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type TestApp = App<FakeCatalog, RecordingEngine>;

/// The build of the player that serves the pipe in these tests, and the build of the player that
/// starts and takes over from it.
const SERVING: &str = "a";
const STARTING: &str = "b";

fn unique_name() -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    format!(r"\\.\pipe\prestissimo-hand-over-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

/// A test's own folder, with a plugins folder holding a copy of the stand-in plugin (with a
/// mode). The DLL stays loaded until the test program exits, so a folder an earlier run left is
/// emptied first, or another one taken.
fn folder(name: &str) -> PathBuf {
    let base = std::path::absolute(env!("CARGO_TARGET_TMPDIR")).expect("an absolute temp folder").join("tui-hand-over");
    let mut root = base.join(name);
    let _ = std::fs::remove_dir_all(&root);
    if root.exists() {
        root = base.join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
    }
    let dir = root.join("plugins").join("fixture");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = "id = \"fixture\"\nname = \"Stand-in fixture\"\nversion = \"1.0.0\"\napi = 1\nauthor = \"latticelabs-au\"\ndescription = \"A stand-in\"\nrepository = \"https://github.com/latticelabs-au/prestissimo\"\nmode = true\n";
    std::fs::write(dir.join("manifest.toml"), manifest).unwrap();
    let dll = std::env::current_exe().unwrap().parent().unwrap().join("prestissimo_plugin_fixture.dll");
    std::fs::copy(dll, dir.join("fixture.dll")).unwrap();
    root
}

fn places(root: &Path) -> PluginPlaces {
    PluginPlaces { folder: Some(root.join("plugins")), state: root.join("state.json"), log: root.join("plugins.log"), data: None }
}

/// The plugins' log, line by line.
fn log(root: &Path) -> Vec<String> {
    std::fs::read_to_string(root.join("plugins.log")).unwrap_or_default().lines().map(str::to_owned).collect()
}

/// The first ten playable songs of the catalogue the players here have: the third is explicit and
/// the fifth an edited version, so that a hand-over that lost a rating shows.
fn ten_songs() -> Vec<SongInfo> {
    FakeCatalog::demo(100)
        .all_songs()
        .iter()
        .filter(|s| s.catalog_id.is_some())
        .take(10)
        .enumerate()
        .map(|(i, s)| SongInfo {
            catalog_id: s.catalog_id.clone(),
            name: s.name.clone(),
            artist: s.artist.clone(),
            album: s.album.clone(),
            duration_ms: s.duration_ms,
            rating: match i {
                2 => Some(SongRating::Explicit),
                4 => Some(SongRating::Clean),
                _ => None,
            },
        })
        .collect()
}

/// The plugins' log line for an event the stand-in heard.
fn heard(kind: &str) -> String {
    format!(r#" fixture: event {{"kind":"{kind}"}}"#)
}

/// The indexes of the log's lines for an event the stand-in heard.
fn heard_at(lines: &[String], kind: &str) -> Vec<usize> {
    let line = heard(kind);
    lines.iter().enumerate().filter(|(_, l)| l.ends_with(&line)).map(|(i, _)| i).collect()
}

/// The player's loop, as `--headless` runs it: with a terminal on a link no window attaches to, so
/// that nothing is drawn.
fn run_player<E: EngineLink>(app: App<FakeCatalog, E>) -> anyhow::Result<player::Exit> {
    let link = WindowLink::new();
    let terminal = Terminal::new(WindowBackend::new(link.clone()))?;
    player::run(app, terminal, Parts { link, state_path: None, queue_path: None, media_keys: None, after_first_pass: None, on_loop_end: None })
}

/// A headless player with the folder's stand-in running, loaded as `add_dll_plugins` loads it,
/// but with services of its own: they play to a silent output, keep the plugins' data beside the
/// plugins folder and write the plugins' log in the folder. They come back too, so a test can
/// call the host as the plugin would.
fn headless_with_host(root: &Path, notifier: &Notifier, inbox: Inbox) -> (TestApp, Arc<Services>) {
    let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
    app.set_inbox(inbox);
    app.set_headless();
    app.set_build(SERVING);
    let log = Arc::new(PluginLog::new(root.join("plugins.log")));
    let lines = Arc::clone(&log);
    let silent: prestissimo_pluginhost::OutputFactory = Arc::new(|_| Box::new(NullOutput::paced(1.0)) as Box<dyn AudioOutput>);
    let services = Services::with_output(Arc::new(TuiBridge::new(notifier.clone())), move |plugin, line: &str| lines.write(plugin, line), silent).with_data_root(root.join("data"));
    let services = Arc::new(services);
    let (loaded, _) = load_plugins(&root.join("plugins"), &[], &[], 0, &services, |index, manifest| log.name(index, &manifest.id));
    assert_eq!(loaded.len(), 1, "the stand-in loads");
    for plugin in loaded {
        app.add_plugin(Box::new(plugin), notifier);
    }
    app.set_plugin_host(Arc::clone(&services));
    (app, services)
}

/// A book the stand-in plays with audio of its own, as it reports it.
fn book(state: PlaybackState) -> Playing {
    let at_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    Playing { source: "fixture".into(), title: "A Book".into(), artist: "An Author".into(), album: "The Book".into(), length: 3600.0, position: 600.0, state, at_ms, speed: 1.0 }
}

/// How a player's start went with the pipe, as these tests read it: why remote control is off in it
/// (None when it serves the pipe), what was handed over, and the pipe when it serves it.
struct TakeOver {
    off: Option<String>,
    handed: Option<HandedOver>,
    serving: Option<Serving>,
}

impl From<PlayerStart> for TakeOver {
    /// A player of this build, or a window of its own, that holds the pipe is one that "could not
    /// hand over".
    fn from(start: PlayerStart) -> TakeOver {
        let off = |why: &str| TakeOver { off: Some(why.to_owned()), handed: None, serving: None };
        match start {
            PlayerStart::Serving { serving, handed } => TakeOver { off: None, handed, serving: Some(serving) },
            PlayerStart::SameBuild | PlayerStart::OlderWindow => off(COULD_NOT_HAND_OVER),
            PlayerStart::Failed(why) => off(&why),
        }
    }
}

/// A player of build [`STARTING`] starts on the pipe `name`, as the program's start does.
fn start(name: &str, n: &Notifier) -> TakeOver {
    TakeOver::from(control::start_player(name, n, STARTING, WindowLink::new()))
}

/// The player that took over, as `main.rs` builds one once its first frame is up: the folder's
/// plugins, then what was handed over, and the mode it starts in (`start_on`). Only a player that
/// serves the pipe gets this far.
fn window(root: &Path, notifier: &prestissimo_tui::Notifier, inbox: prestissimo_tui::Inbox, took: &mut TakeOver, start_on: Option<&str>) -> TestApp {
    assert_eq!(took.off, None, "a player that does not serve the pipe starts nothing");
    let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
    app.resize(200, 60);
    app.set_inbox(inbox);
    start_window_plugins(&mut app, notifier, &places(root), start_on, took.handed.take());
    app
}

#[test]
fn a_starting_player_takes_over_from_another_build_and_plays_on() {
    let root = folder("takes_over");
    let name = unique_name();
    let songs = ten_songs();
    // The headless player: plays the ten songs from the fourth, at 42 s, at 35 percent, with the
    // folder's plugin running.
    let (ready, is_ready) = channel();
    let headless = {
        let (name, root, songs) = (name.clone(), root.clone(), songs.clone());
        std::thread::spawn(move || {
            let (n, inbox) = inbox();
            let serving = control::serve_player_on(&name, n.clone(), WindowLink::new()).unwrap();
            let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
            app.set_inbox(inbox);
            app.set_headless();
            app.set_build(SERVING);
            assert_eq!(add_dll_plugins(&mut app, &n, &places(&root)), Ok(Vec::new()));
            assert_eq!(app.handle_control(ControlRequest::SetVolume { percent: 35 }), ControlResponse::Ok);
            assert_eq!(app.handle_control(ControlRequest::Play { songs: songs.clone(), start: 3 }), ControlResponse::Ok);
            let id = songs[3].catalog_id.clone().unwrap();
            app.on_engine_event(EngineEvent::Playing { catalog_id: id, position: 42.0, duration: 200.0, first_audio_ms: None });
            ready.send(()).unwrap();
            let result = run_player(app);
            // Its process would exit now, and the pipe with it.
            serving.stop();
            result
        })
    };
    is_ready.recv_timeout(Duration::from_secs(5)).expect("the headless player started");
    let started = Instant::now();
    while !log(&root).iter().any(|l| l.ends_with(r#" fixture: event {"kind":"started"}"#)) {
        assert!(started.elapsed() < Duration::from_secs(5), "the headless player's plugin never started: {:?}", log(&root));
        std::thread::sleep(Duration::from_millis(5));
    }

    // A player of another build starts: the pipe is taken, so it asks for it.
    let (n, inbox) = inbox();
    let t = Instant::now();
    let started = control::start_player(&name, &n, STARTING, WindowLink::new());
    let took_for = t.elapsed();
    eprintln!("the player took over in {took_for:?}");
    let PlayerStart::Serving { serving, handed } = started else { panic!("the starting player serves the pipe") };
    let mut took = TakeOver { off: None, handed, serving: Some(serving) };
    let handed: &HandedOver = took.handed.as_ref().expect("the headless player handed over");
    assert_eq!(handed.songs, songs, "the queue, in the order it plays");
    assert_eq!(handed.current, Some(3));
    assert!(handed.playing);
    assert_eq!(handed.volume, 35);
    assert!((42.0..44.0).contains(&handed.position), "{}", handed.position);
    assert_eq!(handed.plugin, None, "Apple Music was playing, not a plugin");
    assert!(!handed.queue_kept, "this player has no queue file to keep, and says so");
    let position = handed.position;
    assert!(took_for < Duration::from_secs(3), "{took_for:?}");
    // The headless player has exited, saying it handed over (not that it quit), and its plugin quit
    // before the window's loads.
    assert_eq!(headless.join().unwrap().unwrap(), player::Exit::HandedOver);
    let before = log(&root);
    assert_eq!(before.iter().filter(|l| l.ends_with(r#" fixture: event {"kind":"quit"}"#)).count(), 1, "{before:?}");

    let app = window(&root, &n, inbox, &mut took, None);
    assert_eq!(app.plugin_ids().collect::<Vec<_>>(), ["fixture"], "the window runs the plugin now");
    // The queue and the place: the fourth song plays on from where it was, at its volume.
    assert_eq!(app.queue().len(), 10);
    assert_eq!(app.queue().pos(), Some(3));
    assert_eq!(app.volume_percent(), 35);
    let id = songs[3].catalog_id.clone().unwrap();
    assert!(app.engine().sent.contains(&Command::Play { catalog_id: id, position: Some(position) }), "{:?}", app.engine().sent);
    // The queue keeps each song's rating: the explicit song is still explicit, so its mark shows.
    let ratings: Vec<ContentRating> = app.queue().entries().iter().map(|e| e.song.rating).collect();
    let mut expected = vec![ContentRating::None; 10];
    expected[2] = ContentRating::Explicit;
    expected[4] = ContentRating::Clean;
    assert_eq!(ratings, expected);
    // Loaded once at a time: the headless player's plugin quit before the window's started.
    let started = Instant::now();
    loop {
        let lines = log(&root);
        let starts: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| l.ends_with(r#" fixture: event {"kind":"started"}"#)).map(|(i, _)| i).collect();
        let quit = lines.iter().position(|l| l.ends_with(r#" fixture: event {"kind":"quit"}"#)).unwrap();
        if starts.len() == 2 {
            assert!(starts[0] < quit && quit < starts[1], "{lines:?}");
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "the window's plugin never started: {lines:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
    // And remote control reaches the window now.
    let pipe = std::fs::OpenOptions::new().read(true).write(true).open(&name).expect("the window serves the pipe");
    drop(pipe);
    // Quitting waits for the plugin to handle Quit, so by then it has logged all it heard: it was
    // never told to play on, since it was not playing.
    drop(app);
    let lines = log(&root);
    assert_eq!(heard_at(&lines, "quit").len(), 2, "{lines:?}");
    assert!(heard_at(&lines, "play_on").is_empty(), "{lines:?}");
    took.serving.take().unwrap().stop();
}

/// A plugin playing in the headless player plays on in the window. The hand-over names it, and
/// right after Started there, it hears PlayOn (and only there, only then). Apple Music, which it
/// had paused, waits paused on its song.
#[test]
fn a_plugin_playing_in_the_headless_player_hears_play_on_in_the_window() {
    let root = folder("plugin_plays_on");
    let name = unique_name();
    let songs = ten_songs();
    let (ready, is_ready) = channel();
    let headless = {
        let (name, root, songs) = (name.clone(), root.clone(), songs.clone());
        std::thread::spawn(move || {
            let (n, inbox) = inbox();
            let serving = control::serve_player_on(&name, n.clone(), WindowLink::new()).unwrap();
            let (mut app, services) = headless_with_host(&root, &n, inbox);
            // Apple Music plays, then the plugin starts audio of its own: Apple Music pauses.
            assert_eq!(app.handle_control(ControlRequest::Play { songs: songs.clone(), start: 3 }), ControlResponse::Ok);
            let id = songs[3].catalog_id.clone().unwrap();
            app.on_engine_event(EngineEvent::Playing { catalog_id: id, position: 42.0, duration: 200.0, first_audio_ms: None });
            assert_eq!(services.answer(0, HostCall::ReportPlaying(Some(book(PlaybackState::Playing)))), HostAnswer::Ok);
            app.poll_inbox();
            let now = app.now_playing().unwrap();
            assert_eq!((now.song.name.as_str(), now.state.as_str()), ("A Book", "playing"), "the plugin has the transport");
            assert!(app.engine().sent.contains(&Command::Pause), "Apple Music paused for it: {:?}", app.engine().sent);
            ready.send(()).unwrap();
            let result = run_player(app).map(|_| ());
            serving.stop();
            result
        })
    };
    is_ready.recv_timeout(Duration::from_secs(5)).expect("the headless player started");

    let (n, inbox) = inbox();
    let mut took = start(&name, &n);
    assert_eq!(took.off, None, "the window serves the pipe");
    let handed = took.handed.as_ref().expect("the headless player handed over");
    assert_eq!(handed.plugin.as_deref(), Some("fixture"), "the hand-over names the plugin that was playing");
    assert_eq!((handed.current, handed.playing), (Some(3), false), "Apple Music's song waited, paused");
    headless.join().unwrap().unwrap();
    assert_eq!(heard_at(&log(&root), "quit").len(), 1, "the plugin quit in the headless player: {:?}", log(&root));

    let app = window(&root, &n, inbox, &mut took, None);
    assert_eq!(app.plugin_ids().collect::<Vec<_>>(), ["fixture"]);
    let started = Instant::now();
    loop {
        let lines = log(&root);
        let (starts, quits, play_on) = (heard_at(&lines, "started"), heard_at(&lines, "quit"), heard_at(&lines, "play_on"));
        if !play_on.is_empty() {
            // Started and Quit in the headless player, then Started and PlayOn in the window.
            assert_eq!((starts.len(), quits.len(), play_on.len()), (2, 1, 1), "{lines:?}");
            assert!(starts[0] < quits[0] && quits[0] < starts[1] && starts[1] < play_on[0], "{lines:?}");
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "the window's plugin never heard PlayOn: {lines:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
    // Apple Music waits paused on its song: nothing plays it until asked.
    assert_eq!(app.queue().pos(), Some(3));
    assert!(app.engine().sent.iter().all(|c| !matches!(c, Command::Play { .. })), "{:?}", app.engine().sent);
    assert_eq!(app.now_playing().map(|n| n.state).as_deref(), Some("paused"));
    drop(app);
    assert_eq!(heard_at(&log(&root), "play_on").len(), 1, "told once: {:?}", log(&root));
    took.serving.take().unwrap().stop();
}

/// A window started in the playing plugin's own mode (`prestissimo <id>`): the plugin hears PlayOn
/// right after Started, before its mode opens, so it plays on from its place before it draws.
#[test]
fn a_window_started_in_a_plugins_mode_hears_play_on_before_its_mode_opens() {
    let root = folder("plugin_plays_on_in_its_mode");
    let name = unique_name();
    let songs = ten_songs();
    let (ready, is_ready) = channel();
    let headless = {
        let (name, root, songs) = (name.clone(), root.clone(), songs.clone());
        std::thread::spawn(move || {
            let (n, inbox) = inbox();
            let serving = control::serve_player_on(&name, n.clone(), WindowLink::new()).unwrap();
            let (mut app, services) = headless_with_host(&root, &n, inbox);
            assert_eq!(app.handle_control(ControlRequest::Play { songs: songs.clone(), start: 3 }), ControlResponse::Ok);
            assert_eq!(services.answer(0, HostCall::ReportPlaying(Some(book(PlaybackState::Playing)))), HostAnswer::Ok);
            app.poll_inbox();
            ready.send(()).unwrap();
            let result = run_player(app).map(|_| ());
            serving.stop();
            result
        })
    };
    is_ready.recv_timeout(Duration::from_secs(5)).expect("the headless player started");

    let (n, inbox) = inbox();
    let mut took = start(&name, &n);
    assert_eq!(took.off, None, "the window serves the pipe");
    assert_eq!(took.handed.as_ref().and_then(|h| h.plugin.as_deref()), Some("fixture"));
    headless.join().unwrap().unwrap();
    let quit_at = heard_at(&log(&root), "quit");
    assert_eq!(quit_at.len(), 1, "the plugin quit in the headless player: {:?}", log(&root));

    let app = window(&root, &n, inbox, &mut took, Some("fixture"));
    assert_eq!(app.plugin_ids().collect::<Vec<_>>(), ["fixture"]);
    // Quitting waits for the plugin to handle Quit, so by then it has logged all it heard.
    drop(app);
    let lines = log(&root);
    // The window's lines: those after the headless player's Quit.
    let window_lines = &lines[quit_at[0] + 1..];
    let (started, play_on, opened) = (heard_at(window_lines, "started"), heard_at(window_lines, "play_on"), heard_at(window_lines, "mode_opened"));
    assert_eq!((started.len(), play_on.len(), opened.len()), (1, 1, 1), "each once: {lines:?}");
    assert!(started[0] < play_on[0] && play_on[0] < opened[0], "started, then play_on, then mode_opened: {lines:?}");
    took.serving.take().unwrap().stop();
}

/// A plugin that paused in the headless player is not named in the hand-over: nothing plays on
/// by itself in the window.
#[test]
fn a_plugin_paused_in_the_headless_player_is_not_told_to_play_on() {
    let root = folder("plugin_paused");
    let (n, its) = inbox();
    let (mut app, services) = headless_with_host(&root, &n, its);
    for state in [PlaybackState::Playing, PlaybackState::Paused] {
        assert_eq!(services.answer(0, HostCall::ReportPlaying(Some(book(state)))), HostAnswer::Ok);
        app.poll_inbox();
    }
    let now = app.now_playing().unwrap();
    assert_eq!((now.song.name.as_str(), now.state.as_str()), ("A Book", "paused"), "it keeps the transport, paused");
    match app.handle_control(ControlRequest::HandOver { build: Some(STARTING.into()) }) {
        ControlResponse::HandedOver { plugin, .. } => assert_eq!(plugin, None),
        other => panic!("{other:?}"),
    }
    drop(app);
}

/// A player started in a plugin's mode (`--open <id>`) holds Apple Music's library sync back until
/// Apple Music's mode comes on screen, as a start straight into a plugin always did. Should that
/// plugin not be there (it is off, or did not load), Apple Music's mode is what is on screen, and
/// the sync waits for nothing: it runs as the plugins have loaded.
#[test]
fn a_player_started_in_a_plugins_mode_syncs_only_when_that_mode_is_not_there() {
    let synced = |start_on: &str, name: &str| {
        let root = folder(name);
        let (n, its) = inbox();
        let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
        app.set_inbox(its);
        let syncs = Arc::new(AtomicUsize::new(0));
        app.defer_library_sync(true);
        let counted = syncs.clone();
        app.set_settings_sync(
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
                true
            },
            |_| {},
            false,
        );
        start_window_plugins(&mut app, &n, &places(&root), Some(start_on), None);
        let in_plugin = app.open_plugin_screen().map(|p| p.id().to_owned());
        drop(app);
        (in_plugin, syncs.load(Ordering::SeqCst))
    };
    assert_eq!(synced("fixture", "start_in_mode"), (Some("fixture".to_owned()), 0), "in the plugin's mode, Apple Music's sync waits");
    assert_eq!(synced("nope", "start_in_no_mode"), (None, 1), "with no such mode, Apple Music's sync runs");
}

/// Opens the pipe as a client, retrying while every instance is busy.
fn connect(name: &str) -> std::fs::File {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(name) {
            Ok(f) => return f,
            Err(e) if e.raw_os_error() == Some(231) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
            Err(e) => panic!("connecting to {name}: {e}"),
        }
    }
}

/// One request through the pipe, as prestissimo-mcp sends it, and its answer.
fn ask(name: &str, request: &ControlRequest) -> ControlResponse {
    let pipe = connect(name);
    let mut line = serde_json::to_string(request).unwrap();
    line.push('\n');
    (&pipe).write_all(line.as_bytes()).unwrap();
    let mut answer = String::new();
    BufReader::new(&pipe).read_line(&mut answer).unwrap();
    serde_json::from_str(&answer).unwrap_or_else(|e| panic!("{e}: {answer:?}"))
}

/// A headless player still starting (loading its plugins, say) comes to a window's hand-over
/// only after its pipe server gave up waiting and told the window it is busy. It drops the
/// request: the window runs without the pipe, as it was told, and the headless player plays on,
/// keeps the pipe and its plugins, and hands over when asked again.
#[test]
fn a_hand_over_the_headless_player_comes_to_too_late_is_dropped_and_it_plays_on() {
    let root = folder("too_late");
    let name = unique_name();
    let songs = ten_songs();
    let (ready, is_ready) = channel();
    let (go, gone) = channel::<()>();
    let headless = {
        let (name, root, songs) = (name.clone(), root.clone(), songs.clone());
        std::thread::spawn(move || {
            let (n, inbox) = inbox();
            let serving = control::serve_player_on(&name, n.clone(), WindowLink::new()).unwrap();
            let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
            app.set_inbox(inbox);
            app.set_headless();
            app.set_build(SERVING);
            assert_eq!(add_dll_plugins(&mut app, &n, &places(&root)), Ok(Vec::new()));
            assert_eq!(app.handle_control(ControlRequest::Play { songs: songs.clone(), start: 3 }), ControlResponse::Ok);
            let id = songs[3].catalog_id.clone().unwrap();
            app.on_engine_event(EngineEvent::Playing { catalog_id: id, position: 42.0, duration: 200.0, first_audio_ms: None });
            ready.send(()).unwrap();
            // Its loop starts only once the starting player has had its answer.
            gone.recv().unwrap();
            let result = run_player(app).map(|_| ());
            serving.stop();
            result
        })
    };
    is_ready.recv_timeout(Duration::from_secs(5)).expect("the headless player started");

    let (n, _window) = inbox();
    let t = Instant::now();
    let started = control::start_player(&name, &n, STARTING, WindowLink::new());
    let took_for = t.elapsed();
    assert!(matches!(&started, PlayerStart::Failed(why) if why == COULD_NOT_HAND_OVER), "{started:?}");
    // Told no once the server stopped waiting, and the starting player did not wait for the pipe after.
    assert!(took_for >= control::REPLY_TIMEOUT && took_for < control::REPLY_TIMEOUT + Duration::from_secs(1), "{took_for:?}");

    // The loop runs now and comes to the request: it drops it and plays on.
    go.send(()).unwrap();
    match ask(&name, &ControlRequest::NowPlaying) {
        ControlResponse::NowPlaying { now: Some(now), .. } => {
            assert_eq!((now.song.name.as_str(), now.state.as_str()), (songs[3].name.as_str(), "playing"));
        }
        other => panic!("{other:?}"),
    }
    let quit = r#" fixture: event {"kind":"quit"}"#;
    assert!(!log(&root).iter().any(|l| l.ends_with(quit)), "its plugin never heard Quit: {:?}", log(&root));

    // Asked again, it hands over what it plays.
    let (n, _window) = inbox();
    let PlayerStart::Serving { serving, handed } = control::start_player(&name, &n, STARTING, WindowLink::new()) else { panic!("the starting player serves the pipe") };
    let handed = handed.expect("handed over when asked again");
    assert_eq!((handed.songs, handed.current, handed.playing), (songs, Some(3), true));
    headless.join().unwrap().unwrap();
    assert_eq!(log(&root).iter().filter(|l| l.ends_with(quit)).count(), 1);
    serving.stop();
}

/// A headless player that handed over exits only once its answer has reached the window whole:
/// here the window holds off reading it for a while, and the player waits for it, well within
/// its limit.
#[test]
fn a_headless_player_that_handed_over_exits_only_once_the_window_has_read_its_answer() {
    let name = unique_name();
    // More than the pipe's buffer holds: much of the answer is still on its way as the window waits.
    let songs: Vec<SongInfo> = (0..5_000)
        .map(|i| SongInfo { catalog_id: Some(format!("c{i}")), name: format!("Song number {i} with a longer name"), artist: "An Artist".into(), album: "An Album".into(), duration_ms: 200_000, rating: None })
        .collect();
    let (ready, is_ready) = channel();
    let headless = {
        let name = name.clone();
        std::thread::spawn(move || {
            let (n, inbox) = inbox();
            let serving = control::serve_player_on(&name, n, WindowLink::new()).unwrap();
            let mut app = App::new(FakeCatalog::demo(10), RecordingEngine::default(), Saved::default());
            app.set_inbox(inbox);
            app.set_headless();
            app.set_build(SERVING);
            assert_eq!(app.handle_control(ControlRequest::Play { songs, start: 0 }), ControlResponse::Ok);
            ready.send(()).unwrap();
            let result = run_player(app).map(|_| ());
            // Its process would exit now: the answer must be read by then.
            let returned = Instant::now();
            serving.stop();
            result.map(|_| returned)
        })
    };
    is_ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let pipe = connect(&name);
    let asked = Instant::now();
    let mut line = serde_json::to_string(&ControlRequest::HandOver { build: Some(STARTING.into()) }).unwrap();
    line.push('\n');
    (&pipe).write_all(line.as_bytes()).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    let reading = Instant::now();
    let mut answer = String::new();
    BufReader::new(&pipe).read_line(&mut answer).unwrap();
    let returned = headless.join().unwrap().unwrap();
    match serde_json::from_str::<ControlResponse>(&answer) {
        Ok(ControlResponse::HandedOver { songs, .. }) => assert_eq!(songs.len(), 5_000),
        other => panic!("{other:?}"),
    }
    assert!(returned >= reading, "the player went {:?} after the ask, before the window began to read at {:?}", returned - asked, reading - asked);
    assert!(returned - asked < Duration::from_secs(2), "it went once the answer was read, not at its limit: {:?}", returned - asked);
}

/// An older player answers a request it does not know as its pipe server answers any line it
/// cannot read: "malformed request", with serde's words. This is the request enum as it was
/// before the hand-over, to get those words exactly.
#[derive(Debug, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[allow(dead_code)]
enum OlderRequest {
    NowPlaying,
    Play { songs: Vec<SongInfo>, start: usize },
    Enqueue { songs: Vec<SongInfo>, next: bool },
    Pause,
    Resume,
    TogglePause,
    Next,
    Previous,
    Seek { seconds: f64 },
    SetVolume { percent: u8 },
    Queue { limit: usize },
}

#[test]
fn a_player_that_does_not_know_hand_over_is_left_alone_and_the_starting_player_serves_nothing() {
    let root = folder("older");
    let name = unique_name();
    // The older player: its loop answers what it can; the hand-over it could not read.
    let (n, older) = inbox();
    let _serving = control::serve_player_on(&name, n, WindowLink::new()).unwrap();
    let words = prestissimo_protocol::decode::<OlderRequest>(&serde_json::to_string(&ControlRequest::HandOver { build: None }).unwrap()).unwrap_err().to_string();
    let answered = std::thread::spawn(move || {
        let (wake, woken) = channel::<()>();
        older.set_waker(std::sync::Arc::new(move || {
            let _ = wake.send(());
        }));
        let mut asked = Vec::new();
        while woken.recv_timeout(Duration::from_secs(5)).is_ok() {
            while let Some(update) = older.try_recv() {
                let (request, reply) = match update {
                    Update::Control { request, reply } => (request, reply),
                    Update::HandOver { build, reply, .. } => (ControlRequest::HandOver { build }, reply),
                    _ => continue,
                };
                let answer = match request {
                    ControlRequest::HandOver { .. } => ControlResponse::Error { message: format!("malformed request: {words}") },
                    _ => ControlResponse::Ok,
                };
                asked.push(request);
                let _ = reply.send(answer);
                return asked;
            }
        }
        asked
    });

    let (n, _starting) = inbox();
    let t = Instant::now();
    let took = start(&name, &n);
    // A no is taken as it is: the starting player does not wait for the pipe.
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    assert_eq!(answered.join().unwrap(), [ControlRequest::HandOver { build: Some(STARTING.into()) }], "it was asked once, with the starter's build");
    assert_eq!(took.off.as_deref(), Some(COULD_NOT_HAND_OVER));
    assert!(took.handed.is_none() && took.serving.is_none(), "it serves nothing, so it loads no plugin and plays nothing");
    assert!(log(&root).is_empty(), "nothing loaded the plugin: {:?}", log(&root));
}

/// A player that handed over refuses what comes after, saying why (in the words a starting
/// player knows it by: `HANDING_OVER`), and goes quiet at once.
#[test]
fn once_a_player_has_handed_over_it_takes_no_more_requests() {
    let songs = ten_songs();
    let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
    app.set_headless();
    app.set_build(SERVING);
    assert_eq!(app.handle_control(ControlRequest::Play { songs: songs.clone(), start: 1 }), ControlResponse::Ok);
    match app.handle_control(ControlRequest::HandOver { build: Some(STARTING.into()) }) {
        ControlResponse::HandedOver { songs: handed, current, playing, .. } => {
            assert_eq!((handed, current, playing), (songs, Some(1), true), "a song still loading counts as playing");
        }
        other => panic!("{other:?}"),
    }
    assert!(app.should_quit());
    assert_eq!(app.engine().sent.last(), Some(&Command::Shutdown), "quiet at once");
    for request in [ControlRequest::Pause, ControlRequest::NowPlaying, ControlRequest::HandOver { build: Some(STARTING.into()) }] {
        assert_eq!(app.handle_control(request.clone()), ControlResponse::Error { message: HANDING_OVER.into() }, "{request:?}");
    }
}

/// A player pairs only with a window of its own build: another build is told so (and starts a
/// player of its own), and the player plays on either way.
#[test]
fn a_player_takes_an_attach_of_its_own_build_only() {
    assert_eq!(OTHER_BUILD, "This Prestissimo is another build.");
    let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
    app.set_headless();
    app.set_build(SERVING);
    assert_eq!(app.handle_control(ControlRequest::Play { songs: ten_songs(), start: 0 }), ControlResponse::Ok);
    let sent = app.engine().sent.len();
    let attach = |build: &str| ControlRequest::Attach { build: build.into(), width: 120, height: 40, open: Some("fixture".into()), session: None };
    assert_eq!(app.handle_control(attach(SERVING)), ControlResponse::Ok);
    assert_eq!(app.handle_control(attach(STARTING)), ControlResponse::Error { message: OTHER_BUILD.into() });
    assert_eq!(app.handle_control(attach("")), ControlResponse::Error { message: OTHER_BUILD.into() });
    assert_eq!(app.engine().sent.len(), sent, "nothing went to the engine");
    assert!(!app.should_quit() && !app.handed_over());
    // A player with no build of its own pairs with nobody.
    let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
    app.set_headless();
    assert_eq!(app.handle_control(attach(SERVING)), ControlResponse::Error { message: OTHER_BUILD.into() });
}

/// A headless player hands over only to a player of another build. An asker of its own build is
/// told so, and one with no build (a window from before this change) is refused in the words such
/// a window already knows. Either way the player plays on and keeps the pipe.
#[test]
fn a_player_hands_over_only_to_another_build() {
    // The words a window from before this change classifies as a refusal: they never change.
    assert_eq!(HAS_A_WINDOW, "This Prestissimo has a window of its own, so it keeps remote control and its plugins.");
    let songs = ten_songs();
    let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
    app.set_headless();
    app.set_build(SERVING);
    assert_eq!(app.handle_control(ControlRequest::Play { songs: songs.clone(), start: 2 }), ControlResponse::Ok);
    let sent = app.engine().sent.len();

    assert_eq!(app.handle_control(ControlRequest::HandOver { build: Some(SERVING.into()) }), ControlResponse::Error { message: SAME_BUILD.into() });
    assert_eq!(app.handle_control(ControlRequest::HandOver { build: None }), ControlResponse::Error { message: HAS_A_WINDOW.into() });
    assert!(!app.should_quit() && !app.handed_over(), "it plays on");
    assert_eq!(app.engine().sent.len(), sent, "and nothing went to the engine");
    assert!(matches!(app.handle_control(ControlRequest::Queue { limit: 3 }), ControlResponse::Queue { .. }), "it still takes requests");

    match app.handle_control(ControlRequest::HandOver { build: Some(STARTING.into()) }) {
        ControlResponse::HandedOver { songs: handed, current, .. } => assert_eq!((handed, current), (songs, Some(2))),
        other => panic!("{other:?}"),
    }
    assert!(app.handed_over() && app.should_quit());
}

/// A player that starts while one of its own build serves the pipe is told so at once, and the
/// one that serves it plays on, its plugins undisturbed. A player of another build then takes over.
#[test]
fn a_starting_player_that_finds_its_own_build_says_so_at_once() {
    let root = folder("same_build");
    let name = unique_name();
    let songs = ten_songs();
    let (ready, is_ready) = channel();
    let headless = {
        let (name, root, songs) = (name.clone(), root.clone(), songs.clone());
        std::thread::spawn(move || {
            let (n, inbox) = inbox();
            let serving = control::serve_player_on(&name, n.clone(), WindowLink::new()).unwrap();
            let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
            app.set_inbox(inbox);
            app.set_headless();
            app.set_build(SERVING);
            assert_eq!(add_dll_plugins(&mut app, &n, &places(&root)), Ok(Vec::new()));
            assert_eq!(app.handle_control(ControlRequest::Play { songs: songs.clone(), start: 3 }), ControlResponse::Ok);
            let id = songs[3].catalog_id.clone().unwrap();
            app.on_engine_event(EngineEvent::Playing { catalog_id: id, position: 42.0, duration: 200.0, first_audio_ms: None });
            ready.send(()).unwrap();
            let result = run_player(app).map(|_| ());
            serving.stop();
            result
        })
    };
    is_ready.recv_timeout(Duration::from_secs(5)).expect("the headless player started");

    let (n, _starting) = inbox();
    let t = Instant::now();
    let started = control::start_player(&name, &n, SERVING, WindowLink::new());
    let said_for = t.elapsed();
    assert!(matches!(started, PlayerStart::SameBuild), "{started:?}");
    assert!(said_for < Duration::from_secs(1), "{said_for:?}");
    match ask(&name, &ControlRequest::NowPlaying) {
        ControlResponse::NowPlaying { now: Some(now), .. } => assert_eq!((now.song.name.as_str(), now.state.as_str()), (songs[3].name.as_str(), "playing")),
        other => panic!("{other:?}"),
    }
    let quit = r#" fixture: event {"kind":"quit"}"#;
    assert!(!log(&root).iter().any(|l| l.ends_with(quit)), "its plugin never heard Quit: {:?}", log(&root));

    // A player of another build still takes over from it.
    let PlayerStart::Serving { serving, handed } = control::start_player(&name, &n, STARTING, WindowLink::new()) else { panic!("the starting player serves the pipe") };
    assert_eq!(handed.map(|h| (h.songs, h.current)), Some((songs, Some(3))));
    headless.join().unwrap().unwrap();
    serving.stop();
}

/// A player with a window of its own (a release from before the window became a view of the
/// player) keeps the pipe and refuses a hand-over, whatever build asks: the starting player is told
/// at once, and the window plays on undisturbed.
#[test]
fn a_starting_player_that_finds_a_window_says_so_at_once() {
    let name = unique_name();
    let (n, its) = inbox();
    let _serving = control::serve_player_on(&name, n, WindowLink::new()).unwrap();
    let (wake, woken) = channel::<()>();
    its.set_waker(Arc::new(move || {
        let _ = wake.send(());
    }));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // What such a window answers a hand-over, in the words it has always used.
    let window = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut asked = Vec::new();
            while !stop.load(Ordering::Acquire) {
                if woken.recv_timeout(Duration::from_millis(10)).is_ok() {
                    while let Some(update) = its.try_recv() {
                        if let Update::HandOver { claim, build, reply } = update {
                            assert!(claim.take());
                            asked.push(build);
                            let _ = reply.send(ControlResponse::Error { message: HAS_A_WINDOW.into() });
                        }
                    }
                }
            }
            asked
        })
    };
    let (n, _starting) = inbox();
    for build in [SERVING, STARTING] {
        let t = Instant::now();
        let started = control::start_player(&name, &n, build, WindowLink::new());
        assert!(matches!(started, PlayerStart::OlderWindow), "{build}: {started:?}");
        assert!(t.elapsed() < Duration::from_secs(1), "{build}: {:?}", t.elapsed());
    }
    stop.store(true, Ordering::Release);
    assert_eq!(window.join().unwrap(), [Some(SERVING.to_owned()), Some(STARTING.to_owned())], "the window was asked each time, and played on");
}

/// A player started by a window says when it serves the pipe, through the named event the window
/// made: the window waits on it instead of polling.
#[test]
fn the_ready_event_is_set_once_the_pipe_is_served() {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    static N: AtomicUsize = AtomicUsize::new(0);
    let name = format!(r"Local\prestissimo-ready-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // A manual-reset event, not set: what the window creates before it starts the player.
    // SAFETY: plain Win32 calls; `wide` is NUL-terminated and outlives them, and the handle is closed below.
    let event = unsafe { CreateEventW(None, true, false, PCWSTR(wide.as_ptr())) }.expect("creating the event");
    assert_ne!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0, "not set yet");
    control::signal_ready(&name).expect("signalling the event");
    assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0, "set now");
    // A manual-reset event stays set, so a window that comes to wait late still sees it.
    assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
    unsafe { CloseHandle(event) }.unwrap();
    // No such event (the window gave up and closed it): an error, not a panic.
    assert!(control::signal_ready(&name).is_err());
}

/// The largest plausible queue, a whole 50,000-song library, hands over within budget: the
/// answer is made, sent through the pipe and read, the other player exits and the starting
/// player serves the pipe, all within 500 ms, and the queue is played on.
#[test]
fn a_queue_of_fifty_thousand_songs_hands_over_within_budget() {
    let name = unique_name();
    let songs: Vec<SongInfo> = (0..50_000)
        .map(|i| SongInfo { catalog_id: Some(format!("c{i}")), name: format!("Song number {i} with a longer name"), artist: "An Artist".into(), album: "An Album".into(), duration_ms: 200_000, rating: None })
        .collect();
    let (ready, is_ready) = channel();
    let headless = {
        let (name, songs) = (name.clone(), songs.clone());
        std::thread::spawn(move || {
            let (n, inbox) = inbox();
            let serving = control::serve_player_on(&name, n, WindowLink::new()).unwrap();
            let mut app = App::new(FakeCatalog::demo(10), RecordingEngine::default(), Saved::default());
            app.set_inbox(inbox);
            app.set_headless();
            app.set_build(SERVING);
            assert_eq!(app.handle_control(ControlRequest::Play { songs, start: 25_000 }), ControlResponse::Ok);
            ready.send(()).unwrap();
            let result = run_player(app).map(|_| ());
            serving.stop();
            result
        })
    };
    is_ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let (n, inbox) = inbox();
    let t = Instant::now();
    let started = control::start_player(&name, &n, STARTING, WindowLink::new());
    let answered = t.elapsed();
    let PlayerStart::Serving { serving, handed } = started else { panic!("the starting player serves the pipe") };
    let handed = handed.expect("handed over");
    assert_eq!(handed.songs.len(), 50_000);
    assert_eq!(handed.current, Some(25_000));
    let mut app = App::new(FakeCatalog::demo(10), RecordingEngine::default(), Saved::default());
    app.set_inbox(inbox);
    let t = Instant::now();
    app.take_handed_over(handed);
    let played = t.elapsed();
    eprintln!("50,000 songs handed over in {answered:?}, played on in {played:?}");
    assert_eq!((app.queue().len(), app.queue().pos()), (50_000, Some(25_000)));
    assert!(answered < Duration::from_millis(500), "{answered:?}");
    assert!(played < Duration::from_millis(100), "{played:?}");
    headless.join().unwrap().unwrap();
    serving.stop();
    drop(n);
}

/// What a headless player had paused waits paused in the window, on its song and place: nothing
/// plays until Space, which plays it from there.
#[test]
fn a_paused_song_handed_over_waits_paused_and_space_plays_it_from_its_place() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let songs = ten_songs();
    let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
    app.resize(200, 60);
    app.engine_mut().take_sent();
    app.take_handed_over(HandedOver { songs: songs.clone(), current: Some(2), position: 30.5, playing: false, volume: 50, plugin: None, queue_kept: false, started: false });
    assert_eq!((app.queue().len(), app.queue().pos()), (10, Some(2)));
    assert!(app.engine().sent.iter().all(|c| !matches!(c, Command::Play { .. })), "{:?}", app.engine().sent);
    let now = app.now_playing().unwrap();
    assert_eq!((now.song.name.as_str(), now.state.as_str(), now.position), (songs[2].name.as_str(), "paused", 30.5));
    app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    let id = songs[2].catalog_id.clone().unwrap();
    assert!(app.engine().sent.contains(&Command::Play { catalog_id: id, position: Some(30.5) }), "{:?}", app.engine().sent);
}

/// What an engine was sent, each command with when it came.
type Stamps = Arc<Mutex<Vec<(Instant, Command)>>>;

/// An engine as these tests have it: it keeps what it is sent, stamped with the time, and (unless
/// it is silent) answers as the real one does: `Ready` when a `Warm` starts it, and `Prefetched` for
/// each song a `Prefetch` names. Like the real link, it wakes whoever asked to be woken as it
/// queues an answer, so a wait on it sleeps until then, and a silent one is slept on for the whole
/// wait.
/// It keeps the output it is told, as the real link does for the engine it starts.
struct StampedEngine {
    inner: RecordingEngine,
    stamps: Stamps,
    silent: bool,
    waker: Option<Waker>,
    output: Option<Option<String>>,
}

impl StampedEngine {
    fn new(stamps: &Stamps) -> StampedEngine {
        StampedEngine { inner: RecordingEngine::default(), stamps: Arc::clone(stamps), silent: false, waker: None, output: None }
    }

    /// One that never says a word back.
    fn silent(stamps: &Stamps) -> StampedEngine {
        StampedEngine { silent: true, ..StampedEngine::new(stamps) }
    }
}

impl EngineLink for StampedEngine {
    fn send(&mut self, cmd: Command) -> anyhow::Result<()> {
        self.stamps.lock().unwrap().push((Instant::now(), cmd.clone()));
        if let Command::SetOutput { device } = &cmd {
            self.output = Some(device.clone());
        }
        if !self.silent {
            match &cmd {
                Command::Warm { .. } => self.inner.events.push_back(EngineEvent::Ready { startup_ms: 1 }),
                Command::Prefetch { catalog_ids, .. } => self.inner.events.extend(catalog_ids.iter().map(|id| EngineEvent::Prefetched { catalog_id: id.clone() })),
                _ => {}
            }
            if let Some(wake) = &self.waker {
                wake();
            }
        }
        self.inner.send(cmd)
    }

    fn try_recv(&mut self) -> Option<EngineEvent> {
        self.inner.try_recv()
    }

    fn set_waker(&mut self, waker: Waker) -> bool {
        self.waker = Some(waker);
        true
    }

    fn has_output(&self, device: Option<&str>) -> bool {
        self.output.as_ref().is_some_and(|told| told.as_deref() == device)
    }
}

/// The commands an engine was sent, without the times.
fn commands(stamps: &Stamps) -> Vec<Command> {
    stamps.lock().unwrap().iter().map(|(_, c)| c.clone()).collect()
}

/// Whether `sent` begins as a new build prepares `id` at the place it plays at there: `Warm`, then a
/// `Prefetch` at 42 s in, or a little after (the player there plays on while it is looked at), of
/// that song and the one after it, which is prepared from its start, holding nothing (so the engine
/// builds only the song, and the Play never waits behind a second build).
fn prepares_at_the_place(sent: &[Command], id: &str) -> bool {
    let songs = ten_songs();
    let after = songs.iter().position(|s| s.catalog_id.as_deref() == Some(id)).and_then(|i| songs.get(i + 1)).and_then(|s| s.catalog_id.clone());
    match sent {
        [Command::Warm { catalog_id: warmed }, Command::Prefetch { catalog_ids, from: Some(place), held: false }, ..] => {
            warmed == id && catalog_ids.as_slice() == [Some(id.to_owned()), after].into_iter().flatten().collect::<Vec<_>>().as_slice() && (42.0..43.0).contains(place)
        }
        _ => false,
    }
}

/// A state file no test writes: no audio output is chosen in it.
fn no_state() -> PathBuf {
    std::path::absolute(env!("CARGO_TARGET_TMPDIR")).expect("an absolute temp folder").join("tui-hand-over").join("no-state").join("state.json")
}

/// A headless player of build [`SERVING`] on the pipe `name`: its real loop, on a thread of its own,
/// with the fourth of `songs` at 42 s (paused there when `paused`). Its engine is stamped, and is
/// sent `Shutdown` the moment the player carries out a hand-over, so that stamp is when it
/// received the request.
fn stand_in(name: &str, songs: &[SongInfo], paused: bool, stamps: &Stamps) -> std::thread::JoinHandle<anyhow::Result<player::Exit>> {
    stand_in_holding(name, songs, paused, stamps, Duration::ZERO)
}

/// [`stand_in`] that holds the pipe for `hold` after its loop has ended, as a player does that takes
/// its time to exit (its plugins quit, its media keys stop, its engine drops).
fn stand_in_holding(name: &str, songs: &[SongInfo], paused: bool, stamps: &Stamps, hold: Duration) -> std::thread::JoinHandle<anyhow::Result<player::Exit>> {
    let (ready, is_ready) = channel();
    let (name, songs, stamps) = (name.to_owned(), songs.to_vec(), Arc::clone(stamps));
    let headless = std::thread::spawn(move || {
        let (n, inbox) = inbox();
        let serving = control::serve_player_on(&name, n, WindowLink::new()).unwrap();
        let mut app = App::new(FakeCatalog::demo(100), StampedEngine::new(&stamps), Saved::default());
        app.set_inbox(inbox);
        app.set_headless();
        app.set_build(SERVING);
        assert_eq!(app.handle_control(ControlRequest::Play { songs: songs.clone(), start: 3 }), ControlResponse::Ok);
        let id = songs[3].catalog_id.clone().unwrap();
        app.on_engine_event(EngineEvent::Playing { catalog_id: id, position: 42.0, duration: 200.0, first_audio_ms: None });
        if paused {
            assert_eq!(app.handle_control(ControlRequest::Pause), ControlResponse::Ok);
        }
        assert_eq!(app.now_playing().map(|n| n.state), Some(if paused { "paused" } else { "playing" }.to_owned()));
        ready.send(()).unwrap();
        let result = run_player(app);
        std::thread::sleep(hold);
        // Its process would exit now, and the pipe with it.
        serving.stop();
        result
    });
    is_ready.recv_timeout(Duration::from_secs(5)).expect("the headless player started");
    headless
}

/// A new build takes over like a prepared song. The player it takes over from plays the fourth
/// song at 42 s. Before it asks to take over, the new build warms its engine and prepares that song:
/// its engine is sent `Warm` and `Prefetch` for it, and the other player receives the hand-over
/// after (both stamped), so the engine has the song ready when the new build plays it on from the
/// place the answer gives.
#[test]
fn a_new_build_prepares_the_song_before_it_asks_to_take_over() {
    let name = unique_name();
    let songs = ten_songs();
    let id = songs[3].catalog_id.clone().unwrap();
    let old = Stamps::default();
    let headless = stand_in(&name, &songs, false, &old);

    let new = Stamps::default();
    let mut engine = StampedEngine::new(&new);
    let (n, its) = inbox();
    let (started, heard) = control::start_player_prepared(&name, &n, STARTING, WindowLink::new(), &mut engine, &no_state());
    let PlayerStart::Serving { serving, handed } = started else { panic!("the new build serves the pipe: {started:?}") };
    let handed = handed.expect("the player handed over");
    assert!(handed.started, "the song was sent to the engine to play as the answer came");
    assert_eq!(headless.join().unwrap().unwrap(), player::Exit::HandedOver);

    // Warm, then Prefetch, for the song that plays there, at the place it plays at (42 s): the first two
    // things its engine heard.
    let sent = new.lock().unwrap().clone();
    assert!(prepares_at_the_place(&commands(&new), &id), "{:?}", commands(&new));
    // Both before the other player received the hand-over: it is sent Shutdown as it carries it out.
    let received = old.lock().unwrap().iter().find(|(_, c)| *c == Command::Shutdown).map(|(at, _)| *at).expect("the other player carried out the hand-over");
    assert!(sent[0].0 < received && sent[1].0 < received, "prepared at {:?} and {:?}, the hand-over received at {received:?}", sent[0].0, sent[1].0);
    assert_eq!(heard, [EngineEvent::Ready { startup_ms: 1 }, EngineEvent::Prefetched { catalog_id: id.clone() }], "what the engine said while it prepared");

    // The app takes the engine and what it said, and plays on from the place the answer carries.
    let mut app = App::new(FakeCatalog::demo(100), engine, Saved::default());
    app.set_inbox(its);
    for event in heard {
        app.on_engine_event(event);
    }
    // It heard that its engine is up, so its own warm-up has nothing to send.
    app.enable_auto_warm();
    assert_eq!(commands(&new).iter().filter(|c| matches!(c, Command::Warm { .. })).count(), 1, "the engine is warm already: {:?}", commands(&new));
    app.take_handed_over(handed);
    let sent = commands(&new);
    let played = sent.iter().position(|c| matches!(c, Command::Play { catalog_id, position: Some(p) } if *catalog_id == id && *p >= 42.0)).expect("the song plays on from its place");
    assert!(played >= 2, "it plays after it was prepared: {sent:?}");
    assert_eq!(sent.iter().filter(|c| matches!(c, Command::Play { .. })).count(), 1, "the Play went once, as the answer came, and not again as the app took the song in: {sent:?}");
    assert_eq!(app.now_playing().map(|n| n.state), Some("loading".to_owned()), "the song is taken in as one that is starting");
    serving.stop();
}

/// The other player's engine is muted the moment it answers the hand-over, so the new build starts
/// the song as the answer arrives: not once that player has exited and let the pipe go, and not
/// once this one has started up and loaded its plugins. The song is sent at the volume it was heard
/// at, before the Play. What the engine says of it waits in the link until the app has the song in
/// its queue (or it would be dropped as a report of a song nobody asked for), and the app then takes
/// the song in as playing, with no second Play.
#[test]
fn a_new_build_starts_the_song_as_the_answer_comes_and_not_once_the_other_player_has_exited() {
    let name = unique_name();
    let songs = ten_songs();
    let id = songs[3].catalog_id.clone().unwrap();
    let hold = Duration::from_millis(600);
    let old = Stamps::default();
    let headless = stand_in_holding(&name, &songs, false, &old, hold);

    let new = Stamps::default();
    let mut engine = StampedEngine::new(&new);
    let (n, its) = inbox();
    let (started, _heard) = control::start_player_prepared(&name, &n, STARTING, WindowLink::new(), &mut engine, &no_state());
    let served_at = Instant::now();
    let PlayerStart::Serving { serving, handed } = started else { panic!("the new build serves the pipe: {started:?}") };
    let handed = handed.expect("the player handed over");
    assert!(handed.started);
    assert_eq!(headless.join().unwrap().unwrap(), player::Exit::HandedOver);

    let sent = new.lock().unwrap().clone();
    let at = sent.iter().position(|(_, c)| matches!(c, Command::Play { catalog_id, position: Some(p) } if *catalog_id == id && *p >= 42.0)).expect("the song was sent to play");
    // The other player was sent Shutdown as it answered; its engine had gone quiet by the Play.
    let muted = old.lock().unwrap().iter().find(|(_, c)| *c == Command::Shutdown).map(|(at, _)| *at).expect("the other player carried out the hand-over");
    assert!(sent[at].0 >= muted, "nothing plays twice");
    // Sent while that player still held the pipe for `hold`: well before this one served it.
    let early = served_at.duration_since(sent[at].0);
    assert!(early >= hold / 2, "the song was sent {early:?} before the pipe was let go");
    // At the volume it was heard at (the other player's, half), just before.
    assert_eq!(sent[at - 1].1, Command::SetVolume { volume: 0.5 }, "{sent:?}");

    // What the engine says waits until the song is in the queue.
    let mut app = App::new(FakeCatalog::demo(100), engine, Saved::default());
    app.set_inbox(its);
    app.hold_warm_up_for_hand_over();
    app.hold_engine_events_for_started_play();
    app.engine_mut().inner.events.push_back(EngineEvent::Loading { catalog_id: id.clone() });
    app.engine_mut().inner.events.push_back(EngineEvent::Playing { catalog_id: id.clone(), position: 43.0, duration: 200.0, first_audio_ms: Some(40) });
    assert!(!app.poll_engine(), "held until the song is in the queue");
    assert_eq!(app.now_playing(), None);
    app.take_handed_over(handed);
    assert_eq!(app.now_playing().map(|n| n.state), Some("loading".to_owned()));
    assert!(app.poll_engine(), "what it said while the song was starting is heard now");
    assert_eq!(app.now_playing().map(|n| (n.state, n.song.catalog_id)), Some(("playing".to_owned(), Some(id.clone()))));
    assert_eq!(commands(&new).iter().filter(|c| matches!(c, Command::Play { .. })).count(), 1, "one Play");
    serving.stop();
}

/// A window attaches in the loop's first pass, before the song handed over is taken in, and a song
/// lies under its cursor. The app sends the engine nothing in between: a `Prefetch` for the song under
/// the cursor would make the engine drop the song it has built at the place, and the Play would
/// prepare it from nothing. After the Play, prefetching goes on as it does anywhere.
#[test]
fn a_window_that_attaches_before_the_take_over_leaves_the_song_prepared_for_the_play() {
    let name = unique_name();
    let songs = ten_songs();
    let id = songs[3].catalog_id.clone().unwrap();
    let old = Stamps::default();
    let headless = stand_in(&name, &songs, false, &old);

    let new = Stamps::default();
    let mut engine = StampedEngine::new(&new);
    let (n, its) = inbox();
    let (started, heard) = control::start_player_prepared(&name, &n, STARTING, WindowLink::new(), &mut engine, &no_state());
    let PlayerStart::Serving { serving, handed } = started else { panic!("the new build serves the pipe: {started:?}") };
    let handed = handed.expect("the player handed over");
    assert_eq!(headless.join().unwrap().unwrap(), player::Exit::HandedOver);

    // As main.rs begins it: the app on the songs list, which holds a song under the cursor, told it
    // takes over from a player, and told what its engine said while it prepared.
    let mut app = App::new(FakeCatalog::demo(100), engine, Saved { view: View::Songs, ..Saved::default() });
    app.set_inbox(its);
    app.hold_warm_up_for_hand_over();
    for event in heard {
        app.on_engine_event(event);
    }
    // The loop's first pass: the window that started this player attaches, then the take-over comes
    // after the first frame.
    app.window_attached(None);
    app.take_handed_over(handed);

    let sent = commands(&new);
    let played = sent.iter().position(|c| matches!(c, Command::Play { catalog_id, position: Some(p) } if *catalog_id == id && *p >= 42.0)).expect("the song plays on from its place");
    assert!(prepares_at_the_place(&sent, &id), "the song was prepared at the place it plays at: {sent:?}");
    // Between that and the Play the engine is sent no Prefetch (the volume, which the app tells an engine
    // it takes over, does no harm to what is built).
    assert!(sent[2..played].iter().all(|c| !matches!(c, Command::Prefetch { .. } | Command::Warm { .. })), "{sent:?}");
    assert!(
        sent[played + 1..].iter().any(|c| matches!(c, Command::Prefetch { .. })),
        "what the window shows is prefetched once the song plays: {sent:?}"
    );
    serving.stop();

    // The same app with no hand-over waiting does prefetch the song under the cursor as a window
    // attaches, which is what the hold keeps from the engine here.
    let mut other = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved { view: View::Songs, ..Saved::default() });
    other.on_engine_event(EngineEvent::Ready { startup_ms: 1 });
    other.window_attached(None);
    assert!(other.engine_mut().take_sent().iter().any(|c| matches!(c, Command::Prefetch { .. })), "the song under the cursor is prefetched");
}

/// A new build takes over with an audio output chosen in Settings. Its engine link is told that output
/// before the song is prepared, so the song is built on the output it plays on. The player's start that
/// follows, as `main.rs` runs it (Settings' output read right after the app is built, then the folder's
/// plugins, then what was handed over), sends the engine nothing between the take-over's Prefetch and
/// the Play: no SetOutput, which would make the engine build the song again, and no Prefetch or Warm.
/// A first list that comes after without the chosen output sends the default and no Play.
#[test]
fn a_new_build_prepares_the_song_on_the_output_chosen_and_plays_it_without_building_it_again() {
    let root = folder("prepares_on_the_output");
    let state = places(&root).state;
    let chosen = prestissimo_tui::output::Choice { id: "{endpoint}".into(), name: "Headphones".into() };
    prestissimo_tui::state::save_output(&state, Some(&chosen)).unwrap();
    let name = unique_name();
    let songs = ten_songs();
    let id = songs[3].catalog_id.clone().unwrap();
    let old = Stamps::default();
    let headless = stand_in(&name, &songs, false, &old);

    let new = Stamps::default();
    let mut engine = StampedEngine::new(&new);
    let (n, its) = inbox();
    let (started, heard) = control::start_player_prepared(&name, &n, STARTING, WindowLink::new(), &mut engine, &state);
    let PlayerStart::Serving { serving, handed } = started else { panic!("the new build serves the pipe: {started:?}") };
    let handed = handed.expect("the player handed over");
    assert_eq!(headless.join().unwrap().unwrap(), player::Exit::HandedOver);

    // As main.rs begins it (Settings' output read as the app is built), then as the loop's first pass
    // goes on: the folder's plugins, then what was handed over.
    let mut app = App::new(FakeCatalog::demo(100), engine, Saved::default());
    app.resize(200, 60);
    app.set_inbox(its);
    app.set_output_state(state.clone());
    app.hold_warm_up_for_hand_over();
    for event in heard {
        app.on_engine_event(event);
    }
    start_window_plugins(&mut app, &n, &places(&root), None, Some(handed));

    let sent = commands(&new);
    assert_eq!(sent.first(), Some(&Command::SetOutput { device: Some("{endpoint}".into()) }), "the output goes before anything else: {sent:?}");
    assert!(prepares_at_the_place(&sent[1..], &id), "{sent:?}");
    let played = sent.iter().position(|c| matches!(c, Command::Play { catalog_id, position: Some(p) } if *catalog_id == id && *p >= 42.0)).expect("the song plays on from its place");
    assert!(
        sent[3..played].iter().all(|c| !matches!(c, Command::SetOutput { .. } | Command::Prefetch { .. } | Command::Warm { .. })),
        "nothing between the Prefetch and the Play builds the song again: {sent:?}"
    );
    assert!(app.engine().has_output(Some("{endpoint}")), "the output chosen stands");

    // The chosen output was unplugged as the player started: the engine, told it first, built the
    // song on the default by its own look, and the first list, which comes after the song is under
    // way, does not have it. The engine is told the default and nothing more, never a Play that
    // would prepare the song again (the second review's first finding).
    let before = commands(&new).len();
    let speakers = prestissimo_tui::output::OutputDevice { id: "{speakers}".into(), name: "Speakers".into(), default: true };
    n.send(prestissimo_tui::Update::Settings(prestissimo_tui::settings::Outcome::Outputs(Ok(vec![speakers]))));
    app.poll_inbox();
    let after = commands(&new)[before..].to_vec();
    assert_eq!(after.iter().filter(|c| matches!(c, Command::SetOutput { .. })).collect::<Vec<_>>(), [&Command::SetOutput { device: None }], "{after:?}");
    assert!(after.iter().all(|c| !matches!(c, Command::Play { .. } | Command::Stop)), "the song is not started again: {after:?}");
    drop(app);
    serving.stop();

    // So the test cannot pass because Settings sent nothing: a player whose engine link was not told
    // the output tells it as it reads Settings.
    let mut other = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
    other.engine_mut().take_sent();
    other.set_output_state(state.clone());
    assert_eq!(other.engine_mut().take_sent(), [Command::SetOutput { device: Some("{endpoint}".into()) }]);
}

/// A player of another build handed over a song that waits, paused: nothing was prepared for it, and a
/// window that attached first has the song under its cursor prefetched once the hand-over is taken in.
#[test]
fn what_a_window_shows_is_prefetched_once_a_paused_hand_over_is_taken_in() {
    let songs = ten_songs();
    let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved { view: View::Songs, ..Saved::default() });
    app.on_engine_event(EngineEvent::Ready { startup_ms: 1 });
    app.hold_warm_up_for_hand_over();
    app.window_attached(None);
    assert!(app.engine_mut().take_sent().iter().all(|c| !matches!(c, Command::Prefetch { .. })), "held while a hand-over waits");
    app.take_handed_over(HandedOver { songs, current: Some(3), position: 42.0, playing: false, volume: 50, plugin: None, queue_kept: false, started: false });
    assert!(app.engine_mut().take_sent().iter().any(|c| matches!(c, Command::Prefetch { .. })), "prefetched once it is taken in");
}

/// A song that waits, paused, is not prepared: the new build takes over as it did, and its engine
/// hears nothing before the Play.
#[test]
fn a_new_build_prepares_nothing_when_nothing_plays_there() {
    let name = unique_name();
    let songs = ten_songs();
    let old = Stamps::default();
    let headless = stand_in(&name, &songs, true, &old);

    let new = Stamps::default();
    let mut engine = StampedEngine::new(&new);
    let (n, _its) = inbox();
    let (started, heard) = control::start_player_prepared(&name, &n, STARTING, WindowLink::new(), &mut engine, &no_state());
    let PlayerStart::Serving { serving, handed } = started else { panic!("the new build serves the pipe: {started:?}") };
    assert_eq!(handed.map(|h| (h.current, h.playing)), Some((Some(3), false)), "it took over all the same");
    assert_eq!(headless.join().unwrap().unwrap(), player::Exit::HandedOver);
    assert!(heard.is_empty(), "{heard:?}");
    assert!(commands(&new).is_empty(), "nothing was sent to the engine: {:?}", commands(&new));
    serving.stop();
}

/// An engine that does not say the song is prepared does not hold the take-over up for ever: the
/// new build gives up on it after [`control::PREPARE_WAIT`] and asks all the same.
#[test]
fn a_new_build_whose_engine_does_not_answer_takes_over_after_the_wait() {
    let name = unique_name();
    let songs = ten_songs();
    let old = Stamps::default();
    let headless = stand_in(&name, &songs, false, &old);

    let new = Stamps::default();
    let mut engine = StampedEngine::silent(&new);
    let (n, _its) = inbox();
    let t = Instant::now();
    let (started, heard) = control::start_player_prepared(&name, &n, STARTING, WindowLink::new(), &mut engine, &no_state());
    let took = t.elapsed();
    let PlayerStart::Serving { serving, handed } = started else { panic!("the new build serves the pipe: {started:?}") };
    assert!(handed.is_some(), "it took over all the same");
    assert!(heard.is_empty(), "{heard:?}");
    // Warm and Prefetch went, and then, as the answer came, the volume and the Play: the engine said
    // nothing, and the song is sent to it all the same, as the app would have sent it.
    let sent = commands(&new);
    assert!(matches!(sent.as_slice(), [Command::Warm { .. }, Command::Prefetch { .. }, Command::SetVolume { .. }, Command::Play { .. }]), "{sent:?}");
    assert!(took >= control::PREPARE_WAIT && took < control::PREPARE_WAIT + Duration::from_secs(2), "{took:?}");
    assert_eq!(headless.join().unwrap().unwrap(), player::Exit::HandedOver);
    serving.stop();
}

/// With no player to take over from, a new build serves the pipe at once and prepares nothing.
#[test]
fn a_new_build_that_finds_the_pipe_free_prepares_nothing() {
    let name = unique_name();
    let new = Stamps::default();
    let mut engine = StampedEngine::new(&new);
    let (n, _its) = inbox();
    let t = Instant::now();
    let (started, heard) = control::start_player_prepared(&name, &n, STARTING, WindowLink::new(), &mut engine, &no_state());
    let took = t.elapsed();
    let PlayerStart::Serving { serving, handed } = started else { panic!("the new build serves the pipe: {started:?}") };
    assert!(handed.is_none() && heard.is_empty());
    assert!(commands(&new).is_empty(), "{:?}", commands(&new));
    assert!(took < Duration::from_secs(1), "{took:?}");
    serving.stop();
}

/// A player of the new build's own build is not prepared for: the same build is told so as fast as it
/// ever was, with no engine started, and a player of another build is then prepared for as before.
#[test]
fn a_new_build_prepares_nothing_for_a_player_of_its_own_build() {
    let name = unique_name();
    let songs = ten_songs();
    let id = songs[3].catalog_id.clone().unwrap();
    let old = Stamps::default();
    let headless = stand_in(&name, &songs, false, &old);

    let same = Stamps::default();
    let mut engine = StampedEngine::new(&same);
    let (n, _its) = inbox();
    let t = Instant::now();
    let (started, heard) = control::start_player_prepared(&name, &n, SERVING, WindowLink::new(), &mut engine, &no_state());
    let took = t.elapsed();
    assert!(matches!(started, PlayerStart::SameBuild), "{started:?}");
    assert!(heard.is_empty() && commands(&same).is_empty(), "nothing was prepared: {heard:?} {:?}", commands(&same));
    assert!(took < Duration::from_secs(1), "the refusal came after {took:?}");

    // A player of another build is prepared for, and takes over.
    let other = Stamps::default();
    let mut engine = StampedEngine::new(&other);
    let (started, _) = control::start_player_prepared(&name, &n, STARTING, WindowLink::new(), &mut engine, &no_state());
    let PlayerStart::Serving { serving, handed } = started else { panic!("the starting player serves the pipe: {started:?}") };
    assert!(handed.is_some());
    assert!(prepares_at_the_place(&commands(&other), &id), "{:?}", commands(&other));
    headless.join().unwrap().unwrap();
    serving.stop();
}

/// A player that says no build in its `NowPlaying` (one from before it was said, or a window of its
/// own, which refuses a hand-over whoever asks) is not prepared for either: its refusal comes as
/// fast as it ever did, and no engine starts for it.
#[test]
fn a_new_build_prepares_nothing_for_a_player_that_does_not_say_its_build() {
    let name = unique_name();
    let (n, its) = inbox();
    let _serving = control::serve_player_on(&name, n, WindowLink::new()).unwrap();
    let (wake, woken) = channel::<()>();
    its.set_waker(Arc::new(move || {
        let _ = wake.send(());
    }));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Such a window plays a song, says nothing of a build, and answers a hand-over in the words it has
    // always used.
    let window = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let (mut looked, mut asked) = (0, 0);
            while !stop.load(Ordering::Acquire) {
                if woken.recv_timeout(Duration::from_millis(10)).is_ok() {
                    while let Some(update) = its.try_recv() {
                        match update {
                            Update::Control { request: ControlRequest::NowPlaying, reply } => {
                                looked += 1;
                                let song = SongInfo { catalog_id: Some("c3".into()), name: "Song".into(), ..Default::default() };
                                let now = NowPlaying { song, state: "playing".into(), position: 42.0, duration: 200.0, volume_percent: 50 };
                                let _ = reply.send(ControlResponse::NowPlaying { now: Some(now), build: None });
                            }
                            Update::HandOver { claim, reply, .. } => {
                                assert!(claim.take());
                                asked += 1;
                                let _ = reply.send(ControlResponse::Error { message: HAS_A_WINDOW.into() });
                            }
                            _ => {}
                        }
                    }
                }
            }
            (looked, asked)
        })
    };
    let (n, _starting) = inbox();
    let new = Stamps::default();
    let mut engine = StampedEngine::new(&new);
    let t = Instant::now();
    let (started, heard) = control::start_player_prepared(&name, &n, STARTING, WindowLink::new(), &mut engine, &no_state());
    let took = t.elapsed();
    stop.store(true, Ordering::Release);
    assert_eq!(window.join().unwrap(), (1, 1), "it was looked at once and asked once, and played on");
    assert!(matches!(started, PlayerStart::OlderWindow), "{started:?}");
    assert!(heard.is_empty() && commands(&new).is_empty(), "nothing was prepared: {heard:?} {:?}", commands(&new));
    assert!(took < Duration::from_secs(1), "the refusal came after {took:?}");
}

/// The claude.ai relay goes with the player that serves the pipe, as the player's start wires it
/// (`main.rs`): it starts after the player's first frame and is told to stop as its loop ends.
/// In a take-over, the player that hands over stops its relay before it lets the pipe go, and the
/// player that took over starts its own only after that, once its own first frame is out. The
/// relay here is a record of when each was told.
#[test]
fn the_relay_stops_as_a_player_hands_over_and_starts_in_the_player_that_took_over() {
    type Events = Arc<Mutex<Vec<&'static str>>>;
    let name = unique_name();
    let events: Events = Arc::default();
    // Runs a player's loop, as `--headless` does, with a relay told to start and stop.
    fn run_with_relay(app: TestApp, events: &Events, started: &'static str, stopped: &'static str) -> anyhow::Result<player::Exit> {
        let (on_start, on_stop) = (Arc::clone(events), Arc::clone(events));
        let link = WindowLink::new();
        let terminal = Terminal::new(WindowBackend::new(link.clone())).unwrap();
        let parts = Parts {
            link,
            state_path: None,
            queue_path: None,
            media_keys: None,
            after_first_pass: Some(Box::new(move |_: &mut TestApp| on_start.lock().unwrap().push(started))),
            on_loop_end: Some(Box::new(move || on_stop.lock().unwrap().push(stopped))),
        };
        player::run(app, terminal, parts)
    }

    // The headless player of the other build, with its relay running.
    let (ready, is_ready) = channel();
    let headless = {
        let name = name.clone();
        let events = Arc::clone(&events);
        std::thread::spawn(move || {
            let (n, inbox) = inbox();
            let serving = control::serve_player_on(&name, n.clone(), WindowLink::new()).unwrap();
            let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
            app.set_inbox(inbox);
            app.set_headless();
            app.set_build(SERVING);
            assert_eq!(app.handle_control(ControlRequest::Play { songs: ten_songs(), start: 0 }), ControlResponse::Ok);
            ready.send(()).unwrap();
            let exit = run_with_relay(app, &events, "old relay started", "old relay stopped");
            // Its process would exit now, and the pipe with it.
            events.lock().unwrap().push("old player let the pipe go");
            serving.stop();
            exit
        })
    };
    is_ready.recv_timeout(Duration::from_secs(5)).expect("the headless player started");
    let started = Instant::now();
    while !events.lock().unwrap().contains(&"old relay started") {
        assert!(started.elapsed() < Duration::from_secs(5), "the headless player's relay never started");
        std::thread::sleep(Duration::from_millis(5));
    }

    // A player of this build starts and takes over, then runs its loop, and is quit from its icon.
    let (n, inbox) = inbox();
    let PlayerStart::Serving { serving, handed } = control::start_player(&name, &n, STARTING, WindowLink::new()) else {
        panic!("the starting player serves the pipe")
    };
    assert!(handed.is_some(), "the headless player handed over");
    assert_eq!(headless.join().unwrap().unwrap(), player::Exit::HandedOver);
    let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved::default());
    app.set_inbox(inbox);
    app.set_build(STARTING);
    let quitter = {
        let (n, events) = (n.clone(), Arc::clone(&events));
        std::thread::spawn(move || {
            let started = Instant::now();
            while !events.lock().unwrap().contains(&"new relay started") {
                assert!(started.elapsed() < Duration::from_secs(5), "the new player's relay never started");
                std::thread::sleep(Duration::from_millis(5));
            }
            n.send(Update::Tray(prestissimo_tui::tray::TrayAction::Quit));
        })
    };
    assert_eq!(run_with_relay(app, &events, "new relay started", "new relay stopped").unwrap(), player::Exit::Quit);
    quitter.join().unwrap();
    serving.stop();
    assert_eq!(
        *events.lock().unwrap(),
        ["old relay started", "old relay stopped", "old player let the pipe go", "new relay started", "new relay stopped"],
        "one relay at a time, and the new player's after the old one stopped"
    );
}
