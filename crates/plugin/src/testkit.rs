//! A stand-in for Prestissimo, so a plugin's own tests can drive it and check what it asks of
//! the host, without Prestissimo. Turn on the `testkit` feature in `[dev-dependencies]`.
//!
//! ```
//! use prestissimo_plugin::testkit::{drive, TestHost};
//! use prestissimo_plugin::{Event, Host, HostCall, Plugin};
//!
//! struct Hello(Host);
//!
//! impl Plugin for Hello {
//!     fn new(host: Host) -> Self {
//!         Hello(host)
//!     }
//!     fn event(&mut self, event: Event) {
//!         if event == Event::ModeOpened {
//!             self.0.notice("Hello");
//!         }
//!     }
//! }
//!
//! let test_host = TestHost::new();
//! let mut plugin: Hello = drive(&test_host);
//! plugin.event(Event::ModeOpened);
//! assert_eq!(test_host.calls(), vec![HostCall::Notice { text: "Hello".into() }]);
//! ```
//!
//! [`check_rules`] checks a plugin against the rules Prestissimo holds every plugin to: quick
//! events, a screen as its mode opens, a Pause reflected at once, and a quick quit.

use crate::abi::{HostVtable, WriteFn, CALL_OK, CALL_REFUSED};
use crate::{ControlAnswer, ControlOp, Event, Hidden, Host, HostAnswer, HostCall, PlaybackState, Plugin, TransportCommand, API_VERSION, MAX_MESSAGE};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A test's own answer: `None` leaves the call to the default answer.
type Answer = Arc<dyn Fn(&HostCall) -> Option<HostAnswer> + Send + Sync>;

/// A stand-in host. It records every call and answers it: by default with an empty answer of the
/// right shape, keeping settings and secrets in memory; or as [`TestHost::answer_with`] or
/// [`TestHost::answer_some`] says. [`TestHost::wait_until`] waits for a call that a plugin's own
/// thread makes.
pub struct TestHost {
    inner: Arc<Inner>,
    vtable: &'static HostVtable,
}

#[derive(Default)]
struct Inner {
    calls: Mutex<Vec<HostCall>>,
    /// Woken at each call recorded.
    called: Condvar,
    answer: RwLock<Option<Answer>>,
    settings: Mutex<BTreeMap<String, serde_json::Value>>,
    secrets: Mutex<BTreeMap<String, String>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Default for TestHost {
    fn default() -> Self {
        TestHost::new()
    }
}

impl TestHost {
    pub fn new() -> TestHost {
        let inner = Arc::new(Inner::default());
        // The table and the context it points at are leaked, as Prestissimo leaks its own: a
        // plugin may keep its `Host` for as long as it likes.
        let ctx = Arc::into_raw(Arc::clone(&inner)) as *const c_void;
        let vtable = Box::leak(Box::new(HostVtable { api: API_VERSION, ctx, call }));
        TestHost { inner, vtable }
    }

    /// A [`Host`] that reaches this test host through the same C boundary and JSON a real one
    /// does.
    pub fn host(&self) -> Host {
        Host::from_vtable(self.vtable)
    }

    /// The table to pass to a plugin's `prestissimo_plugin_start`.
    pub fn vtable(&self) -> &'static HostVtable {
        self.vtable
    }

    /// Every call so far, in order. A call is recorded once it is answered, so whatever its answer
    /// did is done by the time a call is seen here.
    pub fn calls(&self) -> Vec<HostCall> {
        lock(&self.inner.calls).clone()
    }

    /// Answers every later call with `f`.
    pub fn answer_with(&self, f: impl Fn(&HostCall) -> HostAnswer + Send + Sync + 'static) {
        self.set_answer(Arc::new(move |call: &HostCall| Some(f(call))));
    }

    /// Answers the later calls `f` has an answer for with it. The rest get the default answer,
    /// with settings and secrets kept as before.
    pub fn answer_some(&self, f: impl Fn(&HostCall) -> Option<HostAnswer> + Send + Sync + 'static) {
        self.set_answer(Arc::new(f));
    }

    fn set_answer(&self, answer: Answer) {
        *self.inner.answer.write().unwrap_or_else(|e| e.into_inner()) = Some(answer);
    }

