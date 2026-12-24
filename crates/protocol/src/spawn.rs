//! Starting the player: one way for the window and `prestissimo-mcp` alike.
//!
//! [`spawn_detached`] starts a program with no window, no console of ours, its own process
//! group and none of our handles. [`spawn_in_new_console`] starts a program in a console window of
//! its own, also with none of our handles, and not even our standard ones: it gets the new
//! console's. [`open_process`] opens a started process by id, so its starter can wait on it and
//! read its exit code.

use std::path::Path;

/// Starts `program` with `args` detached: no window, no console of ours, its own process group, and
/// (when the job we run in allows it) outside our job, so it outlives us. It inherits none of our
/// handles: holding the stdio pipes a parent gave us would hide our exit from that parent for as
/// long as the child runs. Returns its process id. Nothing is kept of it: the child is not ours to
/// wait for.
#[cfg(windows)]
pub fn spawn_detached(program: &Path, args: &[&str], dir: Option<&Path>) -> std::io::Result<u32> {
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const ERROR_ACCESS_DENIED: i32 = 5;
    let flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    match detached::spawn(program, args, dir, flags | CREATE_BREAKAWAY_FROM_JOB) {
        // A job that forbids breaking away refuses the flag: start it inside the job then.
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) => detached::spawn(program, args, dir, flags),
        other => other,
    }
}

/// Off Windows (so the protocol crate builds and tests anywhere): a plain spawn with no standard
/// handles.
#[cfg(not(windows))]
pub fn spawn_detached(program: &Path, args: &[&str], dir: Option<&Path>) -> std::io::Result<u32> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    cmd.spawn().map(|c| c.id())
}

/// Starts `program` with `args` in a console window of its own, as a double-click on it would. The
/// program gets that console's standard input, output and error, and none of our handles: a player
/// that was started with NUL for its standard handles (see [`spawn_detached`]) would otherwise
/// hand them on, and the window would draw into NUL. Returns its process id. Nothing is kept of
/// it: the child is not ours to wait for.
#[cfg(windows)]
pub fn spawn_in_new_console(program: &Path, args: &[&str]) -> std::io::Result<u32> {
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    detached::spawn_plain(program, args, CREATE_NEW_CONSOLE)
}

/// Off Windows (so the protocol crate builds and tests anywhere): a plain spawn.
#[cfg(not(windows))]
pub fn spawn_in_new_console(program: &Path, args: &[&str]) -> std::io::Result<u32> {
    std::process::Command::new(program).args(args).spawn().map(|c| c.id())
}

