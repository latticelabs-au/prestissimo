//! The C boundary between Prestissimo and a plugin's DLL.
//!
//! Nothing Rust-specific crosses it: two tables of C functions, and JSON bytes. Each side frees
//! its own memory. A plugin exports two functions, which [`crate::export!`] writes:
//!
//! - `prestissimo_plugin_api() -> u32`: the API version it was built against.
//! - `prestissimo_plugin_start(host: *const HostVtable) -> PluginVtable`: starts it.
//!
//! The host calls the plugin's `event` from one thread at a time, and the plugin calls the host's
//! `call` from any of its threads. Every C function body runs inside `catch_unwind`, so a panic
//! never crosses the boundary.
//!
//! Every function across the boundary takes raw pointers, so each is an `unsafe` function: the
//! caller keeps the promises its type documents. [`crate::Host`] and [`LoadedPlugin`] keep them,
//! so plugins and Prestissimo never call these directly.

use crate::{Event, Host, Plugin, API_VERSION, MAX_MESSAGE};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::null_mut;
use std::sync::OnceLock;

/// The host's call succeeded.
pub const CALL_OK: u8 = 0;
/// The host refused the call; the answer, a `HostAnswer::Refused`, explains.
pub const CALL_REFUSED: u8 = 1;
/// The plugin took the event.
pub const EVENT_OK: u8 = 0;
/// The plugin could not read the event (bad JSON, too long, or a kind it does not know) and
/// ignored it.
pub const EVENT_UNREAD: u8 = 1;
/// The plugin panicked, now or earlier, and runs no more of its code.
pub const EVENT_PANICKED: u8 = 2;

/// Where the host writes its answer to a call: `write(out, bytes, len)` appends `len` bytes to the
/// caller's buffer.
///
/// # Safety
///
/// `out` is the `out` the caller passed to this call, and `bytes` points at `len` readable bytes.
pub type WriteFn = unsafe extern "C" fn(out: *mut c_void, bytes: *const u8, len: usize);

/// One call to the host: `req` holds `len` bytes of a JSON `HostCall`. The host writes its
/// answer, a JSON `HostAnswer`, by calling `write(out, bytes, len)` once or more before
/// returning, and returns [`CALL_OK`] or [`CALL_REFUSED`].
///
/// # Safety
///
/// `ctx` is the `ctx` of the table this function came from, `req` points at `len` readable bytes
/// for the length of the call, and `out` is whatever `write` expects, alive until the call
/// returns.
pub type CallFn = unsafe extern "C" fn(ctx: *const c_void, req: *const u8, len: usize, out: *mut c_void, write: WriteFn) -> u8;

/// One event for the plugin: `len` bytes of a JSON `Event`. Returns [`EVENT_OK`],
/// [`EVENT_UNREAD`] or [`EVENT_PANICKED`].
///
/// # Safety
///
/// `instance` is the instance of the table this function came from, not yet dropped, and no
/// other event for it runs at the same time. `event` points at `len` readable bytes.
pub type EventFn = unsafe extern "C" fn(instance: *mut c_void, event: *const u8, len: usize) -> u8;

/// Ends the plugin and frees it.
///
/// # Safety
///
/// `instance` is the instance of the table this function came from. It is called once, last, and
/// the instance is never used again.
pub type DropFn = unsafe extern "C" fn(instance: *mut c_void);

/// Prestissimo's side, handed to the plugin at start. The host leaks one per plugin, so it lives
/// as long as the process.
#[repr(C)]
pub struct HostVtable {
    pub api: u32,
    /// The host's own context, passed back on each call.
    pub ctx: *const c_void,
    /// One call, from any of the plugin's threads. See [`CallFn`].
    pub call: CallFn,
}

// SAFETY: the host promises that `ctx` and `call` may be used from any thread at once.
unsafe impl Send for HostVtable {}
unsafe impl Sync for HostVtable {}

/// The plugin's side, returned by `prestissimo_plugin_start`.
#[repr(C)]
pub struct PluginVtable {
    pub api: u32,
    /// The running plugin; null when it failed to start.
    pub instance: *mut c_void,
    /// One event. See [`EventFn`].
    pub event: EventFn,
    /// Ends the plugin and frees it, once, last. After the plugin panicked it frees nothing and
    /// runs none of its code. See [`DropFn`].
    pub drop: DropFn,
}

/// The type of `prestissimo_plugin_api`.
pub type ApiFn = unsafe extern "C" fn() -> u32;
/// The type of `prestissimo_plugin_start`.
pub type StartFn = unsafe extern "C" fn(host: *const HostVtable) -> PluginVtable;

/// A running plugin on its own side of the boundary.
pub(crate) struct Instance<P> {
    plugin: P,
    panicked: bool,
}

