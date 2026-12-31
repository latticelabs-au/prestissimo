//! Running plugins: each on its own thread, calls to the host, a panic that stops one plugin and
//! runs none of its code again (its thread-local drops included), malformed and oversized calls,
//! a plugin that hangs when asked to quit, calls acting on the player that the UI never answers
//! or that wait while it quits, searches answered without the UI, and the time from a key to the
//! plugin's new screen.
//!
//! Each test loads its own copies of the stand-in plugin's DLL, which cargo builds beside this
//! test binary. The copies go under cargo's target folder, so `cargo clean` removes them.

use prestissimo_apple::{ContentRating, Playlist, Song};
use prestissimo_plugin::abi::HostVtable;
use prestissimo_plugin::serde_json::{self, json};
use prestissimo_plugin::{Body, ControlAnswer, ControlOp, Event, Form, HostAnswer, HostCall, Screen, SongRating, SongRef};
use prestissimo_pluginhost::{discover, load, Bridge, RunState, Runner, Services, ACT_LIMIT};
use prestissimo_sources::{Catalogue, LocalLibrary};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The stand-in plugin's DLL, built by cargo beside this test binary.
fn fixture_dll() -> PathBuf {
    let dll = std::env::current_exe().unwrap().parent().unwrap().join("prestissimo_plugin_fixture.dll");
    assert!(dll.is_file(), "{} is missing: cargo builds it as a dev-dependency", dll.display());
    dll
}

/// A folder of its own for one test: the plugins in `plugins`, their data in `data`, never in
/// %APPDATA%. The DLLs in it stay loaded until the test program exits, so the folder is emptied
/// when the next run starts.
struct Plugins(PathBuf);

