//! Watching what plays: each change published reaches every plugin that turned watching on, on
//! its own thread, and no plugin that did not.
//!
//! Each test loads its own copies of the stand-in plugin's DLL, which cargo builds beside this
//! test binary. The copies go under cargo's target folder, so `cargo clean` removes them.

use prestissimo_plugin::{ControlAnswer, ControlOp, Event, Form, HostCall, PlaybackState, Playing, Screen};
use prestissimo_pluginhost::{discover, load, Bridge, Runner, Services, APPLE_MUSIC};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A UI side that takes nothing.
struct NoUi;

impl Bridge for NoUi {
    fn screen(&self, _plugin: usize, _screen: Screen) {}
    fn notice(&self, _plugin: usize, _text: String) {}
    fn ask(&self, _plugin: usize, _id: String, _question: String) {}
    fn settings_form(&self, _plugin: usize, _form: Form) {}
    fn act(&self, _plugin: usize, _op: ControlOp, _reply: Sender<ControlAnswer>) {}
    fn stopped(&self, _plugin: usize, _why: String) {}
}

/// A folder of its own for a test: the plugins in `plugins`, their data in `data`. The DLLs stay
/// loaded until the test program exits, so the folder is emptied when the next run starts.
fn folder(name: &str) -> PathBuf {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("pluginhost-watch");
    let mut root = base.join(name);
    let _ = std::fs::remove_dir_all(&root);
    if root.exists() {
        // Another run still holds a DLL in it.
        root = base.join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
    }
    std::fs::create_dir_all(root.join("plugins")).unwrap();
    root
}

