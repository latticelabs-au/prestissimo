//! The remote-control pipe server: `prestissimo-mcp` (or anything else speaking
//! [`prestissimo_protocol::control`]) drives the running player through the named pipe
//! [`prestissimo_protocol::control::pipe_name`].
//!
//! One background thread waits for clients (blocked in `ConnectNamedPipe`, so an idle server
//! costs nothing) and gives each connected client a thread of its own. A client sends one JSON
//! [`ControlRequest`] per line; each goes to the UI loop as an [`Update::Control`] through the
//! [`Notifier`] (which wakes the loop), and the [`ControlResponse`] it answers with goes back as
//! one JSON line. The pipe takes local clients of the current user only (its DACL names nobody
//! else). A line that is not a request, or a player that does not answer within
//! [`REPLY_TIMEOUT`], gets an `Error` response; nothing a client sends can make the server panic.
//!
//! One player per user runs plugins: the one that serves the pipe. A window that starts while a
//! headless player serves it takes over ([`take_over`]): it asks the headless player to hand
//! over ([`hand_over`]), and once that player has exited and let the pipe go, it serves the pipe
//! itself. The headless player's answer is flushed to the window before the player goes: the
//! server tells its loop with [`Update::HandOverSent`].

use crate::inbox::{Notifier, Update};
use prestissimo_protocol::control::{ControlRequest, ControlResponse, SongInfo};
use anyhow::{anyhow, Context, Result};
use std::ffi::c_void;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{HRESULT, PCWSTR};
use windows::Win32::Foundation::{ERROR_NO_DATA, ERROR_PIPE_CONNECTED, GENERIC_ALL, HANDLE};
use windows::Win32::Security::{
    AddAccessAllowedAce, GetLengthSid, GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor, SetSecurityDescriptorDacl,
    TokenUser, ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
    PIPE_WAIT,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// How long a request waits for the UI loop to answer it.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(3);
/// What a client is told when the UI loop has not answered within [`REPLY_TIMEOUT`]. The request
/// is still in the loop's inbox and runs when the loop gets to it, so the client must not take
/// this as "nothing happened" and send it again.
pub const BUSY_MESSAGE: &str = "the player is busy; the request may still take effect";
/// The longest request line taken (a Play of a very large playlist fits easily).
pub const MAX_LINE: usize = 16 << 20;
/// Each pipe instance's buffer, each way.
const PIPE_BUFFER: u32 = 64 << 10;
/// How long a window waits for a headless player that handed over to exit and let the pipe go.
pub const HAND_OVER_WAIT: Duration = Duration::from_secs(3);
/// How long a window waits for a headless player's answer to [`ControlRequest::HandOver`]: the
/// player's loop answers within [`REPLY_TIMEOUT`], or its server says it is busy.
const HAND_OVER_ANSWER: Duration = Duration::from_secs(5);
/// The longest answer to a hand-over a window reads: a queue of 50,000 songs with long names fits.
const HAND_OVER_LINE: u64 = 64 << 20;
/// What the window says when another player has the pipe and did not hand it over.
pub const COULD_NOT_HAND_OVER: &str = "Another Prestissimo is running and could not hand over, so plugins are off.";

/// The Windows error for a pipe whose every instance is busy (another client is just connecting).
const ERROR_PIPE_BUSY: i32 = 231;

/// Serving failed because the pipe is served already: another player has remote control.
#[derive(Debug)]
pub struct Taken(String);

impl std::fmt::Display for Taken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "another prestissimo player is already running (its remote-control pipe {} is taken)", self.0)
    }
}

impl std::error::Error for Taken {}

/// The pipe as this player serves it. Dropped, it is served on until the process ends, as a
/// player does; [`Serving::stop`] lets it go sooner (a stand-in player in the tests).
#[derive(Debug)]
pub struct Serving {
    name: String,
    stop: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
}

impl Serving {
    /// Stops taking clients and closes the instance waiting for one, as a player's exit does. A
    /// client connected still is served until it leaves; then the name is free again.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        // The listener waits in ConnectNamedPipe: a connection wakes it, and it sees the flag. A
        // client of its own may have woken it first: it has finished then.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if self.listener.as_ref().is_none_or(|l| l.is_finished()) {
                break;
            }
            match open_client(&self.name) {
                Ok(pipe) => {
                    drop(pipe);
                    break;
                }
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
                Err(_) => break,
            }
        }
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}

