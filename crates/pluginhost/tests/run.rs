//! Running plugins: each on its own thread, calls to the host, a panic that stops one plugin,
//! malformed and oversized calls, a plugin that hangs when asked to quit, and the time from a key
//! to the plugin's new screen.
//!
//! Each test loads its own copies of the stand-in plugin's DLL, which cargo builds beside this
//! test binary.

use prestissimo_plugin::abi::HostVtable;
use prestissimo_plugin::serde_json::{self, json};
use prestissimo_plugin::{Body, ControlAnswer, ControlOp, Event, Form, HostAnswer, HostCall, Screen};
use prestissimo_pluginhost::{discover, load, Bridge, RunState, Runner, Services};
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

/// A plugins folder of its own for one test, removed afterwards (as far as Windows lets go of
/// the DLLs, which stay loaded).
struct Plugins(PathBuf);

impl Plugins {
    fn new(name: &str) -> Plugins {
        let dir = std::env::temp_dir().join(format!("prestissimo-pluginhost-run-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Plugins(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// A copy of the stand-in under this id, loaded and started as plugin `index`.
    fn start(&self, id: &str, index: usize, services: &Arc<Services>) -> Runner {
        let dir = self.0.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = format!(
            "id = \"{id}\"\nname = \"Stand-in {id}\"\nversion = \"1.0.0\"\napi = 1\nauthor = \"latticelabs-au\"\ndescription = \"A stand-in\"\nrepository = \"https://github.com/latticelabs-au/prestissimo\"\nmode = true\n"
        );
        std::fs::write(dir.join("manifest.toml"), manifest).unwrap();
        std::fs::copy(fixture_dll(), dir.join(format!("{id}.dll"))).unwrap();
        let found = discover(&self.0).into_iter().find(|f| f.dir.ends_with(id)).unwrap();
        Runner::start(index, load(&found).unwrap(), Arc::clone(services))
    }
}

impl Drop for Plugins {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A UI side that records what it is given.
struct RecordingBridge {
    screens: Sender<(usize, Screen)>,
    stopped: Sender<(usize, String)>,
}

impl Bridge for RecordingBridge {
    fn screen(&self, plugin: usize, screen: Screen) {
        let _ = self.screens.send((plugin, screen));
    }

    fn notice(&self, _plugin: usize, _text: String) {}

    fn ask(&self, _plugin: usize, _id: String, _question: String) {}

    fn settings_form(&self, _plugin: usize, _form: Form) {}

    fn act(&self, _plugin: usize, _op: ControlOp, reply: Sender<ControlAnswer>) {
        let _ = reply.send(ControlAnswer::Ok);
    }

    fn stopped(&self, plugin: usize, why: String) {
        let _ = self.stopped.send((plugin, why));
    }
}

struct Recorder {
    screens: Receiver<(usize, Screen)>,
    stopped: Receiver<(usize, String)>,
    logs: Arc<Mutex<Vec<(usize, String)>>>,
}

impl Recorder {
    fn logs(&self) -> Vec<(usize, String)> {
        self.logs.lock().unwrap().clone()
    }
}

fn services() -> (Arc<Services>, Recorder) {
    let (screens_tx, screens) = channel();
    let (stopped_tx, stopped) = channel();
    let logs = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&logs);
    let bridge = Arc::new(RecordingBridge { screens: screens_tx, stopped: stopped_tx });
    let services = Services::new(bridge, move |plugin, line: &str| sink.lock().unwrap().push((plugin, line.to_string())));
    (Arc::new(services), Recorder { screens, stopped, logs })
}

/// Calls the host as a plugin would, with raw bytes.
fn call_raw(vtable: &HostVtable, request: &[u8]) -> (u8, HostAnswer) {
    extern "C" fn write(out: *mut c_void, bytes: *const u8, len: usize) {
        // SAFETY: `out` is the Vec below, and the host passes `len` readable bytes.
        unsafe { (*(out as *mut Vec<u8>)).extend_from_slice(std::slice::from_raw_parts(bytes, len)) };
    }
    let mut out: Vec<u8> = Vec::new();
    let status = (vtable.call)(vtable.ctx, request.as_ptr(), request.len(), &mut out as *mut Vec<u8> as *mut c_void, write);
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
    let (services, recorder) = services();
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
    let (services, recorder) = services();
    let panics = plugins.start("panics", 0, &services);
    let carries_on = plugins.start("carries_on", 1, &services);

    panics.send(Event::Action { key: '!', row: None });
    let (plugin, why) = recorder.stopped.recv_timeout(Duration::from_secs(2)).expect("the bridge never heard of the stop");
    assert_eq!(plugin, 0);
    assert!(!why.is_empty() && !why.contains('\n'), "{why:?}");
    assert!(matches!(panics.state(), RunState::Stopped(_)), "{:?}", panics.state());
    assert!(recorder.stopped.recv_timeout(Duration::from_millis(200)).is_err(), "stopped is called once");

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

#[test]
fn calls_after_a_stop_fail_at_once_and_never_deadlock() {
    let plugins = Plugins::new("probe");
    let (services, recorder) = services();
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
    let (services, _recorder) = services();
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
    let (services, recorder) = services();
    let runner = plugins.start("malformed", 0, &services);
    let vtable = runner.host_vtable();

    let (status, answer) = call_raw(vtable, b"{\"kind\":\"show\",\"value\":{not json");
    assert_eq!(status, 1);
    assert!(matches!(answer, HostAnswer::Refused(_)), "{answer:?}");

    let oversized = vec![b' '; 17 << 20];
    let started = Instant::now();
    let (status, answer) = call_raw(vtable, &oversized);
    assert_eq!(status, 1);
    assert!(matches!(answer, HostAnswer::Refused(_)), "{answer:?}");
    assert!(started.elapsed() < Duration::from_millis(50), "the oversized call was read: {:?}", started.elapsed());

    let (status, _) = call_raw(vtable, b"");
    assert_eq!(status, 1);

    // The host logs each refusal once, in one line.
    let refusals: Vec<String> = recorder.logs().into_iter().map(|(_, line)| line).filter(|line| line.starts_with("Prestissimo refused")).collect();
    assert_eq!(refusals.len(), 3, "{refusals:?}");
    assert!(refusals.iter().all(|line| !line.contains('\n')));

    // And the plugin carries on.
    assert_eq!(runner.state(), RunState::Running);
    runner.send(Event::ModeOpened);
    let (_, screen) = recorder.screens.recv_timeout(Duration::from_secs(1)).expect("the plugin stopped answering");
    assert_eq!(rows(&screen), 3);
    runner.quit(QUIT);
}

#[test]
fn a_key_to_a_new_screen_takes_well_under_a_frame() {
    let plugins = Plugins::new("keys");
    let (services, recorder) = services();
    let runner = plugins.start("keys", 0, &services);
    runner.send(Event::ModeOpened);
    recorder.screens.recv_timeout(Duration::from_secs(1)).expect("no first screen");

    // Keys the stand-in has no special meaning for (p, s, t and w do).
    let keys: Vec<char> = "abcdefghijklmnoqruvxyz0123456789".chars().collect();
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
