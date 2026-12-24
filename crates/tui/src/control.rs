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
//! One player per user runs plugins: the one that serves the pipe. A player that starts
//! ([`start_player`]) serves the pipe, or, when another player serves it, asks that player to hand
//! over ([`hand_over`]), saying its own build. A headless player of another build hands over and
//! exits, and once it has let the pipe go, the starting player serves it itself. A player of the
//! same build says so ([`SAME_BUILD`]) and keeps the pipe, as does a player with a window of its
//! own ([`HAS_A_WINDOW`]). The headless player's answer is flushed to the starting player before
//! the player goes: the server tells its loop with [`Update::HandOverSent`].
//!
//! A hand-over goes to the loop as [`Update::HandOver`], with a [`HandOverClaim`]: the loop
//! carries it out only if it comes to it while the server still waits for the answer. One the
//! server gave up on (the loop was busy for [`REPLY_TIMEOUT`]) is dropped, and the player plays
//! on and keeps the pipe, as the asker was told.

use crate::inbox::{Notifier, Update};
use prestissimo_protocol::control::{ControlRequest, ControlResponse, SongInfo};
use anyhow::{anyhow, Context, Result};
use std::ffi::c_void;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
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
use windows::Win32::System::Threading::{GetCurrentProcess, OpenEventW, OpenProcessToken, SetEvent, EVENT_MODIFY_STATE};

/// How long a request waits for the UI loop to answer it.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(3);
/// What a client is told when the UI loop has not answered within [`REPLY_TIMEOUT`]. The request
/// is still in the loop's inbox and runs when the loop gets to it, so the client must not take
/// this as "nothing happened" and send it again.
pub const BUSY_MESSAGE: &str = "the player is busy; the request may still take effect";
/// What a client is told when the player's loop has exited or stopped taking requests: the
/// player is on its way out.
pub const SHUTTING_DOWN: &str = "the player is shutting down";
/// The longest request line taken (a Play of a very large playlist fits easily).
pub const MAX_LINE: usize = 16 << 20;
/// Each pipe instance's buffer, each way.
const PIPE_BUFFER: u32 = 64 << 10;
/// How long a starting player waits for a headless player on its way out to exit and let the pipe
/// go: the longest that exit takes, with a second to spare. Its plugins have [`QUIT_LIMIT`] to quit, its
/// engine link up to [`EXIT_GRACE`] and [`DROP_MARGIN`] to close, and its media keys
/// [`STOP_WAIT`] to stop.
///
/// [`QUIT_LIMIT`]: crate::plugins_dll::QUIT_LIMIT
/// [`EXIT_GRACE`]: crate::engine::EXIT_GRACE
/// [`DROP_MARGIN`]: crate::engine::DROP_MARGIN
/// [`STOP_WAIT`]: crate::media_keys::STOP_WAIT
pub const HAND_OVER_WAIT: Duration = crate::plugins_dll::QUIT_LIMIT
    .saturating_add(crate::engine::EXIT_GRACE)
    .saturating_add(crate::engine::DROP_MARGIN)
    .saturating_add(crate::media_keys::STOP_WAIT)
    .saturating_add(Duration::from_secs(1));