/// Starts serving remote control on [`prestissimo_protocol::control::pipe_name`] for this player. Fails
/// at once when another player (the TUI or `prestissimo --headless`) already serves it, with
/// [`Taken`].
pub fn serve(notifier: Notifier) -> Result<Serving> {
    serve_on(&prestissimo_protocol::control::pipe_name(), notifier)
}

/// [`serve`] on any pipe name (tests use names of their own).
pub fn serve_on(name: &str, notifier: Notifier) -> Result<Serving> {
    serve_with(name, notifier, REPLY_TIMEOUT)
}

fn serve_with(name: &str, notifier: Notifier, timeout: Duration) -> Result<Serving> {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // The first instance claims the name: when it is taken, another player is running.
    let first = create_instance(&wide, true).map_err(|e| match e.raw_os_error() {
        // ERROR_ACCESS_DENIED or ERROR_PIPE_BUSY: the pipe already exists.
        Some(5) | Some(231) => anyhow::Error::new(Taken(name.to_owned())),
        _ => anyhow::Error::new(e).context(format!("creating the remote-control pipe {name}")),
    })?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    let listener = std::thread::Builder::new()
        .name("control".into())
        .spawn(move || listen(wide, first, notifier, timeout, &stopped))
        .context("starting the remote-control thread")?;
    Ok(Serving { name: name.to_owned(), stop, listener: Some(listener) })
}

/// The pipe opened as a client, at the identification level only (as prestissimo-mcp opens it):
/// the name is predictable, so another account could serve it first.
fn open_client(name: &str) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    /// `SECURITY_IDENTIFICATION` (std adds `SECURITY_SQOS_PRESENT`).
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
    std::fs::OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION).open(name)
}

/// What a headless player played as it handed over (see [`ControlRequest::HandOver`]).
#[derive(Clone, Debug, PartialEq)]
pub struct HandedOver {
    /// Its queue, in the order it plays.
    pub songs: Vec<SongInfo>,
    /// The current song's index in `songs`.
    pub current: Option<usize>,
    /// The place in the current song, in seconds.
    pub position: f64,
    /// It was playing (or loading) the current song.
    pub playing: bool,
    /// Its volume, in percent.
    pub volume: u8,
}

/// Asks the player serving `name` to hand over (see [`ControlRequest::HandOver`]): one line
/// sent, one read. `Ok(None)` when the player did not know the request (an older one). An error
/// when it refused (it has a window of its own), did not answer within a few seconds, or could
/// not be reached.
pub fn hand_over(name: &str) -> Result<Option<HandedOver>> {
    let (tx, rx) = mpsc::channel();
    let name = name.to_owned();
    // On a thread of its own: a player that never answers holds that thread, not the window.
    std::thread::Builder::new().name("hand-over".into()).spawn(move || {
        let _ = tx.send(ask_hand_over(&name));
    })?;
    rx.recv_timeout(HAND_OVER_ANSWER).unwrap_or_else(|_| Err(anyhow!("the other player did not answer")))
}

fn ask_hand_over(name: &str) -> Result<Option<HandedOver>> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let pipe = loop {
        match open_client(name) {
            Ok(pipe) => break pipe,
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
            Err(e) => return Err(anyhow!(e).context("connecting to the other player")),
        }
    };
    let mut line = serde_json::to_string(&ControlRequest::HandOver)?;
    line.push('\n');
    (&pipe).write_all(line.as_bytes()).context("asking the other player")?;
    let mut answer = Vec::new();
    BufReader::new(&pipe).take(HAND_OVER_LINE).read_until(b'\n', &mut answer).context("reading the other player's answer")?;
    if answer.last() != Some(&b'\n') {
        return Err(anyhow!("the other player's answer was cut short"));
    }
    let text = std::str::from_utf8(&answer).context("the other player's answer")?;
    match prestissimo_protocol::decode::<ControlResponse>(text).context("the other player's answer")? {
        ControlResponse::HandedOver { songs, current, position, playing, volume } => Ok(Some(HandedOver { songs, current, position, playing, volume })),
        // An older player's server could not read the request (see `answer`).
        ControlResponse::Error { message } if message.starts_with("malformed request") => Ok(None),
        ControlResponse::Error { message } => Err(anyhow!(message)),
        other => Err(anyhow!("the other player answered {other:?}")),
    }
}

