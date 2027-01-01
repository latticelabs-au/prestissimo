//! The relay as the player runs it: on a thread of its own, started after the player's first
//! frame while claude.ai is connected, and stopped as the player quits or hands over.
//!
//! - [`Host::start`] starts the relay's thread, unless it runs already, and never waits. The
//!   thread takes the per-user mutex [`sys::instance_name`] for as long as the relay runs (so
//!   `prestissimo connect claude-web --remove` can wait for it to stop, and an older
//!   prestissimo-relay still running keeps the link to itself), reads relay.json, and ends at once,
//!   writing nothing, when there is none: claude.ai is not connected. A relay.json other accounts
//!   can open, or could while it was plain text, or that this account cannot decrypt, is refused
//!   (said in relay.log) until `prestissimo connect claude-web` saves new secrets, which asks the
//!   player to start the relay again.
//! - The link ([`run_with`]) runs on a tokio runtime with two workers, driven from the relay's own
//!   thread (as `prestissimo-relay` ran it: a burst of envelopes is read and answered on both
//!   workers at once), and each tool call on a blocking thread of its own. The player's loop never
//!   waits on the relay: the relay asks the loop what `prestissimo-mcp` asks the player, and waits
//!   for the answer on its own threads. The workers sleep while nothing comes.
//! - [`Host::stop`] tells the relay to stop and returns at once; the link is closed with code
//!   1001. A stopped host starts nothing more: the player that takes over starts its own.
//! - relay.log and the backoff are [`link::run_link`]'s.

