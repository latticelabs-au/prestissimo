//! A plugin's storage: its data folder, its settings in `settings.json` there, and its secrets in
//! `secrets.json`, a file only the user's account can open. A secret's text never reaches a log
//! or a Debug form.
//!
//! Each test loads its own copy of the stand-in plugin's DLL, which cargo builds beside this test
//! binary, with its data folder under the test's own folder, never in %APPDATA%. The folders go
//! under cargo's target folder, so `cargo clean` removes them.

use prestissimo_plugin::abi::HostVtable;
use prestissimo_plugin::serde_json::{self, json, Value};
use prestissimo_plugin::{ControlAnswer, ControlOp, Form, Hidden, HostAnswer, HostCall, Screen};
use prestissimo_pluginhost::{discover, load, private_file, Bridge, Runner, Services};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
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
    let base = std::path::absolute(env!("CARGO_TARGET_TMPDIR")).expect("an absolute temp folder").join("pluginhost-storage");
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

/// A copy of the stand-in under this id (in its own folder, `copy`, so a second copy can be
/// loaded as a later start of the same plugin), started as plugin 0.
fn start(root: &Path, id: &str, copy: &str, services: &Arc<Services>) -> Runner {
    let dir = root.join("plugins").join(copy).join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = format!(
        "id = \"{id}\"\nname = \"Stand-in {id}\"\nversion = \"1.0.0\"\napi = 1\nauthor = \"latticelabs-au\"\ndescription = \"A stand-in\"\nrepository = \"https://github.com/latticelabs-au/prestissimo\"\nmode = true\n"
    );
    std::fs::write(dir.join("manifest.toml"), manifest).unwrap();
    let dll = std::env::current_exe().unwrap().parent().unwrap().join("prestissimo_plugin_fixture.dll");
    std::fs::copy(dll, dir.join(format!("{id}.dll"))).unwrap();
    let found = discover(&root.join("plugins").join(copy)).into_iter().next().unwrap();
    Runner::start(0, load(&found).unwrap(), Arc::clone(services))
}

/// Services whose log lines go to `logs`, with the data folders under `root`.
fn make_services(root: &Path, logs: &Arc<Mutex<Vec<String>>>) -> Arc<Services> {
    let sink = Arc::clone(logs);
    Arc::new(Services::new(Arc::new(NoUi), move |_, line: &str| sink.lock().unwrap().push(line.to_string())).with_data_root(root.join("data")))
}

/// Calls the host as the plugin would.
fn call(vtable: &HostVtable, call: &HostCall) -> HostAnswer {
    unsafe extern "C" fn write(out: *mut c_void, bytes: *const u8, len: usize) {
        // SAFETY: `out` is the Vec below, and the host passes `len` readable bytes.
        unsafe { (*(out as *mut Vec<u8>)).extend_from_slice(std::slice::from_raw_parts(bytes, len)) };
    }
    let request = serde_json::to_vec(call).unwrap();
    let mut out: Vec<u8> = Vec::new();
    // SAFETY: the table is the runner's, the request is readable, and `out` is what `write` expects.
    unsafe { (vtable.call)(vtable.ctx, request.as_ptr(), request.len(), &mut out as *mut Vec<u8> as *mut c_void, write) };
    serde_json::from_slice(&out).unwrap()
}

const SECRET: &str = "s3cr3t-t0ken-4471";