/// Starts plugin `P` for `prestissimo_plugin_start`. A null `host`, a host of another API version
/// or a panic in [`Plugin::new`] gives a table with a null instance.
///
/// # Safety
///
/// `host` is null or points at a [`HostVtable`] that lives as long as the process.
#[doc(hidden)]
pub unsafe fn start<P: Plugin>(host: *const HostVtable) -> PluginVtable {
    let instance = catch_unwind(AssertUnwindSafe(|| {
        if host.is_null() {
            return null_mut();
        }
        // SAFETY: the caller's promise.
        let vtable: &'static HostVtable = unsafe { &*host };
        if vtable.api != API_VERSION {
            return null_mut();
        }
        let host = Host::from_vtable(vtable);
        if host_is_another_module(vtable) {
            log_panics_through(&host);
        }
        let plugin = P::new(host);
        Box::into_raw(Box::new(Instance { plugin, panicked: false })) as *mut c_void
    }))
    .unwrap_or(null_mut());
    PluginVtable { api: API_VERSION, instance, event: event::<P>, drop: drop_instance::<P> }
}

/// The host that this copy of the standard library reports panics to.
static PANIC_HOST: OnceLock<Host> = OnceLock::new();

/// Sends every panic in this copy of the standard library to the plugin's log, as one line,
/// instead of to the console, where it would land on top of Prestissimo's screen. Only the first
/// host counts.
///
/// A plugin's DLL carries its own copy of the standard library, so its panic hook is its own: this
/// changes nothing for Prestissimo or for another plugin. It is called only when the host is in
/// another module, so a test that links a plugin and a stand-in host into one program keeps its
/// own hook.
fn log_panics_through(host: &Host) {
    if PANIC_HOST.set(host.clone()).is_ok() {
        std::panic::set_hook(Box::new(|info| {
            if let Some(host) = PANIC_HOST.get() {
                host.log(&panic_line(info));
            }
        }));
    }
}

/// "The plugin panicked at <file:line:column>: <message>", on one line.
fn panic_line(info: &std::panic::PanicHookInfo<'_>) -> String {
    let message = info.payload_as_str().unwrap_or("a panic with no message");
    let place = info.location().map_or_else(|| "an unknown place".to_string(), |l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
    let line = format!("The plugin panicked at {place}: {message}");
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether the host's code is in another module (DLL or program) than this code, as it is for a
/// plugin DLL that Prestissimo loaded. Then this copy of the standard library is the plugin's own.
#[cfg(windows)]
fn host_is_another_module(vtable: &HostVtable) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleExW(flags: u32, name: *const u16, module: *mut *mut c_void) -> i32;
    }
    const FROM_ADDRESS: u32 = 0x4;
    const UNCHANGED_REFCOUNT: u32 = 0x2;
    /// An address in this module.
    static HERE: u8 = 0;
    let module = |address: *const c_void| {
        let mut module = null_mut();
        // SAFETY: with FROM_ADDRESS the name is only an address inside a module, and with
        // UNCHANGED_REFCOUNT the module's reference count stays as it is.
        let found = unsafe { GetModuleHandleExW(FROM_ADDRESS | UNCHANGED_REFCOUNT, address as *const u16, &mut module) };
        (found != 0).then_some(module)
    };
    match (module(vtable.call as *const c_void), module(&HERE as *const u8 as *const c_void)) {
        (Some(host), Some(here)) => host != here,
        _ => false,
    }
}

#[cfg(not(windows))]
fn host_is_another_module(_vtable: &HostVtable) -> bool {
    false
}

/// Takes the plugin back out of an instance that [`start`] made.
///
/// # Safety
///
/// `instance` came from `start::<P>`, is not null and is not used again.
#[cfg(feature = "testkit")]
pub(crate) unsafe fn into_plugin<P: Plugin>(instance: *mut c_void) -> P {
    // SAFETY: the caller's promise.
    unsafe { Box::from_raw(instance as *mut Instance<P>) }.plugin
}

unsafe extern "C" fn event<P: Plugin>(instance: *mut c_void, ptr: *const u8, len: usize) -> u8 {
    catch_unwind(AssertUnwindSafe(|| {
        if instance.is_null() {
            return EVENT_UNREAD;
        }
        // SAFETY: a non-null instance came from `start::<P>`, and the host sends one event at a
        // time, never after `drop`.
        let instance = unsafe { &mut *(instance as *mut Instance<P>) };
        if instance.panicked {
            return EVENT_PANICKED;
        }
        if len > MAX_MESSAGE || (ptr.is_null() && len > 0) {
            return EVENT_UNREAD;
        }
        // SAFETY: the host passes `len` readable bytes at `ptr`.
        let bytes = if len == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(ptr, len) } };
        let Ok(event) = serde_json::from_slice::<Event>(bytes) else {
            return EVENT_UNREAD;
        };
        match catch_unwind(AssertUnwindSafe(|| instance.plugin.event(event))) {
            Ok(()) => EVENT_OK,
            Err(_) => {
                instance.panicked = true;
                EVENT_PANICKED
            }
        }
    }))
    .unwrap_or(EVENT_PANICKED)
}

