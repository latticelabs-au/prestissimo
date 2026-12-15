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

use crate::{Event, Host, Plugin, API_VERSION, MAX_MESSAGE};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::null_mut;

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

/// Prestissimo's side, handed to the plugin at start. The host leaks one per plugin, so it lives
/// as long as the process.
#[repr(C)]
pub struct HostVtable {
    pub api: u32,
    /// The host's own context, passed back on each call.
    pub ctx: *const c_void,
    /// One call: `req` holds `len` bytes of a JSON `HostCall`. The host writes its answer, a JSON
    /// `HostAnswer`, by calling `write(out, bytes, len)` once or more before returning, and
    /// returns [`CALL_OK`] or [`CALL_REFUSED`].
    pub call: extern "C" fn(ctx: *const c_void, req: *const u8, len: usize, out: *mut c_void, write: extern "C" fn(*mut c_void, *const u8, usize)) -> u8,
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
    /// One event: `len` bytes of a JSON `Event`. Returns [`EVENT_OK`], [`EVENT_UNREAD`] or
    /// [`EVENT_PANICKED`].
    pub event: extern "C" fn(*mut c_void, *const u8, usize) -> u8,
    /// Ends the plugin and frees it. Called once, last.
    pub drop: extern "C" fn(*mut c_void),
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
        let plugin = P::new(Host::from_vtable(vtable));
        Box::into_raw(Box::new(Instance { plugin, panicked: false })) as *mut c_void
    }))
    .unwrap_or(null_mut());
    PluginVtable { api: API_VERSION, instance, event: event::<P>, drop: drop_instance::<P> }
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

extern "C" fn event<P: Plugin>(instance: *mut c_void, ptr: *const u8, len: usize) -> u8 {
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

extern "C" fn drop_instance<P: Plugin>(instance: *mut c_void) {
    if instance.is_null() {
        return;
    }
    // SAFETY: a non-null instance came from `start::<P>`, and the host drops it once, last.
    let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(instance as *mut Instance<P>) })));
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

/// A started plugin, from the host's side. Dropping it ends the plugin.
#[cfg(feature = "host")]
pub struct LoadedPlugin {
    vtable: PluginVtable,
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
        Ok(LoadedPlugin { vtable })
    }

    /// Hands the plugin one event and waits for it to return. An event the plugin cannot read
    /// is ignored on its side.
    pub fn event(&mut self, e: &Event) -> Result<(), Panicked> {
        let Ok(bytes) = serde_json::to_vec(e) else {
            return Ok(());
        };
        if bytes.len() > MAX_MESSAGE {
            return Ok(());
        }
        match (self.vtable.event)(self.vtable.instance, bytes.as_ptr(), bytes.len()) {
            EVENT_PANICKED => Err(Panicked),
            _ => Ok(()),
        }
    }
}

#[cfg(feature = "host")]
impl Drop for LoadedPlugin {
    fn drop(&mut self) {
        (self.vtable.drop)(self.vtable.instance);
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

        /// Starts the plugin. `host` points at Prestissimo's table, which lives as long as the
        /// process does.
        #[no_mangle]
        pub extern "C" fn prestissimo_plugin_start(host: *const $crate::abi::HostVtable) -> $crate::abi::PluginVtable {
            // SAFETY: Prestissimo passes its table, which it never frees.
            unsafe { $crate::abi::start::<$plugin>(host) }
        }
    };
}
