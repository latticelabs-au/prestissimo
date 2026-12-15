//! Answering plugins' calls: [`Services`] and the UI's side, [`Bridge`].

use prestissimo_plugin::serde_json::Value;
use prestissimo_plugin::{ControlAnswer, ControlOp, Form, HostAnswer, HostCall, Screen};
use std::collections::HashMap;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The UI's side of the host. Every method is called on a plugin's thread and returns at once:
/// the UI picks the work up on its own thread.
pub trait Bridge: Send + Sync {
    /// The plugin's latest screen. Only the latest one matters.
    fn screen(&self, plugin: usize, screen: Screen);
    fn notice(&self, plugin: usize, text: String);
    fn ask(&self, plugin: usize, id: String, question: String);
    fn settings_form(&self, plugin: usize, form: Form);
    /// An operation on Prestissimo's own player. The answer goes back through `reply`.
    fn act(&self, plugin: usize, op: ControlOp, reply: Sender<ControlAnswer>);
    /// The plugin stopped on its own (it panicked, or did not start), and why.
    fn stopped(&self, plugin: usize, why: String);
}

/// How long a call acting on the player waits for the UI before giving up.
pub const ACT_LIMIT: Duration = Duration::from_secs(5);

/// Everything the host offers plugins. Shared by every plugin's thread.
pub struct Services {
    pub(crate) bridge: Arc<dyn Bridge>,
    log: Box<dyn Fn(usize, &str) + Send + Sync>,
    /// Until settings are kept in each plugin's data folder, they last as long as the process.
    settings: Mutex<HashMap<(usize, String), Value>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Services {
    /// `log` takes the plugin's lines, and the host's own lines about a plugin (each starting
    /// "Prestissimo").
    pub fn new(bridge: Arc<dyn Bridge>, log: impl Fn(usize, &str) + Send + Sync + 'static) -> Services {
        Services { bridge, log: Box::new(log), settings: Mutex::new(HashMap::new()) }
    }

    /// A line in the log for a plugin.
    pub fn log(&self, plugin: usize, line: &str) {
        (self.log)(plugin, line);
    }

    /// Answers one call from plugin `plugin`, on the caller's thread. It never waits on the UI
    /// thread, except that acting on the player waits for the UI's answer for at most
    /// [`ACT_LIMIT`].
    pub fn answer(&self, plugin: usize, call: HostCall) -> HostAnswer {
        match call {
            HostCall::Show(screen) => {
                self.bridge.screen(plugin, screen);
                HostAnswer::Ok
            }
            HostCall::Notice { text } => {
                self.bridge.notice(plugin, text);
                HostAnswer::Ok
            }
            HostCall::Ask { id, question } => {
                self.bridge.ask(plugin, id, question);
                HostAnswer::Ok
            }
            HostCall::SettingsForm(form) => {
                self.bridge.settings_form(plugin, form);
                HostAnswer::Ok
            }
            HostCall::Act(op) => HostAnswer::Control(self.act(plugin, op)),
            HostCall::Log { line } => {
                self.log(plugin, &line);
                HostAnswer::Ok
            }
            HostCall::Setting { key } => HostAnswer::Setting(lock(&self.settings).get(&(plugin, key)).cloned()),
            HostCall::SetSetting { key, value } => {
                lock(&self.settings).insert((plugin, key), value);
                HostAnswer::Ok
            }
            HostCall::Play(_)
            | HostCall::Player(_)
            | HostCall::Position
            | HostCall::ReportPlaying(_)
            | HostCall::Download(_)
            | HostCall::StopDownload { .. }
            | HostCall::RemoveDownload { .. }
            | HostCall::Downloads
            | HostCall::LocalFile { .. }
            | HostCall::Watch { .. }
            | HostCall::DataDir
            | HostCall::Secret { .. }
            | HostCall::SetSecret { .. } => HostAnswer::Refused("not yet".into()),
        }
    }

    fn act(&self, plugin: usize, op: ControlOp) -> ControlAnswer {
        let (reply, answer) = channel();
        self.bridge.act(plugin, op, reply);
        answer.recv_timeout(ACT_LIMIT).unwrap_or_else(|_| ControlAnswer::Error("the player is busy".into()))
    }
}