/// How a window's start went with remote control (see [`take_over`]).
pub struct TakeOver {
    /// Why remote control, and so plugins, are off in this window: a sentence for its status
    /// line. None when it serves the pipe.
    pub off: Option<String>,
    /// What a headless player played as it handed over, for this window to play on.
    pub handed: Option<HandedOver>,
    /// The pipe, when this window serves it.
    pub serving: Option<Serving>,
}

/// A window's start: it serves remote control on [`prestissimo_protocol::control::pipe_name`],
/// taking over from a headless player that has it. See [`take_over_on`].
pub fn take_over(notifier: &Notifier) -> TakeOver {
    take_over_on(&prestissimo_protocol::control::pipe_name(), notifier)
}

/// [`take_over`] on any pipe name. When another player serves it, that player is asked to hand
/// over ([`hand_over`]). One that does waits for its answer to reach this window, lets its
/// plugins quit and exits; this window then serves the pipe, as soon as it is free and within
/// [`HAND_OVER_WAIT`], so its plugins load only after the other player's have quit. One that
/// does not (an older player, or one with a window of its own) keeps the pipe, and this window
/// runs without it, and without plugins.
pub fn take_over_on(name: &str, notifier: &Notifier) -> TakeOver {
    let off = |why: String, handed: Option<HandedOver>| TakeOver { off: Some(why), handed, serving: None };
    match serve_on(name, notifier.clone()) {
        Ok(serving) => return TakeOver { off: None, handed: None, serving: Some(serving) },
        Err(e) if e.is::<Taken>() => {}
        Err(e) => return off(format!("Remote control is off: {e:#}. Plugins are off here too."), None),
    }
    let handed = match hand_over(name) {
        Ok(Some(handed)) => handed,
        // The other player may have exited just now (idle, say): the pipe is free then.
        Ok(None) | Err(_) => {
            return match serve_on(name, notifier.clone()) {
                Ok(serving) => TakeOver { off: None, handed: None, serving: Some(serving) },
                Err(_) => off(COULD_NOT_HAND_OVER.into(), None),
            }
        }
    };
    // A bounded wait, once, at start: the other player exits within its plugins' limit to quit.
    let deadline = Instant::now() + HAND_OVER_WAIT;
    loop {
        match serve_on(name, notifier.clone()) {
            Ok(serving) => return TakeOver { off: None, handed: Some(handed), serving: Some(serving) },
            Err(e) if e.is::<Taken>() && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => return off(COULD_NOT_HAND_OVER.into(), Some(handed)),
        }
    }
}

/// A new instance of the pipe, waiting for its client.
fn create_instance(wide_name: &[u16], first: bool) -> io::Result<OwnedHandle> {
    let mut open = PIPE_ACCESS_DUPLEX;
    if first {
        open |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let mut security = UserOnly::new()?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security.descriptor().0,
        bInheritHandle: false.into(),
    };
    // SAFETY: `wide_name` is NUL-terminated and outlives the call, and so do `attributes` and the
    // descriptor and ACL it points to (`security`); the pipe keeps its own copy of them.
    let h = unsafe {
        CreateNamedPipeW(PCWSTR(wide_name.as_ptr()), open, mode, PIPE_UNLIMITED_INSTANCES, PIPE_BUFFER, PIPE_BUFFER, 0, Some(&attributes))
    };
    let created = io::Error::last_os_error();
    drop(security);
    if h.is_invalid() {
        return Err(created);
    }
    // SAFETY: a valid handle we own from here on.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0) })
}

