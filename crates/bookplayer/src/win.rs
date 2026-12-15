//! COM and Media Foundation start-up, and [`Wake`], the event a render thread sleeps on.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::MediaFoundation::{MFStartup, MFSTARTUP_FULL, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject, INFINITE};

use crate::error::{Error, ErrorKind};

thread_local! {
    static COM: Cell<bool> = const { Cell::new(false) };
}

/// Makes sure COM is initialized on this thread (the multithreaded apartment, unless the thread
/// already chose one) and Media Foundation is started in the process. Returns false when Media
/// Foundation could not start (a Windows N edition without the Media Feature Pack).
///
/// The same pattern as `prestissimo_media::win::ensure_com`, kept here so this crate stands alone.
pub(crate) fn ensure_com() -> bool {
    COM.with(|c| {
        if !c.get() {
            // SAFETY: initializing COM on the current thread; an already-initialized thread
            // (RPC_E_CHANGED_MODE, S_FALSE) keeps its apartment.
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            c.set(true);
        }
    });
    static MF: OnceLock<bool> = OnceLock::new();
    // SAFETY: MFStartup has no preconditions; it is reference counted and never shut down here
    // (Media Foundation stays up until the process ends).
    *MF.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok() })
}

/// Windows wait time in milliseconds: `None` waits forever; a short positive wait is at least 1 ms.
pub(crate) fn millis(timeout: Option<Duration>) -> u32 {
    match timeout {
        None => INFINITE,
        Some(d) if d.is_zero() => 0,
        Some(d) => d.as_millis().clamp(1, (INFINITE - 1) as u128) as u32,
    }
}

/// An auto-reset Windows event: [`Wake::set`] wakes one [`Wake::wait`], or the next one if
/// nothing waits yet. The player's render thread sleeps on it (together with the device's own
/// event in [`crate::WasapiOutput`]); every control call sets it.
pub struct Wake(HANDLE);

// SAFETY: an event handle can be set and waited on from any thread.
unsafe impl Send for Wake {}
unsafe impl Sync for Wake {}

impl Wake {
    pub fn new() -> Result<Wake, Error> {
        // SAFETY: an unnamed auto-reset event, initially not set; closed in Drop.
        unsafe { CreateEventW(None, false, false, None) }
            .map(Wake)
            .map_err(|e| Error::new(ErrorKind::Other, "Windows could not create an event.").with_code(e.code().0))
    }

    /// Wakes the waiter.
    pub fn set(&self) {
        // SAFETY: the handle is a live event until Drop.
        let _ = unsafe { SetEvent(self.0) };
    }

    /// Blocks until set or until `timeout` passes (`None`: no limit). True when it was set.
    pub fn wait(&self, timeout: Option<Duration>) -> bool {
        // SAFETY: the handle is a live event until Drop.
        unsafe { WaitForSingleObject(self.0, millis(timeout)) == WAIT_OBJECT_0 }
    }

    /// The raw event handle, for an [`crate::AudioOutput`] that waits on it together with its own
    /// events (`WaitForMultipleObjects`). It stays owned by this `Wake`.
    pub fn raw(&self) -> *mut c_void {
        self.0 .0
    }

    pub(crate) fn handle(&self) -> HANDLE {
        self.0
    }
}

impl Drop for Wake {
    fn drop(&mut self) {
        // SAFETY: closing the event this value owns, once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl std::fmt::Debug for Wake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Wake")
    }
}
