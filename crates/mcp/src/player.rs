//! The player end: one JSON line per [`ControlRequest`] over the control pipe of the running
//! player (the `prestissimo` TUI, or `prestissimo --headless`), one [`ControlResponse`] line back.
//!
//! The connection is opened on the first request and kept. When no player is running, one is
//! started (`prestissimo.exe --headless` next to this executable, or `PRESTISSIMO_PLAYER`), detached, without a
//! window and without any of our handles, and the connection is retried for up to
//! [`LAUNCH_WAIT`].
//!
//! The pipe is opened at the identification level only: whoever serves it can tell who we are,
//! but can never act as us.

use prestissimo_protocol::control::{ControlRequest, ControlResponse};
use prestissimo_protocol::spawn::spawn_detached;
use anyhow::{anyhow, bail, Context, Result};
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long a freshly started player gets to open its pipe.
pub const LAUNCH_WAIT: Duration = Duration::from_secs(8);
/// How long to keep trying while every instance of the pipe is busy (another client is just
/// connecting).
const BUSY_WAIT: Duration = Duration::from_secs(2);
/// The longest response line read (a queue listing is far smaller).
const MAX_RESPONSE: u64 = 16 << 20;

/// What the tools ask the player.
pub trait Player: Send + Sync {
    fn request(&self, request: ControlRequest) -> Result<ControlResponse>;
}

impl<T: Player + ?Sized> Player for Box<T> {
    fn request(&self, request: ControlRequest) -> Result<ControlResponse> {
        (**self).request(request)
    }
}

/// Starts a player; the client then waits for its pipe.
pub type Launcher = Box<dyn Fn() -> Result<()> + Send + Sync>;

pub struct PipeClient {
    name: String,
    conn: Mutex<Option<Conn>>,
    launch: Launcher,
    launch_wait: Duration,
}

struct Conn {
    reader: BufReader<File>,
    writer: File,
}

impl Conn {
    fn new(pipe: File) -> Result<Conn> {
        Ok(Conn { reader: BufReader::new(pipe.try_clone().context("opening the player pipe")?), writer: pipe })
    }

    fn send(&mut self, line: &str) -> std::io::Result<()> {
        self.writer.write_all(line.as_bytes())
    }

    fn receive(&mut self) -> Result<ControlResponse> {
        let mut line = String::new();
        let n = (&mut self.reader).take(MAX_RESPONSE).read_line(&mut line).context("reading the player's answer")?;
        if n == 0 {
            bail!("the player closed the connection");
        }
        serde_json::from_str(line.trim()).with_context(|| format!("the player's answer is not a response: {}", clip(&line, 120)))
    }
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Windows error codes for opening a pipe.
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_PIPE_BUSY: i32 = 231;

/// `SECURITY_IDENTIFICATION` as a pipe client's quality-of-service flag (std adds
/// `SECURITY_SQOS_PRESENT`): the server may learn our identity, never impersonate us.
#[cfg(windows)]
const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;

fn open(name: &str) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // The name is predictable, so another account could serve it before a player does.
        options.security_qos_flags(SECURITY_IDENTIFICATION);
    }
    options.open(name)
}

impl PipeClient {
    /// The current user's player, started with [`launch_player`] when none is running.
    pub fn new() -> Self {
        Self::with(prestissimo_protocol::control::pipe_name(), Box::new(launch_player), LAUNCH_WAIT)
    }

    /// Any pipe name and launcher (tests).
    pub fn with(name: String, launch: Launcher, launch_wait: Duration) -> Self {
        PipeClient { name, conn: Mutex::new(None), launch, launch_wait }
    }

    /// Opens the pipe; Ok(None) when no player serves it.
    fn try_open(&self) -> Result<Option<File>> {
        let deadline = Instant::now() + BUSY_WAIT;
        loop {
            match open(&self.name) {
                Ok(f) => return Ok(Some(f)),
                Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => return Ok(None),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(e) => return Err(anyhow!(e).context("connecting to the player")),
            }
        }
    }