unsafe extern "C" fn drop_instance<P: Plugin>(instance: *mut c_void) {
    if instance.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: a non-null instance came from `start::<P>`, and the host drops it once, last.
        let instance = unsafe { Box::from_raw(instance as *mut Instance<P>) };
        if instance.panicked {
            // A plugin that panicked runs no more of its code, not even its drop: its state may be
            // half changed, and its drop could wait for something that never comes. Leaked.
            std::mem::forget(instance);
        }
    }));
}

/// The plugin panicked, now or earlier. It runs no more of its code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panicked;

impl std::fmt::Display for Panicked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The plugin stopped after an error in its code.")
    }
}

impl std::error::Error for Panicked {}

/// A started plugin, from the host's side. Dropping it ends the plugin, unless it panicked: then
/// none of its code runs again, its drop included.
#[cfg(feature = "host")]
pub struct LoadedPlugin {
    vtable: PluginVtable,
    panicked: bool,
}

// SAFETY: a plugin is `Send` (the `Plugin` trait requires it), and `LoadedPlugin` calls into it
// from one thread at a time (`event` takes `&mut self`).
#[cfg(feature = "host")]
unsafe impl Send for LoadedPlugin {}

#[cfg(feature = "host")]
impl LoadedPlugin {
    /// Starts a plugin through its `prestissimo_plugin_start`.
    ///
    /// # Safety
    ///
    /// `start` is a plugin's `prestissimo_plugin_start` whose `prestissimo_plugin_api` answered
    /// [`API_VERSION`], from a DLL that stays loaded while the plugin runs.
    pub unsafe fn start(start: StartFn, host: &'static HostVtable) -> Result<LoadedPlugin, String> {
        // SAFETY: the caller's promise; the start function catches its own panics.
        let vtable = unsafe { start(host) };
        if vtable.api != API_VERSION {
            // Its table may not be laid out as this one is, so none of it is called, not even drop.
            return Err(format!("The plugin answered for API version {}, and Prestissimo speaks version {API_VERSION}.", vtable.api));
        }
        if vtable.instance.is_null() {
            return Err("The plugin did not start: its code stopped with an error.".into());
        }
        Ok(LoadedPlugin { vtable, panicked: false })
    }

    /// Hands the plugin one event and waits for it to return. An event the plugin cannot read
    /// is ignored on its side. After a panic the plugin is not called again.
    pub fn event(&mut self, e: &Event) -> Result<(), Panicked> {
        if self.panicked {
            return Err(Panicked);
        }
        let Ok(bytes) = serde_json::to_vec(e) else {
            return Ok(());
        };
        if bytes.len() > MAX_MESSAGE {
            return Ok(());
        }
        // SAFETY: the table and its live instance came from the plugin's start function, events
        // go one at a time (`&mut self`), and the instance is dropped only with `self`.
        match unsafe { (self.vtable.event)(self.vtable.instance, bytes.as_ptr(), bytes.len()) } {
            EVENT_PANICKED => {
                self.panicked = true;
                Err(Panicked)
            }
            _ => Ok(()),
        }
    }
}

#[cfg(feature = "host")]
impl Drop for LoadedPlugin {
    fn drop(&mut self) {
        if self.panicked {
            return;
        }
        // SAFETY: as in `event`; this is the last use of the instance.
        unsafe { (self.vtable.drop)(self.vtable.instance) };
    }
}

/// Exports a [`Plugin`] from a DLL: `export!(MyPlugin);` once, at the crate root of a `cdylib`.
#[macro_export]
macro_rules! export {
    ($plugin:ty) => {
        /// The plugin API version this plugin was built against.
        #[no_mangle]
        pub extern "C" fn prestissimo_plugin_api() -> u32 {
            $crate::API_VERSION
        }

        /// Starts the plugin. When Prestissimo loaded this DLL, the first start also sends the
        /// DLL's panics to the plugin's log, as one line each, instead of to the console.
        ///
        /// # Safety
        ///
        /// `host` is null or points at Prestissimo's table, which lives as long as the process.
        #[no_mangle]
        pub unsafe extern "C" fn prestissimo_plugin_start(host: *const $crate::abi::HostVtable) -> $crate::abi::PluginVtable {
            // SAFETY: the caller's promise.
            unsafe { $crate::abi::start::<$plugin>(host) }
        }
    };
}