use super::config;
use super::link::{self, stop_signal, Ended, LinkSettings, Stop, Stopper};
use super::log::{self, Log};
use super::sys;
use crate::server::AmServer;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Keeps the link for the relay.json at `path` until it is removed or `stop` comes: a watch on its
/// folder, a tokio runtime with two workers driven from the calling thread (tools run on blocking
/// threads of their own), and [`link::run_link`]. It stops at once only without a relay.json, or
/// with one other accounts can open (or could while it was plain text) or this account cannot
/// decrypt; a relay.json that cannot be read yet (a scanner holding it, a roaming AppData not
/// reachable yet at sign-in) is tried again on the backoff schedule, as it is once linked.
pub fn run_with(path: &Path, server: AmServer, settings: &LinkSettings, log: &Log, stop: Stop) -> anyhow::Result<Ended> {
    match config::load(path) {
        Ok(Some(_)) => {}
        Ok(None) => {
            log.line("there is no relay.json (run `prestissimo connect claude-web`): nothing to do");
            return Ok(Ended::Removed);
        }
        Err(e) if config::is_refused(&e) => {
            log.line(&format!("{e:#}"));
            return Err(e);
        }
        // run_link says why in the log, and tries again.
        Err(_) => {}
    }
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("claude.ai relay worker").enable_all().build()?;
    let result = runtime.block_on(async {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let folder = path.parent().unwrap_or(Path::new("."));
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or(config::FILE_NAME);
        let watcher = match sys::watch(folder, name, move || {
            let _ = tx.send(());
        }) {
            Ok(w) => Some(w),
            Err(e) => {
                log.line(&format!("relay.json is checked on each link only ({e})"));
                None
            }
        };
        let changes = watcher.as_ref().map(|_| rx);
        let ended = link::run_link(path, &server, settings, changes, log, stop).await;
        drop(watcher);
        ended
    });
    // A tool stuck on the network must not hold the relay's thread.
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

/// The relay as the player holds it. Clones are the same relay.
#[derive(Clone)]
pub struct Host {
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    log: Log,
    settings: LinkSettings,
    /// The per-user mutex held while the relay runs; None: this account's ([`sys::instance_name`],
    /// worked out on the relay's thread, so making a host asks nothing of Windows).
    instance: Option<String>,
    /// The handler for each run: the same one the stdio server serves.
    server: Box<dyn Fn() -> AmServer + Send + Sync>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    phase: Phase,
    /// Asked to start while its thread ran: it goes round once more as its run ends, if relay.json
    /// is there then (a run that had not read it yet when `prestissimo connect claude-web` saved it
    /// would otherwise miss it).
    again: bool,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Running(Stopper),
    /// Told to stop: it starts nothing more.
    Stopped,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

impl Host {
    /// The relay of this Windows account: `%APPDATA%\prestissimo\relay.json`, the log
    /// `%LOCALAPPDATA%\prestissimo\relay.log`, the contract's timings and the per-user mutex.
    pub fn for_this_account(server: impl Fn() -> AmServer + Send + Sync + 'static) -> Host {
        let path = config::default_path().unwrap_or_default();
        let log = log::default_path().map(Log::new).unwrap_or_else(Log::off);
        Host::with(path, log, LinkSettings::default(), None, server)
    }

    /// A relay for the relay.json at `path`, writing to `log`, with these timings, holding the
    /// mutex `instance` while it runs (tests give each their own).
    pub fn new(path: PathBuf, log: Log, settings: LinkSettings, instance: String, server: impl Fn() -> AmServer + Send + Sync + 'static) -> Host {
        Host::with(path, log, settings, Some(instance), server)
    }

    fn with(path: PathBuf, log: Log, settings: LinkSettings, instance: Option<String>, server: impl Fn() -> AmServer + Send + Sync + 'static) -> Host {
        let inner = Inner { path, log, settings, instance, server: Box::new(server), state: Mutex::new(State::default()) };
        Host { inner: Arc::new(inner) }
    }

    /// Starts the relay on a thread of its own, unless it runs already (a relay that runs reads a
    /// new relay.json by itself) or the host was stopped. Never waits: the thread reads relay.json
    /// and ends at once when claude.ai is not connected. Whether a relay runs or is on its way.
    pub fn start(&self) -> bool {
        let mut state = lock(&self.inner.state);
        match state.phase {
            Phase::Stopped => false,
            Phase::Running(_) => {
                state.again = true;
                true
            }
            Phase::Idle => {
                let (stopper, stop) = stop_signal();
                let inner = Arc::clone(&self.inner);
                match std::thread::Builder::new().name("claude.ai relay".into()).spawn(move || relay_thread(&inner, stop)) {
                    Ok(thread) => {
                        state.phase = Phase::Running(stopper);
                        state.thread = Some(thread);
                        true
                    }
                    Err(e) => {
                        self.inner.log.line(&format!("the relay could not start: {e}"));
                        false
                    }
                }
            }
        }
    }

    /// Tells the relay to stop, and that nothing starts it again, and returns at once: the link is
    /// closed with code 1001 and its thread ends on its own.
    pub fn stop(&self) {
        let mut state = lock(&self.inner.state);
        if let Phase::Running(stopper) = std::mem::replace(&mut state.phase, Phase::Stopped) {
            stopper.stop();
        }
    }

    /// Whether the relay's thread is running.
    pub fn running(&self) -> bool {
        lock(&self.inner.state).thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Waits up to `within` for the relay's thread to end; whether it has (tests).
    pub fn wait_ended(&self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while self.running() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
}

/// The relay's thread: one run for each start, holding the per-user mutex meanwhile, released on
/// this thread before the host hears that the relay is idle, so a start that comes next finds it
/// free.
///
/// A start that came while it ran makes it go round once more, but only while relay.json is
/// there: with relay.json gone (`prestissimo connect claude-web --remove`, or Settings' unlink)
/// there is nothing to run, and the mutex is not asked for again. `--remove` waits for the mutex
/// as this thread lets go of it, so a second ask could find it held by that wait and say another
/// relay runs when none does. relay.json is looked at off the state's lock (the player's loop
/// starts the relay under it, and never waits on the disk), and a start that came meanwhile is
/// seen after the look, so none is lost.
fn relay_thread(inner: &Inner, stop: Stop) {
    let instance = inner.instance.clone().unwrap_or_else(sys::instance_name);
    let mut first = true;
    loop {
        if first || inner.path.exists() {
            match sys::single_instance(&instance) {
                Ok(Some(held)) => {
                    run_once(inner, stop.clone());
                    drop(held);
                }
                Ok(None) => inner.log.line("another relay runs for this account (an older prestissimo-relay, say), so the player leaves the link to it"),
                Err(e) => inner.log.line(&format!("cannot tell whether another relay runs for this account: {e}")),
            }
        }
        first = false;
        let mut state = lock(&inner.state);
        let again = std::mem::take(&mut state.again);
        if !matches!(state.phase, Phase::Running(_)) || stop.is_set() {
            return;
        }
        if again {
            continue;
        }
        state.phase = Phase::Idle;
        return;
    }
}

/// One run of the relay: nothing when claude.ai is not connected, a word in the log when its
/// relay.json is refused, else the link until relay.json goes or the relay is told to stop.
fn run_once(inner: &Inner, stop: Stop) {
    match config::load(&inner.path) {
        // claude.ai is not connected: nothing to do, and nothing to say.
        Ok(None) => return,
        Err(e) if config::is_refused(&e) => {
            inner.log.line(&format!("{e:#}"));
            return;
        }
        // Linked, or tried again on the backoff schedule.
        Ok(Some(_)) | Err(_) => {}
    }
    if stop.is_set() {
        return;
    }
    inner.log.line(&format!("the relay {} started in the player", env!("CARGO_PKG_VERSION")));
    let server = (inner.server)();
    // A panic stops the relay, never the player; nothing here ever formats a secret or a message
    // body into one.
    let ran = std::panic::catch_unwind(AssertUnwindSafe(|| run_with(&inner.path, server, &inner.settings, &inner.log, stop)));
    if let Err(panic) = ran {
        let what = panic.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| panic.downcast_ref::<String>().cloned()).unwrap_or_default();
        inner.log.line(&format!("the relay stopped on an internal error: {what}"));
    }
}