    /// A connection to the running player, starting one first when none runs.
    fn connect(&self) -> Result<Conn> {
        if let Some(f) = self.try_open()? {
            return Conn::new(f);
        }
        (self.launch)().context("starting the player")?;
        let deadline = Instant::now() + self.launch_wait;
        let mut pause = Duration::from_millis(10);
        loop {
            match open(&self.name) {
                Ok(f) => return Conn::new(f),
                Err(e) if matches!(e.raw_os_error(), Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY)) && Instant::now() < deadline => {
                    // Bounded: only while a player we just started comes up.
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_millis(100));
                }
                Err(e) => bail!("the player did not come up within {} s ({e})", self.launch_wait.as_secs_f64()),
            }
        }
    }
}

impl Default for PipeClient {
    fn default() -> Self {
        Self::new()
    }
}

impl Player for PipeClient {
    fn request(&self, request: ControlRequest) -> Result<ControlResponse> {
        let mut line = serde_json::to_string(&request).context("encoding the request")?;
        line.push('\n');
        let mut slot = lock(&self.conn);
        if let Some(conn) = slot.as_mut() {
            if conn.send(&line).is_ok() {
                let answer = conn.receive();
                if answer.is_err() {
                    // Never resent: the player may have acted on it before it went away.
                    *slot = None;
                }
                return answer;
            }
            // The player went away since the last request (a write to a closed pipe fails before
            // anything is delivered): connect again, starting a new player if need be.
            *slot = None;
        }
        let mut conn = self.connect()?;
        conn.send(&line).context("sending to the player")?;
        let answer = conn.receive()?;
        *slot = Some(conn);
        Ok(answer)
    }
}

/// The player executable: `PRESTISSIMO_PLAYER`, else `prestissimo.exe` next to this executable.
pub fn player_path() -> Result<PathBuf> {
    player_path_from(std::env::var_os("PRESTISSIMO_PLAYER"), std::env::current_exe)
}

/// [`player_path`] from the value of `PRESTISSIMO_PLAYER` and the way to find this executable.
fn player_path_from(am_player: Option<OsString>, this_exe: impl FnOnce() -> std::io::Result<PathBuf>) -> Result<PathBuf> {
    match am_player {
        Some(p) if !p.is_empty() => Ok(PathBuf::from(p)),
        _ => Ok(this_exe().context("locating prestissimo-mcp")?.with_file_name(format!("prestissimo{}", std::env::consts::EXE_SUFFIX))),
    }
}

/// Opens Apple's sign-in window on the PC: `prestissimo signin --background`, which stays quiet for
/// a while after the user closed one.
pub fn open_sign_in() {
    if let Ok(player) = player_path() {
        let _ = spawn_detached(&player, &["signin", "--background"], None);
    }
}

/// Starts `prestissimo --headless` detached: no window, no console of ours, its own process group, and
/// (when the job we run in allows it) outside our job, so the music outlives this MCP session.
/// It inherits none of our handles: holding the stdio pipes our MCP client gave us would hide
/// our exit from that client for as long as the player runs.
pub fn launch_player() -> Result<()> {
    let program = player_path()?;
    if !program.is_file() {
        bail!("the player {} is missing (set PRESTISSIMO_PLAYER to the path of prestissimo.exe)", program.display());
    }
    let dir = program.parent().filter(|d| !d.as_os_str().is_empty());
    spawn_detached(&program, &["--headless"], dir)
        .map(drop)
        .with_context(|| format!("starting {} --headless", program.display()))
}

#[cfg(test)]
pub(crate) mod fake_server {
    //! A stand-in player pipe for tests (plain Win32 calls: this crate has no Windows bindings).

