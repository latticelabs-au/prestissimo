//! A small pseudo console driver for tests: runs a real program the way a terminal does, and
//! times how long its output takes to show something.
//!
//! The program gets a Windows pseudo console (ConPTY) of a size the test picks, with two
//! anonymous pipes behind it: what the program draws comes out of one, and keys go into the
//! other. `wait_for` times from the start (or from the last `send`) to the first output that
//! holds the text it waits for. Output is read on a thread of its own and every chunk is stamped
//! as it arrives, so the wait wakes on data and nothing polls.
//!
//! The pseudo console adds a little time of its own to every figure. The same driver measures
//! before and after a change, so a comparison stays fair; an absolute figure includes it.
//!
//! Included by a test file with `#[path = "support/conpty.rs"] mod conpty;`.
#![allow(dead_code)]

use std::collections::{BTreeMap, VecDeque};
use std::ffi::{c_void, OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::Console::{ClosePseudoConsole, CreatePseudoConsole, COORD, HPCON};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
};

/// How long `kill` waits for the program to be gone.
const EXIT_WAIT_MS: u32 = 10_000;

/// A program running in a pseudo console.
pub struct Pty {
    console: HPCON,
    /// Where keys go in.
    input: HANDLE,
    process: HANDLE,
    /// What the reader thread read, with the time each chunk arrived.
    output: Receiver<(Instant, Vec<u8>)>,
    /// Unread output since the mark, and where each chunk ended in it, with its arrival time.
    pending: Vec<u8>,
    stamps: VecDeque<(usize, Instant)>,
    /// The start the next `wait_for` measures from: `launch`, or the last `send`.
    mark: Instant,
    gone: bool,
}

/// Starts `exe` with `args` in a pseudo console of `cols` by `rows`. The program's environment is
/// this process's, with `env` set on top (a name already there is replaced).
pub fn launch(exe: &Path, args: &[&str], env: &[(&str, &OsStr)], cols: i16, rows: i16) -> io::Result<Pty> {
    let (input_read, input_write) = pipe()?;
    let (output_read, output_write) = match pipe() {
        Ok(ends) => ends,
        Err(e) => {
            close(input_read);
            close(input_write);
            return Err(e);
        }
    };
    // SAFETY: both pipe ends are open handles of this process; the pseudo console duplicates
    // what it keeps, so this process closes its copies of the two ends it does not use.
    let console = unsafe { CreatePseudoConsole(COORD { X: cols, Y: rows }, input_read, output_write, 0) };
    close(input_read);
    close(output_write);
    let console = match console {
        Ok(console) => console,
        Err(e) => {
            close(input_write);
            close(output_read);
            return Err(win_error(e));
        }
    };

    // Blocks in ReadFile, so it wakes the moment the program draws. It starts before the program
    // does, so a chunk is stamped as it arrives. It ends when the pseudo console closes (the pipe
    // breaks), and closes its end of the pipe then.
    let (sender, output) = channel();
    let read_end = output_read.0 as usize;
    let spawned = std::thread::Builder::new().name("conpty-output".into()).spawn(move || {
        let handle = HANDLE(read_end as *mut c_void);
        let mut buffer = vec![0u8; 16 * 1024];
        loop {
            let mut read = 0u32;
            // SAFETY: `buffer` is valid for its length; the call writes at most that many bytes.
            let ok = unsafe { ReadFile(handle, Some(&mut buffer), Some(&mut read), None) };
            if ok.is_err() || read == 0 {
                break;
            }
            let at = Instant::now();
            if sender.send((at, buffer[..read as usize].to_vec())).is_err() {
                break;
            }
        }
        close(handle);
    });
    if let Err(e) = spawned {
        // SAFETY: the console was created above and nothing else holds it.
        unsafe { ClosePseudoConsole(console) };
        close(input_write);
        close(output_read);
        return Err(e);
    }

    let started = Instant::now();
    let process = match start_process(exe, args, env, console) {
        Ok(process) => process,
        Err(e) => {
            // SAFETY: as above. The output thread ends with the console.
            unsafe { ClosePseudoConsole(console) };
            close(input_write);
            return Err(e);
        }
    };
    Ok(Pty { console, input: input_write, process, output, pending: Vec::new(), stamps: VecDeque::new(), mark: started, gone: false })
}