/// How long a starting player keeps trying to reach the pipe while every instance of it is busy.
const CONNECT_WAIT: Duration = Duration::from_secs(2);
/// How long a starting player waits for the answer to its [`ControlRequest::HandOver`]. The
/// player's server answers within [`REPLY_TIMEOUT`] of the request, or a moment after when its
/// loop took the hand-over on just then. This outlasts that and the connecting, with time to
/// spare, so a starting player never gives up on an answer still on its way.
const HAND_OVER_ANSWER: Duration = CONNECT_WAIT.saturating_add(REPLY_TIMEOUT).saturating_add(Duration::from_secs(3));
/// The longest answer to a hand-over a starting player reads: a queue of 50,000 songs with long
/// names fits.
const HAND_OVER_LINE: u64 = 64 << 20;
/// What the window says when another player has the pipe and did not hand it over.
pub const COULD_NOT_HAND_OVER: &str = "Another Prestissimo is running and could not hand over, so plugins are off.";
/// What the window says when a headless player handed over its music but its pipe never freed.
pub const TOOK_OVER_WITHOUT_PIPE: &str = "Took over from the other Prestissimo, but it kept remote control, so plugins are off.";
/// What a player with a window of its own answers a hand-over, whoever asks, and what a headless
/// player answers one that comes with no build (a window from before builds). These are the exact
/// words such a window classifies as a refusal, so they never change.
pub const HAS_A_WINDOW: &str = "This Prestissimo has a window of its own, so it keeps remote control and its plugins.";
/// What a headless player answers a hand-over from a player of its own build: that build is
/// already running, so the asker has nothing to take over.
pub const SAME_BUILD: &str = "This build of Prestissimo is already running.";
/// The exit code of a player that started and found its own build serving the pipe.
pub const EXIT_SAME_BUILD: i32 = 2;
/// The exit code of a player that started and found a window of its own holding the pipe (an older
/// one: it refuses to hand over).
pub const EXIT_OLDER_WINDOW: i32 = 3;
/// What a headless player that handed over answers a request that comes after.
pub const HANDING_OVER: &str = "Prestissimo's window is taking over from this player: ask again in a moment.";
/// What a starting player is told when the other player's loop did not come to its hand-over
/// within [`REPLY_TIMEOUT`]. Unlike [`BUSY_MESSAGE`], the request is dropped: the player plays on
/// and keeps the pipe.
pub const NOT_HANDED_OVER: &str = "the player is busy and did not hand over";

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

/// The other player said no to a hand-over, and keeps the pipe: it has a window of its own, it is
/// of the same build, another player is taking over from it, or its loop did not come to the
/// request in time.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// A starting player's hand-over on its way to the player's loop ([`Update::HandOver`]). Either
/// the loop takes it on ([`HandOverClaim::take`]) or the pipe server gives up waiting for the
/// answer ([`HandOverClaim::give_up`]), whichever comes first; the other then finds it gone. So a
/// headless player goes quiet only while the asker still waits for its answer.
#[derive(Clone, Debug, Default)]
pub struct HandOverClaim(Arc<AtomicU8>);

impl HandOverClaim {
    const WAITING: u8 = 0;
    const TAKEN: u8 = 1;
    const DROPPED: u8 = 2;

    pub fn new() -> HandOverClaim {
        HandOverClaim::default()
    }

