//! Answering plugins' calls: [`Services`] and the UI's side, [`Bridge`].

use crate::player::{OutputFactory, PlayerService};
use prestissimo_bookplayer::{AudioOutput, WasapiOutput};
use prestissimo_plugin::serde_json::Value;
use prestissimo_plugin::{ControlAnswer, ControlOp, Event, Form, HostAnswer, HostCall, PlaybackState, PlayerEvent, Playing, Screen};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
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
    /// An operation on Prestissimo's own player. The answer goes back through `reply`, once. A
    /// reply dropped without an answer leaves the call waiting until [`ACT_LIMIT`].
    fn act(&self, plugin: usize, op: ControlOp, reply: Sender<ControlAnswer>);
    /// The plugin stopped on its own (it panicked, or did not start), and why.
    fn stopped(&self, plugin: usize, why: String);
    /// What the plugin plays changed: through the player service (it started, paused, moved to
    /// another track, ended, failed or stopped), or as it reported its own audio. The UI reads
    /// the new state from [`Services::player`] and [`Services::reported`]. Not called for the
    /// player's position as it moves.
    fn audio_changed(&self, plugin: usize) {
        let _ = plugin;
    }
}

/// How long a call acting on the player waits for the UI before giving up.
pub const ACT_LIMIT: Duration = Duration::from_secs(5);

/// The calls acting on the player that one plugin has waiting on the UI. Closing them answers
/// each at once and refuses later ones, so a plugin never waits on a UI that is busy quitting it.
pub(crate) struct Acts {
    /// The waiting calls' reply channels; `Err` with why, once closed.
    waiting: Mutex<Result<HashMap<u64, Sender<ControlAnswer>>, String>>,
    next: AtomicU64,
}

impl Acts {
    pub(crate) fn new() -> Acts {
        Acts { waiting: Mutex::new(Ok(HashMap::new())), next: AtomicU64::new(0) }
    }

    /// Registers a waiting call. `Err` with why when closed.
    fn enter(&self, reply: &Sender<ControlAnswer>) -> Result<u64, String> {
        let ticket = self.next.fetch_add(1, Ordering::Relaxed);
        match &mut *lock(&self.waiting) {
            Ok(waiting) => {
                waiting.insert(ticket, reply.clone());
                Ok(ticket)
            }
            Err(why) => Err(why.clone()),
        }
    }

    fn leave(&self, ticket: u64) {
        if let Ok(waiting) = &mut *lock(&self.waiting) {
            waiting.remove(&ticket);
        }
    }

    /// Answers every waiting call with an error saying `why`, and refuses later ones with it.
    /// Only the first close counts.
    pub(crate) fn close(&self, why: &str) {
        let mut slot = lock(&self.waiting);
        let Ok(waiting) = &mut *slot else {
            return;
        };
        for (_, reply) in waiting.drain() {
            let _ = reply.send(ControlAnswer::Error(why.to_string()));
        }
        *slot = Err(why.to_string());
    }
}

/// Each running plugin's events, by the plugin's number: how the services reach its thread.
#[derive(Default)]
struct Inboxes(Mutex<HashMap<usize, Sender<Event>>>);

impl Inboxes {
    /// Queues `event` for the plugin's thread. Dropped once the plugin is gone.
    fn send(&self, plugin: usize, event: Event) {
        if let Some(inbox) = lock(&self.0).get(&plugin) {
            let _ = inbox.send(event);
        }
    }
}