/// A security descriptor whose DACL grants the current user full access (creating further
/// instances of a pipe needs more than read and write) and nobody else anything. The default DACL
/// of a pipe would also let every other local account open it for reading, and each such
/// connection would hold a thread here.
struct UserOnly {
    descriptor: Box<SECURITY_DESCRIPTOR>,
    /// The ACL the descriptor points to, in a DWORD-aligned buffer.
    _acl: Vec<u32>,
}

/// This process's user, as a `TOKEN_USER` in a buffer aligned for it (its SID points into the
/// buffer).
fn token_user() -> io::Result<Vec<u64>> {
    // SAFETY: plain Win32 calls on a buffer of the size the first call asks for.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let owned = OwnedHandle::from_raw_handle(token.0);
        let token = HANDLE(owned.as_raw_handle());
        let mut needed = 0u32;
        // Fails with ERROR_INSUFFICIENT_BUFFER, saying how much is needed.
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut user = vec![0u64; (needed as usize).div_ceil(8)];
        GetTokenInformation(token, TokenUser, Some(user.as_mut_ptr().cast()), needed, &mut needed)?;
        Ok(user)
    }
}

impl UserOnly {
    fn new() -> io::Result<UserOnly> {
        let user = token_user()?;
        // SAFETY: plain Win32 calls on buffers sized as the calls ask; the SID in `user` is
        // copied into the ACE while `user` is alive.
        unsafe {
            let sid = (*(user.as_ptr() as *const TOKEN_USER)).User.Sid;
            let acl_len = (std::mem::size_of::<ACL>() + std::mem::size_of::<ACCESS_ALLOWED_ACE>() - std::mem::size_of::<u32>()
                + GetLengthSid(sid) as usize)
                .next_multiple_of(4);
            let mut acl = vec![0u32; acl_len / 4];
            let pacl = acl.as_mut_ptr() as *mut ACL;
            InitializeAcl(pacl, acl_len as u32, ACL_REVISION)?;
            AddAccessAllowedAce(pacl, ACL_REVISION, GENERIC_ALL.0, sid)?;
            let mut descriptor = Box::new(SECURITY_DESCRIPTOR::default());
            let pd = PSECURITY_DESCRIPTOR(&mut *descriptor as *mut SECURITY_DESCRIPTOR as *mut c_void);
            // 1 is SECURITY_DESCRIPTOR_REVISION.
            InitializeSecurityDescriptor(pd, 1)?;
            SetSecurityDescriptorDacl(pd, true, Some(pacl as *const ACL), false)?;
            Ok(UserOnly { descriptor, _acl: acl })
        }
    }

    fn descriptor(&mut self) -> PSECURITY_DESCRIPTOR {
        PSECURITY_DESCRIPTOR(&mut *self.descriptor as *mut SECURITY_DESCRIPTOR as *mut c_void)
    }
}

/// Waits for a client on one instance, hands it to a thread of its own, and opens the next
/// instance; until the process ends, or until [`Serving::stop`] sets `stop` (which then wakes
/// it with a connection of its own).
fn listen(wide_name: Vec<u16>, mut instance: OwnedHandle, notifier: Notifier, timeout: Duration, stop: &AtomicBool) {
    loop {
        // SAFETY: a valid pipe handle, opened for synchronous I/O.
        let (connected, unexpected) = match unsafe { ConnectNamedPipe(HANDLE(instance.as_raw_handle()), None) } {
            Ok(()) => (true, false),
            // The client connected between CreateNamedPipe and ConnectNamedPipe.
            Err(e) if e.code() == HRESULT::from_win32(ERROR_PIPE_CONNECTED.0) => (true, false),
            // The client connected and already left.
            Err(e) if e.code() == HRESULT::from_win32(ERROR_NO_DATA.0) => (false, false),
            Err(_) => (false, true),
        };
        if stop.load(Ordering::Acquire) {
            // The last client (perhaps the wake-up itself) is served like any other, and no next
            // instance is opened.
            if connected {
                serve_on_thread(instance, &notifier, timeout);
            }
            return;
        }
        if unexpected {
            // Never seen in practice; the pause keeps a persistent fault from spinning.
            std::thread::sleep(Duration::from_millis(50));
        }
        let next = loop {
            match create_instance(&wide_name, false) {
                Ok(h) => break h,
                // Out of instances (hundreds of clients) or out of memory: try again shortly.
                Err(_) => std::thread::sleep(Duration::from_secs(1)),
            }
        };
        let current = std::mem::replace(&mut instance, next);
        if connected {
            serve_on_thread(current, &notifier, timeout);
        }
        // Otherwise `current` is dropped here, closing that instance.
    }
}

