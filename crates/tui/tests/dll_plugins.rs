//! DLL plugins in the player: the stand-in plugin's DLL, loaded from a plugins folder of its own
//! for each test, runs as a mode beside Apple Music with a `FakeCatalog` and a `RecordingEngine`.
//! What it publishes comes back through the inbox, as in the real player: each wake drains the
//! inbox and draws at most once.
//!
//! Cargo builds the stand-in's DLL beside this test program. The folders go under cargo's target
//! folder, so `cargo clean` removes what a test leaves.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use prestissimo_plugin::serde_json::json;
use prestissimo_plugin::{Body, ControlAnswer, ControlOp, HostAnswer, HostCall, Line, PlaybackState, Screen, SongRating, SongRef, Span, Tone};
use prestissimo_pluginhost::{AudioOutput, Bridge, Found, NullOutput, Services};
use prestissimo_protocol::{Command, Event as EngineEvent};
use prestissimo_tui::app::settings::Item;
use prestissimo_tui::plugin_bridge::TuiBridge;
use prestissimo_tui::plugins_dll::{load_plugins, start_window_plugins, LoadState, PluginPlaces};
use prestissimo_tui::inbox::MediaKey;
use prestissimo_tui::{inbox, state, ui, App, FakeCatalog, Notifier, RecordingEngine, Saved, View};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const W: u16 = 200;
const H: u16 = 60;

type TestApp = App<FakeCatalog, RecordingEngine>;

/// The stand-in plugin's DLL, built by cargo beside this test program.
fn fixture_dll() -> PathBuf {
    let dll = std::env::current_exe().unwrap().parent().unwrap().join("prestissimo_plugin_fixture.dll");
    assert!(dll.is_file(), "{} is missing: cargo builds it as a dev-dependency", dll.display());
    dll
}

/// A test's own folder: a plugins folder in it, and the player's state file beside that. The DLLs
/// in it stay loaded until the test program exits, so it is emptied when the next run starts.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let base = std::path::absolute(env!("CARGO_TARGET_TMPDIR")).expect("an absolute temp folder").join("tui-dll-plugins");
        let mut root = base.join(name);
        let _ = std::fs::remove_dir_all(&root);
        if root.exists() {
            // Another run still holds a DLL in it.
            root = base.join(format!("{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
        }
        std::fs::create_dir_all(root.join("plugins")).unwrap();
        Folder(root)
    }

    fn plugins(&self) -> PathBuf {
        self.0.join("plugins")
    }

    fn state(&self) -> PathBuf {
        self.0.join("state.json")
    }

    /// A folder `name` in the plugins folder with this manifest, and no DLL.
    fn manifest(&self, name: &str, text: &str) -> PathBuf {
        let dir = self.plugins().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("manifest.toml"), text).unwrap();
        dir
    }

    /// A copy of the stand-in under this id, named "Stand-in <id>".
    fn plugin(&self, id: &str, mode: bool) {
        let dir = self.manifest(id, &manifest(id, 1, mode));
        std::fs::copy(fixture_dll(), dir.join(format!("{id}.dll"))).unwrap();
    }

    /// The settings plugin `id` starts with, as an earlier run left them in its data folder.
    fn preset(&self, id: &str, settings: prestissimo_plugin::serde_json::Value) {
        let dir = self.0.join("data").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
    }
}

fn manifest(id: &str, api: u32, mode: bool) -> String {
    format!(
        "id = \"{id}\"\nname = \"Stand-in {id}\"\nversion = \"1.0.0\"\napi = {api}\nauthor = \"latticelabs-au\"\ndescription = \"A stand-in for the tests\"\nrepository = \"https://github.com/latticelabs-au/prestissimo\"\nmode = {mode}\n"
    )
}

/// The player with the folder's plugins loaded as `main.rs` loads them, and the plugins' log.
struct Player {
    app: TestApp,
    /// Each time the inbox wakes the player's loop.
    wakes: Receiver<()>,
    logs: Arc<Mutex<Vec<(usize, String)>>>,
    services: Arc<Services>,
    status: Vec<(Found, LoadState)>,
    /// The audio endpoint each player the service made was asked to open (None: the default).
    outputs: Arc<Mutex<Vec<Option<String>>>>,
    /// Set, it makes the next player the service opens an output that loses its device on its
    /// third write and plays on from the default output.
    unplug: Arc<AtomicBool>,
    /// How many times such an output was opened (the second is the fall back).
    unplugged_opens: Arc<AtomicUsize>,
    _notifier: Notifier,
}

/// A silent output that, when armed, fails on its third write and is opened again on the
/// default output, as a book does when its headphones are unplugged.
struct Unplugging {
    inner: NullOutput,
    writes: u32,
    armed: bool,
    opens: Arc<AtomicUsize>,
}

impl AudioOutput for Unplugging {
    fn open(&mut self, format: prestissimo_pluginhost::Format) -> Result<(), prestissimo_pluginhost::Error> {
        if self.armed {
            self.opens.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.open(format)
    }
    fn writable(&mut self) -> Result<usize, prestissimo_pluginhost::Error> {
        self.inner.writable()
    }
    fn queued(&mut self) -> Result<usize, prestissimo_pluginhost::Error> {
        self.inner.queued()
    }
    fn write(&mut self, samples: &[f32]) -> Result<(), prestissimo_pluginhost::Error> {
        self.writes += 1;
        if self.armed && self.writes == 3 {
            return Err(prestissimo_pluginhost::Error::new(prestissimo_pluginhost::ErrorKind::Output, "The audio device was disconnected."));
        }
        self.inner.write(samples)
    }
    fn start(&mut self) -> Result<(), prestissimo_pluginhost::Error> {
        self.inner.start()
    }
    fn stop(&mut self) -> Result<(), prestissimo_pluginhost::Error> {
        self.inner.stop()
    }
    fn reset(&mut self) -> Result<(), prestissimo_pluginhost::Error> {
        self.inner.reset()
    }
    fn wait(&mut self, wake: &prestissimo_pluginhost::Wake, timeout: Duration) {
        self.inner.wait(wake, timeout)
    }
    fn close(&mut self) {
        self.inner.close()
    }
}

fn player(plugins: &Path, off: &[String]) -> Player {
    player_with(plugins, off, None)
}

/// [`player`], with an in-process plugin added first when given.
fn player_with(plugins: &Path, off: &[String], built_in: Option<Box<dyn prestissimo_tui::inproc::Plugin>>) -> Player {
    let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved { view: View::Songs, sidebar: false, ..Saved::default() });
    app.resize(W, H);
    let (notifier, inbox) = inbox();
    let (wake, wakes) = channel();
    inbox.set_waker(Arc::new(move || {
        let _ = wake.send(());
    }));
    app.set_inbox(inbox);
    if let Some(plugin) = built_in {
        app.add_plugin(plugin, &notifier);
    }
    let logs = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&logs);
    // The player service plays to a silent output, in real time. The plugins' data folders are
    // beside the plugins folder, never in %APPDATA%.
    let outputs: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let asked = Arc::clone(&outputs);
    let unplug: Arc<AtomicBool> = Arc::default();
    let unplugged_opens: Arc<AtomicUsize> = Arc::default();
    let (arm, opens) = (Arc::clone(&unplug), Arc::clone(&unplugged_opens));
    let silent: prestissimo_pluginhost::OutputFactory = Arc::new(move |device| {
        asked.lock().unwrap().push(device.map(str::to_owned));
        let armed = arm.swap(false, Ordering::SeqCst);
        Box::new(Unplugging { inner: NullOutput::paced(1.0), writes: 0, armed, opens: Arc::clone(&opens) }) as Box<dyn AudioOutput>
    });
    let data = plugins.parent().unwrap().join("data");
    let services = Arc::new(Services::with_output(Arc::new(TuiBridge::new(notifier.clone())), move |plugin, line: &str| sink.lock().unwrap().push((plugin, line.to_string())), silent).with_data_root(data));
    let taken: Vec<String> = app.plugin_ids().map(str::to_owned).collect();
    let (loaded, status) = load_plugins(plugins, off, &taken, taken.len(), &services, |_, _| {});
    for plugin in loaded {
        app.add_plugin(Box::new(plugin), &notifier);
    }
    // As add_dll_plugins does: what plays reaches the plugins that watch.
    app.set_plugin_host(Arc::clone(&services));
    app.set_plugins_folder(plugins.to_path_buf());
    app.set_plugin_status(status.clone());
    Player { app, wakes, logs, services, status, outputs, unplug, unplugged_opens, _notifier: notifier }
}

impl Player {
    fn key(&mut self, code: KeyCode) {
        self.app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        self.app.prepare();
    }

    fn buffer(&self) -> Buffer {
        let area = Rect::new(0, 0, W, H);
        let mut buf = Buffer::empty(area);
        ui::draw(&mut buf, area, &self.app);
        buf
    }

    fn screen(&self) -> Vec<String> {
        let buf = self.buffer();
        (0..H).map(|y| line(&buf, y)).collect()
    }

    /// Handles what the plugins send, as the player's loop does, until the screen shows `what`.
    fn until_shown(&mut self, what: &str, within: Duration) -> Vec<String> {
        let deadline = Instant::now() + within;
        loop {
            self.app.poll_inbox();
            let screen = self.screen();
            if screen.iter().any(|l| l.contains(what)) {
                return screen;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "the screen never showed {what:?}:\n{}", screen.join("\n"));
            let _ = self.wakes.recv_timeout(left);
        }
    }

    /// Handles what comes, as the player's loop does, until `done` holds.
    fn until(&mut self, within: Duration, done: impl Fn(&Player) -> bool) {
        let deadline = Instant::now() + within;
        loop {
            self.app.poll_inbox();
            if done(self) {
                return;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "it never happened:\n{}", self.screen().join("\n"));
            let _ = self.wakes.recv_timeout(left.min(Duration::from_millis(20)));
        }
    }

