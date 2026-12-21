//! Quitting a plugin whose thread lingers as it ends. The plugin returns from Quit at once, but a
//! thread-local value in its DLL sleeps in its drop when the thread ends. Windows runs that drop
//! under its loader lock, after the plugin itself is gone. `Runner::quit` must not wait for it.
//!
//! This test has a program of its own: while the plugin's thread holds the loader lock, no other
//! thread in the process can start or end, which would stall the timed tests in `run.rs`.

use prestissimo_plugin::abi::HostVtable;
use prestissimo_plugin::serde_json::{self, json};
use prestissimo_plugin::{ControlAnswer, ControlOp, Form, HostAnswer, HostCall, Screen};
use prestissimo_pluginhost::{discover, load, Bridge, Runner, Services};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct NoUi;

impl Bridge for NoUi {
    fn screen(&self, _plugin: usize, _screen: Screen) {}
    fn notice(&self, _plugin: usize, _text: String) {}
    fn ask(&self, _plugin: usize, _id: String, _question: String) {}
    fn settings_form(&self, _plugin: usize, _form: Form) {}
    fn act(&self, _plugin: usize, _op: ControlOp, reply: std::sync::mpsc::Sender<ControlAnswer>) {
        let _ = reply.send(ControlAnswer::Ok);
    }
    fn stopped(&self, _plugin: usize, _why: String) {}
}

/// A plugins folder under cargo's target folder, so `cargo clean` removes what a test leaves.
fn plugins_dir(name: &str) -> PathBuf {
    let root = std::path::absolute(env!("CARGO_TARGET_TMPDIR")).expect("an absolute temp folder").join("pluginhost-quit");
    let dir = root.join(name);
    let _ = std::fs::remove_dir_all(&dir);
    if dir.exists() {
        // Another run still holds a DLL in it.
        return root.join(format!("{name}-{}", std::process::id()));
    }
    dir
}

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

#[test]
fn quitting_returns_once_the_plugin_is_done_even_while_its_thread_lingers() {
    let dir = plugins_dir("linger");
    let plugin = dir.join("linger");
    std::fs::create_dir_all(&plugin).unwrap();
    let manifest = "id = \"linger\"\nname = \"Linger\"\nversion = \"1.0.0\"\napi = 1\nauthor = \"latticelabs-au\"\ndescription = \"A stand-in\"\nrepository = \"https://github.com/latticelabs-au/prestissimo\"\n";
    std::fs::write(plugin.join("manifest.toml"), manifest).unwrap();
    let fixture = std::env::current_exe().unwrap().parent().unwrap().join("prestissimo_plugin_fixture.dll");
    std::fs::copy(&fixture, plugin.join("linger.dll")).unwrap();

    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&logs);
    // Its data folder is beside it, never in %APPDATA%.
    let services = Arc::new(Services::new(Arc::new(NoUi), move |_, line: &str| sink.lock().unwrap().push(line.to_string())).with_data_root(dir.join("data")));
    let found = discover(&dir).into_iter().find(|f| f.dir.ends_with("linger")).unwrap();
    let runner = Runner::start(0, load(&found).unwrap(), services);

    // Its thread lingers 2.5 s as it ends: longer than the quit limit.
    assert_eq!(call(runner.host_vtable(), &HostCall::SetSetting { key: "linger_ms".into(), value: json!(2_500) }), HostAnswer::Ok);
    let started = Instant::now();
    runner.quit(Duration::from_secs(2));
    let took = started.elapsed();
    println!("quit of a plugin whose thread lingers 2.5 s as it ends: {:.1} ms", took.as_secs_f64() * 1000.0);
    assert!(logs.lock().unwrap().iter().any(|line| line == r#"event {"kind":"quit"}"#), "the plugin never heard Quit");
    assert!(took < Duration::from_millis(500), "quit waited for the plugin's thread to end: {took:?}");
}
