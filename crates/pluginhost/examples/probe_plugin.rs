//! Loads each plugin in a plugins folder as Prestissimo would, with silent services, and says
//! whether it runs:
//!
//! ```text
//! probe_plugin <plugins folder>
//! loaded example 0.1.0, first screen list
//! ```
//!
//! Each plugin starts on its own thread and hears `Started`, then `ModeOpened` when its manifest
//! has `mode = true`. A plugin with a mode must show a screen within 1 second, and every plugin
//! must quit within 2 seconds. The player service plays to a silent output, searches are refused,
//! and the plugins' data goes in a folder of the probe's own under `%TEMP%`, removed at the end.
//! What the plugins log goes to stderr.
//!
//! It exits 0 when every plugin loaded, showed a screen if it has a mode, and quit in time;
//! otherwise 1, with a line saying why. Templates' checks (`templates\check.ps1`) run it.

use prestissimo_plugin::{Body, ControlAnswer, ControlOp, Event, Form, Screen};
use prestissimo_pluginhost::{discover, load, AudioOutput, Bridge, NullOutput, Runner, Services};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How soon a plugin with a mode shows a screen once its mode opens.
const SCREEN_LIMIT: Duration = Duration::from_secs(1);
/// How long a plugin may take to quit.
const QUIT_LIMIT: Duration = Duration::from_secs(2);

/// The UI's side, as the probe sees it: each screen goes to the probe, the rest is let be.
struct Probe {
    screens: Mutex<Sender<(usize, Screen)>>,
}

impl Bridge for Probe {
    fn screen(&self, plugin: usize, screen: Screen) {
        let _ = self.screens.lock().unwrap_or_else(|e| e.into_inner()).send((plugin, screen));
    }
    fn notice(&self, _plugin: usize, _text: String) {}
    fn ask(&self, _plugin: usize, _id: String, _question: String) {}
    fn settings_form(&self, _plugin: usize, _form: Form) {}
    fn act(&self, _plugin: usize, _op: ControlOp, reply: Sender<ControlAnswer>) {
        let _ = reply.send(ControlAnswer::Error("The probe has no player.".into()));
    }
    fn stopped(&self, plugin: usize, why: String) {
        eprintln!("plugin {plugin} stopped: {why}");
    }
}

/// The kind of building block a screen is.
fn kind(screen: &Screen) -> &'static str {
    match screen.body {
        Body::List(_) => "list",
        Body::Shelves(_) => "shelves",
        Body::Page(_) => "page",
        Body::Form(_) => "form",
        Body::Text(_) => "text",
    }
}

fn main() -> ExitCode {
    let Some(folder) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("Usage: probe_plugin <plugins folder>");
        return ExitCode::from(2);
    };
    let data = std::env::temp_dir().join(format!("prs-probe-{}", std::process::id()));
    let (screens_tx, screens) = channel();
    let bridge = Arc::new(Probe { screens: Mutex::new(screens_tx) });
    let silent: prestissimo_pluginhost::OutputFactory = Arc::new(|_| Box::new(NullOutput::paced(1.0)) as Box<dyn AudioOutput>);
    let services = Arc::new(Services::with_output(bridge, |plugin, line: &str| eprintln!("log {plugin}: {line}"), silent).with_data_root(data.clone()));

    let found = discover(&folder);
    if found.is_empty() {
        println!("No plugin folders in {}.", folder.display());
        return ExitCode::FAILURE;
    }
    let mut ok = true;
    for (index, found) in found.iter().enumerate() {
        let name = found.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let dll = match load(found) {
            Ok(dll) => dll,
            Err(e) => {
                println!("{name} did not load: {e}");
                ok = false;
                continue;
            }
        };
        let (id, version, mode) = (dll.manifest.id.clone(), dll.manifest.version.clone(), dll.manifest.mode);
        // The runner sends Started first.
        let runner = Runner::start(index, dll, Arc::clone(&services));
        let mut said = format!("loaded {id} {version}");
        if mode {
            runner.send(Event::ModeOpened);
            let deadline = Instant::now() + SCREEN_LIMIT;
            let first = loop {
                match screens.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok((plugin, screen)) if plugin == index => break Some(screen),
                    Ok(_) => continue,
                    Err(_) => break None,
                }
            };
            match first {
                Some(screen) => said.push_str(&format!(", first screen {}", kind(&screen))),
                None => {
                    said.push_str(", but it showed no screen within 1 second of its mode opening");
                    ok = false;
                }
            }
        } else {
            said.push_str(", no mode");
        }
        let started = Instant::now();
        runner.quit(QUIT_LIMIT);
        let took = started.elapsed();
        if took >= QUIT_LIMIT {
            said.push_str(&format!(", and it did not quit within {} seconds", QUIT_LIMIT.as_secs()));
            ok = false;
        }
        println!("{said}");
    }
    // A plugin's DLL stays loaded until the process exits, but its data folder can go now.
    let _ = std::fs::remove_dir_all(&data);
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
