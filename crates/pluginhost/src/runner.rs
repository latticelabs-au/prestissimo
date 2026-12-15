//! Running a plugin: its own thread, its events, its calls to the host, a panic and quitting.

use crate::calls::{Acts, Services};
use crate::loader::PluginDll;
use crate::manifest::Manifest;
use prestissimo_plugin::abi::{HostVtable, LoadedPlugin, StartFn, WriteFn, CALL_OK, CALL_REFUSED};
use prestissimo_plugin::{Event, HostAnswer, HostCall, API_VERSION, MAX_MESSAGE};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Whether a plugin runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunState {
    Running,
    /// It stopped: it panicked, did not start, or Prestissimo quit. The text says why.
    Stopped(String),
}

/// What the host keeps about one plugin for its calls. Leaked once per plugin, with the table
/// that points at it, so a call from any of the plugin's threads finds it for as long as the
/// process runs.
struct Ctx {
    services: Arc<Services>,
    plugin: usize,
    stopped: AtomicBool,
    why: Mutex<Option<String>>,
    /// The plugin's calls waiting on the UI. Closed when Prestissimo asks the plugin to quit, or
    /// when it stops: each is then answered at once, and later ones are refused.
    acts: Acts,
}

impl Ctx {
    /// Marks the plugin stopped. True when this call stopped it.
    fn stop(&self, why: &str) -> bool {
        let mut slot = self.why.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return false;
        }
        *slot = Some(why.to_string());
        self.stopped.store(true, Ordering::SeqCst);
        drop(slot);
        self.acts.close(why);
        true
    }

    fn state(&self) -> RunState {
        match &*self.why.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(why) => RunState::Stopped(why.clone()),
            None => RunState::Running,
        }
    }

    /// # Safety
    ///
    /// `req` is null or points at `len` readable bytes for the length of the call.
    unsafe fn answer(&self, req: *const u8, len: usize) -> HostAnswer {
        if self.stopped.load(Ordering::SeqCst) {
            return HostAnswer::Refused("The plugin has stopped.".into());
        }
        // Refused before reading a byte of it.
        if len > MAX_MESSAGE {
            self.services.log(self.plugin, &format!("Prestissimo refused a call of {len} bytes: the limit is 16 MiB."));
            return HostAnswer::Refused("The call was over 16 MiB.".into());
        }
        if req.is_null() && len > 0 {
            self.services.log(self.plugin, "Prestissimo refused a call with no bytes to read.");
            return HostAnswer::Refused("The call could not be read.".into());
        }
        // SAFETY: the plugin passes `len` readable bytes at `req` for the length of the call.
        let bytes = if len == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(req, len) } };
        let call: HostCall = match serde_json::from_slice(bytes) {
            Ok(call) => call,
            Err(e) => {
                self.services.log(self.plugin, &format!("Prestissimo refused a call it could not read: {}.", one_line(&e.to_string())));
                return HostAnswer::Refused("The call could not be read.".into());
            }
        };
        self.services.answer_with(self.plugin, call, Some(&self.acts))
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches('.').to_string()
}

/// The host's side of every plugin's calls: `ctx` is the plugin's leaked [`Ctx`].
unsafe extern "C" fn host_call(ctx: *const c_void, req: *const u8, len: usize, out: *mut c_void, write: WriteFn) -> u8 {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: every table this function is in points at a leaked `Ctx`.
        let ctx = unsafe { &*(ctx as *const Ctx) };
        // SAFETY: the plugin keeps the promises of `CallFn`, which are `answer`'s.
        let answer = catch_unwind(AssertUnwindSafe(|| unsafe { ctx.answer(req, len) })).unwrap_or_else(|_| HostAnswer::Refused("Prestissimo could not answer the call.".into()));
        let status = if matches!(answer, HostAnswer::Refused(_)) { CALL_REFUSED } else { CALL_OK };
        if let Ok(bytes) = serde_json::to_vec(&answer) {
            // SAFETY: `write` and `out` are the caller's pair, and `bytes` is readable.
            unsafe { write(out, bytes.as_ptr(), bytes.len()) };
        }
        status
    }))
    .unwrap_or(CALL_REFUSED)
}

/// A plugin running on its own thread, named `plugin-<id>`.
pub struct Runner {
    manifest: Manifest,
    events: Sender<Event>,
    ctx: &'static Ctx,
    vtable: &'static HostVtable,
    /// Disconnects once the plugin's thread has run the last of the plugin's work: its drop, or
    /// its panic. The thread itself is never joined: as it ends, Windows still runs the DLL's
    /// thread-local drops, which may wait on anything. After a stop on its own, it never ends.
    done: Receiver<()>,
}

/// Runs the plugin on its own thread, from its start to its quit, and drops it there. `handled`
/// hears each event the plugin has handled. `Err` says why it stopped on its own: it did not
/// start, or it panicked. Either way the inbox is dropped on return, so later events are dropped
/// too.
fn run(start: StartFn, vtable: &'static HostVtable, inbox: Receiver<Event>, name: &str, handled: &dyn Fn(&Event)) -> Result<(), String> {
    // SAFETY: `load` checked the DLL's API version, and the DLL is never unloaded.
    let mut plugin = unsafe { LoadedPlugin::start(start, vtable) }?;
    // The thread sleeps on its inbox between events.
    for event in std::iter::once(Event::Started).chain(inbox) {
        let quit = event == Event::Quit;
        if plugin.event(&event).is_err() {
            // None of its code runs again: `LoadedPlugin` skips its drop after a panic.
            return Err(format!("{name} stopped after an error in its code."));
        }
        handled(&event);
        if quit {
            break;
        }
    }
    drop(plugin);
    Ok(())
}