    /// Waits for the plugins' log to have this line.
    fn until_logged(&self, plugin: usize, line: &str) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !self.logs.lock().unwrap().iter().any(|(p, l)| *p == plugin && l == line) {
            assert!(Instant::now() < deadline, "never logged {line:?}: {:?}", self.logs.lock().unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Opens Settings and puts the cursor on `item`.
    fn select(&mut self, item: Item) {
        if !self.app.settings_open() {
            self.key(KeyCode::Char(','));
        }
        self.key(KeyCode::Home);
        for _ in 0..100 {
            if self.app.settings_selected() == Some(item) {
                return;
            }
            self.key(KeyCode::Down);
        }
        panic!("{item:?} cannot be selected:\n{}", self.screen().join("\n"));
    }

    /// The first line under the top row (whose mode label names plugins) with `what`.
    fn line_with(&self, what: &str) -> String {
        self.screen().into_iter().skip(1).find(|l| l.contains(what)).unwrap_or_else(|| panic!("no line with {what:?}:\n{}", self.screen().join("\n")))
    }

    /// The hint row at the bottom.
    fn hints(&self) -> String {
        self.screen()[H as usize - 1].clone()
    }
}

/// An in-process plugin, with this id and no mode.
struct BuiltIn(&'static str);

impl prestissimo_tui::inproc::Plugin for BuiltIn {
    fn title(&self) -> &str {
        "Built in"
    }
    fn id(&self) -> &str {
        self.0
    }
    fn attach(&mut self, _mailbox: prestissimo_tui::inproc::Mailbox) {}
    fn has_mode(&self) -> bool {
        false
    }
    fn open(&mut self) {}
    fn close(&mut self) {}
    fn holds_audio(&self) -> bool {
        false
    }
    fn key(&mut self, _key: KeyEvent) -> prestissimo_tui::inproc::Reply {
        prestissimo_tui::inproc::Reply::Ignored
    }
    fn message(&mut self, _message: Box<dyn std::any::Any + Send>) {}
    fn draw(&self, _buf: &mut Buffer, _area: Rect, _now: Instant) {}
    fn now_playing(&self, _now: Instant) -> Option<prestissimo_tui::inproc::NowPlaying> {
        None
    }
    fn command(&mut self, _command: prestissimo_tui::inproc::Command) -> Result<(), String> {
        Err("Nothing plays.".into())
    }
}

fn text_screen(header: &str) -> Screen {
    Screen { header: Some(header.into()), body: Body::Text(vec![Line { spans: vec![Span { text: "Body".into(), tone: Tone::Normal }] }]), actions: Vec::new(), back: None, ..Screen::default() }
}

/// Held by the tests that measure time, so none of them shares the CPU with another.
fn budget_lock() -> std::sync::MutexGuard<'static, ()> {
    static BUDGET: Mutex<()> = Mutex::new(());
    BUDGET.lock().unwrap_or_else(|e| e.into_inner())
}

fn line(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

#[test]
fn a_dll_plugin_is_a_mode_on_zero_and_draws_its_screen() {
    let folder = Folder::new("mode");
    folder.plugin("fixture", true);
    let mut p = player(&folder.plugins(), &[]);
    assert_eq!(p.status.len(), 1);
    assert_eq!(p.status[0].1, LoadState::Loaded);
    assert_eq!(p.app.plugin_titles().collect::<Vec<_>>(), ["Stand-in fixture"]);
    assert!(p.screen()[0].contains("0 Stand-in fixture"), "the mode label names it: {}", p.screen()[0]);

    p.key(KeyCode::Char('0'));
    let screen = p.until_shown("Row 3", Duration::from_secs(2));
    assert!(screen[0].contains("prestissimo") && screen[0].contains("Stand-in fixture"), "{}", screen[0]);
    // Under the player's top row: the plugin's header, a rule, then its three rows.
    assert!(screen[1].contains("fixture"), "{}", screen[1]);
    assert!(screen[2].starts_with('─'), "{}", screen[2]);
    assert_eq!(screen.iter().filter(|l| l.contains("Row ")).count(), 3, "{}", screen.join("\n"));
    assert!(screen[H as usize - 1].contains("p play") && screen[H as usize - 1].contains("0 Apple Music"), "{}", screen[H as usize - 1]);
    p.until_logged(0, r#"event {"kind":"mode_opened"}"#);

    // 0 again: Apple Music, and the plugin hears its mode close.
    p.key(KeyCode::Char('0'));
    assert!(p.app.open_plugin_screen().is_none());
    p.until_logged(0, r#"event {"kind":"mode_closed"}"#);
}

/// A WAV file of silence at 8 kHz, mono, 16-bit.
fn wav(seconds: u32) -> Vec<u8> {
    let rate = 8000u32;
    let data = rate * 2 * seconds;
    let mut v = Vec::new();
    v.extend(b"RIFF");
    v.extend((36 + data).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(rate.to_le_bytes());
    v.extend((rate * 2).to_le_bytes());
    v.extend(2u16.to_le_bytes());
    v.extend(16u16.to_le_bytes());
    v.extend(b"data");
    v.extend(data.to_le_bytes());
    v.extend(std::iter::repeat_n(0u8, data as usize));
    v
}

#[test]
fn a_plugin_playing_pauses_apple_music_and_the_media_keys_reach_it() {
    let folder = Folder::new("plays");
    folder.plugin("fixture", true);
    let book = folder.0.join("book.wav");
    std::fs::write(&book, wav(30)).unwrap();
    let mut p = player(&folder.plugins(), &[]);

    // Apple Music plays a song.
    let first = p.app.catalog().all_songs().iter().position(|s| s.catalog_id.is_some()).unwrap();
    for _ in 0..first {
        p.key(KeyCode::Char('j'));
    }
    p.key(KeyCode::Enter);
    let id = p.app.now_playing().and_then(|n| n.song.catalog_id).unwrap();
    p.app.on_engine_event(EngineEvent::Playing { catalog_id: id, position: 42.0, duration: 200.0, first_audio_ms: None });
    p.app.engine_mut().take_sent();

    // The stand-in plays a book through the player service, from its mode.
    for (key, value) in [("track", json!(book.to_string_lossy())), ("title", json!("A Book"))] {
        assert_eq!(p.services.answer(0, HostCall::SetSetting { key: key.into(), value }), HostAnswer::Ok);
    }
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    p.key(KeyCode::Char('p'));
    p.until(Duration::from_secs(5), |p| p.app.engine().sent.contains(&Command::Pause));
    assert_eq!(p.app.engine_mut().take_sent(), [Command::Pause], "Apple Music paused where it was, and nothing else");
    assert_eq!(p.services.player().holder(), Some(0));
    // Its mode shows what plays, above the hints, and the mode label marks it.
    p.until_shown("A Book · Fixture", Duration::from_secs(2));
    assert!(p.screen()[0].contains("Stand-in fixture ▶"), "{}", p.screen()[0]);
    assert!(p.app.wants_tick(), "its progress moves while it plays");
    p.until_logged(0, r#"event {"kind":"player","value":{"kind":"playing","value":{"at":0.0}}}"#);

    // The media keys reach the book, from Apple Music's mode too.
    p.key(KeyCode::Char('0'));
    assert!(p.app.open_plugin_screen().is_none());
    p.app.handle_media_key(MediaKey::PlayPause);
    assert!(!p.services.player().now().unwrap().1.playing, "the book paused at once");
    let now = p.app.now_playing().unwrap();
    assert_eq!((now.song.name.as_str(), now.state.as_str()), ("A Book", "paused"));
    p.until(Duration::from_secs(2), |p| p.logs.lock().unwrap().iter().any(|(_, l)| l.starts_with(r#"event {"kind":"player","value":{"kind":"paused""#)));
    assert!(p.app.engine_mut().take_sent().is_empty(), "Apple Music stays paused");
    p.app.handle_media_key(MediaKey::PlayPause);
    assert!(p.services.player().now().unwrap().1.playing);

    // Apple Music playing again (Enter on a song: Space is the book's while it is heard) pauses
    // the book, and takes the media keys back.
    p.key(KeyCode::Enter);
    assert!(p.app.engine().sent.iter().any(|c| matches!(c, Command::Resume | Command::Play { .. })), "{:?}", p.app.engine().sent);
    assert!(!p.services.player().now().unwrap().1.playing, "the book paused first");
    assert_eq!(p.services.player().holder(), Some(0), "and kept its place");
    let id = p.app.now_playing().and_then(|n| n.song.catalog_id).unwrap();
    p.app.on_engine_event(EngineEvent::Playing { catalog_id: id, position: 1.0, duration: 200.0, first_audio_ms: None });
    p.app.engine_mut().take_sent();
    p.app.handle_media_key(MediaKey::PlayPause);
    assert_eq!(p.app.engine_mut().take_sent(), [Command::Pause], "the media key went to Apple Music");
    assert!(!p.services.player().now().unwrap().1.playing, "and not to the book");
    p.services.player().command(0, prestissimo_plugin::PlayerCommand::Stop).unwrap();
}

/// In a plugin's mode, the player's keys reach the book the player service plays for it, when
/// its screen does not use them: Space, the skips, the speed, the volume and mute. A key the
/// screen has as an action stays the plugin's.
#[test]
fn in_a_plugins_mode_the_player_keys_reach_its_book_when_the_screen_does_not_use_them() {
    let folder = Folder::new("player_keys");
    folder.plugin("fixture", true);
    let book = folder.0.join("book.wav");
    std::fs::write(&book, wav(120)).unwrap();
    let mut p = player(&folder.plugins(), &[]);
    for (key, value) in [("track", json!(book.to_string_lossy())), ("title", json!("A Book")), ("length", json!(120.0))] {
        assert_eq!(p.services.answer(0, HostCall::SetSetting { key: key.into(), value }), HostAnswer::Ok);
    }
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    p.key(KeyCode::Char('p'));
    p.until(Duration::from_secs(5), |p| p.services.player().now().is_some_and(|(_, now)| now.playing));
    p.until_logged(0, r#"event {"kind":"player","value":{"kind":"playing","value":{"at":0.0}}}"#);
    let now = |p: &Player| p.services.player().now().unwrap().1;

    // Space pauses, a held Space does nothing more, and Space again plays on.
    p.key(KeyCode::Char(' '));
    assert!(!now(&p).playing, "Space paused the book");
    p.app.handle_key(KeyEvent::new_with_kind(KeyCode::Char(' '), KeyModifiers::NONE, crossterm::event::KeyEventKind::Repeat));
    assert!(!now(&p).playing, "a held Space toggles nothing");
    p.key(KeyCode::Char(' '));
    assert!(now(&p).playing, "Space again plays on");
    p.key(KeyCode::Char(' '));
    assert!(!now(&p).playing);

    // Right moves on what the request skips forward (30 s), Left back what it skips back (10 s).
    let at = now(&p).position;
    p.key(KeyCode::Right);
    assert!((now(&p).position - (at + 30.0)).abs() < 0.5, "{at} then {}", now(&p).position);
    p.key(KeyCode::Left);
    assert!((now(&p).position - (at + 20.0)).abs() < 0.5, "{at} then {}", now(&p).position);

    // ] is a tenth faster, and the plugin hears the speed; [ a tenth slower.
    p.key(KeyCode::Char(']'));
    assert_eq!(now(&p).speed, 1.1);
    p.until_logged(0, r#"event {"kind":"player","value":{"kind":"speed","value":{"speed":1.1}}}"#);
    p.key(KeyCode::Char('['));
    assert_eq!(now(&p).speed, 1.0);
    // - and _ are 5 quieter, + and = 5 louder, m mutes: the player's one volume, which the book
    // plays at, and which the plugin hears.
    let start = p.app.volume_percent();
    p.key(KeyCode::Char('-'));
    p.key(KeyCode::Char('_'));
    assert_eq!(now(&p).volume, start - 10, "the book plays at the player's volume");
    p.until_logged(0, &format!(r#"event {{"kind":"player","value":{{"kind":"volume","value":{{"volume":{}}}}}}}"#, start - 10));
    p.key(KeyCode::Char('m'));
    assert_eq!(now(&p).volume, 0, "muted: the book is silent too");
    p.key(KeyCode::Char('m'));
    assert_eq!(now(&p).volume, start - 10, "and comes back");
    for _ in 0..30 {
        p.key(KeyCode::Char('+'));
    }
    assert_eq!(now(&p).volume, 100, "never past 100");
    p.key(KeyCode::Char('='));
    assert_eq!(now(&p).volume, 100);

    // p is the stand-in's own action (play), never the player's Previous: it hears it again.
    let actions = |p: &Player| p.logs.lock().unwrap().iter().filter(|(_, l)| l.starts_with(r#"event {"kind":"action","value":{"key":"p""#)).count();
    assert_eq!(actions(&p), 1);
    p.key(KeyCode::Char('p'));
    p.until(Duration::from_secs(2), |p| actions(p) == 2);
    p.services.player().command(0, prestissimo_plugin::PlayerCommand::Stop).unwrap();
}

/// What [`Speaker`] plays and was told.
#[derive(Default)]
struct Sound {
    holds: bool,
    playing: bool,
    commands: Vec<prestissimo_tui::inproc::Command>,
    mailbox: Option<prestissimo_tui::inproc::Mailbox>,
    /// Its speed and when it started, when its place moves as it plays; otherwise it stays at
    /// 10 s, at 1x.
    pace: Option<(f64, Instant)>,
}

/// An in-process plugin, without a mode, that plays audio of its own, as the Audiobooks plugin
/// once did: it starts or lets go when its thread says so, and pauses at once when told.
#[derive(Clone, Default)]
struct Speaker(Arc<Mutex<Sound>>);

impl Speaker {
    /// Its thread starts playing (or, with `false`, lets go), and the player hears of it.
    fn plays(&self, p: &mut Player, on: bool) {
        let mailbox = {
            let mut s = self.0.lock().unwrap();
            s.holds = on;
            s.playing = on;
            s.mailbox.clone().unwrap()
        };
        // The mailbox posts to the inbox at once.
        mailbox.send(());
        p.app.poll_inbox();
    }

    fn commands(&self) -> Vec<prestissimo_tui::inproc::Command> {
        self.0.lock().unwrap().commands.clone()
    }

    fn playing(&self) -> bool {
        self.0.lock().unwrap().playing
    }
}

impl prestissimo_tui::inproc::Plugin for Speaker {
    fn title(&self) -> &str {
        "Speaker"
    }
    fn id(&self) -> &str {
        "speaker"
    }
    fn attach(&mut self, mailbox: prestissimo_tui::inproc::Mailbox) {
        self.0.lock().unwrap().mailbox = Some(mailbox);
    }
    fn has_mode(&self) -> bool {
        false
    }
    fn open(&mut self) {}
    fn close(&mut self) {}
    fn holds_audio(&self) -> bool {
        self.0.lock().unwrap().holds
    }
    fn key(&mut self, _key: KeyEvent) -> prestissimo_tui::inproc::Reply {
        prestissimo_tui::inproc::Reply::Ignored
    }
    fn message(&mut self, _message: Box<dyn std::any::Any + Send>) {}
    fn draw(&self, _buf: &mut Buffer, _area: Rect, _now: Instant) {}
    fn now_playing(&self, _now: Instant) -> Option<prestissimo_tui::inproc::NowPlaying> {
        let s = self.0.lock().unwrap();
        s.holds.then(|| prestissimo_tui::inproc::NowPlaying {
            song: prestissimo_tui::inproc::SongInfo { name: "Speaker song".into(), album: "Speaker album".into(), artist: "Speaker artist".into(), duration_ms: 300_000, catalog_id: None, rating: None },
            state: if s.playing { "playing" } else { "paused" }.into(),
            position: match s.pace {
                Some((speed, since)) if s.playing => 10.0 + since.elapsed().as_secs_f64() * speed,
                _ => 10.0,
            },
            duration: 300.0,
            volume_percent: 100,
        })
    }
    fn speed(&self) -> f64 {
        self.0.lock().unwrap().pace.map_or(1.0, |(speed, _)| speed)
    }
    fn command(&mut self, command: prestissimo_tui::inproc::Command) -> Result<(), String> {
        use prestissimo_tui::inproc::Command as C;
        let mut s = self.0.lock().unwrap();
        s.commands.push(command);
        match command {
            C::Pause => s.playing = false,
            C::Play => s.playing = true,
            C::PlayPause => s.playing = !s.playing,
            _ => {}
        }
        Ok(())
    }
}

/// Two plugins that play: an in-process one with audio of its own, and the stand-in through the
/// player service. Whichever starts pauses Apple Music and the other, and takes the media keys;
/// Apple Music about to play pauses whichever plays.
#[test]
fn one_source_plays_at_a_time_and_the_media_keys_follow_the_plugin_that_started_last() {
    use prestissimo_tui::inproc::Command as To;
    let folder = Folder::new("two_sources");
    folder.plugin("fixture", true);
    let book = folder.0.join("book.wav");
    std::fs::write(&book, wav(30)).unwrap();
    let speaker = Speaker::default();
    let mut p = player_with(&folder.plugins(), &[], Some(Box::new(speaker.clone())));
    let book_playing = |p: &Player| p.services.player().now().is_some_and(|(_, now)| now.playing);
    for (key, value) in [("track", json!(book.to_string_lossy())), ("title", json!("A Book"))] {
        assert_eq!(p.services.answer(1, HostCall::SetSetting { key: key.into(), value }), HostAnswer::Ok);
    }

    // Apple Music plays a song, then the in-process plugin starts: the song pauses.
    let first = p.app.catalog().all_songs().iter().position(|s| s.catalog_id.is_some()).unwrap();
    for _ in 0..first {
        p.key(KeyCode::Char('j'));
    }
    p.key(KeyCode::Enter);
    let id = p.app.now_playing().and_then(|n| n.song.catalog_id).unwrap();
    p.app.on_engine_event(EngineEvent::Playing { catalog_id: id, position: 42.0, duration: 200.0, first_audio_ms: None });
    p.app.engine_mut().take_sent();
    speaker.plays(&mut p, true);
    assert_eq!(p.app.engine_mut().take_sent(), [Command::Pause]);
    assert_eq!(p.app.now_playing().unwrap().song.name, "Speaker song");

    // The stand-in, numbered after it, plays a book: the in-process plugin pauses, and the media
    // keys reach the book.
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    p.key(KeyCode::Char('p'));
    p.until(Duration::from_secs(5), |p| book_playing(p) && p.app.now_playing().is_some_and(|n| n.song.name == "A Book"));
    assert_eq!(speaker.commands(), [To::Pause], "the in-process plugin paused for the book");
    assert!(!speaker.playing());
    assert!(p.screen()[0].contains("Stand-in fixture ▶"), "{}", p.screen()[0]);
    p.app.handle_media_key(MediaKey::PlayPause);
    assert!(!book_playing(&p), "the media key paused the book");
    p.app.handle_media_key(MediaKey::PlayPause);
    assert!(book_playing(&p));
    assert_eq!(speaker.commands(), [To::Pause], "nothing more reached the in-process plugin");

    // The in-process plugin starts again on its own: the book pauses, and the keys follow it.
    speaker.plays(&mut p, true);
    assert!(!book_playing(&p), "the book paused for it");
    assert_eq!(p.services.player().holder(), Some(1), "and kept its place");
    assert_eq!(p.app.now_playing().unwrap().song.name, "Speaker song");
    p.app.handle_media_key(MediaKey::PlayPause);
    assert_eq!(speaker.commands().last(), Some(&To::PlayPause));
    assert!(!speaker.playing() && !book_playing(&p), "the key paused it, and the book stayed paused");
    p.app.handle_media_key(MediaKey::PlayPause);
    assert!(speaker.playing() && !book_playing(&p));
    assert!(p.app.engine_mut().take_sent().is_empty(), "Apple Music stayed paused throughout");

    // Apple Music about to play pauses what plays, and takes the keys back.
    p.key(KeyCode::Char('0'));
    p.key(KeyCode::Enter);
    assert!(p.app.engine().sent.iter().any(|c| matches!(c, Command::Resume | Command::Play { .. })), "{:?}", p.app.engine().sent);
    assert!(!speaker.playing() && !book_playing(&p));
    assert!(p.app.now_playing().unwrap().song.catalog_id.is_some(), "what is heard is Apple Music's");
    p.services.player().command(1, prestissimo_plugin::PlayerCommand::Stop).unwrap();
}

/// A plugin playing its own audio reports its place each second, its mode on screen: the player
/// wakes only for news, and redraws only when what shows changed (the mode label's mark, or the
/// song the one bar names), never for a position report.
#[test]
fn a_plugins_own_audio_reports_wake_and_redraw_the_player_only_for_what_shows() {
    use prestissimo_plugin::Playing;
    let folder = Folder::new("reports");
    folder.plugin("fixture", true);
    let mut p = player(&folder.plugins(), &[]);
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let quiet = |p: &mut Player| {
        p.app.poll_inbox();
        p.app.take_dirty();
        while p.wakes.try_recv().is_ok() {}
    };
    // Reports a song; true when the player woke for it, then whether it would redraw.
    let report = |p: &mut Player, title: &str, position: f64, state: PlaybackState, at_ms: u64| -> (bool, bool) {
        let playing = Playing { source: "fixture".into(), title: title.into(), artist: "A".into(), album: "B".into(), length: 200.0, position, state, at_ms, speed: 1.0 };
        assert_eq!(p.services.answer(0, HostCall::ReportPlaying(Some(playing))), HostAnswer::Ok);
        let woke = p.wakes.recv_timeout(Duration::from_millis(200)).is_ok();
        p.app.poll_inbox();
        (woke, p.app.take_dirty())
    };
    quiet(&mut p);
    assert_eq!(report(&mut p, "Song A", 0.0, PlaybackState::Playing, at), (true, true), "it plays: the mode label marks it");
    assert!(p.screen()[0].contains("Stand-in fixture ▶"), "{}", p.screen()[0]);
    assert_eq!(p.app.now_playing().unwrap().song.name, "Song A", "the overlay and AI clients hear it");
    for s in 1..=5u64 {
        assert_eq!(report(&mut p, "Song A", s as f64, PlaybackState::Playing, at + s * 1000), (false, false), "playing on, at {s} s");
    }
    assert_eq!(report(&mut p, "Song B", 0.0, PlaybackState::Playing, at + 6_000), (true, true), "another song: news, and the one bar shows its title");
    assert_eq!(p.app.now_playing().unwrap().song.name, "Song B");
    assert_eq!(report(&mut p, "Song B", 1.0, PlaybackState::Paused, at + 7_000), (true, true), "paused: the mark goes");
    assert!(!p.screen()[0].contains("▶"), "{}", p.screen()[0]);
}

/// A plugin's own audio, reported as playing, moves the bar's time in Apple Music's mode too: the
/// player ticks while it plays and stops when it pauses.
#[test]
fn a_plugins_reported_audio_ticks_the_bar_in_every_mode_while_it_plays() {
    use prestissimo_plugin::Playing;
    let folder = Folder::new("report_tick");
    folder.plugin("fixture", true);
    let mut p = player(&folder.plugins(), &[]);
    assert!(p.app.open_plugin_screen().is_none(), "Apple Music's mode is on screen");
    assert!(!p.app.wants_tick());
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let report = |p: &mut Player, state: PlaybackState| {
        let playing = Playing { source: "fixture".into(), title: "Own song".into(), artist: "A".into(), album: "B".into(), length: 200.0, position: 10.0, state, at_ms: at, speed: 1.0 };
        assert_eq!(p.services.answer(0, HostCall::ReportPlaying(Some(playing))), HostAnswer::Ok);
        p.app.poll_inbox();
    };
    report(&mut p, PlaybackState::Playing);
    assert!(p.app.wants_tick(), "the song heard moves the bar");
    p.app.take_dirty();
    p.app.on_tick(std::time::Instant::now());
    assert!(p.app.take_dirty(), "a tick redraws the bar");
    report(&mut p, PlaybackState::Paused);
    assert!(!p.app.wants_tick(), "no timer once it is paused");
}

/// A plugin playing its own audio reports from its audio thread. Apple Music about to play
/// pauses it, taken as done at once. A report it sent before its own thread handled that Pause
/// still says it plays: it is out of date, and never pauses Apple Music again.
#[test]
fn a_report_sent_before_a_plugin_handled_its_pause_never_pauses_apple_music_again() {
    use prestissimo_plugin::{Event, Playing, TransportCommand};
    let folder = Folder::new("late_report");
    folder.plugin("fixture", true);
    let mut p = player(&folder.plugins(), &[]);
    let report = |p: &Player, position: f64, state: PlaybackState| {
        let playing = Playing { source: "fixture".into(), title: "Own song".into(), artist: "A".into(), album: "B".into(), length: 200.0, position, state, at_ms: 0, speed: 1.0 };
        assert_eq!(p.services.answer(0, HostCall::ReportPlaying(Some(playing))), HostAnswer::Ok);
    };

    // Apple Music plays a song, then the plugin starts its own audio: the song pauses.
    let first = p.app.catalog().all_songs().iter().position(|s| s.catalog_id.is_some()).unwrap();
    for _ in 0..first {
        p.key(KeyCode::Char('j'));
    }
    p.key(KeyCode::Enter);
    let id = p.app.now_playing().and_then(|n| n.song.catalog_id).unwrap();
    p.app.on_engine_event(EngineEvent::Playing { catalog_id: id, position: 42.0, duration: 200.0, first_audio_ms: None });
    p.app.engine_mut().take_sent();
    report(&p, 0.0, PlaybackState::Playing);
    p.app.poll_inbox();
    assert_eq!(p.app.engine_mut().take_sent(), [Command::Pause]);
    assert_eq!(p.app.now_playing().unwrap().song.name, "Own song");

    // The plugin's own thread is busy: it acts on the player, which has not answered yet.
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    p.app.poll_inbox();
    while p.wakes.try_recv().is_ok() {}
    p.key(KeyCode::Char('A'));
    p.wakes.recv_timeout(Duration::from_secs(5)).expect("the plugin never acted");

    // Enter on a song in Apple Music's mode: the song plays, and the plugin is sent a Pause.
    p.key(KeyCode::Char('0'));
    p.key(KeyCode::Enter);
    assert!(p.app.engine().sent.iter().any(|c| matches!(c, Command::Resume | Command::Play { .. })), "{:?}", p.app.engine().sent);
    p.app.engine_mut().take_sent();
    assert_eq!(p.services.reported(0).map(|r| r.state), Some(PlaybackState::Paused), "taken as paused at once");

    // Its audio thread's report, sent before its own thread handled the Pause, says it plays.
    // Then the player answers its act, and it handles the Pause.
    report(&p, 1.0, PlaybackState::Playing);
    p.app.poll_inbox();
    p.until_logged(0, &format!("event {}", prestissimo_plugin::serde_json::to_string(&Event::Transport(TransportCommand::Pause)).unwrap()));
    p.app.poll_inbox();
    assert!(!p.app.engine().sent.contains(&Command::Pause), "the song was paused again: {:?}", p.app.engine().sent);
    assert!(p.app.now_playing().unwrap().song.catalog_id.is_some(), "what is heard is Apple Music's");
    assert_eq!(p.services.reported(0).map(|r| r.state), Some(PlaybackState::Paused));
    let top = p.screen()[0].clone();
    assert!(top.contains("Apple Music ▶") && !top.contains("Stand-in fixture ▶"), "the mode label marks Apple Music only: {top}");
}

/// A watcher hears an in-process plugin too, by its id: playing, paused, and stopped once it lets
/// go, each once.
#[test]
fn a_watcher_hears_an_in_process_plugin() {
    let folder = Folder::new("watch_built_in");
    folder.plugin("listens", true);
    let speaker = Speaker::default();
    let mut p = player_with(&folder.plugins(), &[], Some(Box::new(speaker.clone())));
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    p.key(KeyCode::Char('w'));
    p.until_logged(1, "watching");

    let watched = |p: &Player, state: &str| logged(p, 1).iter().filter(|l| l.starts_with(r#"event {"kind":"watch""#) && l.contains(r#""source":"speaker""#) && l.contains(&format!(r#""state":{{"kind":"{state}"}}"#))).count();
    speaker.plays(&mut p, true);
    p.app.publish_playing();
    p.until(Duration::from_secs(2), |p| watched(p, "playing") == 1);
    assert!(logged(&p, 1).iter().any(|l| l == "watched Speaker song"));
    // Nothing new: nothing more is said.
    p.app.publish_playing();
    p.app.handle_media_key(MediaKey::PlayPause);
    p.app.publish_playing();
    p.until(Duration::from_secs(2), |p| watched(p, "paused") == 1);
    speaker.plays(&mut p, false);
    p.app.publish_playing();
    p.until(Duration::from_secs(2), |p| watched(p, "stopped") == 1);
    p.app.publish_playing();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!((watched(&p, "playing"), watched(&p, "paused"), watched(&p, "stopped")), (1, 1, 1), "{:?}", logged(&p, 1));
}

/// An in-process plugin playing a book at 3x, as a book plugin can, moves three seconds each
/// second: the watchers hear it start, with its speed, and nothing more while it plays on,
/// however often the player looks.
#[test]
fn a_watcher_hears_a_book_at_speed_play_on_without_a_seek() {
    let folder = Folder::new("watch_speed");
    folder.plugin("listens", true);
    let speaker = Speaker::default();
    let mut p = player_with(&folder.plugins(), &[], Some(Box::new(speaker.clone())));
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    p.key(KeyCode::Char('w'));
    p.until_logged(1, "watching");

    let watched = |p: &Player| logged(p, 1).into_iter().filter(|l| l.starts_with(r#"event {"kind":"watch""#) && l.contains(r#""source":"speaker""#)).collect::<Vec<_>>();
    speaker.0.lock().unwrap().pace = Some((3.0, Instant::now()));
    speaker.plays(&mut p, true);
    // The player's loop tells the host after each pass: here, twenty times a second for 2 s.
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end {
        p.app.publish_playing();
        std::thread::sleep(Duration::from_millis(50));
    }
    p.until(Duration::from_secs(2), |p| !watched(p).is_empty());
    std::thread::sleep(Duration::from_millis(100));
    let heard = watched(&p);
    assert_eq!(heard.len(), 1, "playing on at 3x is no seek: {heard:?}");
    assert!(heard[0].contains(r#""speed":3.0"#), "{}", heard[0]);
    let now = p.app.now_playing().unwrap();
    assert!(now.position > 14.0, "it moved at 3x: {}", now.position);
    speaker.plays(&mut p, false);
}

/// The lines plugin `plugin` logged, in order.
fn logged(p: &Player, plugin: usize) -> Vec<String> {
    p.logs.lock().unwrap().iter().filter(|(i, _)| *i == plugin).map(|(_, l)| l.clone()).collect()
}

#[test]
fn a_watcher_sees_apple_music_and_another_plugins_book() {
    let folder = Folder::new("watch");
    folder.plugin("listens", true);
    folder.plugin("plays", true);
    let book = folder.0.join("book.wav");
    std::fs::write(&book, wav(30)).unwrap();
    let mut p = player(&folder.plugins(), &[]);

    // The first copy watches, from its mode.
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    p.key(KeyCode::Char('w'));
    p.until_logged(0, "watching");

    // Apple Music plays a song, and the player tells the watchers after the pass, as its loop does.
    p.key(KeyCode::Char('0'));
    p.key(KeyCode::Char('0'));
    assert!(p.app.open_plugin_screen().is_none());
    let first = p.app.catalog().all_songs().iter().position(|s| s.catalog_id.is_some()).unwrap();
    for _ in 0..first {
        p.key(KeyCode::Char('j'));
    }
    p.key(KeyCode::Enter);
    let now = p.app.now_playing().unwrap();
    let (song, id) = (now.song.name.clone(), now.song.catalog_id.clone().unwrap());
    p.app.on_engine_event(EngineEvent::Playing { catalog_id: id, position: 42.0, duration: 200.0, first_audio_ms: None });
    p.app.publish_playing();
    p.until_logged(0, &format!("watched {song}"));
    // Nothing new: nothing more is said.
    p.app.publish_playing();

    // The other copy plays a book through the player service, from its mode.
    for (key, value) in [("track", json!(book.to_string_lossy())), ("title", json!("A Book"))] {
        assert_eq!(p.services.answer(1, HostCall::SetSetting { key: key.into(), value }), HostAnswer::Ok);
    }
    p.key(KeyCode::Char('0'));
    p.key(KeyCode::Char('0'));
    assert_eq!(p.app.open_plugin_screen().map(|s| s.title()), Some("Stand-in plays"));
    p.until_shown("Row 3", Duration::from_secs(2));
    p.key(KeyCode::Char('p'));
    p.until(Duration::from_secs(5), |p| logged(p, 0).iter().any(|l| l == "watched A Book"));
    // Apple Music paused for the book (the player took the plugin's word that it plays), and the
    // watcher hears that too after the pass.
    p.until(Duration::from_secs(2), |p| p.app.engine().sent.contains(&Command::Pause));
    p.app.publish_playing();
    let apple_paused = |l: &String| l.starts_with(r#"event {"kind":"watch""#) && l.contains(r#""source":"apple-music""#) && l.contains(r#""state":{"kind":"paused"}"#);
    p.until(Duration::from_secs(2), |p| logged(p, 0).iter().any(apple_paused));

    // The watcher heard the song first, then the book.
    let lines = logged(&p, 0);
    let watched: Vec<&String> = lines.iter().filter(|l| l.starts_with("watched ")).collect();
    assert_eq!(watched[0], &format!("watched {song}"), "{watched:?}");
    assert!(watched.iter().position(|l| *l == "watched A Book").is_some_and(|at| at > 0), "{watched:?}");
    // Each source is named, and no event carries a token or lyrics.
    let events: Vec<&String> = lines.iter().filter(|l| l.starts_with(r#"event {"kind":"watch""#)).collect();
    assert!(events.iter().any(|e| e.contains(r#""source":"apple-music""#) && e.contains(&format!(r#""title":"{song}""#)) && e.contains(r#""state":{"kind":"playing"}"#)), "{events:?}");
    assert!(events.iter().any(|e| e.contains(r#""source":"plays""#) && e.contains(r#""title":"A Book""#) && e.contains(r#""state":{"kind":"playing"}"#)), "{events:?}");
    for e in &events {
        assert!(!e.contains("token") && !e.contains("lyrics"), "{e}");
    }
    // The song was heard playing once: the pass with nothing new said nothing.
    let song_playing = events.iter().filter(|e| e.contains(r#""source":"apple-music""#) && e.contains(r#""state":{"kind":"playing"}"#)).count();
    assert_eq!(song_playing, 1, "{events:?}");
    p.services.player().command(1, prestissimo_plugin::PlayerCommand::Stop).unwrap();
}

/// The stand-in acts on the player with `op` (its action `A`, from its mode), and the player
/// answers as its loop does. Returns the answer the plugin got.
fn act(p: &mut Player, op: ControlOp) -> ControlAnswer {
    let before = logged(p, 0).iter().filter(|l| l.starts_with("act answered ")).count();
    let value = prestissimo_plugin::serde_json::to_value(&op).unwrap();
    assert_eq!(p.services.answer(0, HostCall::SetSetting { key: "act".into(), value }), HostAnswer::Ok);
    p.key(KeyCode::Char('A'));
    p.until(Duration::from_secs(2), |p| logged(p, 0).iter().filter(|l| l.starts_with("act answered ")).count() > before);
    let line = logged(p, 0).into_iter().filter(|l| l.starts_with("act answered ")).nth(before).unwrap();
    let json = line.strip_prefix("act answered ").and_then(|rest| rest.rsplit_once(" in ")).map(|(json, _)| json.to_owned()).unwrap();
    prestissimo_plugin::serde_json::from_str(&json).unwrap_or_else(|e| panic!("{line}: {e}"))
}

#[test]
fn a_plugin_can_play_queue_and_pause_apple_music() {
    let folder = Folder::new("acts");
    folder.plugin("fixture", true);
    let mut p = player(&folder.plugins(), &[]);
    p.key(KeyCode::Char('0'));
    p.until_shown("A act", Duration::from_secs(2));
    let two: Vec<SongRef> = p
        .app
        .catalog()
        .all_songs()
        .iter()
        .filter(|s| s.catalog_id.is_some())
        .take(2)
        .map(|s| SongRef { id: s.catalog_id.clone(), name: s.name.clone(), artist: s.artist.clone(), album: s.album.clone(), length: s.duration_ms as f64 / 1000.0, rating: None })
        .collect();
    let first = two[0].id.clone().unwrap();

    // Play two songs: Apple Music plays the first, with the second queued after it.
    p.app.engine_mut().take_sent();
    assert_eq!(act(&mut p, ControlOp::Play { songs: two.clone(), start: 0 }), ControlAnswer::Ok);
    assert!(p.app.engine().sent.contains(&Command::Play { catalog_id: first.clone(), position: None }), "{:?}", p.app.engine().sent);
    match act(&mut p, ControlOp::Queue { limit: 10 }) {
        ControlAnswer::Songs { current: Some(0), songs } => assert_eq!(songs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), [two[0].name.as_str(), two[1].name.as_str()]),
        other => panic!("{other:?}"),
    }
    p.app.on_engine_event(EngineEvent::Playing { catalog_id: first.clone(), position: 3.0, duration: two[0].length, first_audio_ms: None });

    // Pause: the engine hears it, and what plays says so.
    p.app.engine_mut().take_sent();
    assert_eq!(act(&mut p, ControlOp::Pause), ControlAnswer::Ok);
    assert_eq!(p.app.engine_mut().take_sent(), [Command::Pause]);
    match act(&mut p, ControlOp::NowPlaying) {
        ControlAnswer::NowPlaying(Some(now)) => {
            assert_eq!((now.source.as_str(), now.title.as_str(), now.state), ("apple-music", two[0].name.as_str(), PlaybackState::Paused));
        }
        other => panic!("{other:?}"),
    }
    // What cannot be done says why.
    assert!(matches!(act(&mut p, ControlOp::Volume(101)), ControlAnswer::Error(_)));
}

/// A song a plugin queues keeps its rating across the DLL's JSON boundary: the queue marks the
/// explicit one with an E (a clean edit and a song with no rating have none), and the queue the
/// plugin reads has each rating back.
#[test]
fn an_explicit_song_a_plugin_queues_is_marked_in_the_queue() {
    let folder = Folder::new("explicit_queue");
    folder.plugin("fixture", true);
    let mut p = player(&folder.plugins(), &[]);
    p.key(KeyCode::Char('0'));
    p.until_shown("A act", Duration::from_secs(2));
    let song = |i: usize, rating| SongRef { id: Some(format!("q{i}")), name: format!("Queued Tune {i}"), artist: "Someone".into(), album: "Something".into(), length: 180.0, rating };
    let three = vec![song(0, Some(SongRating::Explicit)), song(1, None), song(2, Some(SongRating::Clean))];
    assert_eq!(act(&mut p, ControlOp::Play { songs: three, start: 0 }), ControlAnswer::Ok);

    // The plugin reads the queue back with each rating, and a song with none has none.
    match act(&mut p, ControlOp::Queue { limit: 10 }) {
        ControlAnswer::Songs { current: Some(0), songs } => {
            let heard: Vec<_> = songs.iter().take(3).map(|s| s.rating).collect();
            assert_eq!(heard, [Some(SongRating::Explicit), None, Some(SongRating::Clean)]);
        }
        other => panic!("{other:?}"),
    }

    // Apple Music's queue draws the E after the explicit song's title, and after no other.
    p.key(KeyCode::Char('0'));
    p.key(KeyCode::Char('9'));
    let screen = p.screen();
    let row_of = |name: &str| screen.iter().find(|l| l.contains(name)).unwrap_or_else(|| panic!("{name} is in the queue:\n{}", screen.join("\n"))).clone();
    for (i, marked) in [(0, true), (1, false), (2, false)] {
        let name = format!("Queued Tune {i}");
        assert_eq!(row_of(&name).contains(&format!("{name} E")), marked, "{}", row_of(&name));
    }
}

#[test]
fn a_plugin_settings_page_shows_its_form_and_sends_the_values() {
    let folder = Folder::new("settings_page");
    folder.plugin("fixture", true);
    // As an earlier run left it: its settings page on, with a server.
    folder.preset("fixture", json!({"settings_form": true, "server": "https://abs.example"}));
    let mut p = player(&folder.plugins(), &[]);
    p.app.set_plugins_state(folder.state());
    p.until_logged(0, "settings form shown");
    p.app.poll_inbox();

    // Settings › Plugins: Enter opens its page, under the plugin's name.
    p.select(Item::Plugin(0));
    p.line_with("Enter opens its settings");
    // Settings' own label column, as its plugin list has it.
    let list_label_x = {
        let row = p.line_with("Stand-in fixture");
        row[..row.find("Stand-in fixture").unwrap()].chars().count()
    };
    p.key(KeyCode::Enter);
    p.line_with("Settings › Plugins › Stand-in fixture");
    p.line_with("Stand-in settings");
    assert!(p.line_with("Server").contains("https://abs.example"), "{}", p.line_with("Server"));
    assert!(p.screen().iter().any(|l| l.contains("enter save") && l.contains("esc back")), "{}", p.screen().join("\n"));

    // The page looks like the rest of Settings (#22): no rule across the width under the title row,
    // the labels in Settings' columns, and every field in a box, the empty password too.
    let lines = p.screen();
    for (y, l) in lines.iter().enumerate().take(8).skip(1) {
        assert!(l.trim().is_empty() || l.chars().any(|c| c != '─' && c != ' ' && c != '┃' && c != '│'), "row {y} is a bare rule: {l}");
    }
    let buf = p.buffer();
    let row_of = |what: &str| (0..H).find(|&y| line(&buf, y).contains(what)).unwrap();
    let col_of = |y: u16, what: &str| line(&buf, y).find(what).map(|b| line(&buf, y)[..b].chars().count() as u16).unwrap();
    let (server_y, password_y) = (row_of("Server"), row_of("Password"));
    let label_x = col_of(server_y, "Server");
    assert_eq!(label_x, col_of(password_y, "Password"), "labels in one column");
    assert_eq!(label_x as usize, list_label_x, "the form's labels start where Settings' own labels do, not centred");
    // The values start where look::columns, the one function Settings' pages use, puts them for the
    // longest label: the same distance from the labels.
    let (settings_label_x, _, settings_value_x) = prestissimo_tui::look::columns(Rect::new(0, 0, 64, 10), "Password".len());
    let value_x = col_of(server_y, "https://abs.example");
    assert_eq!(value_x - label_x, settings_value_x - settings_label_x, "Settings' label column");
    for x in value_x..value_x + 8 {
        assert_ne!(buf[(x, password_y)].bg, ratatui::style::Color::Reset, "the empty password shows its box at {x}");
    }

    // Every key types here, the player's own included, and a secret shows as dots. The server is
    // filled in, so the form opens on its first empty field, the password.
    assert!(p.app.plugin_page_open());
    for c in "q0,hunter".chars() {
        p.key(KeyCode::Char(c));
    }
    assert!(!p.app.should_quit() && p.app.settings_open());
    assert!(p.line_with("Password").contains("•••••••••"), "{}", p.line_with("Password"));
    // Alt+? shows every key over the page, and Esc closes only that.
    p.app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::ALT));
    assert!(p.app.keys_open());
    p.key(KeyCode::Esc);
    assert!(!p.app.keys_open() && p.app.plugin_page_open(), "Esc went past the keys to the page");
    assert!(p.line_with("Password").contains("•••••••••"), "what was typed stays");
    assert!(!p.screen().iter().any(|l| l.contains("hunter")));
    // Ctrl or Alt with an arrow, Enter, Backspace or a page key stays on the page: Settings'
    // cursor is on the plugin's row under it, where Left or Right would turn the plugin off and
    // Backspace would close Settings with the password typed.
    let held = [
        (KeyCode::Left, KeyModifiers::CONTROL),
        (KeyCode::Right, KeyModifiers::CONTROL),
        (KeyCode::Left, KeyModifiers::ALT),
        (KeyCode::Right, KeyModifiers::ALT),
        (KeyCode::Backspace, KeyModifiers::CONTROL),
        (KeyCode::Enter, KeyModifiers::CONTROL),
        (KeyCode::PageDown, KeyModifiers::CONTROL),
        // Alt+/ goes nowhere, so it must not close Settings with what was typed.
        (KeyCode::Char('/'), KeyModifiers::ALT),
    ];
    for (code, held) in held {
        p.app.handle_key(KeyEvent::new(code, held));
        assert!(p.app.plugin_page_open(), "{held:?}+{code:?} left the page");
        assert!(state::load_plugins_off(&folder.state()).is_empty(), "{held:?}+{code:?} turned the plugin off");
        assert!(p.line_with("Password").contains("•••••••••"), "{held:?}+{code:?} lost what was typed");
    }
    assert_eq!(p.app.settings_selected(), Some(Item::Plugin(0)), "Settings' cursor stayed on the plugin");

    // Enter sends the values to the plugin as its settings, and its new page comes back.
    p.key(KeyCode::Enter);
    p.until_logged(0, "settings password,server");
    p.until_shown("Saved.", Duration::from_secs(2));
    assert_eq!(p.services.answer(0, HostCall::Secret { key: "password".into() }), HostAnswer::Secret(Some(prestissimo_plugin::Hidden("q0,hunter".into()))));
    assert_eq!(p.services.answer(0, HostCall::Setting { key: "server".into() }), HostAnswer::Setting(Some(json!("https://abs.example"))));
    assert!(!p.screen().iter().any(|l| l.contains("hunter")), "the secret sent is gone from the page");
    assert!(p.logs.lock().unwrap().iter().all(|(_, l)| !l.contains("hunter")), "a secret reached the log");

    // Esc goes back to the plugins, where Space still turns it off after a restart.
    p.key(KeyCode::Esc);
    assert!(p.app.settings_open());
    assert_eq!(p.app.settings_selected(), Some(Item::Plugin(0)));
    p.key(KeyCode::Char(' '));
    assert_eq!(state::load_plugins_off(&folder.state()), ["fixture"]);
    p.key(KeyCode::Esc);
    assert!(!p.app.settings_open());
}

#[test]
fn a_plugin_without_a_mode_runs_but_is_no_mode() {
    let folder = Folder::new("no_mode");
    folder.plugin("quiet", false);
    let mut p = player(&folder.plugins(), &[]);
    p.until_logged(0, r#"event {"kind":"started"}"#);
    assert!(!p.screen()[0].contains("Stand-in quiet"), "{}", p.screen()[0]);
    p.key(KeyCode::Char('0'));
    assert!(p.app.open_plugin_screen().is_none(), "0 has no mode to go to");
}

#[test]
fn turning_a_plugin_off_is_saved_and_it_is_not_loaded_next_start() {
    let folder = Folder::new("off");
    folder.plugin("fixture", true);
    let path = folder.state();
    let mut p = player(&folder.plugins(), &state::load_plugins_off(&path));
    p.app.set_plugins_state(path.clone());

    // Settings › Plugins lists it, on, with its version and author.
    p.select(Item::Plugin(0));
    let row = p.line_with("Stand-in fixture");
    assert!(row.contains("On") && row.contains("1.0.0") && row.contains("latticelabs-au"), "{row}");
    assert!(p.line_with("Turning one on or off").contains("takes effect after a restart"));
    assert!(p.line_with("Plugins folder").contains(&folder.plugins().display().to_string()));

    p.key(KeyCode::Enter);
    assert_eq!(state::load_plugins_off(&path), ["fixture"]);
    assert!(p.line_with("Stand-in fixture").contains("Off after a restart"));
    // The rest of the state is saved as before, and the list stays.
    state::save(&path, &p.app.saved()).unwrap();
    assert_eq!(state::load_plugins_off(&path), ["fixture"]);
    assert_eq!(state::load(&path), p.app.saved());
    drop(p);

    // The next start: it is not loaded, and Settings lists it as off.
    let mut next = player(&folder.plugins(), &state::load_plugins_off(&path));
    assert_eq!(next.app.plugin_titles().count(), 0);
    assert_eq!(next.status.len(), 1);
    assert_eq!(next.status[0].1, LoadState::Off);
    next.app.set_plugins_state(path.clone());
    next.select(Item::Plugin(0));
    assert!(next.line_with("Stand-in fixture").contains("Off"));
    // And on again, from the start after.
    next.key(KeyCode::Enter);
    assert!(state::load_plugins_off(&path).is_empty());
    assert!(next.line_with("Stand-in fixture").contains("On after a restart"));
}

/// Two windows list the same plugins (one runs them, the other does not): each turns one on or
/// off, and neither undoes what the other saved.
#[test]
fn two_windows_turning_plugins_on_and_off_keep_each_others_changes() {
    let folder = Folder::new("two_windows");
    folder.plugin("a", false);
    folder.plugin("b", false);
    let path = folder.state();
    let mut one = player(&folder.plugins(), &[]);
    let mut two = player(&folder.plugins(), &[]);
    one.app.set_plugins_state(path.clone());
    two.app.set_plugins_state(path.clone());

    one.select(Item::Plugin(0));
    one.key(KeyCode::Enter);
    assert_eq!(state::load_plugins_off(&path), ["a"]);
    two.select(Item::Plugin(1));
    two.key(KeyCode::Enter);
    assert_eq!(state::load_plugins_off(&path), ["a", "b"], "the first window's change stays");
    assert!(two.line_with("Stand-in a").contains("Off after a restart"), "the second window sees it now");

    // The first window turns its plugin on again: the second window's change stays.
    one.select(Item::Plugin(0));
    one.key(KeyCode::Enter);
    assert_eq!(state::load_plugins_off(&path), ["b"]);
    assert!(one.line_with("Stand-in a").contains("On"), "{}", one.line_with("Stand-in a"));
    assert!(one.line_with("Stand-in b").contains("Off after a restart"), "{}", one.line_with("Stand-in b"));
}

/// What the player says about plugins as it starts (one could not load, or plugins are off)
/// goes to the mode it starts in: a plugin's mode never draws Apple Music's status line.
#[test]
fn a_start_in_a_plugins_mode_shows_the_note_about_plugins_there() {
    let folder = Folder::new("start_note");
    folder.plugin("fixture", true);
    folder.manifest("future", &manifest("future", 2, true));
    let places = PluginPlaces { folder: Some(folder.plugins()), state: folder.state(), log: folder.0.join("plugins.log"), data: None };
    let empty = Folder::new("start_note_none");

    let mut p = player(&empty.plugins(), &[]);
    start_window_plugins(&mut p.app, &p._notifier.clone(), &places, Some("fixture"), None);
    assert_eq!(p.app.open_plugin_screen().map(|s| s.title()), Some("Stand-in fixture"));
    p.until_shown("Row 3", Duration::from_secs(2));
    assert!(p.hints().contains("A plugin could not load: see Settings › Plugins."), "{}", p.hints());
    p.key(KeyCode::Down);
    assert!(!p.hints().contains("could not load"), "the next key clears it: {}", p.hints());

    // Started in Apple Music's mode: on its status line.
    let mut q = player(&empty.plugins(), &[]);
    start_window_plugins(&mut q.app, &q._notifier.clone(), &places, None, None);
    assert!(q.app.open_plugin_screen().is_none());
    q.line_with("A plugin could not load: see Settings › Plugins.");

    // With no plugins folder at all, the mode started in says plugins are off.
    let mut r = player(&empty.plugins(), &[]);
    r.app.add_plugin(Box::new(Moded), &r._notifier.clone());
    let nowhere = PluginPlaces { folder: None, ..places };
    start_window_plugins(&mut r.app, &r._notifier.clone(), &nowhere, Some("moded"), None);
    assert_eq!(r.app.open_plugin_screen().map(|s| s.title()), Some("Moded"));
    // It is the player's status line, which every mode draws.
    assert_eq!(r.app.status(), Some("Plugins are off: %LOCALAPPDATA% is not set to a full path."));
}

#[test]
fn the_player_tidies_the_plugins_folder_before_it_loads_them() {
    let folder = Folder::new("tidy");
    folder.plugin("fixture", true);
    let dir = folder.plugins().join("fixture");
    // An update cut off after its new DLL came in, and an old DLL left aside.
    std::fs::write(dir.join("manifest.toml.new"), manifest("fixture", 1, true).replace("1.0.0", "1.1.0")).unwrap();
    std::fs::write(dir.join("fixture.dll.old"), b"old").unwrap();
    let places = PluginPlaces { folder: Some(folder.plugins()), state: folder.state(), log: folder.0.join("plugins.log"), data: None };
    let empty = Folder::new("tidy_none");

    // The player finishes the update before it loads it.
    let mut q = player(&empty.plugins(), &[]);
    start_window_plugins(&mut q.app, &q._notifier.clone(), &places, None, None);
    assert!(!dir.join("manifest.toml.new").exists() && !dir.join("fixture.dll.old").exists());
    q.select(Item::Plugin(0));
    let row = q.line_with("Stand-in fixture");
    assert!(row.contains("1.1.0"), "{row}");
}

#[test]
fn the_player_encrypts_a_turned_off_plugins_plain_secrets_on_a_worker() {
    let folder = Folder::new("plain_secrets");
    folder.plugin("fixture", true);
    state::save_plugins_off(&folder.state(), &["fixture".to_string()]).unwrap();
    // As an earlier release left it: plain. The plugin is off, so it never asks for its secrets.
    let secrets = folder.0.join("data").join("fixture").join("secrets.json");
    std::fs::create_dir_all(secrets.parent().unwrap()).unwrap();
    std::fs::write(&secrets, r#"{"token": "made-up-plugin-secret"}"#).unwrap();
    let places = PluginPlaces { folder: Some(folder.plugins()), state: folder.state(), log: folder.0.join("plugins.log"), data: Some(folder.0.join("data")) };
    let empty = Folder::new("plain_secrets_none");

    let mut q = player(&empty.plugins(), &[]);
    start_window_plugins(&mut q.app, &q._notifier.clone(), &places, None, None);
    // On a worker: the player's start does not wait for it.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !prestissimo_secrets::is_encrypted_file(&secrets).unwrap() {
        assert!(Instant::now() < deadline, "secrets.json was not encrypted within 5 s");
        std::thread::sleep(Duration::from_millis(5));
    }
    let on_disk = std::fs::read(&secrets).unwrap();
    assert!(!on_disk.windows(b"made-up-plugin-secret".len()).any(|w| w == b"made-up-plugin-secret"), "in plain text no more");
    let kept = prestissimo_secrets::read(&secrets).unwrap().unwrap();
    assert_eq!(kept.as_bytes(), br#"{"token": "made-up-plugin-secret"}"#, "the same secrets, for when it is turned on");
    assert!(q.app.open_plugin_screen().is_none(), "the plugin stayed off");
}

/// An in-process plugin with a mode, which plays nothing.
struct Moded;

impl prestissimo_tui::inproc::Plugin for Moded {
    fn title(&self) -> &str {
        "Moded"
    }
    fn id(&self) -> &str {
        "moded"
    }
    fn attach(&mut self, _mailbox: prestissimo_tui::inproc::Mailbox) {}
    fn open(&mut self) {}
    fn close(&mut self) {}
    fn holds_audio(&self) -> bool {
        false
    }
    fn key(&mut self, _key: KeyEvent) -> prestissimo_tui::inproc::Reply {
        prestissimo_tui::inproc::Reply::Ignored
    }
    fn message(&mut self, _message: Box<dyn std::any::Any + Send>) {}
    fn draw(&self, _buf: &mut Buffer, _area: Rect, _now: Instant) {}
    fn now_playing(&self, _now: Instant) -> Option<prestissimo_tui::inproc::NowPlaying> {
        None
    }
    fn command(&mut self, _command: prestissimo_tui::inproc::Command) -> Result<(), String> {
        Err("Nothing plays.".into())
    }
}

#[test]
fn a_plugin_that_failed_to_load_is_listed_with_its_reason() {
    let folder = Folder::new("failed");
    folder.plugin("fixture", true);
    folder.manifest("future", &manifest("future", 2, true));
    std::fs::create_dir_all(folder.plugins().join("empty")).unwrap();
    let mut p = player(&folder.plugins(), &[]);
    let reasons: Vec<(String, LoadState)> = p.status.iter().map(|(f, state)| (f.dir.file_name().unwrap().to_string_lossy().into_owned(), state.clone())).collect();
    assert_eq!(reasons[0], ("empty".into(), LoadState::Failed("The folder has no manifest.toml.".into())));
    assert_eq!(reasons[1], ("fixture".into(), LoadState::Loaded));
    assert_eq!(reasons[2], ("future".into(), LoadState::Failed("The plugin was built for plugin API version 2, and this Prestissimo runs version 1.".into())));
    // The player carries on with the one that loaded.
    assert_eq!(p.app.plugin_titles().collect::<Vec<_>>(), ["Stand-in fixture"]);

    p.app.set_plugins_state(folder.state());
    p.select(Item::Plugin(2));
    let row = p.line_with("Stand-in future");
    assert!(row.contains("Could not load"), "{row}");
    // The line under the page gives the whole reason.
    p.line_with("built for plugin API version 2, and this Prestissimo runs version 1");
    // Rows that did not load are dim; the one that did is not.
    let buf = p.buffer();
    let colour_of = |what: &str| {
        let y = (1..H).find(|&y| line(&buf, y).contains(what)).unwrap();
        let x = line(&buf, y).find(what).map(|b| line(&buf, y)[..b].chars().count() as u16).unwrap();
        buf[(x, y)].fg
    };
    assert_eq!(colour_of("Stand-in future"), Color::DarkGray);
    assert_eq!(colour_of("empty"), Color::DarkGray);
    assert_ne!(colour_of("Stand-in fixture"), Color::DarkGray);

    // A plugin with the id of one the player has already (in process) is skipped.
    let taken = ["fixture".to_string()];
    let (loaded, status) = load_plugins(&folder.plugins(), &[], &taken, taken.len(), &p.services, |_, _| {});
    assert!(loaded.is_empty());
    assert_eq!(status[1].1, LoadState::Failed("Prestissimo already has a plugin with the id fixture, so this one was skipped.".into()));
}

#[test]
fn a_folder_skipped_for_an_in_process_plugins_id_shows_off_once_turned_off() {
    let folder = Folder::new("taken");
    folder.plugin("fixture", true);
    let path = folder.state();
    let start = |off: &[String]| {
        let mut p = player_with(&folder.plugins(), off, Some(Box::new(BuiltIn("fixture"))));
        p.app.set_plugins_state(path.clone());
        p
    };
    let mut p = start(&[]);
    assert!(matches!(&p.status[0].1, LoadState::Failed(why) if why.contains("already has a plugin with the id fixture")));
    p.select(Item::Plugin(0));
    assert!(p.line_with("Stand-in fixture").contains("Could not load"));
    // Turned off: it is off, not "off after a restart", though a plugin with its id runs.
    p.key(KeyCode::Enter);
    assert_eq!(state::load_plugins_off(&path), ["fixture"]);
    let row = p.line_with("Stand-in fixture");
    assert!(row.contains("Off · 1.0.0") && !row.contains("restart"), "{row}");
    drop(p);
    // And after the restart too.
    let mut next = start(&state::load_plugins_off(&path));
    assert_eq!(next.status[0].1, LoadState::Off);
    next.select(Item::Plugin(0));
    let row = next.line_with("Stand-in fixture");
    assert!(row.contains("Off · 1.0.0") && !row.contains("restart"), "{row}");
}

#[test]
fn a_plugin_that_panics_shows_it_stopped_and_the_player_carries_on() {
    let folder = Folder::new("panics");
    folder.plugin("fixture", true);
    let mut p = player(&folder.plugins(), &[]);
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));

    p.key(KeyCode::Char('!'));
    p.until_shown("Stand-in fixture stopped after an error in its code.", Duration::from_secs(2));
    // Its keys do nothing now; the player's still work.
    p.key(KeyCode::Char('s'));
    p.key(KeyCode::Down);
    p.key(KeyCode::Char('0'));
    assert!(p.app.open_plugin_screen().is_none());

    // Apple Music plays on.
    let first = p.app.catalog().all_songs().iter().position(|s| s.catalog_id.is_some()).unwrap();
    for _ in 0..first {
        p.key(KeyCode::Char('j'));
    }
    p.key(KeyCode::Enter);
    assert!(p.app.engine().sent.iter().any(|c| matches!(c, Command::Play { .. })), "{:?}", p.app.engine().sent);

    // Settings says it stopped, and why.
    p.select(Item::Plugin(0));
    let row = p.line_with("Stand-in fixture");
    assert!(row.contains("Stopped · 1.0.0") && !row.contains("On"), "{row}");
    p.line_with("Stand-in fixture stopped after an error in its code. It starts again once Prestissimo restarts (quit it with q or from its icon, then open it again).");
    p.key(KeyCode::Esc);
    assert!(!p.app.settings_open());

    // Its mode still says it stopped, and how it starts again.
    p.key(KeyCode::Char('0'));
    p.until_shown("stopped after an error", Duration::from_secs(1));
    p.until_shown("It starts again once Prestissimo restarts", Duration::from_secs(1));
}

#[test]
fn screens_published_in_a_tight_loop_keep_only_the_latest() {
    let _budget = budget_lock();
    let folder = Folder::new("storm");
    folder.plugin("fixture", true);
    let mut p = player(&folder.plugins(), &[]);
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    let _ = p.app.take_dirty();
    while p.wakes.try_recv().is_ok() {}

    // `s`: the stand-in publishes 10,000 screens, headed "screen 1" to "screen 10000". While the
    // player is busy (it takes nothing from the inbox), one screen waits: the first woke the
    // player, and each one after replaced the one waiting.
    p.key(KeyCode::Char('s'));
    let _ = p.app.take_dirty();
    p.until_logged(0, "storm done");
    assert_eq!(p.wakes.try_iter().count(), 1, "the player woke once for 10,000 screens");
    p.app.poll_inbox();
    assert!(p.app.take_dirty());
    assert!(p.screen()[1].contains("screen 10000"), "{}", p.screen()[1]);
    p.app.poll_inbox();
    assert!(!p.app.take_dirty(), "nothing else waited");

    // Again, with the player taking what comes, as its loop does.
    let started = Instant::now();
    p.key(KeyCode::Char('s'));
    let deadline = started + Duration::from_secs(1);
    let (mut batches, mut frames, mut wakes) = (0u32, 0u32, 0usize);
    loop {
        // As the player's loop: a wake, then everything queued, then at most one frame.
        if p.wakes.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_ok() {
            wakes += 1;
        }
        wakes += p.wakes.try_iter().count();
        batches += 1;
        p.app.poll_inbox();
        if p.app.take_dirty() {
            frames += 1;
            if p.screen()[1].contains("screen 10000") {
                break;
            }
        }
        assert!(Instant::now() < deadline, "the last screen was not drawn within 1 s: {frames} frames in {batches} batches\n{}", p.screen()[1]);
    }
    let took = started.elapsed();
    println!("10,000 screens: the last drawn {:.1} ms after the key, in {frames} frames over {batches} batches, {wakes} wakes", took.as_secs_f64() * 1000.0);
    // Each wake is a screen the player took: the rest were replaced while they waited.
    assert!(wakes < 5_000, "{wakes} wakes: screens were not replaced while waiting");
    // Nothing is left waiting: the view holds the last screen.
    p.app.poll_inbox();
    assert!(!p.app.take_dirty());
    assert!(p.screen()[1].contains("screen 10000"));
}

#[test]
fn a_key_in_a_dll_plugins_mode_redraws_within_a_frame() {
    let _budget = budget_lock();
    let folder = Folder::new("keys");
    folder.plugin("fixture", true);
    let mut p = player(&folder.plugins(), &[]);
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));

    let round_trips = |p: &mut Player, count: usize| {
        let mut worst = Duration::ZERO;
        for i in 0..count {
            // The cursor moves in the player; Enter sends its row, and the stand-in answers with
            // a screen headed by it.
            p.key(if i % 2 == 0 { KeyCode::Down } else { KeyCode::Up });
            let want = if i % 2 == 0 { "row r2" } else { "row r1" };
            let started = Instant::now();
            p.key(KeyCode::Enter);
            loop {
                p.app.poll_inbox();
                if p.app.take_dirty() && p.screen()[1].contains(want) {
                    break;
                }
                let _ = p.wakes.recv_timeout(Duration::from_secs(1));
                assert!(started.elapsed() < Duration::from_secs(1), "no screen for {want}");
            }
            worst = worst.max(started.elapsed());
        }
        worst
    };
    let worst = round_trips(&mut p, 1_000);
    println!("worst of 1,000 keys to a redrawn 3-row screen: {:.3} ms", worst.as_secs_f64() * 1000.0);
    assert!(worst < Duration::from_millis(16), "{worst:?}");

    // The largest plausible screen: a 5,000-row list.
    assert_eq!(p.services.answer(0, HostCall::SetSetting { key: "rows".into(), value: json!(5_000) }), HostAnswer::Ok);
    p.key(KeyCode::Home);
    let worst = round_trips(&mut p, 100);
    println!("worst of 100 keys to a redrawn 5,000-row screen: {:.3} ms", worst.as_secs_f64() * 1000.0);
    assert!(worst < Duration::from_millis(16), "{worst:?}");
}

#[test]
fn twenty_plugins_start_within_budget() {
    let _budget = budget_lock();
    let folder = Folder::new("twenty");
    for i in 0..20 {
        folder.plugin(&format!("p{i:02}"), true);
    }
    let started = Instant::now();
    let p = player(&folder.plugins(), &[]);
    let took = started.elapsed();
    println!("the player with 20 plugins found, loaded and started: {:.1} ms", took.as_secs_f64() * 1000.0);
    assert_eq!(p.app.plugin_titles().count(), 20);
    assert!(p.status.iter().all(|(_, state)| *state == LoadState::Loaded));
    // The player alone, for comparison.
    let empty = Folder::new("none");
    let started = Instant::now();
    let alone = player(&empty.plugins(), &[]);
    let without = started.elapsed();
    println!("the player with no plugins: {:.1} ms", without.as_secs_f64() * 1000.0);
    assert_eq!(alone.app.plugin_titles().count(), 0);
    assert!(took < without + Duration::from_millis(150), "{took:?} against {without:?}");
    for i in 0..20 {
        p.until_logged(i, r#"event {"kind":"started"}"#);
    }
}

#[test]
fn a_plugin_out_of_sight_publishes_without_a_redraw_and_its_questions_wait_or_get_no() {
    let folder = Folder::new("out_of_sight");
    folder.plugin("fixture", true);
    folder.plugin("quiet", false);
    let mut p = player(&folder.plugins(), &[]);
    p.until_logged(0, r#"event {"kind":"started"}"#);
    p.until_logged(1, r#"event {"kind":"started"}"#);
    p.app.poll_inbox();
    let _ = p.app.take_dirty();

    // Apple Music is on screen: screens from a plugin whose mode is closed, and from one with no
    // mode, change nothing in sight.
    for i in 0..20 {
        assert_eq!(p.services.answer(0, HostCall::Show(text_screen(&format!("hidden {i}")))), HostAnswer::Ok);
        assert_eq!(p.services.answer(1, HostCall::Show(text_screen("never seen"))), HostAnswer::Ok);
        p.app.poll_inbox();
        assert!(!p.app.take_dirty(), "a screen out of sight redrew the player");
    }

    // A plugin without a mode hears no at once, and nothing shows.
    assert_eq!(p.services.answer(1, HostCall::Ask { id: "scrobble".into(), question: "Send plays to Last.fm?".into() }), HostAnswer::Ok);
    p.app.poll_inbox();
    assert!(!p.app.take_dirty());
    p.until_logged(1, r#"event {"kind":"answer","value":{"id":"scrobble","yes":false}}"#);

    // A plugin with a mode: the question waits in its mode, and the status line says so.
    assert_eq!(p.services.answer(0, HostCall::Ask { id: "remove".into(), question: "Remove this book?".into() }), HostAnswer::Ok);
    p.app.poll_inbox();
    assert!(p.app.take_dirty());
    p.line_with("Stand-in fixture asks a question in its mode: Remove this book?");

    // Its mode opens on the last screen it published, with the question.
    p.key(KeyCode::Char('0'));
    let screen = p.screen();
    assert!(screen[1].contains("hidden 19"), "{}", screen.join("\n"));
    assert!(screen.join("\n").contains("Remove this book?"), "the question is a box: {}", screen.join("\n"));
    assert!(screen[H as usize - 1].contains("y yes  any other key no"), "{}", screen[H as usize - 1]);
    p.key(KeyCode::Char('y'));
    p.until_logged(0, r#"event {"kind":"answer","value":{"id":"remove","yes":true}}"#);
}

/// A plugin out of sight speaks where the user looks: Apple Music's status line in its mode, or
/// the notice line of the plugin mode on screen, since Apple Music's status line is not drawn
/// there and the next key there clears it.
#[test]
fn a_plugin_out_of_sight_speaks_in_the_mode_on_screen() {
    let folder = Folder::new("notes");
    folder.plugin("a", true);
    folder.plugin("b", true);
    let mut p = player(&folder.plugins(), &[]);
    p.until_logged(1, r#"event {"kind":"started"}"#);
    let notice = |p: &Player| assert_eq!(p.services.answer(1, HostCall::Notice { text: "Sign-in expired, sign in again".into() }), HostAnswer::Ok);

    // Apple Music's mode: on its status line, after the plugin's name.
    notice(&p);
    p.app.poll_inbox();
    p.line_with("Stand-in b: Sign-in expired, sign in again");

    // Another plugin's mode: in place of its hints, until the next key there.
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    assert!(!p.screen().iter().any(|l| l.contains("Sign-in expired")), "the key cleared it");
    let _ = p.app.take_dirty();
    notice(&p);
    p.app.poll_inbox();
    assert!(p.app.take_dirty(), "the mode on screen redraws for it");
    assert!(p.hints().contains("Stand-in b: Sign-in expired, sign in again"), "{}", p.hints());
    p.key(KeyCode::Down);
    assert!(!p.hints().contains("Sign-in expired"), "{}", p.hints());

    // A question: the mode on screen says it waits, and the plugin's own mode has it.
    assert_eq!(p.services.answer(1, HostCall::Ask { id: "remove".into(), question: "Remove this book?".into() }), HostAnswer::Ok);
    p.app.poll_inbox();
    assert!(p.hints().contains("Stand-in b asks a question in its mode: Remove this book?"), "{}", p.hints());
    p.key(KeyCode::Char('0'));
    assert_eq!(p.app.open_plugin_screen().map(|s| s.title()), Some("Stand-in b"));
    assert!(p.screen().join("\n").contains("Remove this book?") && p.hints().contains("y yes  any other key no") && !p.hints().contains("asks a question"), "{}", p.hints());
    p.key(KeyCode::Char('n'));
    p.until_logged(1, r#"event {"kind":"answer","value":{"id":"remove","yes":false}}"#);

    // Word that it stopped, as its thread sends it, reaches the mode on screen too.
    p.key(KeyCode::Char('0'));
    p.key(KeyCode::Char('0'));
    assert_eq!(p.app.open_plugin_screen().map(|s| s.title()), Some("Stand-in a"));
    let bridge = TuiBridge::new(p._notifier.clone());
    bridge.stopped(1, "Stand-in b stopped after an error in its code.".into());
    p.app.poll_inbox();
    assert!(p.hints().contains("Stand-in b stopped after an error in its code.") && !p.hints().contains("Stand-in b: "), "{}", p.hints());
    // A reason that does not name it (from its start) gets its name.
    bridge.stopped(1, "The plugin did not start: its code stopped with an error.".into());
    p.app.poll_inbox();
    assert!(p.hints().contains("Stand-in b: The plugin did not start"), "{}", p.hints());
}

#[test]
fn the_hints_name_the_mode_that_0_moves_to() {
    let folder = Folder::new("next_mode");
    folder.plugin("a", true);
    folder.plugin("b", false);
    folder.plugin("c", true);
    let mut p = player(&folder.plugins(), &[]);
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    // From the first mode, 0 moves to the next plugin with a mode, not Apple Music.
    assert!(p.screen()[0].contains("0 Stand-in c"), "{}", p.screen()[0]);
    assert!(p.hints().contains("/ search  0 Stand-in c") && !p.hints().contains("Apple Music"), "{}", p.hints());
    // The last mode leads back to Apple Music, even before its screen comes.
    p.key(KeyCode::Char('0'));
    assert_eq!(p.app.open_plugin_screen().map(|s| s.title()), Some("Stand-in c"));
    assert!(p.hints().contains("0 Apple Music"), "{}", p.hints());
    p.until_shown("Row 3", Duration::from_secs(2));
    assert!(p.hints().contains("/ search  0 Apple Music"), "{}", p.hints());
}

#[test]
fn settings_and_keys_stay_on_the_line_while_typing_in_a_plugins_search_box() {
    let folder = Folder::new("typing_hints");
    folder.plugin("a", true);
    let mut p = player(&folder.plugins(), &[]);
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    p.key(KeyCode::Char('/'));
    let hints = p.hints();
    assert!(hints.contains("alt+, settings") && hints.contains("alt+? keys"), "{hints}");
    assert_eq!(hints.matches("alt+0 Apple Music").count(), 1, "the way to the next mode is said once: {hints}");
}

#[test]
fn settings_and_keys_outlive_the_search_boxs_own_hints_at_narrow_widths() {
    let folder = Folder::new("typing_hints_narrow");
    folder.plugin("a", true);
    let mut p = player(&folder.plugins(), &[]);
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    p.key(KeyCode::Char('/'));
    for width in [60u16, 65, 80] {
        p.app.resize(width, H);
        p.app.prepare();
        let area = Rect::new(0, 0, width, H);
        let mut buf = Buffer::empty(area);
        ui::draw(&mut buf, area, &p.app);
        let hints = line(&buf, H - 1);
        assert!(hints.contains("alt+, settings") && hints.contains("alt+? keys"), "{width} columns: {hints}");
    }
}

#[test]
fn plugins_quit_side_by_side_within_one_limit() {
    let _budget = budget_lock();
    let folder = Folder::new("quit");
    for id in ["h1", "h2", "h3"] {
        folder.plugin(id, true);
    }
    let p = player(&folder.plugins(), &[]);
    for i in 0..3 {
        p.until_logged(i, r#"event {"kind":"started"}"#);
        // Each hangs as it hears Quit.
        assert_eq!(p.services.answer(i, HostCall::SetSetting { key: "hang".into(), value: json!(true) }), HostAnswer::Ok);
    }
    let logs = Arc::clone(&p.logs);
    let started = Instant::now();
    drop(p);
    let took = started.elapsed();
    println!("three plugins that hang on quit: the player let go after {:.0} ms", took.as_secs_f64() * 1000.0);
    for i in 0..3 {
        assert!(logs.lock().unwrap().iter().any(|(p, l)| *p == i && l == r#"event {"kind":"quit"}"#), "plugin {i} heard Quit");
    }
    assert!(took >= Duration::from_millis(1_900), "{took:?}: it did not wait for them");
    assert!(took < Duration::from_millis(2_600), "{took:?}: they quit one after another");
}

#[test]
fn plugins_flooding_the_inbox_never_hold_up_the_player() {
    let folder = Folder::new("flood");
    folder.plugin("fixture", true);
    let mut p = player(&folder.plugins(), &[]);
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));

    // Three plugins' threads publish screens and notices without a pause for half a second,
    // through the bridge, as plugins' calls do. Plugin 0's mode is on screen; 1 and 2 are out of
    // sight (no such plugins here).
    let _budget = budget_lock();
    let bridge = Arc::new(TuiBridge::new(p._notifier.clone()));
    let started = Instant::now();
    let until = started + Duration::from_millis(500);
    let floods: Vec<_> = (0..3usize)
        .map(|plugin| {
            let bridge = Arc::clone(&bridge);
            std::thread::spawn(move || {
                let mut n = 0u64;
                while Instant::now() < until {
                    n += 1;
                    bridge.screen(plugin, text_screen(&format!("flood {n}")));
                    bridge.notice(plugin, format!("notice {n}"));
                    // The flood goes on at full rate, but a thread that never gives up its core
                    // starves the loop's thread on a machine with few cores (a CI runner), which
                    // would measure the scheduler, not the player. Real plugin threads do not spin.
                    std::thread::yield_now();
                }
                n
            })
        })
        .collect();

    // As the player's loop: each pass takes what is queued and draws once. It must come back
    // within a frame, so keys are read while the flood goes on.
    let (mut passes, mut worst) = (0u32, Duration::ZERO);
    while Instant::now() < until {
        let pass = Instant::now();
        p.app.poll_inbox();
        if p.app.take_dirty() {
            let _ = p.buffer();
        }
        worst = worst.max(pass.elapsed());
        passes += 1;
        let _ = p.wakes.recv_timeout(Duration::from_millis(5));
    }
    let sent: u64 = floods.into_iter().map(|t| t.join().unwrap()).sum();
    println!("{sent} screens and notices from three plugins in 0.5 s: {passes} passes, the worst {:.3} ms", worst.as_secs_f64() * 1000.0);
    assert!(passes > 10, "{passes} passes: the player was held up");
    assert!(worst < Duration::from_millis(16), "{worst:?}");
    // Afterwards one pass takes what is left: one screen and one notice per plugin at most.
    p.app.poll_inbox();
    let _ = p.app.take_dirty();
    assert!(p.screen()[1].contains("flood"), "{}", p.screen()[1]);
    p.app.poll_inbox();
    assert!(!p.app.take_dirty(), "something was left for a later pass");
}

/// An in-process plugin that sends itself a message as it attaches, and another each time it
/// hears one, up to a thousand: as a plugin publishing again as soon as the player took its last.
struct Echo {
    mailbox: Option<prestissimo_tui::inproc::Mailbox>,
    heard: Arc<std::sync::atomic::AtomicUsize>,
}

impl prestissimo_tui::inproc::Plugin for Echo {
    fn title(&self) -> &str {
        "Echo"
    }
    fn id(&self) -> &str {
        "echo"
    }
    fn attach(&mut self, mailbox: prestissimo_tui::inproc::Mailbox) {
        mailbox.send(());
        self.mailbox = Some(mailbox);
    }
    fn has_mode(&self) -> bool {
        false
    }
    fn open(&mut self) {}
    fn close(&mut self) {}
    fn holds_audio(&self) -> bool {
        false
    }
    fn key(&mut self, _key: KeyEvent) -> prestissimo_tui::inproc::Reply {
        prestissimo_tui::inproc::Reply::Ignored
    }
    fn message(&mut self, _message: Box<dyn std::any::Any + Send>) {
        if self.heard.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 1_000 {
            if let Some(mailbox) = &self.mailbox {
                mailbox.send(());
            }
        }
    }
    fn draw(&self, _buf: &mut Buffer, _area: Rect, _now: Instant) {}
    fn now_playing(&self, _now: Instant) -> Option<prestissimo_tui::inproc::NowPlaying> {
        None
    }
    fn command(&mut self, _command: prestissimo_tui::inproc::Command) -> Result<(), String> {
        Err("Nothing plays.".into())
    }
}

#[test]
fn a_pass_takes_only_what_was_queued_as_it_started() {
    let folder = Folder::new("echo");
    let heard = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let echo = Echo { mailbox: None, heard: Arc::clone(&heard) };
    let mut p = player_with(&folder.plugins(), &[], Some(Box::new(echo)));
    let heard = || heard.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(p.wakes.try_iter().count(), 1, "its first message woke the player");
    // Each pass hands it one message: the one it sends meanwhile waits for the next pass, and
    // wakes the player for it, so keys and frames come between.
    for pass in 1..=3 {
        p.app.poll_inbox();
        assert_eq!(heard(), pass, "pass {pass}");
        assert_eq!(p.wakes.try_iter().count(), 1, "pass {pass} left one waiting, with a wake");
    }
}

/// The output chosen in Settings reaches the player service: a book that starts plays on it, and
/// one playing moves to a new choice at the same place, still playing.
#[test]
fn the_audio_output_chosen_reaches_the_player_service_and_moves_a_playing_book() {
    let folder = Folder::new("output");
    folder.plugin("fixture", true);
    let book = folder.0.join("book.wav");
    std::fs::write(&book, wav(120)).unwrap();
    let mut p = player(&folder.plugins(), &[]);
    let choice = |id: &str, name: &str| prestissimo_tui::output::Choice { id: id.into(), name: name.into() };
    // Chosen before any book plays: the first player opens it.
    prestissimo_tui::state::save_output(&folder.state(), Some(&choice("{a}", "Speakers"))).unwrap();
    p.app.set_output_state(folder.state());
    assert_eq!(p.app.engine_mut().take_sent().last(), Some(&Command::SetOutput { device: Some("{a}".into()) }), "Apple Music's engine too");
    for (key, value) in [("track", json!(book.to_string_lossy())), ("title", json!("A Book")), ("length", json!(120.0))] {
        assert_eq!(p.services.answer(0, HostCall::SetSetting { key: key.into(), value }), HostAnswer::Ok);
    }
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    p.key(KeyCode::Char('p'));
    p.until(Duration::from_secs(5), |p| p.services.player().now().is_some_and(|(_, now)| now.playing));
    assert_eq!(p.outputs.lock().unwrap().last().cloned(), Some(Some("{a}".to_string())));
    p.key(KeyCode::Right);
    let at = p.services.player().position(0).unwrap();

    // A new choice while it plays: it plays on, from the same place, on the new output.
    prestissimo_tui::state::save_output(&folder.state(), Some(&choice("{b}", "Headphones"))).unwrap();
    p.app.set_output_state(folder.state());
    assert_eq!(p.outputs.lock().unwrap().last().cloned(), Some(Some("{b}".to_string())));
    let now = p.services.player().now().unwrap().1;
    assert!(now.playing && (now.position - at).abs() < 2.0, "{at} then {}", now.position);
    p.services.player().command(0, prestissimo_plugin::PlayerCommand::Stop).unwrap();
}

/// A book whose headphones were unplugged plays on from the default output. When the listing the
/// player then asks Windows for has the headphones again (they came back first), the book goes
/// back to them, once, at its place and still playing.
#[test]
fn a_book_that_fell_to_the_default_goes_back_when_the_chosen_output_is_listed_again() {
    let folder = Folder::new("output_back");
    folder.plugin("fixture", true);
    let book = folder.0.join("book.wav");
    std::fs::write(&book, wav(120)).unwrap();
    let mut p = player(&folder.plugins(), &[]);
    let choice = prestissimo_tui::output::Choice { id: "{a}".into(), name: "Headphones".into() };
    prestissimo_tui::state::save_output(&folder.state(), Some(&choice)).unwrap();
    p.app.set_output_state(folder.state());
    for (key, value) in [("track", json!(book.to_string_lossy())), ("title", json!("A Book")), ("length", json!(120.0))] {
        assert_eq!(p.services.answer(0, HostCall::SetSetting { key: key.into(), value }), HostAnswer::Ok);
    }
    p.unplug.store(true, Ordering::SeqCst);
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    p.key(KeyCode::Char('p'));
    // The output failed and opened again: the harness hears of it through the inbox.
    p.until(Duration::from_secs(10), |p| p.unplugged_opens.load(Ordering::SeqCst) >= 2);
    let settle = Instant::now() + Duration::from_millis(300);
    while Instant::now() < settle {
        p.app.poll_inbox();
        std::thread::sleep(Duration::from_millis(10));
    }
    let before = p.outputs.lock().unwrap().len();

    // The listing has the headphones: the book moves back to them.
    let listing = || {
        vec![
            prestissimo_tui::output::OutputDevice { id: "{s}".into(), name: "Speakers".into(), default: true },
            prestissimo_tui::output::OutputDevice { id: "{a}".into(), name: "Headphones".into(), default: false },
        ]
    };
    p._notifier.send(prestissimo_tui::Update::Settings(prestissimo_tui::settings::Outcome::Outputs(Ok(listing()))));
    p.until(Duration::from_secs(2), |p| p.outputs.lock().unwrap().len() > before);
    assert_eq!(p.outputs.lock().unwrap().len(), before + 1);
    assert_eq!(p.outputs.lock().unwrap().last().cloned(), Some(Some("{a}".to_string())), "on the chosen output again");
    assert!(p.services.player().now().is_some_and(|(_, now)| now.playing), "still playing");

    // Said once: the next listing starts nothing.
    p._notifier.send(prestissimo_tui::Update::Settings(prestissimo_tui::settings::Outcome::Outputs(Ok(listing()))));
    let settle = Instant::now() + Duration::from_millis(300);
    while Instant::now() < settle {
        p.app.poll_inbox();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(p.outputs.lock().unwrap().len(), before + 1);
    p.services.player().command(0, prestissimo_plugin::PlayerCommand::Stop).unwrap();
}

/// Windows says the outputs changed while a book plays on the chosen output, with no window
/// attached: the outputs' own thread lists them at once on its word (Windows and its lists stood in
/// for), the list reaches the player through the inbox, and the book moves to the system default,
/// still playing, then back to the chosen output, at its place and still playing. Each move is a
/// line for headless.log, by the output's name.
#[test]
fn a_book_follows_the_chosen_output_away_and_back_when_windows_says_the_outputs_changed() {
    use prestissimo_tui::output::{OutputDevice, Watch};
    use prestissimo_tui::settings::{Outcome, Worker};
    let folder = Folder::new("output_watch");
    folder.plugin("fixture", true);
    let book = folder.0.join("book.wav");
    std::fs::write(&book, wav(120)).unwrap();
    let mut p = player(&folder.plugins(), &[]);
    let logged: std::rc::Rc<std::cell::RefCell<Vec<String>>> = std::rc::Rc::default();
    let log = std::rc::Rc::clone(&logged);
    p.app.set_log(move |line| log.borrow_mut().push(line.to_owned()));
    // Windows, stood in for: the outputs it lists, and its word that they changed.
    let speakers = OutputDevice { id: "{s}".into(), name: "Speakers".into(), default: true };
    let headphones = OutputDevice { id: "{a}".into(), name: "Headphones".into(), default: false };
    let listed = Arc::new(Mutex::new(vec![speakers.clone(), headphones.clone()]));
    type Word = Box<dyn Fn() + Send + Sync>;
    let word: Arc<Mutex<Option<Word>>> = Arc::default();
    let (registered, lists, posted) = (Arc::clone(&word), Arc::clone(&listed), p._notifier.clone());
    let watch = Watch::start_with(
        move |said| {
            *registered.lock().unwrap() = Some(said);
            Ok(())
        },
        move || Ok(lists.lock().unwrap().clone()),
        move |list, _windows| posted.send(prestissimo_tui::Update::Settings(Outcome::Outputs(list))),
        |_| {},
    );
    let worker = Worker::new(channel().0, watch);
    p.app.set_settings_worker(move |request| worker.send(request));
    let windows_says = |devices: Vec<OutputDevice>| {
        *listed.lock().unwrap() = devices;
        (word.lock().unwrap().as_ref().expect("registered"))();
    };
    let choice = prestissimo_tui::output::Choice { id: "{a}".into(), name: "Headphones".into() };
    prestissimo_tui::state::save_output(&folder.state(), Some(&choice)).unwrap();
    p.app.set_output_state(folder.state());
    for (key, value) in [("track", json!(book.to_string_lossy())), ("title", json!("A Book")), ("length", json!(120.0))] {
        assert_eq!(p.services.answer(0, HostCall::SetSetting { key: key.into(), value }), HostAnswer::Ok);
    }
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    p.key(KeyCode::Char('p'));
    p.until(Duration::from_secs(5), |p| p.services.player().now().is_some_and(|(_, now)| now.playing));
    assert_eq!(p.outputs.lock().unwrap().last().cloned(), Some(Some("{a}".to_string())), "on the chosen output");
    assert!(logged.borrow().is_empty(), "nothing moved yet: {:?}", logged.borrow());

    // Pulled out: Windows says so, and the outputs' thread lists them at once.
    let before = p.outputs.lock().unwrap().len();
    windows_says(vec![speakers.clone()]);
    p.until(Duration::from_secs(2), |p| p.outputs.lock().unwrap().len() > before);
    assert_eq!(p.outputs.lock().unwrap().last().cloned(), Some(None), "on the system default");
    assert!(p.services.player().now().is_some_and(|(_, now)| now.playing), "still playing");
    assert_eq!(*logged.borrow(), ["Headphones is not listed: the book playing moves to the system default output"]);

    // Plugged back in: listed again at once, and the book goes back to the headphones.
    let at = p.services.player().position(0).unwrap();
    let before = p.outputs.lock().unwrap().len();
    windows_says(vec![speakers, headphones]);
    p.until(Duration::from_secs(2), |p| p.outputs.lock().unwrap().len() > before);
    assert_eq!(p.outputs.lock().unwrap().len(), before + 1, "one player, on the chosen output");
    assert_eq!(p.outputs.lock().unwrap().last().cloned(), Some(Some("{a}".to_string())), "on the chosen output again");
    let now = p.services.player().now().unwrap().1;
    assert!(now.playing && (now.position - at).abs() < 2.0, "{at} then {}", now.position);
    assert_eq!(logged.borrow().last().map(String::as_str), Some("Headphones is listed again: the book playing moves to it"));
    p.services.player().command(0, prestissimo_plugin::PlayerCommand::Stop).unwrap();
}
