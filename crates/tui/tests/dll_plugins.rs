//! DLL plugins in the player: the stand-in plugin's DLL, loaded from a plugins folder of its own
//! for each test, runs as a mode beside Apple Music with a `FakeCatalog` and a `RecordingEngine`.
//! What it publishes comes back through the inbox, as in the real player: each wake drains the
//! inbox and draws at most once.
//!
//! Cargo builds the stand-in's DLL beside this test program. The folders go under cargo's target
//! folder, so `cargo clean` removes what a test leaves.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use prestissimo_plugin::serde_json::json;
use prestissimo_plugin::{HostAnswer, HostCall};
use prestissimo_pluginhost::{Found, Services};
use prestissimo_protocol::Command;
use prestissimo_tui::app::settings::Item;
use prestissimo_tui::plugin_bridge::TuiBridge;
use prestissimo_tui::plugins_dll::load_plugins;
use prestissimo_tui::{inbox, state, ui, App, FakeCatalog, Notifier, RecordingEngine, Saved, View};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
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
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("tui-dll-plugins");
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
    status: Vec<(Found, Option<String>)>,
    _notifier: Notifier,
}

fn player(plugins: &Path, off: &[String]) -> Player {
    let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved { view: View::Songs, sidebar: false, ..Saved::default() });
    app.resize(W, H);
    let (notifier, inbox) = inbox();
    let (wake, wakes) = channel();
    inbox.set_waker(Arc::new(move || {
        let _ = wake.send(());
    }));
    app.set_inbox(inbox);
    let logs = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&logs);
    let services = Arc::new(Services::new(Arc::new(TuiBridge::new(notifier.clone())), move |plugin, line: &str| sink.lock().unwrap().push((plugin, line.to_string()))));
    let taken: Vec<String> = app.plugin_ids().map(str::to_owned).collect();
    let (loaded, status) = load_plugins(plugins, off, &taken, &services, |_, _| {});
    for plugin in loaded {
        app.add_plugin(Box::new(plugin), &notifier);
    }
    app.set_plugins_folder(plugins.to_path_buf());
    app.set_plugin_status(status.clone());
    Player { app, wakes, logs, services, status, _notifier: notifier }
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
    assert_eq!(p.status[0].1, None, "it loaded");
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
    let store = path.clone();
    p.app.set_plugins_off(state::load_plugins_off(&path), move |off: &[String]| state::save_plugins_off(&store, off).unwrap());

    // Settings › Plugins lists it, on, with its version and author.
    p.select(Item::Plugin(0));
    let row = p.line_with("Stand-in fixture");
    assert!(row.contains("On") && row.contains("1.0.0") && row.contains("latticelabs-au"), "{row}");
    assert!(p.line_with("Turning one on or off").contains("takes effect at the next start"));
    assert!(p.line_with("Plugins folder").contains(&folder.plugins().display().to_string()));

    p.key(KeyCode::Enter);
    assert_eq!(state::load_plugins_off(&path), ["fixture"]);
    assert!(p.line_with("Stand-in fixture").contains("Off at the next start"));
    // The rest of the state is saved as before, and the list stays.
    state::save(&path, &p.app.saved()).unwrap();
    assert_eq!(state::load_plugins_off(&path), ["fixture"]);
    assert_eq!(state::load(&path), p.app.saved());
    drop(p);

    // The next start: it is not loaded, and Settings lists it as off.
    let mut next = player(&folder.plugins(), &state::load_plugins_off(&path));
    assert_eq!(next.app.plugin_titles().count(), 0);
    assert_eq!(next.status.len(), 1);
    assert_eq!(next.status[0].1, None, "off is no error");
    let store = path.clone();
    next.app.set_plugins_off(state::load_plugins_off(&path), move |off: &[String]| state::save_plugins_off(&store, off).unwrap());
    next.select(Item::Plugin(0));
    assert!(next.line_with("Stand-in fixture").contains("Off"));
    // And on again, from the start after.
    next.key(KeyCode::Enter);
    assert!(state::load_plugins_off(&path).is_empty());
    assert!(next.line_with("Stand-in fixture").contains("On at the next start"));
}

#[test]
fn a_plugin_that_failed_to_load_is_listed_with_its_reason() {
    let folder = Folder::new("failed");
    folder.plugin("fixture", true);
    folder.manifest("future", &manifest("future", 2, true));
    std::fs::create_dir_all(folder.plugins().join("empty")).unwrap();
    let mut p = player(&folder.plugins(), &[]);
    let reasons: Vec<(String, Option<String>)> = p.status.iter().map(|(f, why)| (f.dir.file_name().unwrap().to_string_lossy().into_owned(), why.clone())).collect();
    assert_eq!(reasons[0], ("empty".into(), Some("The folder has no manifest.toml.".into())));
    assert_eq!(reasons[1], ("fixture".into(), None));
    assert_eq!(reasons[2], ("future".into(), Some("The plugin was built for plugin API version 2, and this Prestissimo runs version 1.".into())));
    // The player carries on with the one that loaded.
    assert_eq!(p.app.plugin_titles().collect::<Vec<_>>(), ["Stand-in fixture"]);

    p.app.set_plugins_off(Vec::new(), |_: &[String]| {});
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

    // A plugin with the id of one the player has already (compiled in) is skipped.
    let taken = ["fixture".to_string()];
    let (loaded, status) = load_plugins(&folder.plugins(), &[], &taken, &p.services, |_, _| {});
    assert!(loaded.is_empty());
    assert_eq!(status[1].1.as_deref(), Some("Prestissimo already has a plugin with the id fixture, so this one was skipped."));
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

    // Its mode still says it stopped.
    p.key(KeyCode::Char('0'));
    p.until_shown("stopped after an error", Duration::from_secs(1));
}

#[test]
fn screens_published_in_a_tight_loop_keep_only_the_latest() {
    let folder = Folder::new("storm");
    folder.plugin("fixture", true);
    let mut p = player(&folder.plugins(), &[]);
    p.key(KeyCode::Char('0'));
    p.until_shown("Row 3", Duration::from_secs(2));
    let _ = p.app.take_dirty();
    while p.wakes.try_recv().is_ok() {}

    // `s`: the stand-in publishes 10,000 screens, headed "screen 1" to "screen 10000".
    let started = Instant::now();
    p.key(KeyCode::Char('s'));
    let deadline = started + Duration::from_secs(1);
    let (mut batches, mut frames) = (0u32, 0u32);
    loop {
        // As the player's loop: a wake, then everything queued, then at most one frame.
        let _ = p.wakes.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        while p.wakes.try_recv().is_ok() {}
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
    println!("10,000 screens: the last drawn {:.1} ms after the key, in {frames} frames over {batches} batches", took.as_secs_f64() * 1000.0);
    assert!(frames <= batches);
    assert!(frames < 1_000, "{frames} frames: screens were not replaced while waiting");
    // Nothing is left waiting: the view holds the last screen.
    p.app.poll_inbox();
    assert!(!p.app.take_dirty());
    assert!(p.screen()[1].contains("screen 10000"));
}

#[test]
fn a_key_in_a_dll_plugins_mode_redraws_within_a_frame() {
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
    let folder = Folder::new("twenty");
    for i in 0..20 {
        folder.plugin(&format!("p{i:02}"), true);
    }
    let started = Instant::now();
    let p = player(&folder.plugins(), &[]);
    let took = started.elapsed();
    println!("the player with 20 plugins found, loaded and started: {:.1} ms", took.as_secs_f64() * 1000.0);
    assert_eq!(p.app.plugin_titles().count(), 20);
    assert!(p.status.iter().all(|(_, why)| why.is_none()));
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