#[test]
fn settings_round_trip_and_secrets_are_owner_only() {
    let root = folder("round_trip");
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let services = make_services(&root, &logs);
    let runner = start(&root, "keeper", "first", &services);
    let vtable = runner.host_vtable();
    let data = root.join("data").join("keeper");

    // The data folder is the plugin's own, a full path, made when asked for.
    assert_eq!(call(vtable, &HostCall::DataDir), HostAnswer::DataDir(data.clone()));
    assert!(data.is_dir());

    // Settings: set, read back, kept in settings.json.
    assert_eq!(call(vtable, &HostCall::Setting { key: "server".into() }), HostAnswer::Setting(None));
    assert_eq!(call(vtable, &HostCall::SetSetting { key: "server".into(), value: json!("https://abs.example") }), HostAnswer::Ok);
    assert_eq!(call(vtable, &HostCall::SetSetting { key: "books".into(), value: json!({"b1": 61.5, "b2": [1, 2]}) }), HostAnswer::Ok);
    assert_eq!(call(vtable, &HostCall::Setting { key: "server".into() }), HostAnswer::Setting(Some(json!("https://abs.example"))));
    let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(data.join("settings.json")).unwrap()).unwrap();
    assert_eq!(on_disk, json!({"server": "https://abs.example", "books": {"b1": 61.5, "b2": [1, 2]}}));
    // A null removes one.
    assert_eq!(call(vtable, &HostCall::SetSetting { key: "books".into(), value: Value::Null }), HostAnswer::Ok);
    assert_eq!(call(vtable, &HostCall::Setting { key: "books".into() }), HostAnswer::Setting(None));

    // A secret: in secrets.json, which only this account can open, and never in settings.json.
    let set = HostCall::SetSecret { key: "token".into(), value: Some(Hidden(SECRET.into())) };
    assert_eq!(call(vtable, &set), HostAnswer::Ok);
    let got = call(vtable, &HostCall::Secret { key: "token".into() });
    assert_eq!(got, HostAnswer::Secret(Some(Hidden(SECRET.into()))));
    let secrets = data.join("secrets.json");
    assert_eq!(private_file::is_owner_only(&secrets).unwrap(), true, "secrets.json can be opened by others");
    assert!(std::fs::read_to_string(&secrets).unwrap().contains(SECRET));
    assert!(!std::fs::read_to_string(data.join("settings.json")).unwrap().contains(SECRET));
    // Changed, it is still owner-only.
    assert_eq!(call(vtable, &HostCall::SetSecret { key: "other".into(), value: Some(Hidden("x".into())) }), HostAnswer::Ok);
    assert_eq!(private_file::is_owner_only(&secrets).unwrap(), true, "a rewritten secrets.json can be opened by others");

    // Its text is in no Debug form and no log line.
    for shown in [format!("{set:?}"), format!("{got:?}"), format!("{services:?}")] {
        assert!(!shown.contains(SECRET), "{shown}");
    }
    runner.quit(Duration::from_secs(2));

    // The next start: the same settings and secret.
    let logs_again = Arc::new(Mutex::new(Vec::<String>::new()));
    let again = make_services(&root, &logs_again);
    let runner = start(&root, "keeper", "second", &again);
    let vtable = runner.host_vtable();
    assert_eq!(call(vtable, &HostCall::Setting { key: "server".into() }), HostAnswer::Setting(Some(json!("https://abs.example"))));
    assert_eq!(call(vtable, &HostCall::Secret { key: "token".into() }), HostAnswer::Secret(Some(Hidden(SECRET.into()))));
    // Removed, it is gone.
    assert_eq!(call(vtable, &HostCall::SetSecret { key: "token".into(), value: None }), HostAnswer::Ok);
    assert_eq!(call(vtable, &HostCall::Secret { key: "token".into() }), HostAnswer::Secret(None));
    assert!(!std::fs::read_to_string(&secrets).unwrap().contains(SECRET));
    runner.quit(Duration::from_secs(2));

    let all: Vec<String> = logs.lock().unwrap().iter().chain(logs_again.lock().unwrap().iter()).cloned().collect();
    assert!(!all.is_empty(), "the plugin logged its events");
    assert!(all.iter().all(|l| !l.contains(SECRET)), "{all:?}");
}

#[test]
fn a_plugin_without_an_app_data_folder_keeps_no_settings_and_says_why() {
    let root = folder("no_folder");
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&logs);
    // Plugin 7 never started here: Prestissimo knows no id, so no folder, for it.
    let services = Services::new(Arc::new(NoUi), move |_, line: &str| sink.lock().unwrap().push(line.to_string())).with_data_root(root.join("data"));
    assert!(matches!(services.answer(7, HostCall::DataDir), HostAnswer::Refused(_)));
    assert!(matches!(services.answer(7, HostCall::SetSetting { key: "a".into(), value: json!(1) }), HostAnswer::Refused(_)));
    assert_eq!(services.answer(7, HostCall::Setting { key: "a".into() }), HostAnswer::Setting(None));
    assert!(matches!(services.answer(7, HostCall::SetSecret { key: "a".into(), value: Some(Hidden(SECRET.into())) }), HostAnswer::Refused(_)));
    assert_eq!(services.answer(7, HostCall::Secret { key: "a".into() }), HostAnswer::Secret(None));
    assert!(!root.join("data").exists(), "nothing was made");
}

/// The largest plausible settings: a thousand keys. Reading one is a lookup in memory; writing
/// one writes the whole file.
#[test]
fn a_thousand_settings_read_and_write_within_budget() {
    let root = folder("budget");
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let services = make_services(&root, &logs);
    let runner = start(&root, "many", "first", &services);
    let vtable = runner.host_vtable();

    let mut writes = Vec::with_capacity(1_000);
    for i in 0..1_000 {
        let started = Instant::now();
        let answer = call(vtable, &HostCall::SetSetting { key: format!("book-{i:04}"), value: json!({"place": i as f64 * 1.5, "title": format!("Book number {i}")}) });
        writes.push(started.elapsed());
        assert_eq!(answer, HostAnswer::Ok);
    }
    let mut reads = Duration::ZERO;
    for i in 0..10_000 {
        let started = Instant::now();
        let answer = call(vtable, &HostCall::Setting { key: format!("book-{:04}", i % 1_000) });
        reads = reads.max(started.elapsed());
        assert!(matches!(answer, HostAnswer::Setting(Some(_))));
    }
    writes.sort();
    let (p95, worst) = (writes[writes.len() * 95 / 100], writes[writes.len() - 1]);
    println!(
        "a setting written, with up to 1,000 kept: p95 {:.2} ms, worst {:.2} ms; read: worst of 10,000 {:.3} ms",
        p95.as_secs_f64() * 1000.0,
        worst.as_secs_f64() * 1000.0,
        reads.as_secs_f64() * 1000.0
    );
    assert!(reads < Duration::from_millis(5), "{reads:?}");
    assert!(p95 < Duration::from_millis(25), "{p95:?}");
    let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(root.join("data").join("many").join("settings.json")).unwrap()).unwrap();
    assert_eq!(on_disk.as_object().map(|o| o.len()), Some(1_000));
    runner.quit(Duration::from_secs(2));
}
