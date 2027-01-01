//! What the relay asks of Windows, through plain Win32 calls (this crate has no Windows bindings):
//! one relay per user, and word when relay.json changes. Who may open a file is
//! prestissimo-secrets' rule, the one every secret file is written by.

pub use prestissimo_secrets::owner_only::{create_new as create_owner_only, is_owner_only, owner_only, user_sid};
#[cfg(windows)]
pub use prestissimo_secrets::owner_only::create_with_sddl;

/// The name of the relay's single-instance mutex for the current user:
/// `Local\prestissimo-relay-<SID>`, held by the relay's thread in the player while it runs
/// (`prestissimo connect claude-web --remove` waits on the same name). Releases before the relay
/// moved into the player held it in `prestissimo-relay.exe`, so one of those still running keeps
/// the link to itself.
pub fn instance_name() -> String {
    let who = user_sid().unwrap_or_else(|_| {
        let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
        user.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect()
    });
    format!("Local\\prestissimo-relay-{who}")
}

#[cfg(windows)]
pub use windows_impl::*;

#[cfg(windows)]
mod windows_impl {
    use std::ffi::{c_void, OsStr};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    type Handle = *mut c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *const c_void,
            disposition: u32,
            flags: u32,
            template: Handle,
        ) -> Handle;
        fn CloseHandle(handle: Handle) -> i32;
        fn CreateMutexW(attributes: *const c_void, initial_owner: i32, name: *const u16) -> Handle;
        fn ReleaseMutex(handle: Handle) -> i32;
        fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
        fn GetLastError() -> u32;
        fn ReadDirectoryChangesW(
            directory: Handle,
            buffer: *mut c_void,
            length: u32,
            watch_subtree: i32,
            filter: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
            completion: *mut c_void,
        ) -> i32;
        fn CancelSynchronousIo(thread: Handle) -> i32;
    }

    const OPEN_EXISTING: u32 = 3;
    const FILE_LIST_DIRECTORY: u32 = 0x0001;
    const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_NOTIFY_CHANGE_FILE_NAME: u32 = 0x1;
    const FILE_NOTIFY_CHANGE_SIZE: u32 = 0x8;
    const FILE_NOTIFY_CHANGE_LAST_WRITE: u32 = 0x10;
    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_ABANDONED: u32 = 0x80;

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    /// Held for as long as the relay runs. Dropped on the thread that made it, it releases the
    /// mutex, so whoever waits on it wakes at once; that thread ending, or the process, lets it go
    /// too (abandoned).
    pub struct SingleInstance(Handle);

    // SAFETY: a mutex handle may be closed from any thread (it is released only by the thread
    // that owns it; ReleaseMutex on another fails and changes nothing).
    unsafe impl Send for SingleInstance {}

    impl Drop for SingleInstance {
        fn drop(&mut self) {
            // SAFETY: our handle, released (when this thread owns it) and closed once.
            unsafe {
                ReleaseMutex(self.0);
                CloseHandle(self.0);
            }
        }
    }

    /// The named mutex `name`, unless another thread or process has it already (Ok(None)). The
    /// calling thread owns it until the guard is dropped there or the thread ends, so a process
    /// waiting on it (`prestissimo connect claude-web --remove`) wakes when the relay stops,
    /// without polling.
    pub fn single_instance(name: &str) -> io::Result<Option<SingleInstance>> {
        let wide_name = wide(OsStr::new(name));
        // SAFETY: a NUL-terminated name; the handle is owned by the returned guard.
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 1, wide_name.as_ptr());
            let err = GetLastError();
            if h.is_null() {
                // A mutex of that name made by another account: not ours to share, so not ours to run.
                return if err == ERROR_ACCESS_DENIED { Ok(None) } else { Err(io::Error::from_raw_os_error(err as i32)) };
            }
            if err == ERROR_ALREADY_EXISTS {
                // Opened, not owned (initial ownership is not taken for a mutex that exists):
                // another holds it, or nobody does and someone only has it open (a look at whether
                // the relay runs, or a wait for it to stop that ended). Taken when nobody holds it.
                match WaitForSingleObject(h, 0) {
                    WAIT_OBJECT_0 | WAIT_ABANDONED => return Ok(Some(SingleInstance(h))),
                    _ => {
                        CloseHandle(h);
                        return Ok(None);
                    }
                }
            }
            Ok(Some(SingleInstance(h)))
        }
    }

    /// Calls back (from its own thread) whenever a file named `name` in a folder is created,
    /// replaced, renamed, removed or written, or when the folder can no longer be watched (it was
    /// removed). It waits in ReadDirectoryChangesW: no polling, no CPU while nothing changes.
    pub struct Watcher {
        thread: Option<JoinHandle<()>>,
        stop: Arc<AtomicBool>,
    }

    pub fn watch(dir: &Path, name: &str, notify: impl Fn() + Send + 'static) -> io::Result<Watcher> {
        let path = wide(dir.as_os_str());
        // SAFETY: a NUL-terminated path; the handle is moved to the thread, which closes it. Every
        // sharing mode is allowed, so the folder can still be renamed or deleted.
        let h = unsafe {
            CreateFileW(path.as_ptr(), FILE_LIST_DIRECTORY, FILE_SHARE_ALL, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, std::ptr::null_mut())
        };
        if h as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        let handle = h as usize;
        let name: Vec<u16> = name.encode_utf16().collect();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = std::thread::Builder::new().name("relay.json watch".into()).spawn(move || {
            let h = handle as Handle;
            // u32 cells: FILE_NOTIFY_INFORMATION records are DWORD aligned.
            let mut buf = vec![0u32; 4096];
            while !stopping.load(Ordering::SeqCst) {
                let mut returned = 0u32;
                // SAFETY: a valid directory handle and a buffer of the size given, both ours.
                let ok = unsafe {
                    ReadDirectoryChangesW(
                        h,
                        buf.as_mut_ptr().cast(),
                        (buf.len() * 4) as u32,
                        0,
                        FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE,
                        &mut returned,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if stopping.load(Ordering::SeqCst) {
                    break;
                }
                if ok == 0 {
                    // The folder is gone (or cannot be watched): the file is as good as gone.
                    notify();
                    break;
                }
                // Zero bytes: more changed than fit, so it may have been the file.
                if returned == 0 || names_in(&buf, returned as usize).any(|n| eq_ignore_case(&n, &name)) {
                    notify();
                }
            }
            // SAFETY: our handle, closed once.
            unsafe { CloseHandle(h) };
        })?;
        Ok(Watcher { thread: Some(thread), stop })
    }

    /// The file names in a buffer of FILE_NOTIFY_INFORMATION records.
    fn names_in(buf: &[u32], len: usize) -> impl Iterator<Item = Vec<u16>> + '_ {
        let bytes = len.min(buf.len() * 4);
        let mut offset = Some(0usize);
        std::iter::from_fn(move || {
            let at = offset?;
            if at + 12 > bytes {
                offset = None;
                return None;
            }
            let word = |i: usize| buf[(at + i) / 4];
            let (next, name_len) = (word(0) as usize, word(8) as usize);
            let start = at + 12;
            let end = (start + name_len).min(bytes);
            let name: Vec<u16> = (start..end)
                .step_by(2)
                .map(|b| {
                    let w = buf[b / 4];
                    if b % 4 == 0 { (w & 0xffff) as u16 } else { (w >> 16) as u16 }
                })
                .collect();
            offset = if next == 0 { None } else { Some(at + next) };
            Some(name)
        })
    }

    fn eq_ignore_case(a: &[u16], b: &[u16]) -> bool {
        let lower = |c: u16| if (b'A' as u16..=b'Z' as u16).contains(&c) { c + 32 } else { c };
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| lower(*x) == lower(*y))
    }

    impl Drop for Watcher {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let Some(thread) = self.thread.take() else { return };
            // The thread waits inside ReadDirectoryChangesW: cancel that wait. It may be just
            // about to call it, so try again until it has ended (bounded).
            let deadline = Instant::now() + Duration::from_secs(2);
            while !thread.is_finished() && Instant::now() < deadline {
                // SAFETY: the thread's own handle, valid while the JoinHandle lives.
                unsafe { CancelSynchronousIo(thread.as_raw_handle()) };
                std::thread::sleep(Duration::from_millis(5));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::super::{create_owner_only, create_with_sddl, is_owner_only, user_sid};
        use super::*;

        #[test]
        fn names_are_read_from_notify_records() {
            // Two records: "a.txt" then "relay.json".
            let mut bytes: Vec<u8> = Vec::new();
            let rec = |next: u32, name: &str| {
                let n: Vec<u16> = name.encode_utf16().collect();
                let mut r = Vec::new();
                r.extend(next.to_le_bytes());
                r.extend(1u32.to_le_bytes());
                r.extend(((n.len() * 2) as u32).to_le_bytes());
                for c in n {
                    r.extend(c.to_le_bytes());
                }
                while r.len() % 4 != 0 {
                    r.push(0);
                }
                r
            };
            let first = rec(0, "a.txt");
            let next = first.len() as u32;
            bytes.extend(rec(next, "a.txt"));
            bytes.extend(rec(0, "relay.json"));
            let words: Vec<u32> = bytes.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
            let names: Vec<String> = names_in(&words, bytes.len()).map(|n| String::from_utf16_lossy(&n)).collect();
            assert_eq!(names, ["a.txt", "relay.json"]);
            assert!(eq_ignore_case(&"RELAY.json".encode_utf16().collect::<Vec<_>>(), &"relay.json".encode_utf16().collect::<Vec<_>>()));
            // A truncated buffer ends the walk instead of reading past it.
            assert_eq!(names_in(&words, 8).count(), 0);
        }

        #[test]
        fn one_instance_per_name() {
            let name = format!("Local\\prestissimo-relay-test-{}-{:?}", std::process::id(), std::thread::current().id());
            let first = single_instance(&name).unwrap().expect("the first one runs");
            // Another thread of the same process does not (the relay runs in the player now, and
            // any other process would be told the same).
            let other = name.clone();
            assert!(std::thread::spawn(move || single_instance(&other).unwrap().is_none()).join().unwrap(), "a second one does not");
            drop(first);
            assert!(single_instance(&name).unwrap().is_some(), "once the first is gone, another may run");
            // A holder on a thread that drops it while the thread goes on: it is free at once.
            let (held, release) = (std::sync::mpsc::channel::<()>(), std::sync::mpsc::channel::<()>());
            let (held_tx, held_rx) = held;
            let (release_tx, release_rx) = release;
            let n = name.clone();
            let holder = std::thread::spawn(move || {
                let guard = single_instance(&n).unwrap().expect("free");
                held_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                drop(guard);
                held_tx.send(()).unwrap();
                // The thread goes on after the drop.
                release_rx.recv().unwrap();
            });
            held_rx.recv().unwrap();
            assert!(single_instance(&name).unwrap().is_none(), "held by the other thread");
            release_tx.send(()).unwrap();
            held_rx.recv().unwrap();
            assert!(single_instance(&name).unwrap().is_some(), "released by the drop, while that thread still runs");
            release_tx.send(()).unwrap();
            holder.join().unwrap();
            // A mutex someone only has open (a look at whether the relay runs) is taken all the same.
            let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            // SAFETY: a NUL-terminated name; the handle is closed below.
            let looking = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
            assert!(!looking.is_null());
            let taken = single_instance(&name).unwrap();
            assert!(taken.is_some(), "a mutex nobody holds is taken though it is open elsewhere");
            assert!(std::thread::spawn({
                let n = name.clone();
                move || single_instance(&n).unwrap().is_none()
            })
            .join()
            .unwrap(), "and then it is held");
            drop(taken);
            // SAFETY: the handle made above, closed once.
            unsafe { CloseHandle(looking) };
        }

        #[test]
        fn owner_only_files_are_told_from_shared_ones() {
            let dir = std::env::temp_dir().join(format!("prestissimo-relay-sys-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mine = dir.join("mine.json");
            drop(create_owner_only(&mine).unwrap());
            assert!(is_owner_only(&mine).unwrap());
            let shared = dir.join("shared.json");
            drop(create_with_sddl(&shared, &format!("D:P(A;;FA;;;{})(A;;FR;;;BU)", user_sid().unwrap())).unwrap());
            assert!(!is_owner_only(&shared).unwrap(), "Users can read it");
            let inherited = dir.join("plain.json");
            std::fs::write(&inherited, "{}").unwrap();
            assert!(!is_owner_only(&inherited).unwrap(), "a plain file takes its folder's access list");
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn the_watch_wakes_for_its_file_only_and_ends_when_dropped() {
            use std::sync::mpsc;
            let dir = std::env::temp_dir().join(format!("prestissimo-relay-watch-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let (tx, rx) = mpsc::channel();
            let watcher = watch(&dir, "relay.json", move || {
                let _ = tx.send(Instant::now());
            })
            .unwrap();
            std::fs::write(dir.join("other.txt"), "x").unwrap();
            assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "another file wakes nothing");
            let t = Instant::now();
            std::fs::write(dir.join("Relay.JSON"), "{}").unwrap();
            let woke = rx.recv_timeout(Duration::from_secs(2)).expect("creating it wakes the watch");
            assert!(woke - t < Duration::from_secs(1));
            while rx.recv_timeout(Duration::from_millis(100)).is_ok() {}
            std::fs::remove_file(dir.join("Relay.JSON")).unwrap();
            rx.recv_timeout(Duration::from_secs(2)).expect("removing it wakes the watch");
            let t = Instant::now();
            drop(watcher);
            assert!(t.elapsed() < Duration::from_secs(1), "dropping the watch ends its thread at once");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(not(windows))]
pub use other_impl::*;

#[cfg(not(windows))]
mod other_impl {
    use std::io;
    use std::path::Path;

    pub struct SingleInstance;

    /// Without named mutexes: always the only one.
    pub fn single_instance(_name: &str) -> io::Result<Option<SingleInstance>> {
        Ok(Some(SingleInstance))
    }

    pub struct Watcher;

    /// Without a watch, relay.json is read again on each reconnect.
    pub fn watch(_dir: &Path, _name: &str, _notify: impl Fn() + Send + 'static) -> io::Result<Watcher> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "no folder watch on this system"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_access_list_for_the_user_alone_counts_as_owner_only() {
        let me = |t: &str| t == "S-1-5-21-1-2-3-1001";
        assert!(owner_only("D:P(A;;FA;;;S-1-5-21-1-2-3-1001)", &me));
        assert!(!owner_only("D:(A;;FA;;;S-1-5-21-1-2-3-1001)", &me), "inherited ACEs may follow");
        assert!(!owner_only("D:P(A;;FA;;;S-1-5-21-1-2-3-1001)(A;;FR;;;WD)", &me), "Everyone can read");
        assert!(!owner_only("D:P(A;;FA;;;SY)", &me));
        assert!(!owner_only("D:NO_ACCESS_CONTROL", &me));
        assert!(!owner_only("", &me));
        assert!(instance_name().starts_with("Local\\prestissimo-relay-"));
    }
}
