//! Running a plugin: its own thread, its events, its calls to the host, a panic and quitting.

use crate::calls::Services;
use crate::loader::PluginDll;
use crate::manifest::Manifest;
use prestissimo_plugin::abi::{HostVtable, LoadedPlugin, CALL_OK, CALL_REFUSED};
use prestissimo_plugin::{Event, HostAnswer, HostCall, API_VERSION, MAX_MESSAGE};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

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
    /// Set when Prestissimo asks the plugin to quit. Calls that would wait on the UI are then
    /// refused at once.
    quitting: AtomicBool,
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
        true
    }

    fn state(&self) -> RunState {
        match &*self.why.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(why) => RunState::Stopped(why.clone()),
            None => RunState::Running,
        }
    }

    fn answer(&self, req: *const u8, len: usize) -> HostAnswer {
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
        if self.quitting.load(Ordering::SeqCst) && matches!(call, HostCall::Act(_)) {
            return HostAnswer::Refused("Prestissimo is quitting.".into());
        }
        self.services.answer(self.plugin, call)
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches('.').to_string()
}

/// The host's side of every plugin's calls: `ctx` is the plugin's leaked [`Ctx`].
extern "C" fn host_call(ctx: *const c_void, req: *const u8, len: usize, out: *mut c_void, write: extern "C" fn(*mut c_void, *const u8, usize)) -> u8 {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: every table this function is in points at a leaked `Ctx`.
        let ctx = unsafe { &*(ctx as *const Ctx) };
        let answer = catch_unwind(AssertUnwindSafe(|| ctx.answer(req, len))).unwrap_or_else(|_| HostAnswer::Refused("Prestissimo could not answer the call.".into()));
        let status = if matches!(answer, HostAnswer::Refused(_)) { CALL_REFUSED } else { CALL_OK };
        if let Ok(bytes) = serde_json::to_vec(&answer) {
            write(out, bytes.as_ptr(), bytes.len());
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
    /// Disconnects when the plugin's thread ends.
    done: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl Runner {
    /// Starts plugin number `index` on its own thread: it calls the DLL's start function there,
    /// then sends [`Event::Started`]. The DLL stays loaded until the process exits.
    pub fn start(index: usize, dll: PluginDll, services: Arc<Services>) -> Runner {
        let (manifest, lib, start) = dll.into_parts();
        // Never unloaded: the plugin's own threads may run its code until the process exits.
        std::mem::forget(lib);
        let ctx: &'static Ctx = Box::leak(Box::new(Ctx { services, plugin: index, stopped: AtomicBool::new(false), why: Mutex::new(None), quitting: AtomicBool::new(false) }));
        let vtable: &'static HostVtable = Box::leak(Box::new(HostVtable { api: API_VERSION, ctx: ctx as *const Ctx as *const c_void, call: host_call }));
        let (events, inbox) = channel::<Event>();
        let (done_tx, done) = channel::<()>();
        let name = manifest.name.clone();
        let spawned = std::thread::Builder::new().name(format!("plugin-{}", manifest.id)).spawn(move || {
            let _done = done_tx;
            // SAFETY: `load` checked the DLL's API version, and the DLL is never unloaded.
            let mut plugin = match unsafe { LoadedPlugin::start(start, vtable) } {
                Ok(plugin) => plugin,
                Err(why) => {
                    if ctx.stop(&why) {
                        ctx.services.bridge.stopped(index, why);
                    }
                    return;
                }
            };
            // The thread sleeps on its inbox between events.
            for event in std::iter::once(Event::Started).chain(inbox) {
                let quit = event == Event::Quit;
                if plugin.event(&event).is_err() {
                    // None of its code runs again, not even its drop.
                    std::mem::forget(plugin);
                    let why = format!("{name} stopped after an error in its code.");
                    if ctx.stop(&why) {
                        ctx.services.bridge.stopped(index, why);
                    }
                    return;
                }
                if quit {
                    break;
                }
            }
            drop(plugin);
        });
        let thread = match spawned {
            Ok(thread) => Some(thread),
            Err(e) => {
                let why = format!("{} could not start a thread: {e}.", manifest.name);
                if ctx.stop(&why) {
                    ctx.services.bridge.stopped(index, why);
                }
                None
            }
        };
        Runner { manifest, events, ctx, vtable, done, thread }
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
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
    pub fn quit(mut self, limit: Duration) {
        self.ctx.quitting.store(true, Ordering::SeqCst);
        self.send(Event::Quit);
        let finished = !matches!(self.done.recv_timeout(limit), Err(RecvTimeoutError::Timeout));
        if finished {
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
        self.ctx.stop("Prestissimo quit.");
    }
}