/// Opens the process `pid` for waiting on it and reading its exit code (`SYNCHRONIZE` and
/// `PROCESS_QUERY_LIMITED_INFORMATION`, no more). The handle is not inheritable and is closed
/// when dropped. Fails when no such process runs, or when it is not ours to open.
#[cfg(windows)]
pub fn open_process(pid: u32) -> std::io::Result<std::os::windows::io::OwnedHandle> {
    use std::ffi::c_void;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    // SAFETY: a plain call; it gives NULL on failure, and a handle we own otherwise.
    let handle = unsafe { OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a valid handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// CreateProcessW through plain Win32 calls (this crate has no Windows bindings), in two ways.
/// [`spawn`](detached::spawn) gives the child an explicit list of the handles it inherits: one
/// NUL handle for its standard input, output and error. [`spawn_plain`](detached::spawn_plain)
/// gives it none, and no standard handles either, so that a console it gets is its own.
/// `std::process::Command` can do neither: it lets the child inherit every inheritable handle of
/// this process, and the stdio pipes an MCP client starts us with are inheritable; and whatever
/// standard handles this process has (NUL, for a player) it hands on, with the flag that makes
/// them the child's.
#[cfg(windows)]
mod detached {
    use std::ffi::{c_void, OsStr};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::ptr::{null, null_mut};

    type Handle = *mut c_void;

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        reserved: *mut u16,
        desktop: *mut u16,
        title: *mut u16,
        x: u32,
        y: u32,
        x_size: u32,
        y_size: u32,
        x_count_chars: u32,
        y_count_chars: u32,
        fill_attribute: u32,
        flags: u32,
        show_window: u16,
        reserved2_len: u16,
        reserved2: *mut u8,
        std_input: Handle,
        std_output: Handle,
        std_error: Handle,
    }

    #[repr(C)]
    struct StartupInfoExW {
        startup_info: StartupInfoW,
        attribute_list: *mut c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        process: Handle,
        thread: Handle,
        process_id: u32,
        thread_id: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn InitializeProcThreadAttributeList(list: *mut c_void, count: u32, flags: u32, size: *mut usize) -> i32;
        fn UpdateProcThreadAttribute(
            list: *mut c_void,
            flags: u32,
            attribute: usize,
            value: *const c_void,
            size: usize,
            previous: *mut c_void,
            return_size: *mut usize,
        ) -> i32;
        fn DeleteProcThreadAttributeList(list: *mut c_void);
        fn CreateProcessW(
            application: *const u16,
            command_line: *mut u16,
            process_attributes: *const c_void,
            thread_attributes: *const c_void,
            inherit_handles: i32,
            creation_flags: u32,
            environment: *const c_void,
            current_directory: *const u16,
            startup_info: *const StartupInfoW,
            process_information: *mut ProcessInformation,
        ) -> i32;
        fn SetHandleInformation(handle: Handle, mask: u32, flags: u32) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    const HANDLE_FLAG_INHERIT: u32 = 1;
    const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
    const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    /// One argument as the C runtime splits a command line.
    pub(super) fn quote(arg: &str) -> String {
        if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
            return arg.to_string();
        }
        let mut out = String::from('"');
        let mut backslashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => backslashes += 1,
                '"' => {
                    out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                    out.push('"');
                    backslashes = 0;
                }
                _ => {
                    out.extend(std::iter::repeat_n('\\', backslashes));
                    out.push(c);
                    backslashes = 0;
                }
            }
        }
        out.extend(std::iter::repeat_n('\\', backslashes * 2));
        out.push('"');
        out
    }

    /// Deletes the attribute list when done with it, whatever happened.
    struct AttributeList(*mut c_void);

    impl Drop for AttributeList {
        fn drop(&mut self) {
            // SAFETY: initialized by InitializeProcThreadAttributeList, deleted once.
            unsafe { DeleteProcThreadAttributeList(self.0) }
        }
    }

    pub(super) fn spawn(program: &Path, args: &[&str], dir: Option<&Path>, flags: u32) -> io::Result<u32> {
        // The child's standard handles: NUL, the only handle it inherits. A handle in the list
        // must be inheritable; this one is ours alone and closed when we return.
        let nul = std::fs::OpenOptions::new().read(true).write(true).open("NUL")?;
        let nul_handle = nul.as_raw_handle();
        // SAFETY: a valid handle we own.
        if unsafe { SetHandleInformation(nul_handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // Declared before the attribute list, so it outlives it, as UpdateProcThreadAttribute needs.
        let inherited: [Handle; 1] = [nul_handle];

        let mut size = 0usize;
        // SAFETY: a null list only asks for the size (the call fails with ERROR_INSUFFICIENT_BUFFER).
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size) };
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u64; size.div_ceil(8)];
        let raw_list = buffer.as_mut_ptr().cast::<c_void>();
        // SAFETY: `buffer` holds `size` bytes, aligned, and outlives the list.
        if unsafe { InitializeProcThreadAttributeList(raw_list, 1, 0, &mut size) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let list = AttributeList(raw_list);
        // SAFETY: `inherited` outlives the list (declared before it).
        let ok = unsafe {
            UpdateProcThreadAttribute(
                list.0,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                inherited.as_ptr().cast(),
                std::mem::size_of_val(&inherited),
                null_mut(),
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: all-zero is a valid STARTUPINFOEXW to fill in.
        let mut info: StartupInfoExW = unsafe { std::mem::zeroed() };
        info.startup_info.cb = std::mem::size_of::<StartupInfoExW>() as u32;
        info.startup_info.flags = STARTF_USESTDHANDLES;
        info.startup_info.std_input = nul_handle;
        info.startup_info.std_output = nul_handle;
        info.startup_info.std_error = nul_handle;
        info.attribute_list = list.0;

        let created = create(program, args, dir, true, flags | EXTENDED_STARTUPINFO_PRESENT, &info.startup_info);
        drop(list);
        drop(nul);
        created
    }

    /// Starts `program` inheriting no handle, and with no standard handles given: a console
    /// program that gets a console of its own (`flags` has `CREATE_NEW_CONSOLE` or
    /// `CREATE_NO_WINDOW`) has that console's.
    pub(super) fn spawn_plain(program: &Path, args: &[&str], flags: u32) -> io::Result<u32> {
        // SAFETY: all-zero is a valid STARTUPINFOW to fill in.
        let mut info: StartupInfoW = unsafe { std::mem::zeroed() };
        info.cb = std::mem::size_of::<StartupInfoW>() as u32;
        create(program, args, None, false, flags, &info)
    }

    /// CreateProcessW for `program` with a command line of `program` and `args` quoted. The
    /// handles it gives back are closed: the child is not ours to wait for.
    fn create(program: &Path, args: &[&str], dir: Option<&Path>, inherit: bool, flags: u32, info: &StartupInfoW) -> io::Result<u32> {
        let application = wide(program.as_os_str());
        // A path cannot contain a quote, so quoting it whole is exact.
        let mut line = std::ffi::OsString::from("\"");
        line.push(program.as_os_str());
        line.push("\"");
        for arg in args {
            line.push(" ");
            line.push(quote(arg));
        }
        let mut command_line = wide(&line);
        let directory = dir.map(|d| wide(d.as_os_str()));
        // SAFETY: all-zero is a valid PROCESS_INFORMATION to receive into.
        let mut process: ProcessInformation = unsafe { std::mem::zeroed() };
        // SAFETY: every pointer is valid for the call; the command line buffer is writable, as
        // CreateProcessW requires; `info` is a whole STARTUPINFOW, or the start of a STARTUPINFOEXW
        // when `flags` says so, and its `cb` says which.
        let created = unsafe {
            CreateProcessW(
                application.as_ptr(),
                command_line.as_mut_ptr(),
                null(),
                null(),
                i32::from(inherit),
                flags,
                null(),
                directory.as_ref().map_or(null(), |d| d.as_ptr()),
                info,
                &mut process,
            )
        };
        if created == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: handles CreateProcessW gave us, closed once.
        unsafe {
            CloseHandle(process.thread);
            CloseHandle(process.process);
        }
        Ok(process.process_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn a_started_program_gives_its_process_id() {
        let pid = spawn_detached(Path::new("true"), &[], None).expect("starting true");
        assert!(pid > 0);
        let missing = spawn_detached(Path::new("/no/such/prestissimo-program"), &[], None);
        assert!(missing.is_err(), "a missing program is an error, not a process id");
    }

    #[cfg(not(windows))]
    #[test]
    fn a_program_started_in_a_new_console_gives_its_process_id() {
        let pid = spawn_in_new_console(Path::new("true"), &[]).expect("starting true");
        assert!(pid > 0);
        let missing = spawn_in_new_console(Path::new("/no/such/prestissimo-program"), &[]);
        assert!(missing.is_err(), "a missing program is an error, not a process id");
    }

    #[cfg(windows)]
    #[test]
    fn command_line_arguments_are_quoted_as_the_c_runtime_splits_them() {
        use super::detached::quote;
        assert_eq!(quote("--headless"), "--headless");
        assert_eq!(quote(""), r#""""#);
        assert_eq!(quote("a b"), r#""a b""#);
        assert_eq!(quote(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(quote(r"C:\no\space"), r"C:\no\space");
    }

    /// Plain Win32 calls for the tests below.
    #[cfg(windows)]
    mod win {
        use std::ffi::c_void;

        pub type Handle = *mut c_void;

        #[repr(C)]
        pub struct SecurityAttributes {
            pub length: u32,
            pub descriptor: *mut c_void,
            pub inherit: i32,
        }

        #[link(name = "kernel32")]
        extern "system" {
            pub fn CreatePipe(read: *mut Handle, write: *mut Handle, attributes: *const SecurityAttributes, size: u32) -> i32;
            pub fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
            pub fn TerminateProcess(process: Handle, code: u32) -> i32;
            pub fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
            pub fn GetExitCodeProcess(process: Handle, code: *mut u32) -> i32;
            pub fn CloseHandle(handle: Handle) -> i32;
        }

        pub const PROCESS_TERMINATE: u32 = 0x0001;
        pub const SYNCHRONIZE: u32 = 0x0010_0000;
        pub const WAIT_OBJECT_0: u32 = 0;
        pub const WAIT_TIMEOUT: u32 = 0x0102;
        pub const STILL_ACTIVE: u32 = 259;
    }

    /// Ends a process by id when dropped (a test's helper process must not outlive it).
    #[cfg(windows)]
    struct Kill(u32);

    #[cfg(windows)]
    impl Kill {
        fn alive(&self) -> bool {
            // SAFETY: plain calls; the handle is closed here.
            unsafe {
                let h = win::OpenProcess(win::SYNCHRONIZE, 0, self.0);
                if h.is_null() {
                    return false;
                }
                let running = win::WaitForSingleObject(h, 0) == win::WAIT_TIMEOUT;
                win::CloseHandle(h);
                running
            }
        }
    }

    #[cfg(windows)]
    impl Drop for Kill {
        fn drop(&mut self) {
            // SAFETY: plain calls; the handle is closed here.
            unsafe {
                let h = win::OpenProcess(win::PROCESS_TERMINATE | win::SYNCHRONIZE, 0, self.0);
                if !h.is_null() {
                    win::TerminateProcess(h, 1);
                    win::WaitForSingleObject(h, 5_000);
                    win::CloseHandle(h);
                }
            }
        }
    }

    /// A long-lived stand-in for the player, started the way a test says.
    #[cfg(windows)]
    fn stand_in_with(start: impl FnOnce(&Path, &[&str]) -> std::io::Result<u32>) -> Kill {
        use std::path::PathBuf;
        let system = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let ping = system.join("System32").join("PING.EXE");
        Kill(start(&ping, &["-n", "30", "127.0.0.1"]).expect("starting ping"))
    }

    /// A long-lived stand-in for the player.
    #[cfg(windows)]
    fn stand_in() -> Kill {
        stand_in_with(|program, args| spawn_detached(program, args, None))
    }

    /// A program started by `start` holds none of our handles: an inheritable pipe, like the
    /// stdio pipes an MCP client starts prestissimo-mcp with, reaches its end once our own copy of
    /// the write end is closed, though the program still runs.
    #[cfg(windows)]
    fn holds_none_of_our_handles(start: impl FnOnce(&Path, &[&str]) -> std::io::Result<u32>) {
        use std::fs::File;
        use std::io::Read;
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use std::time::Duration;
        let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
        let inheritable = win::SecurityAttributes { length: std::mem::size_of::<win::SecurityAttributes>() as u32, descriptor: std::ptr::null_mut(), inherit: 1 };
        // SAFETY: out pointers to locals; the handles are owned right after.
        assert_ne!(unsafe { win::CreatePipe(&mut read, &mut write, &inheritable, 0) }, 0, "{}", std::io::Error::last_os_error());
        let read = File::from(unsafe { OwnedHandle::from_raw_handle(read) });
        let write = unsafe { OwnedHandle::from_raw_handle(write) };

        let child = stand_in_with(start);
        assert!(child.alive(), "the stand-in runs");

        // The end of the pipe comes only once no process holds its write end.
        drop(write);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 16];
            let _ = tx.send((&read).read(&mut buf).map_err(|e| e.to_string()));
        });
        let got = rx.recv_timeout(Duration::from_secs(2));
        let still_running = child.alive();
        drop(child);
        assert!(still_running, "the stand-in was still running when the pipe ended");
        assert_eq!(got, Ok(Ok(0)), "the started process holds no handle of ours");
    }

    #[cfg(windows)]
    #[test]
    fn a_started_player_inherits_none_of_our_handles() {
        holds_none_of_our_handles(|program, args| spawn_detached(program, args, None));
    }

    /// The same for a program in a console of its own. The test's own console has no window
    /// (`CREATE_NO_WINDOW`), so that no test flashes one; the handles are what the flag
    /// `CREATE_NEW_CONSOLE` of [`spawn_in_new_console`] would give too.
    #[cfg(windows)]
    #[test]
    fn a_program_in_a_console_of_its_own_inherits_none_of_our_handles() {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        holds_none_of_our_handles(|program, args| super::detached::spawn_plain(program, args, CREATE_NO_WINDOW));
    }

    /// What PowerShell says about its own standard output: "True" when it is redirected to a
    /// file, a pipe or NUL, "False" when it is a console's. It writes the answer to a file, so
    /// that nothing depends on its output going anywhere.
    #[cfg(windows)]
    fn is_output_redirected(start: impl FnOnce(&Path, &[&str]) -> std::io::Result<u32>) -> String {
        use std::path::PathBuf;
        use std::time::{Duration, Instant};
        let system = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let powershell = system.join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe");
        let answer = std::env::temp_dir().join(format!("prestissimo-protocol-console-test-{}-{:?}.txt", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_file(&answer);
        let quoted = answer.to_string_lossy().replace('\'', "''");
        let command = format!("[Console]::IsOutputRedirected | Out-File -Encoding ascii -LiteralPath '{quoted}'");
        start(&powershell, &["-NoProfile", "-NonInteractive", "-Command", &command]).expect("starting PowerShell");
        let deadline = Instant::now() + Duration::from_secs(30);
        let text = loop {
            if let Some(text) = std::fs::read_to_string(&answer).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
                break text;
            }
            assert!(Instant::now() < deadline, "PowerShell did not answer in time");
            std::thread::sleep(Duration::from_millis(50));
        };
        let _ = std::fs::remove_file(&answer);
        text
    }

    #[cfg(windows)]
    #[test]
    fn a_program_in_a_console_of_its_own_has_that_consoles_standard_handles_not_nul() {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // The player is started with NUL for its standard handles; a window it opens from there
        // must not get them, or it draws into NUL and shows a blank console.
        assert_eq!(is_output_redirected(|program, args| spawn_detached(program, args, None)), "True", "a detached program's output is NUL");
        assert_eq!(
            is_output_redirected(|program, args| super::detached::spawn_plain(program, args, CREATE_NO_WINDOW)),
            "False",
            "a program in a console of its own writes to that console"
        );
    }

    #[cfg(windows)]
    #[test]
    fn an_opened_process_can_be_waited_on_and_its_exit_code_read() {
        use std::os::windows::io::AsRawHandle;
        let child = stand_in();
        let opened = open_process(child.0).expect("opening the stand-in");
        let handle = opened.as_raw_handle();
        let exit_code = || {
            let mut code = 0u32;
            // SAFETY: a valid process handle and an out pointer to a local.
            assert_ne!(unsafe { win::GetExitCodeProcess(handle, &mut code) }, 0, "{}", std::io::Error::last_os_error());
            code
        };
        // SAFETY: a valid handle with SYNCHRONIZE.
        assert_eq!(unsafe { win::WaitForSingleObject(handle, 0) }, win::WAIT_TIMEOUT, "still running");
        assert_eq!(exit_code(), win::STILL_ACTIVE);
        // Kill ends it with exit code 1.
        drop(child);
        // SAFETY: as above.
        assert_eq!(unsafe { win::WaitForSingleObject(handle, 5_000) }, win::WAIT_OBJECT_0, "the end is seen");
        assert_eq!(exit_code(), 1, "its exit code is read");
    }

    #[cfg(windows)]
    #[test]
    fn a_process_that_is_not_running_does_not_open() {
        assert!(open_process(0xFFFF_FFF0).is_err());
    }
}