impl Pty {
    /// Waits for the first output that contains `needle` and returns the time from the start (the
    /// launch, or the last `send`) to the moment that output arrived. `limit` counts from the same
    /// start: output that comes later than that, or none, gives `None`, and so does the program
    /// ending without it.
    ///
    /// An empty `needle` is the first output of any kind. What was read up to the match is
    /// dropped, and what came after it stays for the next call.
    pub fn wait_for(&mut self, needle: &[u8], limit: Duration) -> Option<Duration> {
        let deadline = self.mark + limit;
        let mut searched_from = 0;
        loop {
            let found = if needle.is_empty() { self.stamps.front().map(|(end, _)| *end) } else { find(&self.pending, needle, searched_from) };
            if let Some(end) = found {
                let at = self.stamps.iter().find(|(chunk_end, _)| *chunk_end >= end).map_or(self.mark, |(_, at)| *at);
                self.consume(end);
                return (at <= deadline).then(|| at.saturating_duration_since(self.mark));
            }
            // A needle can start in the last bytes already read and end in the next chunk.
            searched_from = self.pending.len().saturating_sub(needle.len().saturating_sub(1));
            let wait = deadline.saturating_duration_since(Instant::now());
            match self.output.recv_timeout(wait) {
                Ok((at, _)) if at < self.mark => {}
                Ok((at, bytes)) => {
                    self.pending.extend_from_slice(&bytes);
                    self.stamps.push_back((self.pending.len(), at));
                }
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// Types `bytes` into the program, and starts the next `wait_for`'s clock. Output that came
    /// before now is dropped, so a wait after a key sees only what the key caused.
    pub fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        // The clock starts first, so output that arrives from now on is counted, and what was
        // stamped before it is not.
        self.mark = Instant::now();
        while self.output.try_recv().is_ok() {}
        self.pending.clear();
        self.stamps.clear();
        let mut rest = bytes;
        while !rest.is_empty() {
            let mut written = 0u32;
            // SAFETY: `rest` is valid for its length and `input` is open until `kill`.
            unsafe { WriteFile(self.input, Some(rest), Some(&mut written), None) }.map_err(win_error)?;
            if written == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "the pseudo console took no input"));
            }
            rest = &rest[written as usize..];
        }
        Ok(())
    }

    /// Ends the program and closes the pseudo console. Returns once the program is gone, so what
    /// it held (a named pipe, say) is let go.
    pub fn kill(mut self) {
        self.shut_down();
    }

    /// Drops the first `end` bytes of the unread output, with their stamps.
    fn consume(&mut self, end: usize) {
        self.pending.drain(..end);
        while self.stamps.front().is_some_and(|(chunk_end, _)| *chunk_end <= end) {
            self.stamps.pop_front();
        }
        for (chunk_end, _) in &mut self.stamps {
            *chunk_end -= end;
        }
    }

    fn shut_down(&mut self) {
        if std::mem::replace(&mut self.gone, true) {
            return;
        }
        // SAFETY: the handles are this struct's own, and closed only here. The output thread keeps
        // reading until the console closes, so closing it does not wait on a full pipe.
        unsafe {
            let _ = TerminateProcess(self.process, 1);
            WaitForSingleObject(self.process, EXIT_WAIT_MS);
            ClosePseudoConsole(self.console);
        }
        close(self.process);
        close(self.input);
    }
}

impl Drop for Pty {
    /// A test that fails with the program still running must not leave it holding anything.
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// Where `needle` (not empty) first ends in `haystack`, as the count of bytes up to its end,
/// looking from `from`.
fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|start| from + start + needle.len())
}

/// An anonymous pipe: its read end and its write end, neither inheritable.
fn pipe() -> io::Result<(HANDLE, HANDLE)> {
    let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
    // SAFETY: both out parameters are valid for writes.
    unsafe { CreatePipe(&mut read, &mut write, None, 0) }.map_err(win_error)?;
    Ok((read, write))
}

fn close(handle: HANDLE) {
    // SAFETY: only handles this module opened are passed, each once.
    unsafe {
        let _ = CloseHandle(handle);
    }
}

fn win_error(e: windows::core::Error) -> io::Error {
    io::Error::other(e.to_string())
}