/// Everything the host offers plugins. Shared by every plugin's thread.
pub struct Services {
    pub(crate) bridge: Arc<dyn Bridge>,
    log: Box<dyn Fn(usize, &str) + Send + Sync>,
    /// Until settings are kept in each plugin's data folder, they last as long as the process.
    settings: Mutex<HashMap<(usize, String), Value>>,
    inboxes: Arc<Inboxes>,
    player: PlayerService,
    /// What each plugin that plays its own audio last reported.
    reported: Mutex<HashMap<usize, Playing>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Services {
    /// `log` takes the plugin's lines, and the host's own lines about a plugin (each starting
    /// "Prestissimo"). The player service plays to Windows' default output.
    pub fn new(bridge: Arc<dyn Bridge>, log: impl Fn(usize, &str) + Send + Sync + 'static) -> Services {
        Services::with_output(bridge, log, Arc::new(|| Box::new(WasapiOutput::new()) as Box<dyn AudioOutput>))
    }

    /// [`Services::new`], with the player service playing to outputs made by `output` (a silent
    /// one in tests).
    pub fn with_output(bridge: Arc<dyn Bridge>, log: impl Fn(usize, &str) + Send + Sync + 'static, output: OutputFactory) -> Services {
        let inboxes = Arc::new(Inboxes::default());
        let player = {
            let (inboxes, bridge) = (Arc::clone(&inboxes), Arc::clone(&bridge));
            PlayerService::new(output, move |plugin, event| {
                let changed = !matches!(event, PlayerEvent::Position { .. });
                inboxes.send(plugin, Event::Player(event));
                if changed {
                    bridge.audio_changed(plugin);
                }
            })
        };
        Services { bridge, log: Box::new(log), settings: Mutex::new(HashMap::new()), inboxes, player, reported: Mutex::new(HashMap::new()) }
    }

    /// The player service, which plays for whichever plugin played last.
    pub fn player(&self) -> &PlayerService {
        &self.player
    }

    /// What plugin `plugin` last reported playing on its own, when it plays its own audio.
    pub fn reported(&self, plugin: usize) -> Option<Playing> {
        lock(&self.reported).get(&plugin).cloned()
    }

    /// Takes plugin `plugin`'s own audio to be in `state` now: Prestissimo sent it a transport
    /// command that does that, and its next report will say so.
    pub fn assume_reported(&self, plugin: usize, state: PlaybackState) {
        if let Some(playing) = lock(&self.reported).get_mut(&plugin) {
            playing.state = state;
        }
    }

    /// How the services reach plugin `plugin`'s thread.
    pub(crate) fn attach(&self, plugin: usize, inbox: Sender<Event>) {
        lock(&self.inboxes.0).insert(plugin, inbox);
    }

    /// Plugin `plugin` stopped, or quit: what it plays stops, without a word to it.
    pub(crate) fn plugin_gone(&self, plugin: usize) {
        let played = self.player.forget(plugin);
        let reported = lock(&self.reported).remove(&plugin).is_some();
        if played || reported {
            self.bridge.audio_changed(plugin);
        }
    }

    /// The answer to a call that changed what the plugin plays.
    fn audio(&self, plugin: usize, done: Result<(), String>) -> HostAnswer {
        match done {
            Ok(()) => {
                self.bridge.audio_changed(plugin);
                HostAnswer::Ok
            }
            Err(why) => HostAnswer::Refused(why),
        }
    }

    /// A line in the log for a plugin.
    pub fn log(&self, plugin: usize, line: &str) {
        (self.log)(plugin, line);
    }

    /// Answers one call from plugin `plugin`, on the caller's thread. It never waits on the UI
    /// thread, except that acting on the player waits for the UI's answer for at most
    /// [`ACT_LIMIT`].
    pub fn answer(&self, plugin: usize, call: HostCall) -> HostAnswer {
        self.answer_with(plugin, call, None)
    }

    /// As [`Services::answer`], with the plugin's waiting acts, which its runner can close.
    pub(crate) fn answer_with(&self, plugin: usize, call: HostCall, acts: Option<&Acts>) -> HostAnswer {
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
            HostCall::Act(op) => self.act(plugin, op, acts),
            HostCall::Log { line } => {
                self.log(plugin, &line);
                HostAnswer::Ok
            }
            HostCall::Setting { key } => HostAnswer::Setting(lock(&self.settings).get(&(plugin, key)).cloned()),
            HostCall::SetSetting { key, value } => {
                lock(&self.settings).insert((plugin, key), value);
                HostAnswer::Ok
            }
            HostCall::Play(request) => self.audio(plugin, self.player.play(plugin, request)),
            HostCall::Player(command) => self.audio(plugin, self.player.command(plugin, command)),
            HostCall::Position => HostAnswer::Position(self.player.position(plugin)),
            HostCall::ReportPlaying(playing) => {
                match playing {
                    Some(playing) => lock(&self.reported).insert(plugin, playing),
                    None => lock(&self.reported).remove(&plugin),
                };
                self.bridge.audio_changed(plugin);
                HostAnswer::Ok
            }
            HostCall::Download(_)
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

    fn act(&self, plugin: usize, op: ControlOp, acts: Option<&Acts>) -> HostAnswer {
        let (reply, answer) = channel();
        let ticket = match acts.map(|acts| acts.enter(&reply)).transpose() {
            Ok(ticket) => ticket,
            Err(why) => return HostAnswer::Refused(why),
        };
        self.bridge.act(plugin, op, reply);
        let answered = answer.recv_timeout(ACT_LIMIT).unwrap_or_else(|_| ControlAnswer::Error("the player is busy".into()));
        if let (Some(acts), Some(ticket)) = (acts, ticket) {
            acts.leave(ticket);
        }
        HostAnswer::Control(answered)
    }
}