/// Keeps a stopped plugin's thread from ending, until the process exits. Ending would run the
/// DLL's thread-local drops on it, and a plugin that stopped runs none of its code again: its
/// state may be half changed, and a drop could wait on something that never comes. Windows may
/// even run those drops under its loader lock, where a wait stops every thread in the process
/// from starting or ending. A parked thread takes no CPU.
fn park_forever() -> ! {
    loop {
        std::thread::park();
    }
}

impl Runner {
    /// Starts plugin number `index` on its own thread: it calls the DLL's start function there,
    /// then sends [`Event::Started`]. The DLL stays loaded until the process exits.
    pub fn start(index: usize, dll: PluginDll, services: Arc<Services>) -> Runner {
        let (manifest, lib, start) = dll.into_parts();
        // Never unloaded: the plugin's own threads may run its code until the process exits.
        std::mem::forget(lib);
        let ctx: &'static Ctx = Box::leak(Box::new(Ctx { services, plugin: index, stopped: AtomicBool::new(false), why: Mutex::new(None), acts: Acts::new() }));
        let vtable: &'static HostVtable = Box::leak(Box::new(HostVtable { api: API_VERSION, ctx: ctx as *const Ctx as *const c_void, call: host_call }));
        let (events, inbox) = channel::<Event>();
        // The services' events for it (the player's, say) go to its thread too.
        ctx.services.attach(index, &manifest.id, events.clone());
        let (done_tx, done) = channel::<()>();
        let name = manifest.name.clone();
        let spawned = std::thread::Builder::new().name(format!("plugin-{}", manifest.id)).spawn(move || {
            // Its reports after a transport command are taken as they come once it has handled
            // the command (see Services::send_transport).
            let handled = |event: &Event| {
                if matches!(event, Event::Transport(_)) {
                    ctx.services.transport_handled(index);
                }
            };
            let Err(why) = run(start, vtable, inbox, &name, &handled) else {
                // It quit: `done` disconnects now, after its drop, and the thread ends.
                drop(done_tx);
                return;
            };
            if ctx.stop(&why) {
                // What it plays stops with it.
                ctx.services.plugin_gone(index);
                ctx.services.bridge.stopped(index, why);
            }
            // Quitting waits for nothing more from this plugin.
            drop(done_tx);
            park_forever();
        });
        // The handle is dropped, so the thread runs detached.
        if let Err(e) = spawned {
            let why = format!("{} could not start a thread: {e}.", manifest.name);
            if ctx.stop(&why) {
                ctx.services.bridge.stopped(index, why);
            }
        }
        Runner { manifest, events, ctx, vtable, done }
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The plugin's number, which the services and the bridge know it by.
    pub fn index(&self) -> usize {
        self.ctx.plugin
    }

    /// The services the plugin is served by.
    pub fn services(&self) -> &Arc<Services> {
        &self.ctx.services
    }

    /// Queues an event for the plugin's thread and returns at once. Dropped after it stopped.
    pub fn send(&self, event: Event) {
        let _ = self.events.send(event);
    }

    pub fn state(&self) -> RunState {
        self.ctx.state()
    }

    /// The table the plugin calls the host through, for tests that call it as a plugin would.
    pub fn host_vtable(&self) -> &'static HostVtable {
        self.vtable
    }

    /// Sends [`Event::Quit`] and waits for the plugin to finish, for at most `limit`. Then it
    /// returns whatever the plugin does, and every later call from the plugin is refused.
    ///
    /// First, the plugin's calls acting on the player are answered with an error, and later ones
    /// refused: the UI that would answer them is busy here, quitting the plugin.
    ///
    /// To quit several plugins within one limit, call [`Runner::begin_quit`] on each, then
    /// [`Runner::finish_quit`] on each with one deadline.
    pub fn quit(self, limit: Duration) {
        let deadline = Instant::now() + limit;
        self.begin_quit();
        self.finish_quit(deadline);
    }

    /// The first half of [`Runner::quit`]: the plugin's calls acting on the player are answered
    /// with an error and later ones refused, and the plugin hears [`Event::Quit`]. Returns at once.
    pub fn begin_quit(&self) {
        self.ctx.acts.close("Prestissimo is quitting.");
        self.send(Event::Quit);
    }

    /// The second half of [`Runner::quit`]: waits for the plugin to finish, until `deadline` at
    /// the latest. Then every later call from the plugin is refused.
    pub fn finish_quit(self, deadline: Instant) {
        // Ok never comes: the channel only disconnects, when the plugin is done.
        let _ = self.done.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        self.ctx.stop("Prestissimo quit.");
        // What it played stops, now that it had its chance to note its place.
        self.ctx.services.plugin_gone(self.ctx.plugin);
    }
}