    use super::*;
    use std::ffi::c_void;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_size: u32,
            in_size: u32,
            timeout: u32,
            security: *const c_void,
        ) -> *mut c_void;
        fn ConnectNamedPipe(pipe: *mut c_void, overlapped: *mut c_void) -> i32;
        fn GetLastError() -> u32;
    }

    const PIPE_ACCESS_DUPLEX: u32 = 3;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 8;
    const ERROR_PIPE_CONNECTED: u32 = 535;

    pub fn unique_name() -> String {
        static N: AtomicUsize = AtomicUsize::new(0);
        format!(r"\\.\pipe\prestissimo-mcp-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
    }

    pub fn instance(wide: &[u16]) -> File {
        // SAFETY: a NUL-terminated name; the handle is checked and then owned.
        let h = unsafe { CreateNamedPipeW(wide.as_ptr(), PIPE_ACCESS_DUPLEX, PIPE_REJECT_REMOTE_CLIENTS, 255, 65536, 65536, 0, std::ptr::null()) };
        assert!(!h.is_null() && h as isize != -1, "CreateNamedPipeW failed: {}", std::io::Error::last_os_error());
        File::from(unsafe { OwnedHandle::from_raw_handle(h) })
    }

    /// What the fake player saw.
    #[derive(Default)]
    pub struct Seen {
        pub connections: AtomicUsize,
        pub requests: Mutex<Vec<ControlRequest>>,
    }

    /// Serves `name` until the process ends: each connection gets `answer` for every request,
    /// and is hung up on after `per_connection` requests.
    pub fn start(name: &str, per_connection: usize, answer: fn(&ControlRequest) -> ControlResponse) -> Arc<Seen> {
        start_with(name, per_connection, move |r| Some(answer(r)))
    }

    /// [`start`], where a request `answer` gives None for is read and then hung up on, unanswered.
    pub fn start_with(
        name: &str,
        per_connection: usize,
        answer: impl Fn(&ControlRequest) -> Option<ControlResponse> + Send + Sync + 'static,
    ) -> Arc<Seen> {
        let answer = Arc::new(answer);
        let seen = Arc::new(Seen::default());
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let mut next = instance(&wide);
        let s = seen.clone();
        std::thread::spawn(move || loop {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: a valid pipe handle.
            let ok = unsafe { ConnectNamedPipe(next.as_raw_handle(), std::ptr::null_mut()) } != 0
                || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
            let pipe = std::mem::replace(&mut next, instance(&wide));
            if !ok {
                continue;
            }
            s.connections.fetch_add(1, Ordering::SeqCst);
            let s = s.clone();
            let answer = answer.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(pipe.try_clone().unwrap());
                let mut writer = pipe;
                for _ in 0..per_connection {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let request: ControlRequest = serde_json::from_str(&line).unwrap();
                    let response = answer(&request);
                    // Recorded before any hang-up, so a client that saw the hang-up sees it here.
                    lock(&s.requests).push(request);
                    let Some(response) = response else { return };
                    let mut out = serde_json::to_string(&response).unwrap();
                    out.push('\n');
                    if writer.write_all(out.as_bytes()).is_err() {
                        return;
                    }
                }
            });
        });
        seen
    }
}

#[cfg(test)]
mod tests {
    use super::fake_server::{start, start_with, unique_name};
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn ok(_: &ControlRequest) -> ControlResponse {
        ControlResponse::Ok
    }

    fn never_launch() -> Launcher {
        Box::new(|| -> Result<()> { panic!("a player is running: nothing should be started") })
    }

    #[test]
    fn requests_go_over_one_kept_connection() {
        let name = unique_name();
        let seen = start(&name, usize::MAX, |r| match r {
            ControlRequest::Queue { limit } => ControlResponse::Queue { current: None, songs: vec![Default::default(); *limit] },
            _ => ControlResponse::Ok,
        });
        let client = PipeClient::with(name, never_launch(), Duration::from_secs(1));
        assert_eq!(client.request(ControlRequest::Pause).unwrap(), ControlResponse::Ok);
        assert_eq!(client.request(ControlRequest::Queue { limit: 2 }).unwrap(), ControlResponse::Queue { current: None, songs: vec![Default::default(); 2] });
        assert_eq!(client.request(ControlRequest::Seek { seconds: 12.5 }).unwrap(), ControlResponse::Ok);
        assert_eq!(seen.connections.load(Ordering::SeqCst), 1);
        assert_eq!(*lock(&seen.requests), [ControlRequest::Pause, ControlRequest::Queue { limit: 2 }, ControlRequest::Seek { seconds: 12.5 }]);
    }

