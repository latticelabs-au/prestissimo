//! A plugin's storage: its data folder, its settings in `settings.json` there, and its secrets in
//! `secrets.json`, encrypted to the user's Windows account in a file only that account can open.
//! A secret's text never reaches a log, a Debug form or the disk as it is.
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

/// Whether `bytes` hold `text` as it is.
fn holds(bytes: &[u8], text: &str) -> bool {
    bytes.windows(text.len()).any(|w| w == text.as_bytes())
}

/// secrets.json as saved: encrypted (it never holds a secret as it is), and its JSON decrypted.
fn saved_secrets(path: &Path) -> Value {
    let on_disk = std::fs::read(path).unwrap();
    assert!(prestissimo_secrets::is_encrypted(&on_disk), "secrets.json is encrypted");
    serde_json::from_slice(prestissimo_secrets::read(path).unwrap().unwrap().as_bytes()).unwrap()
}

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

    // A secret: in secrets.json, encrypted, which only this account can open, and never in
    // settings.json.
    let set = HostCall::SetSecret { key: "token".into(), value: Some(Hidden(SECRET.into())) };
    assert_eq!(call(vtable, &set), HostAnswer::Ok);
    let got = call(vtable, &HostCall::Secret { key: "token".into() });
    assert_eq!(got, HostAnswer::Secret(Some(Hidden(SECRET.into()))));
    let secrets = data.join("secrets.json");
    assert_eq!(private_file::is_owner_only(&secrets).unwrap(), true, "secrets.json can be opened by others");
    assert!(!holds(&std::fs::read(&secrets).unwrap(), SECRET), "secrets.json holds the secret as it is");
    assert_eq!(saved_secrets(&secrets), json!({"token": SECRET}));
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
    assert_eq!(saved_secrets(&secrets), json!({"other": "x"}));
    runner.quit(Duration::from_secs(2));

    let all: Vec<String> = logs.lock().unwrap().iter().chain(logs_again.lock().unwrap().iter()).cloned().collect();
    assert!(!all.is_empty(), "the plugin logged its events");
    assert!(all.iter().all(|l| !l.contains(SECRET)), "{all:?}");
}

#[test]
fn a_plain_secrets_json_from_an_earlier_release_is_encrypted_and_another_accounts_is_set_aside() {
    let root = folder("plain_secrets");
    let data = root.join("data").join("keeper");
    std::fs::create_dir_all(&data).unwrap();
    let secrets = data.join("secrets.json");
    // As an earlier release wrote it: plain JSON, in a file only this account can open.
    let mut f = private_file::create_new(&secrets).unwrap();
    std::io::Write::write_all(&mut f, format!("{{\"token\": \"{SECRET}\"}}").as_bytes()).unwrap();
    drop(f);
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let services = make_services(&root, &logs);
    let runner = start(&root, "keeper", "first", &services);
    let vtable = runner.host_vtable();
    // The same secret: nobody signs in again. And the file is encrypted now.
    assert_eq!(call(vtable, &HostCall::Secret { key: "token".into() }), HostAnswer::Secret(Some(Hidden(SECRET.into()))));
    assert_eq!(saved_secrets(&secrets), json!({"token": SECRET}));
    assert_eq!(private_file::is_owner_only(&secrets).unwrap(), true);
    runner.quit(Duration::from_secs(2));

    // Encrypted by another account (a master key this account does not have): moved aside with
    // a note that names no secret, and the plugin starts with none, free to store a new one.
    let mut blob = std::fs::read(&secrets).unwrap();
    for b in &mut blob[24..40] {
        *b ^= 0x5a;
    }
    std::fs::write(&secrets, &blob).unwrap();
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let services = make_services(&root, &logs);
    let runner = start(&root, "keeper", "second", &services);
    let vtable = runner.host_vtable();
    assert_eq!(call(vtable, &HostCall::Secret { key: "token".into() }), HostAnswer::Secret(None));
    assert_eq!(std::fs::read(data.join("secrets.json.bad")).unwrap(), blob, "kept, aside");
    let set = HostCall::SetSecret { key: "token".into(), value: Some(Hidden("a-new-sign-in".into())) };
    assert_eq!(call(vtable, &set), HostAnswer::Ok);
    assert_eq!(saved_secrets(&secrets), json!({"token": "a-new-sign-in"}));
    runner.quit(Duration::from_secs(2));
    let all = logs.lock().unwrap().join("\n");
    assert!(all.contains("encrypted by another Windows account or on another PC") && all.contains("secrets.json.bad"), "{all}");
    assert!(!all.contains(SECRET) && !all.contains("a-new-sign-in"), "{all}");
}