    /// The loop takes the hand-over on: true while the server still waits for the answer.
    pub fn take(&self) -> bool {
        self.0.compare_exchange(Self::WAITING, Self::TAKEN, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    /// The server stops waiting for the answer: true unless the loop took the hand-over on first.
    pub fn give_up(&self) -> bool {
        self.0.compare_exchange(Self::WAITING, Self::DROPPED, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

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
    /// The id of the plugin that was playing rather than Apple Music, when one was: it hears
    /// `PlayOn` in the player that took over, right after `Started` (see
    /// [`crate::app::App::take_handed_over`]).
    pub plugin: Option<String>,
}

/// Asks the player serving `name` to hand over to a player of build `build` (see
/// [`ControlRequest::HandOver`]): one line sent, one read. `Ok(None)` when the player did not know
/// the request (an older one). The error [`Refused`] when it said no and keeps the pipe (it has a
/// window of its own, it is of the same build, another player is taking over from it, or it was
/// too busy to come to the request). Another error when it is shutting down, did not answer
/// within a few seconds, or could not be reached or read.
pub fn hand_over(name: &str, build: &str) -> Result<Option<HandedOver>> {
    let (tx, rx) = mpsc::channel();
    let (name, build) = (name.to_owned(), build.to_owned());
    // On a thread of its own: a player that never answers holds that thread, not the caller.
    std::thread::Builder::new().name("hand-over".into()).spawn(move || {
        let _ = tx.send(ask_hand_over(&name, &build));
    })?;
    rx.recv_timeout(HAND_OVER_ANSWER).unwrap_or_else(|_| Err(anyhow!("the other player did not answer")))
}

fn ask_hand_over(name: &str, build: &str) -> Result<Option<HandedOver>> {
    let deadline = Instant::now() + CONNECT_WAIT;
    let pipe = loop {
        match open_client(name) {
            Ok(pipe) => break pipe,
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
            Err(e) => return Err(anyhow!(e).context("connecting to the other player")),
        }
    };
    let mut line = serde_json::to_string(&ControlRequest::HandOver { build: Some(build.to_owned()) })?;
    line.push('\n');
    (&pipe).write_all(line.as_bytes()).context("asking the other player")?;
    let mut answer = Vec::new();
    BufReader::new(&pipe).take(HAND_OVER_LINE).read_until(b'\n', &mut answer).context("reading the other player's answer")?;
    if answer.last() != Some(&b'\n') {
        return Err(anyhow!("the other player's answer was cut short"));
    }
    let text = std::str::from_utf8(&answer).context("the other player's answer")?;
    match prestissimo_protocol::decode::<ControlResponse>(text).context("the other player's answer")? {
        ControlResponse::HandedOver { songs, current, position, playing, volume, plugin } => Ok(Some(HandedOver { songs, current, position, playing, volume, plugin })),
        // An older player's server could not read the request (see `answer`).
        ControlResponse::Error { message } if message.starts_with("malformed request") => Ok(None),
        ControlResponse::Error { message } if [HAS_A_WINDOW, SAME_BUILD, HANDING_OVER, NOT_HANDED_OVER].contains(&message.as_str()) => Err(Refused(message).into()),
        ControlResponse::Error { message } => Err(anyhow!(message)),
        other => Err(anyhow!("the other player answered {other:?}")),
    }
}

/// How a player's start went with remote control (see [`start_player`]).
#[derive(Debug)]
pub enum PlayerStart {
    /// This player serves the pipe: it was free, or the player that had it handed over and let it
    /// go. `handed` is what that player played, for this one to play on (see
    /// [`crate::app::App::take_handed_over`]).
    Serving { serving: Serving, handed: Option<HandedOver> },
    /// A player of this build serves the pipe: this one has nothing to take over.
    SameBuild,
    /// A player with a window of its own holds the pipe and refuses to hand over: an older
    /// window, which cannot pair with this player, or the in-process window.
    OlderWindow,
    /// Remote control is off in this player, with the sentence that says why (for its status
    /// line, or for `headless.log`).
    Failed(String),
}

/// A player's start: it serves remote control on `name` (see
/// [`prestissimo_protocol::control::pipe_name`]), taking over from a headless player of another
/// build that has it. See [`start_player_with`].
pub fn start_player(name: &str, notifier: &Notifier, build: &str) -> PlayerStart {
    start_player_with(name, notifier, build, HAND_OVER_WAIT)
}

/// [`start_player`], waiting at most `wait` for a player on its way out to let the pipe go.
///
/// When another player serves the pipe, that player is asked to hand over ([`hand_over`]), with
/// this player's `build`. One that does waits for its answer to reach this player, lets its
/// plugins quit and exits; this player then serves the pipe, as soon as it is free and within
/// `wait`, so its plugins load only after the other player's have quit. A player of the same
/// build ([`PlayerStart::SameBuild`]) or with a window of its own ([`PlayerStart::OlderWindow`])
/// says so at once and keeps the pipe. One that says no otherwise (an older player that does not
/// know the request, or one too busy to come to it) keeps the pipe too, and remote control stays
/// off here. When there is no answer to go by (the other player is shutting down, or could not be
/// reached or read), it may be on its way out: this player waits for the pipe as after a
/// hand-over.
fn start_player_with(name: &str, notifier: &Notifier, build: &str, wait: Duration) -> PlayerStart {
    match serve_on(name, notifier.clone()) {
        Ok(serving) => return PlayerStart::Serving { serving, handed: None },
        Err(e) if e.is::<Taken>() => {}
        Err(e) => return PlayerStart::Failed(format!("Remote control is off: {e:#}. Plugins are off here too.")),
    }
    // Serves the pipe as soon as it is free, within `wait`: a bounded wait, once, at start. With
    // no wait, it is one more try.
    let serve_within = |wait: Duration| {
        let deadline = Instant::now() + wait;
        loop {
            match serve_on(name, notifier.clone()) {
                Ok(serving) => return Some(serving),
                Err(e) if e.is::<Taken>() && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => return None,
            }
        }
    };
    let (handed, wait) = match hand_over(name, build) {
        Ok(Some(handed)) => (Some(handed), wait),
        // It said no and keeps the pipe, unless it exited just now (idle, say).
        Ok(None) => (None, Duration::ZERO),
        Err(e) => match e.downcast_ref::<Refused>() {
            Some(Refused(why)) if why == SAME_BUILD => return PlayerStart::SameBuild,
            Some(Refused(why)) if why == HAS_A_WINDOW => return PlayerStart::OlderWindow,
            Some(_) => (None, Duration::ZERO),
            // No answer to go by: it may be on its way out.
            None => (None, wait),
        },
    };
    match (serve_within(wait), handed) {
        (Some(serving), handed) => PlayerStart::Serving { serving, handed },
        (None, Some(_)) => PlayerStart::Failed(TOOK_OVER_WITHOUT_PIPE.into()),
        (None, None) => PlayerStart::Failed(COULD_NOT_HAND_OVER.into()),
    }
}

/// Sets the named event `event_name`, which the player's starter made and waits on: the pipe is
/// served, so a window may attach. The event is opened, set and closed here; it stays set for
/// whoever waits on it later. An error when no such event exists (its starter gave up and closed
/// it).
pub fn signal_ready(event_name: &str) -> io::Result<()> {
    let wide: Vec<u16> = event_name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call; the handle it returns is ours.
    let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) }?;
    // SAFETY: a valid handle we own from here on; it closes when `event` drops, set or not.
    let event = unsafe { OwnedHandle::from_raw_handle(event.0) };
    // SAFETY: the handle is valid for the call.
    unsafe { SetEvent(HANDLE(event.as_raw_handle())) }?;
    Ok(())
}

/// How the in-process window's start went with remote control: [`PlayerStart`] as the window
/// shows it, until the window is only a screen for a player of its own.
pub struct TakeOver {
    /// Why remote control, and so plugins, are off in this window: a sentence for its status
    /// line. None when it serves the pipe.
    pub off: Option<String>,
    /// What a headless player played as it handed over, for this window to play on.
    pub handed: Option<HandedOver>,
    /// The pipe, when this window serves it.
    pub serving: Option<Serving>,
}

impl From<PlayerStart> for TakeOver {
    /// A player of this build, or a window, that holds the pipe is one that "could not hand over"
    /// to this window.
    fn from(start: PlayerStart) -> TakeOver {
        let off = |why: &str| TakeOver { off: Some(why.to_owned()), handed: None, serving: None };
        match start {
            PlayerStart::Serving { serving, handed } => TakeOver { off: None, handed, serving: Some(serving) },
            PlayerStart::SameBuild | PlayerStart::OlderWindow => off(COULD_NOT_HAND_OVER),
            PlayerStart::Failed(why) => off(&why),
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
    // A hand-over goes with a claim: the loop carries it out only while this still waits.
    let claim = match request {
        ControlRequest::HandOver { build } => {
            let claim = HandOverClaim::new();
            notifier.send(Update::HandOver { claim: claim.clone(), build, reply });
            Some(claim)
        }
        request => {
            notifier.send(Update::Control { request, reply });
            None
        }
    };
    let shutting_down = || ControlResponse::Error { message: SHUTTING_DOWN.into() };
    match answer.recv_timeout(timeout) {
        Ok(response) => response,
        Err(RecvTimeoutError::Timeout) => match claim {
            // The request stays queued and still runs: the message says so (see BUSY_MESSAGE).
            None => ControlResponse::Error { message: BUSY_MESSAGE.into() },
            // A hand-over the loop has not come to is dropped: the player plays on.
            Some(claim) if claim.give_up() => ControlResponse::Error { message: NOT_HANDED_OVER.into() },
            // The loop took it on just now: its answer comes in a moment, and the window waits
            // for it (see HAND_OVER_ANSWER).
            Some(_) => answer.recv().unwrap_or_else(|_| shutting_down()),
        },
        // The loop has exited, or stopped taking requests (the request was dropped unanswered).
        Err(RecvTimeoutError::Disconnected) => shutting_down(),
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

    /// Stands in for a player's loop that answers each hand-over with `answer`, taking it on as
    /// the real loop does, and anything else with Ok.
    fn hand_over_loop(inbox: Inbox, answer: ControlResponse) -> std::thread::JoinHandle<()> {
        let (wake_tx, wake_rx) = mpsc::channel::<()>();
        inbox.set_waker(Arc::new(move || {
            let _ = wake_tx.send(());
        }));
        std::thread::spawn(move || {
            while wake_rx.recv_timeout(Duration::from_secs(10)).is_ok() {
                while let Some(u) = inbox.try_recv() {
                    match u {
                        Update::HandOver { claim, reply, .. } if claim.take() => {
                            let _ = reply.send(answer.clone());
                        }
                        Update::Control { reply, .. } => {
                            let _ = reply.send(ControlResponse::Ok);
                        }
                        _ => {}
                    }
                }
            }
        })
    }

    /// A headless player's answer: a plugin was playing, and Apple Music's song waited paused.
    fn handed_over() -> ControlResponse {
        let songs = vec![SongInfo { catalog_id: Some("1".into()), name: "Song".into(), ..Default::default() }];
        ControlResponse::HandedOver { songs, current: Some(0), position: 12.0, playing: false, volume: 40, plugin: Some("books".into()) }
    }

    /// A hand-over the loop does not come to within the server's wait is dropped: the asker
    /// hears no, and the loop that comes to it later finds it given up, so the player plays on.
    /// One the loop took on before then is waited for, however long its answer takes.
    #[test]
    fn a_hand_over_the_loop_comes_to_too_late_is_dropped_and_one_it_took_on_is_answered() {
        let name = unique_name();
        let (n, inbox) = inbox(); // read by hand
        serve_with(&name, n, Duration::from_millis(100)).unwrap();
        let mut c = Client::new(&name);
        let t = Instant::now();
        assert_eq!(c.ask(&ControlRequest::HandOver { build: None }), ControlResponse::Error { message: NOT_HANDED_OVER.into() });
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        match inbox.try_recv() {
            Some(Update::HandOver { claim, .. }) => assert!(!claim.take(), "the loop coming to it late finds it given up"),
            other => panic!("{other:?}"),
        }
        // Taken on in time, answered well after the server's wait: the answer still comes.
        let late = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(Update::HandOver { claim, reply, .. }) = inbox.try_recv() {
                    assert!(claim.take());
                    std::thread::sleep(Duration::from_millis(300));
                    let _ = reply.send(handed_over());
                    return;
                }
                assert!(Instant::now() < deadline, "the hand-over never reached the loop");
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let t = Instant::now();
        assert_eq!(c.ask(&ControlRequest::HandOver { build: None }), handed_over());
        assert!(t.elapsed() >= Duration::from_millis(300), "{:?}", t.elapsed());
        late.join().unwrap();
    }

    /// A starting player finds the pipe free: it serves it at once, with nothing handed over.
    #[test]
    fn a_starting_player_serves_a_free_pipe_at_once() {
        let name = unique_name();
        let (n, _starting) = inbox();
        let t = Instant::now();
        match start_player_with(&name, &n, "b", Duration::from_secs(5)) {
            PlayerStart::Serving { serving, handed } => {
                assert!(handed.is_none());
                assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
                serving.stop();
            }
            other => panic!("{other:?}"),
        }
    }

    /// A player on its way out (its loop has ended, so each request is told at once that it is
    /// shutting down) lets the pipe go in a moment: the starting player waits for it and serves it.
    #[test]
    fn a_starting_player_waits_for_a_player_on_its_way_out_to_let_the_pipe_go() {
        let name = unique_name();
        let (n, gone) = inbox();
        drop(gone);
        let serving = serve_on(&name, n).unwrap();
        let exits = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            serving.stop();
        });
        let (n, _starting) = inbox();
        let t = Instant::now();
        let started = start_player_with(&name, &n, "b", Duration::from_secs(5));
        let started_for = t.elapsed();
        exits.join().unwrap();
        let PlayerStart::Serving { serving, handed } = started else { panic!("{started:?}") };
        assert!(handed.is_none());
        assert!(started_for >= Duration::from_millis(500) && started_for < Duration::from_secs(2), "{started_for:?}");
        serving.stop();
    }

    /// A player that says no keeps the pipe, and the starting player does not wait for it: one of
    /// the same build or with a window of its own says which, and the others are a failure.
    #[test]
    fn a_player_that_says_no_is_not_waited_for() {
        for no in [HAS_A_WINDOW, SAME_BUILD, HANDING_OVER, NOT_HANDED_OVER] {
            let name = unique_name();
            let (n, its) = inbox();
            let _looper = hand_over_loop(its, ControlResponse::Error { message: no.into() });
            let _serving = serve_on(&name, n).unwrap();
            let (n, _starting) = inbox();
            let t = Instant::now();
            let started = start_player_with(&name, &n, "b", Duration::from_secs(5));
            match (no, &started) {
                (HAS_A_WINDOW, PlayerStart::OlderWindow) | (SAME_BUILD, PlayerStart::SameBuild) => {}
                (HANDING_OVER | NOT_HANDED_OVER, PlayerStart::Failed(why)) if why == COULD_NOT_HAND_OVER => {}
                _ => panic!("{no}: {started:?}"),
            }
            assert!(t.elapsed() < Duration::from_secs(1), "{no}: {:?}", t.elapsed());
        }
    }

    /// The hand-over carries the starting player's build, which is how the player it asks tells
    /// its own build from another.
    #[test]
    fn the_hand_over_carries_the_starting_players_build() {
        let name = unique_name();
        let (n, its) = inbox();
        let (wake, woken) = mpsc::channel::<()>();
        its.set_waker(Arc::new(move || {
            let _ = wake.send(());
        }));
        let asked = std::thread::spawn(move || {
            while woken.recv_timeout(Duration::from_secs(5)).is_ok() {
                while let Some(u) = its.try_recv() {
                    if let Update::HandOver { claim, build, reply } = u {
                        assert!(claim.take());
                        let _ = reply.send(ControlResponse::Error { message: SAME_BUILD.into() });
                        return build;
                    }
                }
            }
            None
        });
        let _serving = serve_on(&name, n).unwrap();
        let (n, _starting) = inbox();
        assert!(matches!(start_player_with(&name, &n, "0.2.2+1-2", Duration::ZERO), PlayerStart::SameBuild));
        assert_eq!(asked.join().unwrap().as_deref(), Some("0.2.2+1-2"));
    }

    /// A player that handed over but never lets the pipe go: the starting player cannot serve it,
    /// and says so in its own words. It waits for the pipe as long as the slowest exit of a
    /// headless player takes.
    #[test]
    fn a_hand_over_whose_pipe_never_frees_says_so() {
        use crate::engine::{DROP_MARGIN, EXIT_GRACE};
        use crate::media_keys::STOP_WAIT;
        use crate::plugins_dll::QUIT_LIMIT;
        assert!(HAND_OVER_WAIT > QUIT_LIMIT + EXIT_GRACE + DROP_MARGIN + STOP_WAIT, "{HAND_OVER_WAIT:?}");
        let name = unique_name();
        let (n, its) = inbox();
        let _looper = hand_over_loop(its, handed_over());
        let _serving = serve_on(&name, n).unwrap();
        let (n, _starting) = inbox();
        let t = Instant::now();
        let started = start_player_with(&name, &n, "b", Duration::from_millis(300));
        assert!(t.elapsed() >= Duration::from_millis(300), "{:?}", t.elapsed());
        assert!(matches!(&started, PlayerStart::Failed(why) if why == TOOK_OVER_WITHOUT_PIPE), "{started:?}");
    }

    /// The in-process window sees a start as it always saw a take-over: why remote control is off,
    /// what was handed over, and the pipe when it serves it.
    #[test]
    fn the_window_sees_how_the_start_went() {
        let off = |start: PlayerStart| TakeOver::from(start).off;
        assert_eq!(off(PlayerStart::SameBuild).as_deref(), Some(COULD_NOT_HAND_OVER));
        assert_eq!(off(PlayerStart::OlderWindow).as_deref(), Some(COULD_NOT_HAND_OVER));
        assert_eq!(off(PlayerStart::Failed("why".into())).as_deref(), Some("why"));
        let (n, _starting) = inbox();
        let took = TakeOver::from(start_player_with(&unique_name(), &n, "b", Duration::ZERO));
        assert_eq!(took.off, None);
        assert!(took.handed.is_none());
        took.serving.unwrap().stop();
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