    #[test]
    fn a_player_that_went_away_is_reconnected_to() {
        let name = unique_name();
        // Each connection answers one request and hangs up, like a player that restarted.
        let seen = start(&name, 1, ok);
        let client = PipeClient::with(name, never_launch(), Duration::from_secs(1));
        for _ in 0..3 {
            assert_eq!(client.request(ControlRequest::Next).unwrap(), ControlResponse::Ok);
            // Let the hang-up land before the next write.
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(lock(&seen.requests).len(), 3, "each request delivered once");
        assert_eq!(seen.connections.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn with_no_player_one_is_started_and_waited_for() {
        let name = unique_name();
        let launches = Arc::new(AtomicUsize::new(0));
        let launcher: Launcher = {
            let (name, launches) = (name.clone(), launches.clone());
            Box::new(move || -> Result<()> {
                launches.fetch_add(1, Ordering::SeqCst);
                let name = name.clone();
                // The player takes a moment to open its pipe.
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(150));
                    start(&name, usize::MAX, ok);
                });
                Ok(())
            })
        };
        let client = PipeClient::with(name, launcher, Duration::from_secs(5));
        let t = Instant::now();
        assert_eq!(client.request(ControlRequest::Resume).unwrap(), ControlResponse::Ok);
        let took = t.elapsed();
        assert_eq!(client.request(ControlRequest::Pause).unwrap(), ControlResponse::Ok);
        assert_eq!(launches.load(Ordering::SeqCst), 1);
        assert!(took >= Duration::from_millis(150) && took < Duration::from_secs(2), "{took:?}");
    }

    #[test]
    fn a_player_that_never_comes_up_is_an_error_within_the_wait() {
        let client = PipeClient::with(unique_name(), Box::new(|| -> Result<()> { Ok(()) }), Duration::from_millis(300));
        let t = Instant::now();
        let err = format!("{:#}", client.request(ControlRequest::NowPlaying).unwrap_err());
        assert!(err.contains("did not come up"), "{err}");
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        let failing = PipeClient::with(unique_name(), Box::new(|| -> Result<()> { bail!("no prestissimo.exe") }), Duration::from_millis(300));
        let err = format!("{:#}", failing.request(ControlRequest::NowPlaying).unwrap_err());
        assert!(err.contains("starting the player") && err.contains("no prestissimo.exe"), "{err}");
    }

    #[test]
    fn a_burst_of_1000_requests_over_the_pipe_is_quick() {
        let _budget = crate::budget_lock();
        let name = unique_name();
        start(&name, usize::MAX, ok);
        let client = PipeClient::with(name, never_launch(), Duration::from_secs(1));
        // Largest plausible load: far more tool calls than any AI session makes in a row.
        let t = Instant::now();
        for i in 0..1000 {
            assert_eq!(client.request(ControlRequest::SetVolume { percent: (i % 101) as u8 }).unwrap(), ControlResponse::Ok);
        }
        let took = t.elapsed();
        eprintln!("1,000 pipe round trips: {took:?}");
        assert!(took < Duration::from_secs(2), "{took:?}");
    }