/// Serves a connected instance on a thread of its own. If the thread cannot start, the instance
/// is dropped and the client sees the pipe close.
fn serve_on_thread(instance: OwnedHandle, notifier: &Notifier, timeout: Duration) {
    let n = notifier.clone();
    let _ = std::thread::Builder::new().name("control-client".into()).spawn(move || serve_client(File::from(instance), &n, timeout));
}

/// Answers one client's requests, one line each, until it disconnects.
fn serve_client(pipe: File, notifier: &Notifier, timeout: Duration) {
    let mut reader = BufReader::with_capacity(64 << 10, &pipe);
    let mut writer = &pipe;
    let mut line = Vec::with_capacity(512);
    loop {
        if line.capacity() > 1 << 20 {
            // Let go of the memory a huge line needed.
            line = Vec::with_capacity(512);
        }
        line.clear();
        match (&mut reader).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let ended = line.last() == Some(&b'\n');
        let response = if line.len() - ended as usize > MAX_LINE {
            // Too long to be a request: the rest of it is read and dropped, never held.
            if !ended && !skip_line(&mut reader) {
                return;
            }
            ControlResponse::Error { message: format!("request longer than {MAX_LINE} bytes") }
        } else if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        } else {
            answer(&line, notifier, timeout)
        };
        let handed_over = matches!(response, ControlResponse::HandedOver { .. });
        let mut out = serde_json::to_string(&response).unwrap_or_else(|_| r#"{"kind":"error","message":"unencodable response"}"#.into());
        drop(response);
        out.push('\n');
        let written = writer.write_all(out.as_bytes()).is_ok();
        if handed_over {
            // Flushed: once this returns, the window has read it all (or has gone). The player
            // that handed over may go now.
            let _ = pipe.sync_all();
            notifier.send(Update::HandOverSent);
        }
        if !written {
            return;
        }
    }
}

/// Reads up to and including the next newline, keeping nothing; false at the end of input.
fn skip_line(reader: &mut impl BufRead) -> bool {
    loop {
        let (found, n) = match reader.fill_buf() {
            Ok([]) | Err(_) => return false,
            Ok(buf) => match buf.iter().position(|&b| b == b'\n') {
                Some(i) => (true, i + 1),
                None => (false, buf.len()),
            },
        };
        reader.consume(n);
        if found {
            return true;
        }
    }
}