#[cfg(windows)]
#[test]
fn a_secrets_json_this_account_may_not_open_is_left_where_it_is() {
    // A profile moved or restored with another account's access lists keeps them: the file names
    // only another account. It is not moved aside without asking, and nothing is saved over it.
    let root = folder("denied_secrets");
    let data = root.join("data").join("keeper");
    std::fs::create_dir_all(&data).unwrap();
    let secrets = data.join("secrets.json");
    let blob = prestissimo_secrets::encrypt(format!("{{\"token\": \"{SECRET}\"}}").as_bytes()).unwrap();
    let mut f = prestissimo_secrets::owner_only::create_with_sddl(&secrets, "D:P(A;;FA;;;SY)").unwrap();
    std::io::Write::write_all(&mut f, &blob).unwrap();
    drop(f);
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let services = make_services(&root, &logs);
    let runner = start(&root, "keeper", "first", &services);
    let vtable = runner.host_vtable();
    assert_eq!(call(vtable, &HostCall::Secret { key: "token".into() }), HostAnswer::Secret(None));
    let set = HostCall::SetSecret { key: "token".into(), value: Some(Hidden("a-new-sign-in".into())) };
    match call(vtable, &set) {
        HostAnswer::Refused(why) => assert!(why.starts_with("Prestissimo could not read secrets.json: ") && !why.contains("a-new-sign-in"), "{why}"),
        other => panic!("{other:?}"),
    }
    runner.quit(Duration::from_secs(2));
    assert!(std::fs::File::open(&secrets).is_err(), "left as it was");
    assert!(!data.join("secrets.json.bad").exists());
    let all = logs.lock().unwrap().join("\n");
    assert!(!all.contains(SECRET) && !all.contains("a-new-sign-in"), "{all}");
}

#[test]
fn every_plain_secrets_json_is_encrypted_at_a_start_even_a_turned_off_plugins() {
    // Plugins no Runner starts: one turned off, one removed (its data stays), one already
    // encrypted, and a folder with no secrets.
    let root = folder("ahead");
    let data = root.join("data");
    let plain = |id: &str, shared: bool| {
        let dir = data.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("secrets.json");
        let text = format!("{{\"token\": \"{SECRET}-{id}\"}}");
        if shared {
            // Restored from a backup, say: the folder's access list, which other accounts are on.
            std::fs::write(&path, text).unwrap();
        } else {
            let mut f = private_file::create_new(&path).unwrap();
            std::io::Write::write_all(&mut f, text.as_bytes()).unwrap();
        }
        path
    };
    let off = plain("turned-off", false);
    let removed = plain("removed", true);
    let encrypted = data.join("encrypted").join("secrets.json");
    prestissimo_secrets::write(&encrypted, br#"{"token": "kept"}"#).unwrap();
    let before = std::fs::read(&encrypted).unwrap();
    std::fs::create_dir_all(data.join("no-secrets")).unwrap();

    prestissimo_pluginhost::encrypt_plain_secrets(&data);
    assert_eq!(saved_secrets(&off), json!({"token": format!("{SECRET}-turned-off")}));
    assert_eq!(saved_secrets(&removed), json!({"token": format!("{SECRET}-removed")}));
    for path in [&off, &removed] {
        assert!(!holds(&std::fs::read(path).unwrap(), SECRET) && private_file::is_owner_only(path).unwrap());
    }
    // Others could open the removed plugin's: noted as maybe seen. Nobody else the other's.
    assert!(prestissimo_secrets::may_have_been_seen(&removed) && !prestissimo_secrets::may_have_been_seen(&off));
    assert_eq!(std::fs::read(&encrypted).unwrap(), before, "an encrypted one is left as it is");
    assert_eq!(std::fs::read_dir(data.join("no-secrets")).unwrap().count(), 0, "and nothing is made where there is none");
    // Again: nothing left to do. No folder at all: nothing to do.
    prestissimo_pluginhost::encrypt_plain_secrets(&data);
    assert_eq!(saved_secrets(&off), json!({"token": format!("{SECRET}-turned-off")}));
    prestissimo_pluginhost::encrypt_plain_secrets(&root.join("missing"));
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