    #[test]
    fn a_request_the_player_may_have_received_is_never_sent_again() {
        let name = unique_name();
        // Reads a Next, then hangs up without answering: the player took it and went away.
        let seen = start_with(&name, usize::MAX, |r| match r {
            ControlRequest::Next => None,
            _ => Some(ControlResponse::Ok),
        });
        let client = PipeClient::with(name, never_launch(), Duration::from_secs(1));
        let err = format!("{:#}", client.request(ControlRequest::Next).unwrap_err());
        assert!(err.contains("closed the connection") || err.contains("reading the player's answer"), "{err}");
        assert_eq!(*lock(&seen.requests), [ControlRequest::Next], "delivered once and never resent");
        assert_eq!(seen.connections.load(Ordering::SeqCst), 1);
        // The next request connects again.
        assert_eq!(client.request(ControlRequest::Pause).unwrap(), ControlResponse::Ok);
        assert_eq!(*lock(&seen.requests), [ControlRequest::Next, ControlRequest::Pause]);
        assert_eq!(seen.connections.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_player_path_is_am_player_else_am_next_to_this_executable() {
        let exe = || Ok(PathBuf::from(r"C:\tools\prestissimo\prestissimo-mcp.exe"));
        let set = player_path_from(Some(r"D:\elsewhere\prestissimo.exe".into()), || -> std::io::Result<PathBuf> { panic!("not consulted") });
        assert_eq!(set.unwrap(), PathBuf::from(r"D:\elsewhere\prestissimo.exe"));
        let next_to_us = PathBuf::from(format!(r"C:\tools\prestissimo\prestissimo{}", std::env::consts::EXE_SUFFIX));
        assert_eq!(player_path_from(None, exe).unwrap(), next_to_us);
        assert_eq!(player_path_from(Some(OsString::new()), exe).unwrap(), next_to_us, "an empty PRESTISSIMO_PLAYER is unset");
        let lost = player_path_from(None, || Err(std::io::Error::other("gone")));
        assert!(format!("{:#}", lost.unwrap_err()).contains("locating prestissimo-mcp"));
    }

    /// Plain Win32 calls for the tests below.
    mod win {
        use std::ffi::c_void;

        pub type Handle = *mut c_void;

        #[link(name = "kernel32")]
        extern "system" {
            pub fn CloseHandle(handle: Handle) -> i32;
            pub fn ConnectNamedPipe(pipe: Handle, overlapped: *mut c_void) -> i32;
            pub fn GetCurrentThread() -> Handle;
        }

        #[link(name = "advapi32")]
        extern "system" {
            pub fn ImpersonateNamedPipeClient(pipe: Handle) -> i32;
            pub fn RevertToSelf() -> i32;
            pub fn OpenThreadToken(thread: Handle, access: u32, as_self: i32, token: *mut Handle) -> i32;
            pub fn GetTokenInformation(token: Handle, class: u32, info: *mut c_void, length: u32, returned: *mut u32) -> i32;
        }

        pub const TOKEN_QUERY: u32 = 0x0008;
        pub const TOKEN_IMPERSONATION_LEVEL: u32 = 9;
        pub const ERROR_PIPE_CONNECTED: u32 = 535;
    }

    #[test]
    fn the_player_may_identify_this_client_but_never_impersonate_it() {
        use std::os::windows::io::AsRawHandle;
        let name = unique_name();
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let pipe = super::fake_server::instance(&wide);
        let (tx, rx) = std::sync::mpsc::channel();
        // A server that impersonates its client and reports the level it was allowed.
        std::thread::spawn(move || {
            let h = pipe.as_raw_handle();
            // SAFETY: plain calls on our own pipe handle; the token handle is closed here, and the
            // thread reverts to itself before it ends.
            let level = unsafe {
                if win::ConnectNamedPipe(h, std::ptr::null_mut()) == 0 && std::io::Error::last_os_error().raw_os_error() != Some(win::ERROR_PIPE_CONNECTED as i32) {
                    return;
                }
                // A server can impersonate only once it has read from the pipe.
                let mut line = String::new();
                let _ = BufReader::new(&pipe).read_line(&mut line);
                assert_ne!(win::ImpersonateNamedPipeClient(h), 0, "{}", std::io::Error::last_os_error());
                let mut token = std::ptr::null_mut();
                let opened = win::OpenThreadToken(win::GetCurrentThread(), win::TOKEN_QUERY, 1, &mut token);
                let mut level = u32::MAX;
                let mut returned = 0u32;
                if opened != 0 {
                    win::GetTokenInformation(token, win::TOKEN_IMPERSONATION_LEVEL, (&mut level as *mut u32).cast(), 4, &mut returned);
                    win::CloseHandle(token);
                }
                win::RevertToSelf();
                level
            };
            let _ = tx.send(level);
        });
        let client = open(&name).unwrap();
        (&client).write_all(b"hello\n").unwrap();
        let level = rx.recv_timeout(Duration::from_secs(5)).expect("the server reports");
        // SecurityIdentification is 1; without the flag a server gets SecurityImpersonation (2).
        assert_eq!(level, 1, "identification only");
    }
}