/// One request line through the UI loop and back.
pub(crate) fn answer(line: &[u8], notifier: &Notifier, timeout: Duration) -> ControlResponse {
    let request = match std::str::from_utf8(line) {
        Ok(text) => match prestissimo_protocol::decode::<ControlRequest>(text) {
            Ok(r) => r,
            Err(e) => return ControlResponse::Error { message: format!("malformed request: {e}") },
        },
        Err(_) => return ControlResponse::Error { message: "malformed request: not UTF-8".into() },
    };
    let (reply, answer) = mpsc::channel();
    notifier.send(Update::Control { request, reply });
    match answer.recv_timeout(timeout) {
        Ok(response) => response,
        // The request stays queued and still runs: the message says so (see BUSY_MESSAGE).
        Err(RecvTimeoutError::Timeout) => ControlResponse::Error { message: BUSY_MESSAGE.into() },
        // The loop has exited (the request was dropped unanswered).
        Err(RecvTimeoutError::Disconnected) => ControlResponse::Error { message: "the player is shutting down".into() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::{inbox, Inbox};
    use prestissimo_protocol::control::{NowPlaying, SongInfo};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    fn unique_name() -> String {
        static N: AtomicUsize = AtomicUsize::new(0);
        format!(r"\\.\pipe\prestissimo-control-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
    }

    /// Stands in for the UI loop: woken by the notifier, answers every control request.
    fn fake_loop(inbox: Inbox) -> std::thread::JoinHandle<usize> {
        let (wake_tx, wake_rx) = mpsc::channel::<()>();
        inbox.set_waker(Arc::new(move || {
            let _ = wake_tx.send(());
        }));
        std::thread::spawn(move || {
            let mut answered = 0;
            // Ends once no wake has come for a while: the test is over by then.
            while wake_rx.recv_timeout(Duration::from_secs(10)).is_ok() {
                while let Some(u) = inbox.try_recv() {
                    if let Update::Control { request, reply } = u {
                        let _ = reply.send(fake_answer(request));
                        answered += 1;
                    }
                }
            }
            answered
        })
    }

    fn fake_answer(request: ControlRequest) -> ControlResponse {
        match request {
            ControlRequest::NowPlaying => ControlResponse::NowPlaying {
                now: Some(NowPlaying {
                    song: SongInfo { catalog_id: Some("1".into()), name: "Song".into(), ..Default::default() },
                    state: "playing".into(),
                    position: 1.0,
                    duration: 200.0,
                    volume_percent: 50,
                }),
            },
            ControlRequest::Queue { limit } => ControlResponse::Queue { current: Some(0), songs: vec![SongInfo::default(); limit] },
            ControlRequest::Seek { seconds } if seconds < 0.0 => ControlResponse::Error { message: "nope".into() },
            _ => ControlResponse::Ok,
        }
    }

    /// Opens the pipe as a client, retrying while every instance is busy (the server opens the
    /// next one right after each connection).
    fn connect(name: &str) -> File {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match std::fs::OpenOptions::new().read(true).write(true).open(name) {
                Ok(f) => return f,
                Err(e) if e.raw_os_error() == Some(231) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
                Err(e) => panic!("connecting to {name}: {e}"),
            }
        }
    }

    struct Client {
        reader: BufReader<File>,
        writer: File,
    }

    impl Client {
        fn new(name: &str) -> Client {
            let f = connect(name);
            Client { writer: f.try_clone().unwrap(), reader: BufReader::new(f) }
        }
        fn raw(&mut self, line: &str) -> ControlResponse {
            self.writer.write_all(line.as_bytes()).unwrap();
            self.writer.write_all(b"\n").unwrap();
            let mut answer = String::new();
            self.reader.read_line(&mut answer).unwrap();
            serde_json::from_str(&answer).unwrap_or_else(|e| panic!("{e}: {answer:?}"))
        }
        fn ask(&mut self, r: &ControlRequest) -> ControlResponse {
            self.raw(&serde_json::to_string(r).unwrap())
        }
    }

    #[test]
    fn requests_go_through_the_loop_and_bad_lines_get_errors() {
        let name = unique_name();
        let (n, inbox) = inbox();
        let looper = fake_loop(inbox);
        serve_on(&name, n).unwrap();
        let mut c = Client::new(&name);
        assert!(matches!(c.ask(&ControlRequest::NowPlaying), ControlResponse::NowPlaying { now: Some(_) }));
        let play = ControlRequest::Play { songs: vec![SongInfo { catalog_id: Some("7".into()), ..Default::default() }], start: 0 };
        assert_eq!(c.ask(&play), ControlResponse::Ok);
        assert_eq!(c.ask(&ControlRequest::Queue { limit: 3 }), ControlResponse::Queue { current: Some(0), songs: vec![SongInfo::default(); 3] });
        for bad in ["garbage", r#"{"op":"explode"}"#, r#"{"op":"seek"}"#, "{", r#"{"op":"set_volume","percent":300}"#] {
            match c.raw(bad) {
                ControlResponse::Error { message } => assert!(message.starts_with("malformed request"), "{bad}: {message}"),
                other => panic!("{bad}: {other:?}"),
            }
        }
        // Invalid UTF-8 and blank lines: an error, and nothing.
        c.writer.write_all(b"\xff\xfe\n\n  \r\n").unwrap();
        let mut answer = String::new();
        c.reader.read_line(&mut answer).unwrap();
        assert!(answer.contains("not UTF-8"), "{answer}");
        // Still serving after all that, and the player's own errors come through as they are.
        assert_eq!(c.ask(&ControlRequest::Seek { seconds: -1.0 }), ControlResponse::Error { message: "nope".into() });
        assert_eq!(c.ask(&ControlRequest::Pause), ControlResponse::Ok);
        drop(c);
        drop(looper);
    }

    #[test]
    fn the_pipe_admits_the_current_user_only() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::core::BOOL;
        use windows::Win32::Security::{EqualSid, GetAce, GetKernelObjectSecurity, GetSecurityDescriptorDacl, DACL_SECURITY_INFORMATION, PSID};
        let name = unique_name();
        let (n, _inbox) = inbox();
        serve_on(&name, n).unwrap();
        // Read and write, plus READ_CONTROL to read the pipe's DACL back.
        const ACCESS: u32 = 0x8000_0000 | 0x4000_0000 | 0x0002_0000;
        let deadline = Instant::now() + Duration::from_secs(5);
        let pipe = loop {
            match std::fs::OpenOptions::new().access_mode(ACCESS).open(&name) {
                Ok(f) => break f,
                Err(e) if e.raw_os_error() == Some(231) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
                Err(e) => panic!("connecting to {name}: {e}"),
            }
        };
        let user = token_user().unwrap();
        // SAFETY: buffers sized as the calls ask; the ACL and ACE point into `sd`, alive throughout.
        unsafe {
            let me = (*(user.as_ptr() as *const TOKEN_USER)).User.Sid;
            let h = HANDLE(pipe.as_raw_handle());
            let mut needed = 0u32;
            let _ = GetKernelObjectSecurity(h, DACL_SECURITY_INFORMATION.0, None, 0, &mut needed);
            assert!(needed > 0, "{}", io::Error::last_os_error());
            let mut sd = vec![0u64; (needed as usize).div_ceil(8)];
            let psd = PSECURITY_DESCRIPTOR(sd.as_mut_ptr().cast());
            GetKernelObjectSecurity(h, DACL_SECURITY_INFORMATION.0, Some(psd), needed, &mut needed).unwrap();
            let (mut present, mut defaulted) = (BOOL(0), BOOL(0));
            let mut acl: *mut ACL = std::ptr::null_mut();
            GetSecurityDescriptorDacl(psd, &mut present, &mut acl, &mut defaulted).unwrap();
            assert!(present.as_bool() && !acl.is_null(), "a DACL is set (a missing one would admit everyone)");
            assert_eq!((*acl).AceCount, 1, "one entry: the current user, and no Everyone read entry");
            let mut ace: *mut c_void = std::ptr::null_mut();
            GetAce(acl, 0, &mut ace).unwrap();
            let ace = ace as *const ACCESS_ALLOWED_ACE;
            assert_eq!((*ace).Header.AceType, 0, "an access-allowed entry");
            let mask = (*ace).Mask;
            assert!(mask == GENERIC_ALL.0 || mask == 0x001F_01FF, "full access: {mask:#x}");
            let sid = PSID(std::ptr::addr_of!((*ace).SidStart) as *mut c_void);
            assert!(EqualSid(sid, me).is_ok(), "the entry is for this process's user");
        }
        drop(pipe);
    }

    #[test]
    fn a_second_server_on_the_same_name_is_refused_until_the_first_lets_it_go() {
        let name = unique_name();
        let (n, inbox) = inbox();
        let _looper = fake_loop(inbox);
        let first = serve_on(&name, n.clone()).unwrap();
        let err = serve_on(&name, n.clone()).unwrap_err();
        assert!(err.is::<Taken>() && err.to_string().contains("already running"), "{err}");
        // A client still connected is served on; once it leaves, the name is free.
        let mut c = Client::new(&name);
        first.stop();
        assert_eq!(c.ask(&ControlRequest::Pause), ControlResponse::Ok);
        drop(c);
        let deadline = Instant::now() + Duration::from_secs(2);
        let again = loop {
            match serve_on(&name, n.clone()) {
                Ok(serving) => break serving,
                Err(e) if e.is::<Taken>() && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
                Err(e) => panic!("{e:#}"),
            }
        };
        assert_eq!(Client::new(&name).ask(&ControlRequest::Next), ControlResponse::Ok, "the new server answers");
        again.stop();
    }

    #[test]
    fn a_player_that_does_not_answer_or_has_exited_gets_an_error_not_a_hang() {
        let name = unique_name();
        let (n, inbox) = inbox(); // nobody reads this inbox
        serve_with(&name, n, Duration::from_millis(100)).unwrap();
        let mut c = Client::new(&name);
        let t = Instant::now();
        assert_eq!(c.ask(&ControlRequest::Next), ControlResponse::Error { message: BUSY_MESSAGE.into() });
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        // The timed-out request is still queued for the loop: the message warns it may still run.
        assert!(BUSY_MESSAGE.contains("may still take effect"));
        assert!(matches!(inbox.try_recv(), Some(Update::Control { request: ControlRequest::Next, .. })));
        drop(inbox); // the loop is gone: answered at once
        let t = Instant::now();
        assert_eq!(c.ask(&ControlRequest::Next), ControlResponse::Error { message: "the player is shutting down".into() });
        assert!(t.elapsed() < Duration::from_millis(50), "{:?}", t.elapsed());
    }

    #[test]
    fn an_over_long_line_gets_an_error_and_the_next_request_is_served() {
        let name = unique_name();
        let (n, inbox) = inbox();
        let _looper = fake_loop(inbox);
        serve_on(&name, n).unwrap();
        let mut c = Client::new(&name);
        // Written in full before reading: Windows serializes synchronous I/O on one pipe handle
        // (and its clones), so a read waiting for the answer would hold the write up. The server
        // takes it all in as it comes.
        let t = Instant::now();
        let mut big = vec![b'x'; 2 * MAX_LINE + 10];
        big.push(b'\n');
        c.writer.write_all(&big).unwrap();
        let mut answer = String::new();
        c.reader.read_line(&mut answer).unwrap();
        assert!(answer.contains("longer than"), "{answer}");
        assert_eq!(c.ask(&ControlRequest::Pause), ControlResponse::Ok, "the same connection goes on");
        // Exactly the longest line taken is a request like any other (here a malformed one).
        let mut longest = vec![b' '; MAX_LINE - 2];
        longest.extend_from_slice(b"{}");
        longest.push(b'\n');
        c.writer.write_all(&longest).unwrap();
        answer.clear();
        c.reader.read_line(&mut answer).unwrap();
        assert!(answer.contains("malformed request"), "{answer}");
        assert_eq!(c.ask(&ControlRequest::Next), ControlResponse::Ok);
        // Largest plausible abuse: 48 MB through the pipe, read and dropped in bounded memory.
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    }

    #[test]
    fn a_burst_of_1000_requests_from_several_clients_is_answered_quickly() {
        let name = unique_name();
        let (n, inbox) = inbox();
        let looper = fake_loop(inbox);
        serve_on(&name, n.clone()).unwrap();
        // Largest plausible load: prestissimo-mcp sends one request per tool call, so a thousand back to
        // back (one client), then four clients at once, is far beyond any real burst.
        let t = Instant::now();
        let mut c = Client::new(&name);
        for i in 0..1000 {
            let r = if i % 2 == 0 { ControlRequest::NowPlaying } else { ControlRequest::SetVolume { percent: (i % 100) as u8 } };
            let answer = c.ask(&r);
            assert!(matches!(answer, ControlResponse::NowPlaying { .. } | ControlResponse::Ok), "{answer:?}");
        }
        let one = t.elapsed();
        let t = Instant::now();
        let clients: Vec<_> = (0..4)
            .map(|_| {
                let name = name.clone();
                std::thread::spawn(move || {
                    let mut c = Client::new(&name);
                    for _ in 0..250 {
                        assert_eq!(c.ask(&ControlRequest::TogglePause), ControlResponse::Ok);
                    }
                })
            })
            .collect();
        for c in clients {
            c.join().unwrap();
        }
        let four = t.elapsed();
        eprintln!("1,000 requests: {one:?} from one client, {four:?} from four");
        assert!(one < Duration::from_secs(2), "1,000 sequential requests took {one:?}");
        assert!(four < Duration::from_secs(2), "4 x 250 concurrent requests took {four:?}");
        drop(c);
        drop(n);
        drop(looper);
    }
}