/// A copy of the stand-in under this id, loaded and started as plugin `index`.
fn start(root: &std::path::Path, id: &str, index: usize, services: &Arc<Services>) -> Runner {
    let dir = root.join("plugins").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = format!(
        "id = \"{id}\"\nname = \"Stand-in {id}\"\nversion = \"1.0.0\"\napi = 1\nauthor = \"latticelabs-au\"\ndescription = \"A stand-in\"\nrepository = \"https://github.com/latticelabs-au/prestissimo\"\nmode = true\n"
    );
    std::fs::write(dir.join("manifest.toml"), manifest).unwrap();
    let dll = std::env::current_exe().unwrap().parent().unwrap().join("prestissimo_plugin_fixture.dll");
    std::fs::copy(dll, dir.join(format!("{id}.dll"))).unwrap();
    let found = discover(&root.join("plugins")).into_iter().find(|f| f.dir.ends_with(id)).unwrap();
    Runner::start(index, load(&found).unwrap(), Arc::clone(services))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Waits for `count` lines equal to `line`, from any plugin, and returns which plugins sent them.
fn heard(lines: &Receiver<(usize, String)>, line: &str, count: usize, within: Duration) -> Vec<usize> {
    let deadline = Instant::now() + within;
    let mut from = Vec::new();
    while from.len() < count {
        let left = deadline.saturating_duration_since(Instant::now());
        match lines.recv_timeout(left) {
            Ok((plugin, l)) if l == line => from.push(plugin),
            Ok(_) => {}
            Err(_) => panic!("{} of {count} plugins logged {line:?}", from.len()),
        }
    }
    from
}

#[test]
fn twenty_watchers_hear_an_event_within_a_frame() {
    let root = folder("twenty");
    let (tx, lines) = channel::<(usize, String)>();
    let log = move |plugin: usize, line: &str| {
        let _ = tx.send((plugin, line.to_string()));
    };
    let services = Arc::new(Services::new(Arc::new(NoUi), log).with_data_root(root.join("data")));
    // Twenty watchers, and one more that never turns watching on.
    let runners: Vec<Runner> = (0..21).map(|i| start(&root, &format!("w{i:02}"), i, &services)).collect();
    for runner in &runners[..20] {
        runner.send(Event::Action { key: 'w', row: None });
    }
    let mut watching = heard(&lines, "watching", 20, Duration::from_secs(5));
    watching.sort();
    assert_eq!(watching, (0..20).collect::<Vec<_>>());

    let mut worst = Duration::ZERO;
    for round in 0..200 {
        let title = format!("round {round}");
        let playing = Playing {
            source: APPLE_MUSIC.into(),
            title: title.clone(),
            artist: "Artist".into(),
            album: "Album".into(),
            length: 200.0,
            position: round as f64,
            state: PlaybackState::Playing,
            at_ms: now_ms(),
        };
        let started = Instant::now();
        services.watch().publish(playing);
        let mut from = heard(&lines, &format!("watched {title}"), 20, Duration::from_secs(1));
        worst = worst.max(started.elapsed());
        from.sort();
        assert_eq!(from, (0..20).collect::<Vec<_>>(), "round {round}: only the watchers hear it, once each");
    }
    println!("worst of 200 changes to reach 20 watchers: {:.3} ms", worst.as_secs_f64() * 1000.0);
    assert!(worst < Duration::from_millis(16), "{worst:?}");

    // The one that never turned watching on heard none of it, and one that turns it off hears no more.
    std::thread::sleep(Duration::from_millis(50));
    let late: Vec<(usize, String)> = lines.try_iter().filter(|(_, l)| l.starts_with("watched ")).collect();
    assert!(late.is_empty(), "{late:?}");
    services.watch().set(3, false);
    services.watch().publish(Playing { source: APPLE_MUSIC.into(), title: "last".into(), artist: String::new(), album: String::new(), length: 0.0, position: 0.0, state: PlaybackState::Paused, at_ms: now_ms() });
    let mut from = heard(&lines, "watched last", 19, Duration::from_secs(1));
    from.sort();
    assert_eq!(from, (0..20).filter(|&i| i != 3).collect::<Vec<_>>());
    let deadline = Instant::now() + Duration::from_secs(2);
    for runner in &runners {
        runner.begin_quit();
    }
    for runner in runners {
        runner.finish_quit(deadline);
    }
}

/// A UI side that counts how often it hears that what a plugin plays changed.
#[derive(Default)]
struct Counting(AtomicUsize);

impl Bridge for Counting {
    fn screen(&self, _plugin: usize, _screen: Screen) {}
    fn notice(&self, _plugin: usize, _text: String) {}
    fn ask(&self, _plugin: usize, _id: String, _question: String) {}
    fn settings_form(&self, _plugin: usize, _form: Form) {}
    fn act(&self, _plugin: usize, _op: ControlOp, _reply: Sender<ControlAnswer>) {}
    fn stopped(&self, _plugin: usize, _why: String) {}
    fn audio_changed(&self, _plugin: usize) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// A plugin playing its own audio may report its place each second: the UI hears only news (a
/// first report, a seek, another song, another state, the last), never the place as it moves.
#[test]
fn a_report_of_a_plugins_own_audio_wakes_the_ui_only_when_it_is_news() {
    let ui = Arc::new(Counting::default());
    let services = Services::new(Arc::clone(&ui) as Arc<dyn Bridge>, |_, _: &str| {});
    let at = now_ms();
    let report = |title: &str, position: f64, state: PlaybackState, at_ms: u64| {
        let playing = Playing { source: "anything".into(), title: title.into(), artist: "A".into(), album: "B".into(), length: 200.0, position, state, at_ms };
        services.answer(0, HostCall::ReportPlaying(Some(playing)));
        ui.0.load(Ordering::SeqCst)
    };
    assert_eq!(report("One", 0.0, PlaybackState::Playing, at), 1, "the first report");
    for s in 1..=10u64 {
        assert_eq!(report("One", s as f64, PlaybackState::Playing, at + s * 1000), 1, "playing on, at {s} s, is no news");
    }
    assert_eq!(report("One", 60.0, PlaybackState::Playing, at + 11_000), 2, "a seek");
    assert_eq!(report("Two", 0.0, PlaybackState::Playing, at + 12_000), 3, "another song");
    assert_eq!(report("Two", 1.0, PlaybackState::Paused, at + 13_000), 4, "paused");
    assert_eq!(report("Two", 1.0, PlaybackState::Paused, at + 60_000), 4, "still paused");
    services.answer(0, HostCall::ReportPlaying(None));
    assert_eq!(ui.0.load(Ordering::SeqCst), 5, "the last report");
    services.answer(0, HostCall::ReportPlaying(None));
    assert_eq!(ui.0.load(Ordering::SeqCst), 5, "nothing more to stop");
}