/// `CreateProcessW` for `exe` with the pseudo console attached: no inherited handles, standard
/// handles from the pseudo console only, the environment block built from this process's plus
/// `env`.
fn start_process(exe: &Path, args: &[&str], env: &[(&str, &OsStr)], console: HPCON) -> io::Result<HANDLE> {
    let application: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mut command: Vec<u16> = Vec::new();
    for (i, word) in std::iter::once(exe.as_os_str()).chain(args.iter().map(OsStr::new)).enumerate() {
        if i > 0 {
            command.push(b' ' as u16);
        }
        command.extend(quote(word));
    }
    command.push(0);
    let block = environment_block(env);

    // The attribute list: one attribute, the pseudo console. Sized by the first call, which is
    // meant to fail for want of a buffer.
    let mut size = 0usize;
    // SAFETY: a null list with a size out parameter only asks how big the list must be.
    let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut size) };
    // A buffer of whole words, so the list is aligned.
    let mut memory = vec![0usize; size.div_ceil(size_of::<usize>())];
    let list = LPPROC_THREAD_ATTRIBUTE_LIST(memory.as_mut_ptr().cast());
    // SAFETY: `memory` is at least `size` bytes, aligned, and outlives the list's use below.
    unsafe { InitializeProcThreadAttributeList(Some(list), 1, None, &mut size) }.map_err(win_error)?;
    // SAFETY: the attribute's value is the pseudo console's handle itself, `size_of::<HPCON>()` long.
    let attribute = unsafe {
        UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize, Some(console.0 as *const c_void), size_of::<HPCON>(), None, None)
    };
    if let Err(e) = attribute {
        // SAFETY: the list was initialised above.
        unsafe { DeleteProcThreadAttributeList(list) };
        return Err(win_error(e));
    }

    // `STARTF_USESTDHANDLES` with the three handles left null: the program takes its standard
    // handles from the pseudo console, whatever this process's own are. Without the flag, a test
    // program whose output is redirected to a file (the way a build script runs it) can pass those
    // handles on to the program, and its frames would never reach the pseudo console. Windows
    // Terminal and node-pty start a program the same way.
    let startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW { cb: size_of::<STARTUPINFOEXW>() as u32, dwFlags: STARTF_USESTDHANDLES, ..Default::default() },
        lpAttributeList: list,
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: every pointer is valid for the call; `command` is writable, as the call may edit it.
    let created = unsafe {
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            false,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            Some(block.as_ptr().cast()),
            PCWSTR::null(),
            (&raw const startup).cast::<STARTUPINFOW>(),
            &mut info,
        )
    };
    // SAFETY: the list was initialised above and the call is over.
    unsafe { DeleteProcThreadAttributeList(list) };
    created.map_err(win_error)?;
    close(info.hThread);
    Ok(info.hProcess)
}

/// One command line word: quoted when it holds a space, a tab or a quote, or is empty.
fn quote(word: &OsStr) -> Vec<u16> {
    let wide: Vec<u16> = word.encode_wide().collect();
    let plain = !wide.is_empty() && !wide.iter().any(|&c| c == b' ' as u16 || c == b'\t' as u16 || c == b'"' as u16);
    if plain {
        return wide;
    }
    let mut out: Vec<u16> = vec![b'"' as u16];
    let mut backslashes = 0usize;
    for &c in &wide {
        if c == b'\\' as u16 {
            backslashes += 1;
            continue;
        }
        if c == b'"' as u16 {
            // The backslashes before a quote are doubled, and the quote is escaped.
            out.extend(std::iter::repeat_n(b'\\' as u16, backslashes * 2 + 1));
        } else {
            out.extend(std::iter::repeat_n(b'\\' as u16, backslashes));
        }
        backslashes = 0;
        out.push(c);
    }
    // The backslashes before the closing quote are doubled, so they do not escape it.
    out.extend(std::iter::repeat_n(b'\\' as u16, backslashes * 2));
    out.push(b'"' as u16);
    out
}

/// The Unicode environment block: this process's environment with `env` on top, names compared
/// without regard to case as Windows does, sorted by name, each `NAME=value` ended by a NUL and
/// the block by one more.
fn environment_block(env: &[(&str, &OsStr)]) -> Vec<u16> {
    let upper = |name: &OsStr| name.to_string_lossy().to_uppercase();
    let mut vars: BTreeMap<String, (OsString, OsString)> = BTreeMap::new();
    for (name, value) in std::env::vars_os() {
        vars.insert(upper(&name), (name, value));
    }
    for (name, value) in env {
        vars.insert(upper(OsStr::new(name)), (OsString::from(name), value.to_os_string()));
    }
    let mut block = Vec::new();
    for (name, value) in vars.into_values() {
        block.extend(name.encode_wide());
        block.push(b'=' as u16);
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}