    /// Waits until the calls so far meet `done`, for up to `limit`. It checks at once, then again
    /// at each call recorded, never on a timer. False when `limit` passed first. A call counts as
    /// recorded only once it is answered, so what its answer did is done when `done` sees it.
    ///
    /// `done` runs while the calls are locked, so it must not call the host itself.
    pub fn wait_until(&self, limit: Duration, done: impl Fn(&[HostCall]) -> bool) -> bool {
        let deadline = Instant::now() + limit;
        let mut calls = lock(&self.inner.calls);
        loop {
            if done(&calls) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            calls = self.inner.called.wait_timeout(calls, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// Builds plugin `P` through the start function `export!` uses, with `host`'s table. A panic in
/// [`Plugin::new`] fails the test.
pub fn drive<P: Plugin>(host: &TestHost) -> P {
    started::<P>(host).unwrap_or_else(|why| panic!("{why}"))
}

/// Plugin `P` built as [`drive`] builds it, or why it did not start.
fn started<P: Plugin>(host: &TestHost) -> Result<P, String> {
    // SAFETY: the test host's table is leaked, so it lives as long as the process.
    let vtable = unsafe { crate::abi::start::<P>(host.vtable()) };
    if vtable.instance.is_null() {
        return Err("The plugin did not start: its Plugin::new panicked.".into());
    }
    // SAFETY: the instance came from start::<P> just now and is used nowhere else.
    Ok(unsafe { crate::abi::into_plugin::<P>(vtable.instance) })
}

/// How long [`Plugin::event`] may take, in [`check_rules`].
pub const EVENT_LIMIT: Duration = Duration::from_millis(50);
/// How soon a plugin with a mode shows a screen once its mode opens, in [`check_rules`].
pub const SCREEN_LIMIT: Duration = Duration::from_secs(1);
/// How long a plugin may take to quit, its drop included: Prestissimo waits no longer.
pub const QUIT_LIMIT: Duration = Duration::from_secs(2);
/// How long [`check_rules`] watches for a report of playing after a Pause.
const PAUSE_WATCH: Duration = Duration::from_millis(250);

/// Checks plugin `P` against the rules Prestissimo holds every plugin to, and says in one
/// sentence which it broke first. It builds the plugin on `host` as [`drive`] does, then:
///
/// - sends `Started`, and each event after it must return within [`EVENT_LIMIT`];
/// - with `mode` (the manifest's `mode = true`), sends `ModeOpened`, which must bring a
///   [`Host::show`] within [`SCREEN_LIMIT`], then `ModeClosed`;
/// - sends `Transport(Pause)`, after which no `report_playing` may say playing (a report stamped
///   before the Pause was sent is let be, as Prestissimo lets it be);
/// - sends `Quit`, which with the plugin's drop must take at most [`QUIT_LIMIT`]. It is sent
///   after a failed check too, so the plugin's threads stop.
///
/// A panic in the plugin fails the check, and none of its code runs after it, its drop included.
///
/// ```
/// use prestissimo_plugin::testkit::{check_rules, TestHost};
/// use prestissimo_plugin::{Event, Host, Plugin};
///
/// struct Quiet;
///
/// impl Plugin for Quiet {
///     fn new(_host: Host) -> Self {
///         Quiet
///     }
///     fn event(&mut self, _event: Event) {}
/// }
///
/// // Without a mode, a plugin that does nothing keeps every rule.
/// assert_eq!(check_rules::<Quiet>(&TestHost::new(), false), Ok(()));
/// ```
pub fn check_rules<P: Plugin>(host: &TestHost, mode: bool) -> Result<(), String> {
    let mut plugin = Some(started::<P>(host)?);
    let checked = check_events(&mut plugin, host, mode);
    let quit = match plugin {
        Some(plugin) => check_quit(plugin),
        None => Ok(()),
    };
    checked.and(quit)
}

/// Every check of [`check_rules`] but quitting. `plugin` becomes None once it panicked.
fn check_events<P: Plugin>(plugin: &mut Option<P>, host: &TestHost, mode: bool) -> Result<(), String> {
    timed(plugin, Event::Started)?;
    if mode {
        let before = host.calls().len();
        timed(plugin, Event::ModeOpened)?;
        let shown = host.wait_until(SCREEN_LIMIT, |calls| calls.iter().skip(before).any(|c| matches!(c, HostCall::Show(_))));
        if !shown {
            return Err("The plugin showed no screen within 1 second of its mode opening. Call Host::show when it hears ModeOpened.".into());
        }
        timed(plugin, Event::ModeClosed)?;
    }
    let before = host.calls().len();
    let sent_ms = now_ms();
    timed(plugin, Event::Transport(TransportCommand::Pause))?;
    let plays_on = |calls: &[HostCall]| {
        calls.iter().skip(before).any(|c| matches!(c, HostCall::ReportPlaying(Some(p)) if p.state == PlaybackState::Playing && (p.at_ms == 0 || p.at_ms >= sent_ms)))
    };
    if host.wait_until(PAUSE_WATCH, plays_on) {
        return Err("The plugin reported playing after Transport(Pause). Reflect a Pause at once: report paused, or nothing.".into());
    }
    Ok(())
}

/// Sends `event`, and holds the plugin to [`EVENT_LIMIT`]. A plugin that panicked is let go
/// without its drop, as Prestissimo lets it go.
fn timed<P: Plugin>(plugin: &mut Option<P>, event: Event) -> Result<(), String> {
    let Some(p) = plugin.as_mut() else {
        return Ok(());
    };
    let name = format!("{event:?}");
    let started = Instant::now();
    if catch_unwind(AssertUnwindSafe(|| p.event(event))).is_err() {
        std::mem::forget(plugin.take());
        return Err(format!("The plugin panicked while handling {name}."));
    }
    let took = started.elapsed();
    if took > EVENT_LIMIT {
        return Err(format!("The plugin took {} ms to handle {name}. Return from Plugin::event within 50 ms, and do slow work on a thread of your own.", took.as_millis()));
    }
    Ok(())
}

/// Sends `Quit` and drops the plugin, within [`QUIT_LIMIT`].
fn check_quit<P: Plugin>(mut plugin: P) -> Result<(), String> {
    let started = Instant::now();
    if catch_unwind(AssertUnwindSafe(|| plugin.event(Event::Quit))).is_err() {
        std::mem::forget(plugin);
        return Err("The plugin panicked while handling Quit.".into());
    }
    if catch_unwind(AssertUnwindSafe(move || drop(plugin))).is_err() {
        return Err("The plugin panicked as it was dropped.".into());
    }
    let took = started.elapsed();
    if took > QUIT_LIMIT {
        return Err(format!("The plugin took {:.1} s to quit. Finish within 2 seconds of Quit: note your place and stop your threads.", took.as_secs_f64()));
    }
    Ok(())
}

/// Milliseconds since the Unix epoch.
fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Inner {
    fn default_answer(&self, call: &HostCall) -> HostAnswer {
        match call {
            HostCall::Position => HostAnswer::Position(None),
            HostCall::Downloads => HostAnswer::Downloads(Vec::new()),
            HostCall::LocalFile { .. } => HostAnswer::LocalFile(None),
            HostCall::Act(op) => HostAnswer::Control(match op {
                ControlOp::NowPlaying => ControlAnswer::NowPlaying(None),
                ControlOp::Queue { .. } | ControlOp::SearchLibrary { .. } | ControlOp::SearchCatalog { .. } => ControlAnswer::Songs { current: None, songs: Vec::new() },
                ControlOp::Playlists => ControlAnswer::Playlists(Vec::new()),
                _ => ControlAnswer::Ok,
            }),
            HostCall::DataDir => HostAnswer::DataDir(std::env::temp_dir().join("prestissimo-plugin-test")),
            HostCall::Setting { key } => HostAnswer::Setting(lock(&self.settings).get(key).cloned()),
            HostCall::SetSetting { key, value } => {
                lock(&self.settings).insert(key.clone(), value.clone());
                HostAnswer::Ok
            }
            HostCall::Secret { key } => HostAnswer::Secret(lock(&self.secrets).get(key).cloned().map(Hidden)),
            HostCall::SetSecret { key, value } => {
                match value {
                    Some(value) => lock(&self.secrets).insert(key.clone(), value.0.clone()),
                    None => lock(&self.secrets).remove(key),
                };
                HostAnswer::Ok
            }
            _ => HostAnswer::Ok,
        }
    }
}

unsafe extern "C" fn call(ctx: *const c_void, req: *const u8, len: usize, out: *mut c_void, write: WriteFn) -> u8 {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller keeps the promises of `CallFn`, which are `answer`'s.
        let answered = catch_unwind(AssertUnwindSafe(|| unsafe { answer(ctx, req, len) })).unwrap_or_else(|_| HostAnswer::Refused("The test host's answer panicked.".into()));
        let status = if matches!(answered, HostAnswer::Refused(_)) { CALL_REFUSED } else { CALL_OK };
        if let Ok(bytes) = serde_json::to_vec(&answered) {
            // SAFETY: `write` and `out` are the caller's pair, and `bytes` is readable.
            unsafe { write(out, bytes.as_ptr(), bytes.len()) };
        }
        status
    }))
    .unwrap_or(CALL_REFUSED)
}

/// # Safety
///
/// `ctx` is a test host's context, and `req` points at `len` readable bytes.
unsafe fn answer(ctx: *const c_void, req: *const u8, len: usize) -> HostAnswer {
    // SAFETY: `ctx` is the leaked `Arc<Inner>` of `TestHost::new`.
    let inner = unsafe { &*(ctx as *const Inner) };
    if len > MAX_MESSAGE || (req.is_null() && len > 0) {
        return HostAnswer::Refused("The call was over 16 MiB.".into());
    }
    // SAFETY: the caller passes `len` readable bytes at `req`.
    let bytes = if len == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(req, len) } };
    let call: HostCall = match serde_json::from_slice(bytes) {
        Ok(call) => call,
        Err(e) => return HostAnswer::Refused(format!("The call could not be read: {e}")),
    };
    // The answer is worked out first and the call recorded after it, so whatever an answer does
    // is done when a wait sees the call.
    let custom = inner.answer.read().unwrap_or_else(|e| e.into_inner()).clone();
    let answered = custom.and_then(|answer| answer(&call)).unwrap_or_else(|| inner.default_answer(&call));
    lock(&inner.calls).push(call);
    inner.called.notify_all();
    answered
}