impl Plugins {
    fn new(name: &str) -> Plugins {
        let root = std::path::absolute(env!("CARGO_TARGET_TMPDIR")).expect("an absolute temp folder").join("pluginhost-run");
        let mut dir = root.join(name);
        let _ = std::fs::remove_dir_all(&dir);
        if dir.exists() {
            // Another run still holds a DLL in it.
            dir = root.join(format!("{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
        }
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        Plugins(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// Where the plugins' data folders are.
    fn data(&self) -> PathBuf {
        self.0.join("data")
    }

    /// A setting plugin `id` starts with, as an earlier run left it in its data folder.
    fn preset(&self, id: &str, key: &str, value: serde_json::Value) {
        let dir = self.data().join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        let mut settings: serde_json::Map<String, serde_json::Value> = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        settings.insert(key.into(), value);
        std::fs::write(file, serde_json::Value::Object(settings).to_string()).unwrap();
    }

    /// A copy of the stand-in under this id, loaded and started as plugin `index`.
    fn start(&self, id: &str, index: usize, services: &Arc<Services>) -> Runner {
        let plugins = self.0.join("plugins");
        let dir = plugins.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = format!(
            "id = \"{id}\"\nname = \"Stand-in {id}\"\nversion = \"1.0.0\"\napi = 1\nauthor = \"latticelabs-au\"\ndescription = \"A stand-in\"\nrepository = \"https://github.com/latticelabs-au/prestissimo\"\nmode = true\n"
        );
        std::fs::write(dir.join("manifest.toml"), manifest).unwrap();
        std::fs::copy(fixture_dll(), dir.join(format!("{id}.dll"))).unwrap();
        let found = discover(&plugins).into_iter().find(|f| f.dir.ends_with(id)).unwrap();
        Runner::start(index, load(&found).unwrap(), Arc::clone(services))
    }
}

/// A UI side that records what it is given. It answers each act with `Ok`, or with `hold_acts`
/// keeps the reply and never answers, as a UI busy elsewhere would.
struct RecordingBridge {
    screens: Sender<(usize, Screen)>,
    stopped: Sender<(usize, String)>,
    acts: Sender<ControlOp>,
    hold_acts: bool,
    held: Mutex<Vec<Sender<ControlAnswer>>>,
}

impl Bridge for RecordingBridge {
    fn screen(&self, plugin: usize, screen: Screen) {
        let _ = self.screens.send((plugin, screen));
    }

    fn notice(&self, _plugin: usize, _text: String) {}

    fn ask(&self, _plugin: usize, _id: String, _question: String) {}

    fn settings_form(&self, _plugin: usize, _form: Form) {}

    fn act(&self, _plugin: usize, op: ControlOp, reply: Sender<ControlAnswer>) {
        if self.hold_acts {
            self.held.lock().unwrap().push(reply);
        } else {
            let _ = reply.send(ControlAnswer::Ok);
        }
        let _ = self.acts.send(op);
    }

    fn stopped(&self, plugin: usize, why: String) {
        let _ = self.stopped.send((plugin, why));
    }
}

struct Recorder {
    screens: Receiver<(usize, Screen)>,
    stopped: Receiver<(usize, String)>,
    acts: Receiver<ControlOp>,
    logs: Arc<Mutex<Vec<(usize, String)>>>,
}

impl Recorder {
    fn logs(&self) -> Vec<(usize, String)> {
        self.logs.lock().unwrap().clone()
    }

    /// The first log line that starts with `prefix`.
    fn log_starting(&self, prefix: &str) -> Option<String> {
        self.logs().into_iter().map(|(_, line)| line).find(|line| line.starts_with(prefix))
    }
}

fn services(plugins: &Plugins) -> (Arc<Services>, Recorder) {
    services_with(plugins, false)
}

fn services_with(plugins: &Plugins, hold_acts: bool) -> (Arc<Services>, Recorder) {
    services_made(plugins, hold_acts, |services| services)
}

/// The services as [`services_with`] makes them, then given to `finish` (to add the library, say).
fn services_made(plugins: &Plugins, hold_acts: bool, finish: impl FnOnce(Services) -> Services) -> (Arc<Services>, Recorder) {
    let (screens_tx, screens) = channel();
    let (stopped_tx, stopped) = channel();
    let (acts_tx, acts) = channel();
    let logs = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&logs);
    let bridge = Arc::new(RecordingBridge { screens: screens_tx, stopped: stopped_tx, acts: acts_tx, hold_acts, held: Mutex::new(Vec::new()) });
    let services = Services::new(bridge, move |plugin, line: &str| sink.lock().unwrap().push((plugin, line.to_string()))).with_data_root(plugins.data());
    (Arc::new(finish(services)), Recorder { screens, stopped, acts, logs })
}

/// Held by the tests that measure time, and by the heavy work before one, so a measurement never
/// shares the CPU with another heavy test of this program.
fn budget_lock() -> std::sync::MutexGuard<'static, ()> {
    static BUDGET: Mutex<()> = Mutex::new(());
    BUDGET.lock().unwrap_or_else(|e| e.into_inner())
}

/// Calls the host as a plugin would, with raw bytes.
fn call_raw(vtable: &HostVtable, request: &[u8]) -> (u8, HostAnswer) {
    unsafe extern "C" fn write(out: *mut c_void, bytes: *const u8, len: usize) {
        // SAFETY: `out` is the Vec below, and the host passes `len` readable bytes.
        unsafe { (*(out as *mut Vec<u8>)).extend_from_slice(std::slice::from_raw_parts(bytes, len)) };
    }
    let mut out: Vec<u8> = Vec::new();
    // SAFETY: the table is the runner's, the request is readable, and `out` is what `write` expects.
    let status = unsafe { (vtable.call)(vtable.ctx, request.as_ptr(), request.len(), &mut out as *mut Vec<u8> as *mut c_void, write) };
    (status, serde_json::from_slice(&out).expect("the host's answer is a HostAnswer"))
}

fn call(vtable: &HostVtable, call: &HostCall) -> HostAnswer {
    call_raw(vtable, &serde_json::to_vec(call).unwrap()).1
}

fn rows(screen: &Screen) -> usize {
    match &screen.body {
        Body::List(list) => list.sections.iter().map(|s| s.rows.len()).sum(),
        other => panic!("not a list: {other:?}"),
    }
}

const QUIT: Duration = Duration::from_secs(2);

#[test]
fn a_mode_opening_shows_the_stand_ins_screen() {
    let plugins = Plugins::new("mode");
    let (services, recorder) = services(&plugins);
    let runner = plugins.start("mode", 0, &services);

    runner.send(Event::ModeOpened);
    let (plugin, screen) = recorder.screens.recv_timeout(Duration::from_secs(1)).expect("no screen within 1 s");
    assert_eq!(plugin, 0);
    assert_eq!(screen.header.as_deref(), Some("fixture"));
    assert_eq!(rows(&screen), 3);
    assert!(recorder.screens.recv_timeout(Duration::from_millis(100)).is_err(), "one screen only");

    let logs = recorder.logs();
    assert_eq!(logs[0], (0, r#"event {"kind":"started"}"#.to_string()), "Started comes first: {logs:?}");
    assert_eq!(logs[1], (0, r#"event {"kind":"mode_opened"}"#.to_string()));
    assert_eq!(runner.state(), RunState::Running);
    runner.quit(QUIT);
}

#[test]
fn a_panic_stops_only_that_plugin() {
    let plugins = Plugins::new("panic");
    let (services, recorder) = services(&plugins);
    let panics = plugins.start("panics", 0, &services);
    let carries_on = plugins.start("carries_on", 1, &services);

    panics.send(Event::Action { key: '!', row: None });
    let (plugin, why) = recorder.stopped.recv_timeout(Duration::from_secs(2)).expect("the bridge never heard of the stop");
    assert_eq!(plugin, 0);
    assert!(!why.is_empty() && !why.contains('\n'), "{why:?}");
    assert!(matches!(panics.state(), RunState::Stopped(_)), "{:?}", panics.state());
    assert!(recorder.stopped.recv_timeout(Duration::from_millis(200)).is_err(), "stopped is called once");

    // The panic's message reached the plugin's log as one line, and not the console.
    let panic_lines: Vec<String> = recorder.logs().into_iter().filter(|(plugin, line)| *plugin == 0 && line.starts_with("The plugin panicked at ")).map(|(_, line)| line).collect();
    assert_eq!(panic_lines.len(), 1, "{:?}", recorder.logs());
    assert!(panic_lines[0].contains("plugin-fixture") && panic_lines[0].ends_with(": the fixture was asked to panic"), "{}", panic_lines[0]);

    // The stopped plugin hears nothing more; the other one answers.
    panics.send(Event::ModeOpened);
    carries_on.send(Event::ModeOpened);
    let (plugin, screen) = recorder.screens.recv_timeout(Duration::from_secs(1)).expect("the second plugin stopped answering");
    assert_eq!((plugin, rows(&screen)), (1, 3));
    assert!(recorder.screens.recv_timeout(Duration::from_millis(100)).is_err(), "the stopped plugin drew a screen");
    assert_eq!(carries_on.state(), RunState::Running);

    let started = Instant::now();
    panics.quit(QUIT);
    assert!(started.elapsed() < Duration::from_millis(100), "quitting a stopped plugin waits for nothing");
    carries_on.quit(QUIT);
}

/// Set in a child copy of this test program, which then runs only the panic below.
const PANIC_CHILD: &str = "PRESTISSIMO_PLUGINHOST_PANIC_CHILD";

/// A plugin's DLL has its own copy of the standard library. Its panic goes to the host's log as
/// one line, and never to the console, where it would land on top of Prestissimo's screen. The
/// panic runs in a child copy of this program, so its console can be read.
#[test]
fn a_plugins_panic_goes_to_its_log_and_never_to_the_console() {
    const NAME: &str = "a_plugins_panic_goes_to_its_log_and_never_to_the_console";
    if std::env::var_os(PANIC_CHILD).is_some() {
        let plugins = Plugins::new("panic_console");
        let (services, recorder) = services(&plugins);
        let runner = plugins.start("console", 0, &services);
        runner.send(Event::Action { key: '!', row: None });
        recorder.stopped.recv_timeout(Duration::from_secs(2)).expect("the plugin did not stop");
        for (_, line) in recorder.logs().iter().filter(|(_, line)| line.starts_with("The plugin panicked at ")) {
            // On a line of its own: the test harness has written the test's name without one.
            println!("\nlogged: {line}");
        }
        runner.quit(QUIT);
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
        .env(PANIC_CHILD, "1")
        .output()
        .unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{stdout}{stderr}");
    let logged: Vec<&str> = stdout.lines().filter_map(|line| line.strip_prefix("logged: ")).collect();
    assert_eq!(logged.len(), 1, "{stdout}");
    assert!(logged[0].ends_with(": the fixture was asked to panic"), "{}", logged[0]);
    assert!(!stderr.contains("panicked") && !stderr.contains("asked to panic"), "the panic reached the console: {stderr}");
}

/// Whether `file` appears within `within`.
fn appears(file: &Path, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if file.exists() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The stand-in `id`'s thread-local value reports its drop to `report` (see the fixture).
fn report_drops(plugins: &Plugins, id: &str, report: &Path) {
    plugins.preset(id, "drop_report", json!(report.display().to_string()));
}

#[test]
fn a_plugin_that_quits_runs_its_thread_local_drops() {
    let plugins = Plugins::new("drops_on_quit");
    let (services, _recorder) = services(&plugins);
    let report = plugins.path().join("dropped.txt");
    report_drops(&plugins, "quits", &report);
    let runner = plugins.start("quits", 0, &services);

    runner.quit(QUIT);
    assert!(appears(&report, Duration::from_secs(2)), "the thread-local value of a plugin that quit was never dropped");
}

#[test]
fn a_plugin_that_panics_runs_no_thread_local_drop() {
    let plugins = Plugins::new("no_drop_on_panic");
    let (services, recorder) = services(&plugins);
    let report = plugins.path().join("dropped.txt");
    report_drops(&plugins, "panics", &report);
    let runner = plugins.start("panics", 0, &services);

    // The stand-in sets its thread-local value, then panics.
    runner.send(Event::Action { key: '!', row: None });
    recorder.stopped.recv_timeout(Duration::from_secs(2)).expect("the plugin did not stop");
    assert!(!appears(&report, Duration::from_millis(500)), "the plugin's code ran after it panicked: a thread-local drop");

    let started = Instant::now();
    runner.quit(QUIT);
    assert!(started.elapsed() < Duration::from_millis(100), "quitting a stopped plugin waited {:?}", started.elapsed());
    assert!(!appears(&report, Duration::from_millis(100)), "the plugin's code ran after quit");
}

#[test]
fn a_plugin_that_panics_as_it_starts_runs_no_thread_local_drop() {
    let plugins = Plugins::new("no_drop_on_bad_start");
    let (services, recorder) = services(&plugins);
    let report = plugins.path().join("dropped.txt");
    report_drops(&plugins, "bad_start", &report);
    plugins.preset("bad_start", "panic_in_new", json!(true));
    let runner = plugins.start("bad_start", 0, &services);

    let (plugin, why) = recorder.stopped.recv_timeout(Duration::from_secs(2)).expect("the plugin did not stop");
    assert_eq!(plugin, 0);
    assert_eq!(runner.state(), RunState::Stopped(why.clone()));
    assert!(why.contains("did not start"), "{why}");
    assert!(!appears(&report, Duration::from_millis(500)), "the plugin's code ran after it panicked: a thread-local drop");

    let started = Instant::now();
    runner.quit(QUIT);
    assert!(started.elapsed() < Duration::from_millis(100), "quitting a stopped plugin waited {:?}", started.elapsed());
    assert!(!recorder.logs().iter().any(|(_, line)| line.starts_with("event ")), "a plugin that did not start heard an event: {:?}", recorder.logs());
}

#[test]
fn calls_after_a_stop_fail_at_once_and_never_deadlock() {
    let plugins = Plugins::new("probe");
    let (services, recorder) = services(&plugins);
    let runner = plugins.start("probe", 0, &services);
    let probe = plugins.path().join("probe.txt");

    // `t` starts a thread in the plugin; `!` wakes it and panics. The thread then calls the host
    // until a call is refused, and writes how long that call took.
    runner.send(Event::Action { key: 't', row: Some(probe.display().to_string()) });
    runner.send(Event::Action { key: '!', row: None });
    recorder.stopped.recv_timeout(Duration::from_secs(2)).expect("the plugin did not stop");

    let deadline = Instant::now() + Duration::from_secs(5);
    let report = loop {
        if let Ok(report) = std::fs::read_to_string(&probe) {
            if !report.is_empty() {
                break report;
            }
        }
        assert!(Instant::now() < deadline, "the plugin's thread never reported");
        std::thread::sleep(Duration::from_millis(10));
    };
    println!("the plugin's own thread: {report}");
    let micros: u64 = report.strip_prefix("refused in ").and_then(|r| r.split(' ').next()).and_then(|n| n.parse().ok()).unwrap_or_else(|| panic!("{report}"));
    assert!(micros < 10_000, "a call after the stop took {micros} us");

    // Any thread with the plugin's table gets the same at once.
    let started = Instant::now();
    let answer = call(runner.host_vtable(), &HostCall::Log { line: "after the stop".into() });
    assert!(matches!(answer, HostAnswer::Refused(_)), "{answer:?}");
    assert!(started.elapsed() < Duration::from_millis(10), "{:?}", started.elapsed());
    assert!(!recorder.logs().iter().any(|(_, line)| line == "after the stop"));
    runner.quit(QUIT);
}

#[test]
fn quitting_a_plugin_that_hangs_takes_at_most_its_limit() {
    let plugins = Plugins::new("hang");
    let (services, _recorder) = services(&plugins);
    let runner = plugins.start("hangs", 0, &services);
    let vtable = runner.host_vtable();
    assert_eq!(call(vtable, &HostCall::SetSetting { key: "hang".into(), value: json!(true) }), HostAnswer::Ok);

    let started = Instant::now();
    runner.quit(QUIT);
    let took = started.elapsed();
    println!("quit of a plugin that hangs: {:.0} ms", took.as_secs_f64() * 1000.0);
    assert!(took >= Duration::from_millis(1900), "quit did not wait for the plugin: {took:?}");
    assert!(took < Duration::from_millis(2200), "quit took {took:?}");

    // After quitting, its calls are refused at once.
    let started = Instant::now();
    let answer = call(vtable, &HostCall::Log { line: "still here".into() });
    assert!(matches!(answer, HostAnswer::Refused(_)), "{answer:?}");
    assert!(started.elapsed() < Duration::from_millis(10));
}

#[test]
fn a_malformed_or_oversized_message_is_refused_without_a_crash() {
    let plugins = Plugins::new("malformed");
    let (services, recorder) = services(&plugins);
    let runner = plugins.start("malformed", 0, &services);
    let vtable = runner.host_vtable();

    let (status, answer) = call_raw(vtable, b"{\"kind\":\"show\",\"value\":{not json");
    assert_eq!(status, 1);
    assert!(matches!(answer, HostAnswer::Refused(_)), "{answer:?}");

    // A well-formed call that only its size makes wrong: only the size check can refuse it.
    let payload = "x".repeat(17 << 20);
    let oversized = serde_json::to_vec(&HostCall::Log { line: payload.clone() }).unwrap();
    let started = Instant::now();
    let (status, answer) = call_raw(vtable, &oversized);
    assert_eq!(status, 1);
    assert_eq!(answer, HostAnswer::Refused("The call was over 16 MiB.".into()));
    assert!(started.elapsed() < Duration::from_millis(50), "the oversized call was read: {:?}", started.elapsed());
    assert!(!recorder.logs().iter().any(|(_, line)| line.len() >= payload.len()), "the oversized line reached the log");

    let (status, _) = call_raw(vtable, b"");
    assert_eq!(status, 1);

    // The host logs each refusal once, in one line.
    let refusals: Vec<String> = recorder.logs().into_iter().map(|(_, line)| line).filter(|line| line.starts_with("Prestissimo refused")).collect();
    assert_eq!(refusals.len(), 3, "{refusals:?}");
    assert!(refusals.iter().all(|line| !line.contains('\n')));
    assert_eq!(refusals[1], format!("Prestissimo refused a call of {} bytes: the limit is 16 MiB.", oversized.len()));

    // And the plugin carries on.
    assert_eq!(runner.state(), RunState::Running);
    runner.send(Event::ModeOpened);
    let (_, screen) = recorder.screens.recv_timeout(Duration::from_secs(1)).expect("the plugin stopped answering");
    assert_eq!(rows(&screen), 3);
    runner.quit(QUIT);
}

/// The microseconds in a fixture line "... answered <json> in <n> us".
fn micros(line: &str) -> u64 {
    line.rsplit(" in ").next().and_then(|rest| rest.strip_suffix(" us")).and_then(|n| n.parse().ok()).unwrap_or_else(|| panic!("{line}"))
}

#[test]
fn an_act_waiting_on_the_ui_is_answered_when_quitting_starts() {
    let plugins = Plugins::new("act_waiting");
    let (services, recorder) = services_with(&plugins, true);
    let runner = plugins.start("acting", 0, &services);

    // The plugin's own thread acts on the player, and the UI never answers.
    runner.send(Event::Action { key: 'A', row: None });
    assert_eq!(recorder.acts.recv_timeout(Duration::from_secs(1)).expect("the act never reached the UI"), ControlOp::NowPlaying);

    let started = Instant::now();
    runner.quit(QUIT);
    let took = started.elapsed();
    println!("quit of a plugin waiting on the UI: {:.1} ms", took.as_secs_f64() * 1000.0);
    assert!(took < Duration::from_millis(500), "quit waited for the act: {took:?}");

    let answered = recorder.log_starting("act answered ").expect("the act never returned");
    assert!(answered.contains("Prestissimo is quitting"), "{answered}");
    assert!(recorder.logs().iter().any(|(_, line)| line == r#"event {"kind":"quit"}"#), "the plugin never heard Quit: {:?}", recorder.logs());
}

#[test]
fn an_act_the_ui_never_answers_gives_up_after_its_limit() {
    let plugins = Plugins::new("act_limit");
    let (services, recorder) = services_with(&plugins, true);
    let runner = plugins.start("unanswered", 0, &services);

    // The UI keeps the reply and never answers, and nothing quits.
    runner.send(Event::Action { key: 'A', row: None });
    assert_eq!(recorder.acts.recv_timeout(Duration::from_secs(1)).expect("the act never reached the UI"), ControlOp::NowPlaying);

    let deadline = Instant::now() + ACT_LIMIT + Duration::from_secs(3);
    let answered = loop {
        if let Some(line) = recorder.log_starting("act answered ") {
            break line;
        }
        assert!(Instant::now() < deadline, "the act never returned");
        std::thread::sleep(Duration::from_millis(10));
    };
    println!("an act the UI never answers: {answered}");
    let json = answered.strip_prefix("act answered ").and_then(|rest| rest.rsplit_once(" in ")).map(|(json, _)| json).unwrap_or_else(|| panic!("{answered}"));
    let answer: ControlAnswer = serde_json::from_str(json).unwrap_or_else(|e| panic!("{answered}: {e}"));
    assert_eq!(answer, ControlAnswer::Error("the player is busy".into()));
    let took = Duration::from_micros(micros(&answered));
    assert_eq!(ACT_LIMIT, Duration::from_secs(5), "the plan's limit for an act");
    assert!(took >= ACT_LIMIT, "the act gave up early: {took:?}");
    assert!(took < ACT_LIMIT + Duration::from_millis(500), "the act waited {took:?}");

    assert_eq!(runner.state(), RunState::Running);
    runner.quit(QUIT);
}

#[test]
fn a_call_acting_on_the_player_during_quit_is_answered_at_once() {
    let plugins = Plugins::new("act_on_quit");
    let (services, recorder) = services_with(&plugins, true);
    let runner = plugins.start("quitting", 0, &services);
    assert_eq!(call(runner.host_vtable(), &HostCall::SetSetting { key: "act_on_quit".into(), value: json!(true) }), HostAnswer::Ok);

    let started = Instant::now();
    runner.quit(QUIT);
    let took = started.elapsed();
    println!("quit of a plugin that acts as it quits: {:.1} ms", took.as_secs_f64() * 1000.0);
    assert!(took < Duration::from_millis(500), "quit waited for the act: {took:?}");

    let answered = recorder.log_starting("act on quit answered ").expect("the plugin never acted");
    assert!(answered.contains("Prestissimo is quitting"), "{answered}");
    assert!(micros(&answered) < 10_000, "{answered}");
    assert!(recorder.acts.try_recv().is_err(), "the UI was asked while quitting");
}

/// The library a player syncs, as the player syncs it: `songs` made-up songs, every 250th of them
/// named "Love Song <n>", and one playlist ("Everything") of the first 100 (or all of a smaller
/// library).
struct Synced {
    songs: Vec<Song>,
}

impl prestissimo_library::LibrarySource for Synced {
    fn songs(&self, _progress: &mut dyn FnMut(usize, Option<usize>)) -> anyhow::Result<Vec<Song>> {
        Ok(self.songs.clone())
    }
    fn albums(&self) -> anyhow::Result<Vec<prestissimo_library::Album>> {
        Ok(Vec::new())
    }
    fn playlists(&self) -> anyhow::Result<Vec<Playlist>> {
        Ok(vec![Playlist { name: "Everything".into(), library_id: Some("p.1".into()), ..Default::default() }])
    }
    fn playlist_tracks(&self, _playlist: &Playlist) -> anyhow::Result<Vec<Song>> {
        Ok(self.songs[..self.songs.len().min(100)].to_vec())
    }
}

fn synced_library(path: &Path, count: usize) {
    const SYLLABLES: [&str; 16] = ["ka", "lo", "mi", "ne", "ru", "sa", "to", "vi", "ba", "de", "fu", "go", "hi", "ji", "pe", "zo"];
    let word = |n: usize| format!("{}{}{}", SYLLABLES[n % 16], SYLLABLES[n / 16 % 16], SYLLABLES[n / 256 % 16]);
    let songs = (0..count)
        .map(|i| Song {
            catalog_id: Some(format!("{}", 1_500_000_000 + i)),
            library_id: Some(format!("i.{i:08X}")),
            name: if i % 250 == 0 { format!("Love Song {i}") } else { format!("{} {}", word(i), word(i * 7 + 3)) },
            artist: word(i / 13),
            album: word(i / 11 + 5),
            duration_ms: 200_000,
            ..Song::default()
        })
        .collect();
    sync(path, songs);
}

/// Syncs `songs` into a library file, as the player does.
fn sync(path: &Path, songs: Vec<Song>) {
    let mut lib = prestissimo_library::open(path).unwrap();
    lib.sync(&Synced { songs }, &mut |_| {}).unwrap();
}

/// A catalogue no test asks: the library is searched here.
struct NoCatalogue;

impl Catalogue for NoCatalogue {
    fn search_songs(&self, _query: &str, _limit: usize) -> anyhow::Result<Vec<Song>> {
        anyhow::bail!("the catalogue is not searched here")
    }
    fn song(&self, _catalog_id: &str) -> anyhow::Result<Option<Song>> {
        Ok(None)
    }
    fn recent(&self, _limit: usize) -> anyhow::Result<Vec<Song>> {
        Ok(Vec::new())
    }
}

/// A catalogue that answers every search with the same songs.
struct Found(Vec<Song>);

impl Catalogue for Found {
    fn search_songs(&self, _query: &str, _limit: usize) -> anyhow::Result<Vec<Song>> {
        Ok(self.0.clone())
    }
    fn song(&self, _catalog_id: &str) -> anyhow::Result<Option<Song>> {
        Ok(None)
    }
    fn recent(&self, _limit: usize) -> anyhow::Result<Vec<Song>> {
        Ok(Vec::new())
    }
}

/// A song with Apple's `rating`, named `name`.
fn rated(i: usize, name: &str, rating: ContentRating) -> Song {
    Song { catalog_id: Some(format!("{}", 1_500_000_000 + i)), library_id: Some(format!("i.{i:08X}")), name: name.into(), artist: "Band".into(), album: "Record".into(), duration_ms: 200_000, rating, ..Song::default() }
}

/// What a plugin is told of each song's rating (explicit, clean, or none), by name, in the order
/// the songs came.
fn ratings(songs: &[SongRef]) -> Vec<(&str, Option<SongRating>)> {
    songs.iter().map(|s| (s.name.as_str(), s.rating)).collect()
}

/// The same, sorted by name: for a search, whose ranking of equal matches is not what is checked.
fn ratings_by_name(songs: &[SongRef]) -> Vec<(&str, Option<SongRating>)> {
    let mut found = ratings(songs);
    found.sort_by_key(|(name, _)| *name);
    found
}

/// The songs the host gives a plugin (the library's search, the catalogue's search and a playlist
/// it asks to play) carry Apple's rating, so the queue marks an explicit song a plugin plays; a
/// song with no rating carries none, and is the bytes it was before the field existed.
#[test]
fn the_songs_a_plugin_is_given_carry_their_rating() {
    let plugins = Plugins::new("ratings");
    let library = plugins.path().join("library.db");
    // The playlist "Everything" holds these in this order.
    sync(&library, vec![rated(0, "Tune Rough", ContentRating::Explicit), rated(1, "Tune Edited", ContentRating::Clean), rated(2, "Tune Plain", ContentRating::None)]);
    let catalogue = vec![rated(10, "Hit Rough", ContentRating::Explicit), rated(11, "Hit Plain", ContentRating::None)];
    let path = library.clone();
    let (services, recorder) = services_made(&plugins, false, move |s| s.with_sources(LocalLibrary::new(path), Found(catalogue)));
    let runner = plugins.start("ratings", 0, &services);
    let vtable = runner.host_vtable();

    // The library's search.
    let HostAnswer::Control(ControlAnswer::Songs { songs: found, .. }) = call(vtable, &HostCall::Act(ControlOp::SearchLibrary { query: "tune".into(), limit: 20 })) else { panic!("no songs") };
    assert_eq!(ratings_by_name(&found), [("Tune Edited", Some(SongRating::Clean)), ("Tune Plain", None), ("Tune Rough", Some(SongRating::Explicit))]);

    // The catalogue's search.
    let HostAnswer::Control(ControlAnswer::Songs { songs, .. }) = call(vtable, &HostCall::Act(ControlOp::SearchCatalog { query: "hit".into(), limit: 20 })) else { panic!("no songs") };
    assert_eq!(ratings_by_name(&songs), [("Hit Plain", None), ("Hit Rough", Some(SongRating::Explicit))]);

    // A playlist the plugin asks to play goes to the UI as its songs, in the playlist's order, each
    // with its rating.
    assert_eq!(call(vtable, &HostCall::Act(ControlOp::PlayPlaylist { name: "Everything".into() })), HostAnswer::Control(ControlAnswer::Ok));
    match recorder.acts.recv_timeout(Duration::from_secs(1)).expect("the UI was not asked to play") {
        ControlOp::Play { songs, start: 0 } => assert_eq!(ratings(&songs), [("Tune Rough", Some(SongRating::Explicit)), ("Tune Edited", Some(SongRating::Clean)), ("Tune Plain", None)]),
        other => panic!("{other:?}"),
    }

    // What the host gave for a song with no rating says nothing of one (the bytes are what they were
    // before the field existed), and what it gave for a rated one names it.
    let line = |name: &str| serde_json::to_string(found.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name} was not found"))).unwrap();
    let plain = line("Tune Plain");
    assert!(!plain.contains("rating"), "{plain}");
    let rough = line("Tune Rough");
    assert!(rough.contains(r#""rating":{"kind":"explicit"}"#), "{rough}");
    runner.quit(QUIT);
}

#[test]
fn a_plugin_searching_the_library_gets_songs_without_the_ui_thread() {
    let _budget = budget_lock();
    let plugins = Plugins::new("search");
    // The largest plausible library: 50,000 songs.
    let library = plugins.path().join("library.db");
    synced_library(&library, 50_000);
    let path = library.clone();
    let (services, recorder) = services_made(&plugins, false, move |s| s.with_sources(LocalLibrary::new(path), NoCatalogue));
    let runner = plugins.start("searches", 0, &services);
    let vtable = runner.host_vtable();

    let mut worst = Duration::ZERO;
    for _ in 0..20 {
        let started = Instant::now();
        let answer = call(vtable, &HostCall::Act(ControlOp::SearchLibrary { query: "love".into(), limit: 20 }));
        worst = worst.max(started.elapsed());
        let HostAnswer::Control(ControlAnswer::Songs { current: None, songs }) = answer else { panic!("{answer:?}") };
        assert_eq!(songs.len(), 20);
        assert!(songs.iter().all(|s| s.name.starts_with("Love Song ") && s.id.is_some() && s.length == 200.0), "{songs:?}");
    }
    println!("worst of 20 searches of a 50,000-song library through the host: {:.2} ms", worst.as_secs_f64() * 1000.0);
    assert!(worst < Duration::from_millis(100), "{worst:?}");

    // The playlists, and a query of nothing.
    assert_eq!(call(vtable, &HostCall::Act(ControlOp::Playlists)), HostAnswer::Control(ControlAnswer::Playlists(vec!["Everything".into()])));
    let HostAnswer::Control(ControlAnswer::Error(why)) = call(vtable, &HostCall::Act(ControlOp::SearchLibrary { query: "  ".into(), limit: 20 })) else { panic!("an empty query searched") };
    assert!(!why.is_empty());
    assert!(recorder.acts.try_recv().is_err(), "the UI was asked");

    // A playlist by name is read here too, and the UI is asked only to play its songs.
    assert_eq!(call(vtable, &HostCall::Act(ControlOp::PlayPlaylist { name: "every".into() })), HostAnswer::Control(ControlAnswer::Ok));
    match recorder.acts.recv_timeout(Duration::from_secs(1)).expect("the UI was not asked to play") {
        ControlOp::Play { songs, start: 0 } => {
            assert_eq!(songs.len(), 100);
            assert_eq!(songs[0], SongRef { id: Some("1500000000".into()), name: "Love Song 0".into(), artist: songs[0].artist.clone(), album: songs[0].album.clone(), length: 200.0, rating: None });
        }
        other => panic!("{other:?}"),
    }
    let HostAnswer::Control(ControlAnswer::Error(why)) = call(vtable, &HostCall::Act(ControlOp::PlayPlaylist { name: "No such list".into() })) else { panic!("a playlist that is not there played") };
    assert!(why.contains("Everything"), "{why}");
    runner.quit(QUIT);
}

#[test]
fn a_key_to_a_new_screen_takes_well_under_a_frame() {
    let _budget = budget_lock();
    let plugins = Plugins::new("keys");
    let (services, recorder) = services(&plugins);
    let runner = plugins.start("keys", 0, &services);
    runner.send(Event::ModeOpened);
    recorder.screens.recv_timeout(Duration::from_secs(1)).expect("no first screen");

    // Keys the stand-in has no special meaning for (d, p, s, t and w do).
    let keys: Vec<char> = "abcefghijklmnoqruvxyz0123456789".chars().collect();
    let round_trips = |count: usize, rows_each: usize| {
        let mut worst = Duration::ZERO;
        for i in 0..count {
            let key = keys[i % keys.len()];
            let started = Instant::now();
            runner.send(Event::Action { key, row: None });
            let (_, screen) = recorder.screens.recv_timeout(Duration::from_secs(1)).expect("no screen for a key");
            worst = worst.max(started.elapsed());
            assert_eq!(screen.header, Some(format!("key {key}")));
            assert_eq!(rows(&screen), rows_each);
        }
        worst
    };

    let worst = round_trips(1_000, 3);
    println!("worst of 1,000 keys to a new 3-row screen: {:.3} ms", worst.as_secs_f64() * 1000.0);
    assert!(worst < Duration::from_millis(16), "{worst:?}");

    // The largest plausible screen: a 5,000-row list.
    assert_eq!(call(runner.host_vtable(), &HostCall::SetSetting { key: "rows".into(), value: json!(5_000) }), HostAnswer::Ok);
    let worst = round_trips(100, 5_000);
    println!("worst of 100 keys to a new 5,000-row screen: {:.3} ms", worst.as_secs_f64() * 1000.0);
    assert!(worst < Duration::from_millis(16), "{worst:?}");
    runner.quit(QUIT);
}
