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
//! exits, and once it has let the pipe go (it is waited for by its process, asleep until it ends),
//! the starting player serves it itself. A player of the
//! same build says so ([`SAME_BUILD`]) and keeps the pipe, as does a player with a window of its
//! own ([`HAS_A_WINDOW`]). The headless player's answer is flushed to the starting player before
//! the player goes: the server tells its loop with [`Update::HandOverSent`].
//!
//! A new build takes over like a prepared song ([`start_player_prepared`]). Before it asks, it
//! looks at what the player it takes over from plays, and the song after it ([`peek`]), and when a
//! song plays and that player will hand over, warms its own engine and prepares that song at the
//! place it plays at there ([`prepare_song`](crate::engine::prepare_song)), and the next one from
//! its start (prepared, not built: the Play that follows must not wait behind a second pipeline),
//! while the other player plays on. The answer to its hand-over then gives the exact
//! place, a little further on, and the song starts from it in an engine that has the song built
//! there and downloaded past it. It starts at once, as the answer arrives, and not once the other
//! player has let the pipe go and this one has started: that player's engine is muted the moment it
//! answers, so the silence is as short as starting a prepared song ([`HandedOver::started`]). A
//! player that would refuse (the same build, or a window of its own) is not prepared for: its
//! refusal comes as fast as it ever did.
//!
//! An `Attach` that the player answers `Ok` turns its connection into a window's screen, when the
//! pipe is served with a [`WindowLink`] ([`serve_player_on`]): the connection's thread attaches the
//! link, tells the loop ([`Update::WindowAttached`]) and then reads the window's input, one JSON
//! [`WindowInput`] per line, passing each on ([`Update::WindowInput`]) until the connection ends
//! ([`Update::WindowGone`]). The frames go the other way, written by the link's writer thread, while
//! this thread waits for input: a synchronous pipe handle would serialize the two and hold every
//! frame up until the next key, so the pipe's instances are opened for overlapped I/O (`Pipe`).
//! (Only a test's stand-in is served without a link: it answers an `Attach` with [`NO_SCREEN`] at
//! once.)
//!
//! A hand-over goes to the loop as [`Update::HandOver`], with a [`HandOverClaim`]: the loop
//! carries it out only if it comes to it while the server still waits for the answer. One the
//! server gave up on (the loop was busy for [`REPLY_TIMEOUT`]) is dropped, and the player plays
//! on and keeps the pipe, as the asker was told.

use crate::engine::{prepare_song, EngineLink};
use crate::inbox::{Notifier, Update};
use crate::output::Output;
use crate::screen::WindowLink;
use prestissimo_protocol::control::{ControlRequest, ControlResponse, SongInfo};
use prestissimo_protocol::window::WindowInput;
use prestissimo_protocol::{Command, Event};
use anyhow::{anyhow, Context, Result};
use std::ffi::c_void;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, GENERIC_ALL, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Security::{
    AddAccessAllowedAce, GetLengthSid, GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor, SetSecurityDescriptorDacl,
    TokenUser, ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenEventW, OpenProcess, OpenProcessToken, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};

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
/// The longest line a window sends: a key or a size is far shorter. A longer one ends the window's
/// connection.
const MAX_INPUT_LINE: usize = 4096;
/// What a player served with no screen answers an `Attach`: it has nowhere to draw one.
pub const NO_SCREEN: &str = "This player cannot show a window.";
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
/// How long [`peek`] takes in all, connecting to the pipe and the answer to its question. A player's
/// loop answers in a few milliseconds; one that takes longer is too busy to be worth waiting for,
/// and the start goes on without preparing a song.
pub const PEEK_WAIT: Duration = Duration::from_secs(1);
/// The longest answer to a peek that is read: a song's names are far shorter.
const PEEK_LINE: u64 = 1 << 20;
/// How long a new build waits for its engine to prepare the song the player it takes over from
/// plays, before it asks to take over. A slow or failed preparation costs at most this and never
/// stops the take-over: the song then starts as it would have without it.
pub const PREPARE_WAIT: Duration = Duration::from_secs(3);
/// How long a starting player waits for the answer to its [`ControlRequest::HandOver`]. The
/// player's server answers within [`REPLY_TIMEOUT`] of the request, or a moment after when its
/// loop took the hand-over on just then. This outlasts that and the connecting, with time to
/// spare, so a starting player never gives up on an answer still on its way.
const HAND_OVER_ANSWER: Duration = CONNECT_WAIT.saturating_add(REPLY_TIMEOUT).saturating_add(Duration::from_secs(3));
/// The longest answer to a hand-over a starting player reads: a queue of 50,000 songs with long
/// names fits.
const HAND_OVER_LINE: u64 = 64 << 20;
/// What a starting player says (in `headless.log`) when another player has the pipe and did not
/// hand it over.
pub const COULD_NOT_HAND_OVER: &str = "Another Prestissimo is running and could not hand over, so plugins are off.";
/// What a starting player says (in `headless.log`) when a headless player handed over its music but
/// its pipe never freed.
pub const TOOK_OVER_WITHOUT_PIPE: &str = "Took over from the other Prestissimo, but it kept remote control, so plugins are off.";
/// What a player with a window of its own (a release from before the window became a view of the
/// player) answers a hand-over, whoever asks, and what a headless player answers one that comes
/// with no build (a window from before builds). These are the exact words such a window
/// classifies as a refusal, so they never change.
pub const HAS_A_WINDOW: &str = "This Prestissimo has a window of its own, so it keeps remote control and its plugins.";
/// What a headless player answers a hand-over from a player of its own build: that build is
/// already running, so the asker has nothing to take over.
pub const SAME_BUILD: &str = "This build of Prestissimo is already running.";
/// The exit codes of a player that started and found its own build serving the pipe, or a window
/// of its own (an older one: it refuses to hand over) holding it. They are with the words for the
/// other ways a player ends ([`prestissimo_protocol::failure`]), which whoever starts a player
/// reads them with.
pub use prestissimo_protocol::failure::{EXIT_OLDER_WINDOW, EXIT_SAME_BUILD};
/// What a headless player that handed over answers a request that comes after.
pub const HANDING_OVER: &str = "Another build of Prestissimo is taking over from this player: ask again in a moment.";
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

/// The other player said no to a hand-over, and keeps the pipe: it has a window of its own (a
/// release from before the window became a view of the player), it is of the same build, another
/// player is taking over from it, or its loop did not come to the request in time.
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

/// Starts serving remote control on the pipe `name` for this player: a window that attaches is
/// shown the screen drawn into `link`. Fails at once when another player already serves the pipe,
/// with [`Taken`]. A player takes the pipe on [`prestissimo_protocol::control::pipe_name`] only
/// through [`start_player`], which asks a player of another build to hand over first (tests use
/// names of their own).
pub fn serve_player_on(name: &str, notifier: Notifier, link: WindowLink) -> Result<Serving> {
    serve_with(name, notifier, REPLY_TIMEOUT, Some(link))
}

fn serve_with(name: &str, notifier: Notifier, timeout: Duration, link: Option<WindowLink>) -> Result<Serving> {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // The first instance claims the name: when it is taken, another player is running.
    let first = create_instance(&wide, true).map_err(|e| match e.raw_os_error() {
        // ERROR_ACCESS_DENIED or ERROR_PIPE_BUSY: the pipe already exists.
        Some(5) | Some(231) => anyhow::Error::new(Taken(name.to_owned())),
        _ => anyhow::Error::new(e).context(format!("creating the remote-control pipe {name}")),
    })?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    let event = new_event().context("creating the remote-control pipe's event")?;
    let listener = std::thread::Builder::new()
        .name("control".into())
        .spawn(move || listen(wide, first, event, notifier, timeout, link, &stopped))
        .context("starting the remote-control thread")?;
    Ok(Serving { name: name.to_owned(), stop, listener: Some(listener) })
}

/// The pipe opened as a client, at the identification level only (as prestissimo-mcp opens it):
/// the name is predictable, so another account could serve it first. `flags` are the file flags
/// to add (`FILE_FLAG_OVERLAPPED`, for a connection that reads and writes at once).
fn open_pipe(name: &str, flags: u32) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    /// `SECURITY_IDENTIFICATION` (std adds `SECURITY_SQOS_PRESENT`).
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
    std::fs::OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION).custom_flags(flags).open(name)
}

/// The pipe opened for one request and its answer (see [`open_pipe`]).
fn open_client(name: &str) -> io::Result<File> {
    open_pipe(name, 0)
}

/// The pipe opened as a window's connection: for overlapped I/O, so that reading the player's
/// frames and writing the window's keys never wait on each other (see [`Pipe`]). It waits while
/// every instance is busy (see [`open_when_free`]). The error of a pipe nobody serves is
/// `NotFound`.
pub(crate) fn open_screen(name: &str) -> io::Result<Pipe> {
    Pipe::new(OwnedHandle::from(open_when_free(name, FILE_FLAG_OVERLAPPED.0)?))
}

/// [`open_pipe`] with `flags`, waiting while every instance of the pipe is busy (the server opens
/// the next one right after each connection): at most [`CONNECT_WAIT`] in all, asleep in the system
/// until an instance is listening, then it tries again. A window and a starting player ask for the
/// pipe this way. A pipe nobody serves is `NotFound` at once.
fn open_when_free(name: &str, flags: u32) -> io::Result<File> {
    open_when_free_for(name, flags, CONNECT_WAIT)
}

/// [`open_when_free`], waiting at most `wait` (a look at a player, which is given less).
fn open_when_free_for(name: &str, flags: u32, wait: Duration) -> io::Result<File> {
    let deadline = Instant::now() + wait;
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    loop {
        let busy = match open_pipe(name, flags) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => e,
            done => return done,
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(busy);
        }
        // Rounded up, and never 0 (which asks for the pipe's own default) or `u32::MAX` (for ever).
        let millis = left.as_nanos().div_ceil(1_000_000).clamp(1, u128::from(u32::MAX - 1)) as u32;
        // SAFETY: `wide` is NUL-terminated and outlives the call, which only waits.
        if !unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), millis) }.as_bool() {
            // The time ran out, or the pipe went: what the last try finds is the answer.
            return open_pipe(name, flags);
        }
    }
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
    /// The player that handed over wrote its queue to its file, with all it keeps (the station,
    /// the shuffle order, repeat and the Autoplay songs that `songs` leaves out), before it
    /// answered: the player that took over leaves that file as it is until its own queue changes
    /// (see [`crate::app::App::take_handed_over`]). False from a player that keeps none.
    pub queue_kept: bool,
    /// The song was sent to the engine to play already, at the place and at the volume that was
    /// handed over, the moment the answer came (see [`start_player_prepared`]): the player that took
    /// over takes it in without sending the Play again. False in every answer as it comes off the
    /// wire.
    pub started: bool,
}

/// Asks the player serving `name` to hand over to a player of build `build` (see
/// [`ControlRequest::HandOver`]): one line sent, one read. `Ok(None)` when the player did not know
/// the request (an older one). The error [`Refused`] when it said no and keeps the pipe (it has a
/// window of its own, it is of the same build, another player is taking over from it, or it was
/// too busy to come to the request). Another error when it is shutting down, did not answer
/// within a few seconds, or could not be reached or read.
pub fn hand_over(name: &str, build: &str) -> Result<Option<HandedOver>> {
    hand_over_watching(name, build).0
}

/// [`hand_over`], with the player's process too (when it could be opened, and is not this process:
/// a stand-in in a test), for a starting player to wait on until it has exited.
fn hand_over_watching(name: &str, build: &str) -> (Result<Option<HandedOver>>, Option<PlayerProcess>) {
    let (name, build) = (name.to_owned(), build.to_owned());
    match ask_within("hand-over", HAND_OVER_ANSWER, move || Ok(ask_hand_over(&name, &build))) {
        Ok(asked) => asked,
        // No word within the time: nothing is known of the player's process either.
        Err(e) => (Err(e), None),
    }
}

/// The process of the player that serves a pipe: what a starting player sleeps on until the player
/// that handed over has exited and let the pipe go, and what a window reads the exit code of when the
/// player it was attached to ends with no goodbye.
pub(crate) struct PlayerProcess(OwnedHandle);

impl PlayerProcess {
    /// The process on the far end of `pipe`, opened to wait for its end. None when it is this
    /// process (a stand-in player in a test shares it, and would never end), or when it cannot be
    /// opened: the starting player then asks for the pipe again until it is free.
    fn serving(pipe: &File) -> Option<PlayerProcess> {
        PlayerProcess::at(HANDLE(pipe.as_raw_handle()))
    }

    /// The process on the far end of the pipe `pipe` is the client end of, opened to wait for its
    /// end and to read its exit code (see [`PlayerProcess::serving`]).
    fn at(pipe: HANDLE) -> Option<PlayerProcess> {
        let mut id = 0u32;
        // SAFETY: a valid pipe handle, which this call only reads from, and an out pointer to a local.
        unsafe { GetNamedPipeServerProcessId(pipe, &mut id) }.ok()?;
        if id == std::process::id() {
            return None;
        }
        // SAFETY: plain call; the handle it returns is ours from here on.
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, id) }.ok()?;
        // SAFETY: a valid handle we own.
        Some(PlayerProcess(unsafe { OwnedHandle::from_raw_handle(process.0) }))
    }

    /// An open process to read the exit code of (a test's stand-in for a player that ended).
    #[cfg(test)]
    pub(crate) fn of(process: OwnedHandle) -> PlayerProcess {
        PlayerProcess(process)
    }

    /// How the process ended, if it has within `wait`: the exit code Windows gave it (see
    /// [`prestissimo_protocol::spawn::exit_code`]). Asleep until it ends or the time is up.
    pub(crate) fn exit_code(&mut self, wait: Duration) -> Option<u32> {
        prestissimo_protocol::spawn::exit_code(&mut self.0, wait)
    }

    /// Sleeps until the process has exited, at most until `deadline`. True when it has. Never short
    /// of the time: a wait the system's clock ended a tick early waits out the rest.
    fn wait_until_exit(&self, deadline: Instant) -> bool {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            // Rounded up, and short of INFINITE (`u32::MAX`).
            let millis = left.as_nanos().div_ceil(1_000_000).min(u128::from(u32::MAX - 1)) as u32;
            // SAFETY: a handle that lives as long as `self`; the call only waits.
            let woke = unsafe { WaitForSingleObject(HANDLE(self.0.as_raw_handle()), millis) };
            if woke == WAIT_OBJECT_0 {
                return true;
            }
            if woke != WAIT_TIMEOUT || Instant::now() >= deadline {
                return false;
            }
        }
    }
}

/// Runs `ask` on a thread of its own and gives it `wait` to finish: a player that never answers holds
/// that thread, not the caller.
fn ask_within<T: Send + 'static>(thread: &str, wait: Duration, ask: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().name(thread.into()).spawn(move || {
        let _ = tx.send(ask());
    })?;
    rx.recv_timeout(wait).unwrap_or_else(|_| Err(anyhow!("the other player did not answer")))
}

/// One request sent down `pipe` to the player, and its one-line answer, at most `limit` bytes.
fn exchange(pipe: &File, request: &ControlRequest, limit: u64) -> Result<ControlResponse> {
    let mut line = serde_json::to_string(request)?;
    line.push('\n');
    (&*pipe).write_all(line.as_bytes()).context("asking the other player")?;
    let mut answer = Vec::new();
    BufReader::new(pipe).take(limit).read_until(b'\n', &mut answer).context("reading the other player's answer")?;
    if answer.last() != Some(&b'\n') {
        return Err(anyhow!("the other player's answer was cut short"));
    }
    let text = std::str::from_utf8(&answer).context("the other player's answer")?;
    prestissimo_protocol::decode::<ControlResponse>(text).context("the other player's answer")
}

fn ask_hand_over(name: &str, build: &str) -> (Result<Option<HandedOver>>, Option<PlayerProcess>) {
    let pipe = match open_when_free(name, 0).context("connecting to the other player") {
        Ok(pipe) => pipe,
        Err(e) => return (Err(e), None),
    };
    // Found before the answer: the answer may be the last thing this player does.
    let process = PlayerProcess::serving(&pipe);
    let answer = exchange(&pipe, &ControlRequest::HandOver { build: Some(build.to_owned()) }, HAND_OVER_LINE).and_then(|response| match response {
        ControlResponse::HandedOver { songs, current, position, playing, volume, plugin, queue_kept } => Ok(Some(HandedOver { songs, current, position, playing, volume, plugin, queue_kept, started: false })),
        // An older player's server could not read the request (see `answer`).
        ControlResponse::Error { message } if message.starts_with("malformed request") => Ok(None),
        ControlResponse::Error { message } if [HAS_A_WINDOW, SAME_BUILD, HANDING_OVER, NOT_HANDED_OVER].contains(&message.as_str()) => Err(Refused(message).into()),
        ControlResponse::Error { message } => Err(anyhow!(message)),
        other => Err(anyhow!("the other player answered {other:?}")),
    });
    (answer, process)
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
    /// A player with a window of its own holds the pipe and refuses to hand over: a window from
    /// before the window became a view of the player. It cannot pair with this player.
    OlderWindow,
    /// Remote control is off in this player, with the sentence that says why (for its status
    /// line, or for `headless.log`).
    Failed(String),
}

/// A player's start: it serves remote control on `name` (see
/// [`prestissimo_protocol::control::pipe_name`]), taking over from a headless player of another
/// build that has it. A window that attaches is shown the screen drawn into `link`. See
/// [`start_player_with`].
pub fn start_player(name: &str, notifier: &Notifier, build: &str, link: WindowLink) -> PlayerStart {
    start_player_with(name, notifier, build, link, HAND_OVER_WAIT)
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
fn start_player_with(name: &str, notifier: &Notifier, build: &str, link: WindowLink, wait: Duration) -> PlayerStart {
    start_player_hooked(name, notifier, build, link, wait, |_| {})
}

/// [`start_player_with`], calling `on_handed` with what the other player handed over, the moment it
/// arrives: before this player waits for the pipe to be let go, so what it does there (starting the
/// song on, see [`start_player_prepared`]) is not held up by the other player's exit.
fn start_player_hooked(name: &str, notifier: &Notifier, build: &str, link: WindowLink, wait: Duration, on_handed: impl FnOnce(&mut HandedOver)) -> PlayerStart {
    match serve_player_on(name, notifier.clone(), link.clone()) {
        Ok(serving) => return PlayerStart::Serving { serving, handed: None },
        Err(e) if e.is::<Taken>() => {}
        Err(e) => return PlayerStart::Failed(format!("Remote control is off: {e:#}. Plugins are off here too.")),
    }
    // Serves the pipe as soon as it is free, within `wait`: a bounded wait, once, at start. It
    // sleeps until the other player's process has exited, when it can be waited on, and then asks
    // for the pipe: the name may go a moment after the process. A player that cannot be waited on
    // (it shares this process, as a stand-in in a test does) is asked for the pipe every 10 ms. With
    // no wait, it is one more try.
    let serve_within = |wait: Duration, process: Option<&PlayerProcess>| {
        let deadline = Instant::now() + wait;
        let exited = process.is_some_and(|p| p.wait_until_exit(deadline));
        let pause = Duration::from_millis(if exited { 1 } else { 10 });
        loop {
            match serve_player_on(name, notifier.clone(), link.clone()) {
                Ok(serving) => return Some(serving),
                Err(e) if e.is::<Taken>() && Instant::now() < deadline => std::thread::sleep(pause),
                Err(_) => return None,
            }
        }
    };
    let (answer, process) = hand_over_watching(name, build);
    let (handed, wait) = match answer {
        Ok(Some(mut handed)) => {
            on_handed(&mut handed);
            (Some(handed), wait)
        }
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
    match (serve_within(wait, process.as_ref()), handed) {
        (Some(serving), handed) => PlayerStart::Serving { serving, handed },
        (None, Some(_)) => PlayerStart::Failed(TOOK_OVER_WITHOUT_PIPE.into()),
        (None, None) => PlayerStart::Failed(COULD_NOT_HAND_OVER.into()),
    }
}

/// Whether a player of build `own` hands over to a player of build `asker`: only to one of another
/// build. An asker with no build is no player of this kind (a window from before builds), and
/// refused; a player that has none (a stand-in in the tests) hands over to any asker that has.
/// The one rule: the player's answer to a hand-over ([`crate::app::App`]) and a look at it
/// ([`peek`]) both follow it.
pub fn hands_over_to(own: Option<&str>, asker: Option<&str>) -> bool {
    asker.is_some() && own != asker
}

/// What a look at a player that plays ([`peek`]) found.
#[derive(Clone, Debug, PartialEq)]
pub struct Peeked {
    /// The song that plays there.
    pub song: SongInfo,
    /// The place in it, in seconds.
    pub place: f64,
    /// The song after it in the queue, when there is one: the one that plays if this one ends
    /// before the hand-over comes.
    pub next: Option<SongInfo>,
}

/// What the player serving `name` plays, when it plays a song and will hand over to a player of
/// `build`: the song and the place in it, in seconds, and the song after it. None when nobody
/// serves the pipe (a first start asks nothing and starts no thread), when the player plays
/// nothing (it is paused, loading or stopped), when it would refuse the hand-over (it is of the same
/// build, or does not say its build: one from before this look, or a window of its own), or when it
/// does not answer or cannot be read. The whole look, connecting included, takes at most
/// [`PEEK_WAIT`]. A look and nothing more: it changes nothing there.
pub fn peek(name: &str, build: &str) -> Option<Peeked> {
    let deadline = Instant::now() + PEEK_WAIT;
    let pipe = open_when_free_for(name, 0, PEEK_WAIT).ok()?;
    let left = deadline.saturating_duration_since(Instant::now());
    let build = build.to_owned();
    ask_within("peek", left, move || {
        let ControlResponse::NowPlaying { now: Some(now), build: Some(theirs) } = exchange(&pipe, &ControlRequest::NowPlaying, PEEK_LINE)? else { return Ok(None) };
        if now.state != "playing" || !hands_over_to(Some(&theirs), Some(&build)) {
            return Ok(None);
        }
        // The song after it, from the queue. One that is not asked for, or that cannot be read, is
        // no next song; and a queue that has moved on to another song since is not this song's.
        let next = match exchange(&pipe, &ControlRequest::Queue { limit: 2 }, PEEK_LINE) {
            Ok(ControlResponse::Queue { songs, .. }) if songs.first().is_some_and(|first| first.catalog_id == now.song.catalog_id) => songs.into_iter().nth(1),
            _ => None,
        };
        Ok(Some(Peeked { song: now.song, place: now.position, next }))
    })
    .ok()
    .flatten()
}

/// A player's start as a new build takes over from a player that plays: [`peek`] at what plays
/// there, prepare that song in `engine` at the place it plays at ([`crate::engine::prepare_song`],
/// for at most [`PREPARE_WAIT`], the other player playing on meanwhile, so nothing is heard to
/// stop), and only then [`start_player`], whose hand-over answer carries the exact place. The events
/// the engine said come back with it, for the app that takes `engine` over to hear.
///
/// The song after it is prepared too, from its start, so a song that ends before the answer comes
/// does not leave the take-over with nothing prepared. It is only prepared, never built before the
/// Play: the engine builds on the thread that reads the Play, which would wait behind that build.
///
/// The song is prepared on the audio output chosen in Settings, read from the state file `state`
/// only then: `engine` is told it first, and keeps it ([`crate::engine::EngineLink::has_output`]), so
/// the app that reads Settings later has nothing to tell it.
///
/// The moment the answer comes, the song it names is sent to `engine` to play on, when it is one of
/// those prepared and was playing, with the volume it was playing at: [`HandedOver::started`] says
/// so. The other player muted its engine as it answered, so this does not wait for it to exit and
/// let the pipe go, nor for this player to start up and load its plugins. The engine's events for
/// it wait in the link until the app that takes it over has the song in its queue (see
/// [`crate::app::App::hold_engine_events_for_started_play`]).
///
/// Nothing is prepared when nothing plays there, when what plays has no catalogue id (a plugin's
/// book) or is a station (radio is prepared by its Play only), when no player serves the pipe, or
/// when the player there would refuse to hand over (see [`peek`]): a refusal comes as fast as it did
/// before, and no engine starts for it.
pub fn start_player_prepared<E: EngineLink + ?Sized>(name: &str, notifier: &Notifier, build: &str, link: WindowLink, engine: &mut E, state: &Path) -> (PlayerStart, Vec<Event>) {
    // A song the engine can prepare: it has a catalogue id, and is no station.
    let usable = |song: &SongInfo| song.catalog_id.clone().filter(|id| !id.trim().is_empty() && !prestissimo_apple::radio::is_radio_id(id));
    let playing = peek(name, build).and_then(|peeked| Some((usable(&peeked.song)?, peeked.place, peeked.next.as_ref().and_then(usable))));
    // The engine builds the song at the place it plays at there, so the Play at the exact place the
    // answer gives (a little later, as the other player plays on meanwhile) is a short move on, whether
    // the place is the first minute of the song or the last. It builds it on the output the app plays
    // on, as the app reads it from Settings ([`crate::output::Output::new`]).
    let heard = playing
        .as_ref()
        .map(|(id, place, next)| {
            let output = Output::new(crate::state::load_output(state));
            prepare_song(engine, id, next.as_deref(), Some(*place).filter(|p| p.is_finite() && *p > 0.0), output.device(), PREPARE_WAIT)
        })
        .unwrap_or_default();
    let prepared: Vec<String> = playing.iter().flat_map(|(id, _, next)| std::iter::once(id.clone()).chain(next.clone())).collect();
    let started = start_player_hooked(name, notifier, build, link, HAND_OVER_WAIT, |handed| play_prepared(engine, &prepared, handed));
    (started, heard)
}

/// Sends `engine` the song `handed` names to play on, at the volume and place it was handed over
/// at, when it was playing and is one of the `prepared` songs (see [`start_player_prepared`]); then
/// [`HandedOver::started`] is true. It is not for a plugin's playing, which plays on in its own
/// way, nor for a paused song, which waits where it was. The volume goes first, so the song starts
/// at the volume it was heard at.
fn play_prepared<E: EngineLink + ?Sized>(engine: &mut E, prepared: &[String], handed: &mut HandedOver) {
    if !handed.playing || handed.plugin.is_some() || handed.volume > 100 {
        return;
    }
    let song = handed.current.and_then(|i| handed.songs.get(i)).and_then(|song| song.catalog_id.clone());
    let Some(catalog_id) = song.filter(|id| prepared.contains(id)) else { return };
    let position = Some(handed.position).filter(|p| p.is_finite() && *p > 0.0);
    handed.started = engine.send(Command::SetVolume { volume: f64::from(handed.volume) / 100.0 }).is_ok() && engine.send(Command::Play { catalog_id, position }).is_ok();
}

/// What a window starts a player with, after the program's own name: `--headless`, `--ready <the
/// event the window waits on>` and, when the window opens in a plugin's mode (`prestissimo <plugin
/// id>`), `--open <that id>`. A player reads them back with [`PlayerFlags::parse`].
pub fn player_args(ready_event: &str, open: Option<&str>) -> Vec<String> {
    let mut args = vec!["--headless".to_owned(), "--ready".to_owned(), ready_event.to_owned()];
    if let Some(id) = open {
        args.extend(["--open".to_owned(), id.to_owned()]);
    }
    args
}

/// The flag of a player started when the person signs in to Windows, with claude.ai connected
/// (`prestissimo-start`, from the Run value `prestissimo connect claude-web` sets).
pub const AT_SIGN_IN: &str = "--at-sign-in";

/// What a window told a player on its command line (see [`player_args`]), or that it was started at
/// sign-in ([`AT_SIGN_IN`]). A player started by hand, or for an AI client, has none of these.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlayerFlags {
    /// The named event to set once the pipe is served ([`signal_ready`]).
    pub ready: Option<String>,
    /// The plugin whose mode the window opens in: a start straight into it asks nothing of Apple
    /// Music (no sign-in, no library sync) until Apple Music's mode comes on screen.
    pub open: Option<String>,
    /// Started at sign-in, for claude.ai: nobody asked for music yet, so the player starts quietly.
    /// It opens no Apple sign-in window until something plays or a window shows Apple Music's mode.
    /// It warms the engine after its first frame as any player does (with Settings' warm-up on), so
    /// the first Play after sign-in is warm too. Its library syncs at launch and by the clock as any
    /// player's does, with the saved sign-in: claude.ai's library tools read it.
    pub at_sign_in: bool,
}

impl PlayerFlags {
    /// The flags in `args`, the program's arguments after its own name. A flag with nothing after it
    /// is no flag.
    pub fn parse(args: &[String]) -> PlayerFlags {
        let value = |flag: &str| args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone());
        PlayerFlags { ready: value("--ready"), open: value("--open"), at_sign_in: args.iter().any(|a| a == AT_SIGN_IN) }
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

/// A new instance of the pipe, waiting for its client. It is opened for overlapped I/O (see
/// [`Pipe`]).
fn create_instance(wide_name: &[u16], first: bool) -> io::Result<OwnedHandle> {
    let mut open = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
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

/// The Win32 error code in `e`.
fn win32(e: &windows::core::Error) -> u32 {
    let code = e.code().0 as u32;
    // An error from a Win32 call arrives as an HRESULT with the Win32 facility.
    if code >> 16 == 0x8007 {
        code & 0xFFFF
    } else {
        code
    }
}

fn io_error(e: &windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(win32(e) as i32)
}

/// A manual-reset event, not set: what an overlapped call on a pipe waits on.
fn new_event() -> io::Result<OwnedHandle> {
    // SAFETY: plain call; the handle it returns is ours from here on.
    let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(|e| io_error(&e))?;
    // SAFETY: a valid handle we own.
    Ok(unsafe { OwnedHandle::from_raw_handle(event.0) })
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A pipe instance opened for overlapped I/O, read and written through `&Pipe` as a `File` is.
///
/// A handle opened for synchronous I/O serializes its calls: while one thread waits in a read, a
/// write on the same handle (or a clone of it) waits too. A window's connection needs both at
/// once, the player's frames going out while its thread waits for the window's next key, so the
/// instances are overlapped and each call waits on an event of its own. One read and one write may
/// run at the same time; two of the same kind take turns.
pub(crate) struct Pipe {
    handle: OwnedHandle,
    reading: Mutex<OwnedHandle>,
    writing: Mutex<OwnedHandle>,
}

impl Pipe {
    /// Takes `handle`, which must be open for overlapped I/O.
    pub(crate) fn new(handle: OwnedHandle) -> io::Result<Pipe> {
        Ok(Pipe { handle, reading: Mutex::new(new_event()?), writing: Mutex::new(new_event()?) })
    }

    fn raw(&self) -> HANDLE {
        HANDLE(self.handle.as_raw_handle())
    }

    /// The process that serves the other end, kept to read its exit code if it ends with no word
    /// (see [`PlayerProcess`]). None when it is this process or cannot be opened.
    pub(crate) fn player(&self) -> Option<PlayerProcess> {
        PlayerProcess::at(self.raw())
    }

    /// Starts a call with `start`, which is given the call's `OVERLAPPED`, and waits for it to
    /// finish. Returns the bytes it moved.
    fn complete(&self, event: &OwnedHandle, start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>) -> io::Result<usize> {
        let mut overlapped = OVERLAPPED { hEvent: HANDLE(event.as_raw_handle()), ..OVERLAPPED::default() };
        match start(&mut overlapped) {
            Ok(()) => {}
            Err(e) if win32(&e) == ERROR_IO_PENDING.0 => {}
            Err(e) => return Err(io_error(&e)),
        }
        let mut moved = 0u32;
        // SAFETY: `overlapped` is the one the call was started with, and it lives until this
        // returns. Waiting, it returns only once the call has finished, so nothing refers to
        // `overlapped` or the caller's buffer afterwards.
        unsafe { GetOverlappedResult(self.raw(), &overlapped, &mut moved, true) }.map_err(|e| io_error(&e))?;
        Ok(moved as usize)
    }

    /// Waits until the other end has read everything written (`FlushFileBuffers`).
    fn wait_until_read(&self) -> io::Result<()> {
        // SAFETY: a valid pipe handle.
        unsafe { FlushFileBuffers(self.raw()) }.map_err(|e| io_error(&e))
    }
}

impl Read for &Pipe {
    /// The end of the connection, however it came, is `Ok(0)`, as a pipe's end is for `File`.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(u32::MAX as usize);
        let event = lock(&self.reading);
        // SAFETY: `buf` is valid for `len` bytes until `complete` returns, which waits for the call.
        let read = self.complete(&event, |overlapped| unsafe { ReadFile(self.raw(), Some(&mut buf[..len]), None, Some(overlapped)) });
        match read {
            Err(e) if e.raw_os_error().is_some_and(|code| code == ERROR_BROKEN_PIPE.0 as i32 || code == ERROR_HANDLE_EOF.0 as i32) => Ok(0),
            other => other,
        }
    }
}

impl Write for &Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(u32::MAX as usize);
        let event = lock(&self.writing);
        // SAFETY: `buf` is valid for `len` bytes until `complete` returns, which waits for the call.
        self.complete(&event, |overlapped| unsafe { WriteFile(self.raw(), Some(&buf[..len]), None, Some(overlapped)) })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A window's connection as the link's writer thread writes to it.
struct PipeWriter(Arc<Pipe>);

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self.0).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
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

/// Waits until a client connects to `instance`, on `event`.
/// Returns whether a client connected (it may have left already, which is not an error), and
/// whether something unexpected happened.
fn wait_for_client(instance: &OwnedHandle, event: &OwnedHandle) -> (bool, bool) {
    let handle = HANDLE(instance.as_raw_handle());
    let mut overlapped = OVERLAPPED { hEvent: HANDLE(event.as_raw_handle()), ..OVERLAPPED::default() };
    // SAFETY: a valid pipe handle, opened for overlapped I/O, and an `OVERLAPPED` that lives until
    // this returns; when the call is pending, it is waited for below.
    let started = unsafe { ConnectNamedPipe(handle, Some(&mut overlapped)) };
    let outcome = match started {
        Ok(()) => Ok(()),
        Err(e) if win32(&e) == ERROR_IO_PENDING.0 => {
            let mut moved = 0u32;
            // SAFETY: the same handle and `OVERLAPPED`; waiting, it returns once the call finished.
            unsafe { GetOverlappedResult(handle, &overlapped, &mut moved, true) }.map_err(|e| win32(&e))
        }
        Err(e) => Err(win32(&e)),
    };
    match outcome {
        Ok(()) => (true, false),
        // The client connected between CreateNamedPipe and ConnectNamedPipe.
        Err(code) if code == ERROR_PIPE_CONNECTED.0 => (true, false),
        // The client connected and already left.
        Err(code) if code == ERROR_NO_DATA.0 => (false, false),
        Err(_) => (false, true),
    }
}

/// Waits for a client on one instance, hands it to a thread of its own, and opens the next
/// instance; until the process ends, or until [`Serving::stop`] sets `stop` (which then wakes
/// it with a connection of its own). `event` is what it waits on.
fn listen(wide_name: Vec<u16>, mut instance: OwnedHandle, event: OwnedHandle, notifier: Notifier, timeout: Duration, link: Option<WindowLink>, stop: &AtomicBool) {
    loop {
        let (connected, unexpected) = wait_for_client(&instance, &event);
        if stop.load(Ordering::Acquire) {
            // The last client (perhaps the wake-up itself) is served like any other, and no next
            // instance is opened.
            if connected {
                serve_on_thread(instance, &notifier, timeout, &link);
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
            serve_on_thread(current, &notifier, timeout, &link);
        }
        // Otherwise `current` is dropped here, closing that instance.
    }
}

/// Serves a connected instance on a thread of its own. If the thread cannot start, the instance
/// is dropped and the client sees the pipe close.
fn serve_on_thread(instance: OwnedHandle, notifier: &Notifier, timeout: Duration, link: &Option<WindowLink>) {
    let (n, link) = (notifier.clone(), link.clone());
    let _ = std::thread::Builder::new().name("control-client".into()).spawn(move || {
        if let Ok(pipe) = Pipe::new(instance) {
            serve_client(pipe, &n, timeout, link);
        }
    });
}

/// Answers one client's requests, one line each, until it disconnects, or until the client attaches
/// as a window and the connection becomes its screen ([`serve_screen`]).
fn serve_client(pipe: Pipe, notifier: &Notifier, timeout: Duration, link: Option<WindowLink>) {
    let pipe = Arc::new(pipe);
    let mut reader = BufReader::with_capacity(64 << 10, &*pipe);
    let mut writer = &*pipe;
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
        // What a window asked for, when this connection is to become its screen.
        let mut screen = None;
        let response = if line.len() - ended as usize > MAX_LINE {
            // Too long to be a request: the rest of it is read and dropped, never held.
            if !ended && !skip_line(&mut reader) {
                return;
            }
            ControlResponse::Error { message: format!("request longer than {MAX_LINE} bytes") }
        } else if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        } else {
            match decode_request(&line) {
                Err(response) => response,
                // A player with no screen has nowhere to draw one: its loop is not asked.
                Ok(ControlRequest::Attach { .. }) if link.is_none() => ControlResponse::Error { message: NO_SCREEN.into() },
                Ok(request) => {
                    let attach = match &request {
                        ControlRequest::Attach { width, height, open, session, .. } => Some((*width, *height, open.clone(), *session)),
                        _ => None,
                    };
                    let response = ask(request, notifier, timeout);
                    if response == ControlResponse::Ok {
                        screen = attach;
                    }
                    response
                }
            }
        };
        let handed_over = matches!(response, ControlResponse::HandedOver { .. });
        let mut out = serde_json::to_string(&response).unwrap_or_else(|_| r#"{"kind":"error","message":"unencodable response"}"#.into());
        drop(response);
        out.push('\n');
        let written = writer.write_all(out.as_bytes()).is_ok();
        if handed_over {
            // Flushed: once this returns, the window has read it all (or has gone). The player
            // that handed over may go now.
            let _ = pipe.wait_until_read();
            notifier.send(Update::HandOverSent);
        }
        if !written {
            return;
        }
        if let (Some((width, height, open, session)), Some(link)) = (screen, &link) {
            return serve_screen(&pipe, &mut reader, link, notifier, (width, height), open, session);
        }
    }
}

/// A window that runs in another Windows session than the player is told in `headless.log`, since
/// each session has a clipboard of its own: what the player puts on its own is not what that window's
/// user pastes, so a copy is asked of the window's terminal and the player writes none of its own
/// (see [`crate::clipboard`]).
fn log_other_session(window: Option<u32>) {
    if let (Some(window), Some(player)) = (window, crate::clipboard::session()) {
        if window != player {
            crate::state::log_headless(&format!("a window in Windows session {window} attached to the player in session {player}: each session has its own clipboard, so a copy is asked of the window's terminal and the player writes none of its own"));
        }
    }
}

/// A window's connection after its `Attach` was answered `Ok`: it carries the screen. The link
/// writes the player's frames to it, on a thread of its own; this thread reads what the window
/// sends, one line each, and passes it to the player's loop, until the connection ends. Keys of a
/// window another one has replaced are let go, and so is a line that is no input. A goodbye
/// ([`prestissimo_protocol::window::Bye`]) does not end this thread: it waits in its read, and the
/// connection ends only when the window closes it, which a window does on the goodbye.
fn serve_screen(pipe: &Arc<Pipe>, reader: &mut impl BufRead, link: &WindowLink, notifier: &Notifier, (width, height): (u16, u16), open: Option<String>, session: Option<u32>) {
    let id = link.attach(Box::new(PipeWriter(Arc::clone(pipe))), width, height);
    log_other_session(session);
    notifier.send(Update::WindowAttached { open, session });
    let mut line = Vec::with_capacity(256);
    loop {
        line.clear();
        match (&mut *reader).take(MAX_INPUT_LINE as u64 + 1).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        // A line that is too long, or that the connection ended inside, is the end of it.
        if line.last() != Some(&b'\n') || line.len() > MAX_INPUT_LINE {
            break;
        }
        let Some(input) = std::str::from_utf8(&line).ok().and_then(|text| prestissimo_protocol::decode::<WindowInput>(text).ok()) else { continue };
        if !link.has_screen(id) {
            continue;
        }
        match input {
            WindowInput::Resize { width, height } => {
                // The link has the size before the loop hears of it, and the loop is told the one
                // it will find there.
                link.resize(id, width, height);
                let (width, height) = link.size();
                notifier.send(Update::WindowInput(WindowInput::Resize { width, height }));
            }
            key => notifier.send(Update::WindowInput(key)),
        }
    }
    // Gone, unless another window took the screen first (or the player said goodbye).
    if link.detach(id) {
        notifier.send(Update::WindowGone);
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

/// A request line as the request it is, or the error to answer a line that is not one.
fn decode_request(line: &[u8]) -> std::result::Result<ControlRequest, ControlResponse> {
    match std::str::from_utf8(line) {
        Ok(text) => prestissimo_protocol::decode::<ControlRequest>(text).map_err(|e| ControlResponse::Error { message: format!("malformed request: {e}") }),
        Err(_) => Err(ControlResponse::Error { message: "malformed request: not UTF-8".into() }),
    }
}

/// One request through the player's loop and back, as a request over the pipe goes: the claude.ai
/// relay in the player asks this way, on its own threads, waiting at most [`REPLY_TIMEOUT`] for the
/// answer (the loop never waits on the relay). A loop that has ended, or that stopped taking
/// requests, is told at once ([`SHUTTING_DOWN`]).
pub(crate) fn ask_loop(request: ControlRequest, notifier: &Notifier) -> ControlResponse {
    ask(request, notifier, REPLY_TIMEOUT)
}

/// How long [`ask_player`] gives the player serving the pipe, connecting and answering.
pub const ASK_WAIT: Duration = CONNECT_WAIT.saturating_add(REPLY_TIMEOUT).saturating_add(Duration::from_secs(1));

/// One request to the player that serves `name`, from another process (`prestissimo connect
/// claude-web` asking it to start its relay): its answer, or None when no player serves the pipe.
/// It waits while every instance of the pipe is busy, and at most [`ASK_WAIT`] in all.
pub fn ask_player(name: &str, request: ControlRequest) -> Result<Option<ControlResponse>> {
    let name = name.to_owned();
    ask_within("ask-player", ASK_WAIT, move || {
        let pipe = match open_when_free(&name, 0) {
            Ok(pipe) => pipe,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(anyhow!(e).context("connecting to the player")),
        };
        exchange(&pipe, &request, PEEK_LINE).map(Some)
    })
}

/// One request through the UI loop and back.
fn ask(request: ControlRequest, notifier: &Notifier, timeout: Duration) -> ControlResponse {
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
    use crate::screen::{WindowBackend, WindowLink, OTHER_BUILD};
    use prestissimo_protocol::control::{NowPlaying, SongInfo};
    use prestissimo_protocol::window::{read_output, Bye, Key, KeyCode, KeyKind, WindowInput, WindowOutput};
    use prestissimo_protocol::Command;
    use ratatui::widgets::Paragraph;
    use ratatui::Terminal;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    /// Serves `name` with no screen: an `Attach` is answered [`NO_SCREEN`] without troubling the loop.
    /// No player is served this way, so it is a test's alone.
    fn serve_on(name: &str, notifier: Notifier) -> Result<Serving> {
        serve_with(name, notifier, REPLY_TIMEOUT, None)
    }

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
                build: None,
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
        assert!(matches!(c.ask(&ControlRequest::NowPlaying), ControlResponse::NowPlaying { now: Some(_), .. }));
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

    /// Runs `body` on a thread of its own and fails the test, rather than hanging it, if it has
    /// not finished within `limit`: a screen connection that is stuck is a bug to see, not wait on.
    fn within<T: Send + 'static>(limit: Duration, body: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let _ = tx.send(body());
        });
        match rx.recv_timeout(limit) {
            Ok(done) => {
                thread.join().unwrap();
                done
            }
            Err(RecvTimeoutError::Timeout) => panic!("not done within {limit:?}: the connection is stuck"),
            Err(RecvTimeoutError::Disconnected) => std::panic::resume_unwind(thread.join().unwrap_err()),
        }
    }

    /// Stands in for the UI loop with a screen: answers an `Attach` with `attach` and every other
    /// request with Ok, and hands on what a window sends and the player's other updates.
    fn window_loop(inbox: Inbox, attach: ControlResponse) -> mpsc::Receiver<Update> {
        let (wake_tx, wake_rx) = mpsc::channel::<()>();
        inbox.set_waker(Arc::new(move || {
            let _ = wake_tx.send(());
        }));
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            while wake_rx.recv_timeout(Duration::from_secs(30)).is_ok() {
                while let Some(u) = inbox.try_recv() {
                    match u {
                        Update::Control { request: ControlRequest::Attach { .. }, reply } => {
                            let _ = reply.send(attach.clone());
                        }
                        Update::Control { reply, .. } => {
                            let _ = reply.send(ControlResponse::Ok);
                        }
                        other => {
                            let _ = tx.send(other);
                        }
                    }
                }
            }
        });
        rx
    }

    fn heard(updates: &mpsc::Receiver<Update>) -> Update {
        updates.recv_timeout(Duration::from_secs(10)).expect("the loop heard nothing within 10 s")
    }

    fn key(c: char) -> WindowInput {
        WindowInput::Key(Key { code: KeyCode::Char(c), modifiers: 0, kind: KeyKind::Press, pasted: false })
    }

    fn send(c: &mut Client, input: &WindowInput) {
        let mut line = serde_json::to_string(input).unwrap();
        line.push('\n');
        c.writer.write_all(line.as_bytes()).unwrap();
    }

    fn attach(width: u16, height: u16) -> ControlRequest {
        ControlRequest::Attach { build: "b".into(), width, height, open: None, session: None }
    }

    /// After an `Ok` to an `Attach`, the connection carries the screen: the player's frames come
    /// down it while its thread waits for the window's input (so the pipe's instances are
    /// overlapped: on a synchronous handle that wait would hold every frame up), and the window's
    /// keys and resizes go up it. Closing it is the window gone.
    #[test]
    fn an_attach_turns_the_connection_into_the_screen() {
        within(Duration::from_secs(60), || {
            let name = unique_name();
            let (n, inbox) = inbox();
            let updates = window_loop(inbox, ControlResponse::Ok);
            let link = WindowLink::new();
            serve_with(&name, n, REPLY_TIMEOUT, Some(link.clone())).unwrap();
            let mut c = Client::new(&name);
            let ask = ControlRequest::Attach { build: "b".into(), width: 30, height: 4, open: Some("books".into()), session: Some(5) };
            assert_eq!(c.ask(&ask), ControlResponse::Ok);
            match heard(&updates) {
                Update::WindowAttached { open, session } => {
                    assert_eq!(open.as_deref(), Some("books"));
                    assert_eq!(session, Some(5), "the window's session reaches the loop");
                }
                other => panic!("{other:?}"),
            }
            assert!(link.attached());
            assert_eq!(link.size(), (30, 4));

            // The player draws: the frame reaches a window that has sent nothing. (One word: a
            // blank between two is not drawn, so a frame has the cursor move across it.)
            let mut terminal = Terminal::new(WindowBackend::new(link.clone())).unwrap();
            terminal.draw(|f| f.render_widget(Paragraph::new("screen"), f.area())).unwrap();
            match read_output(&mut c.reader).unwrap() {
                WindowOutput::Frame(bytes) => assert!(String::from_utf8_lossy(&bytes).contains("screen")),
                other => panic!("{other:?}"),
            }

            // A key goes up, then a resize, which the link has by the time the loop hears of it.
            send(&mut c, &key('x'));
            assert!(matches!(heard(&updates), Update::WindowInput(got) if got == key('x')));
            assert!(link.take_redraw(), "the attach asked for a whole draw");
            send(&mut c, &WindowInput::Resize { width: 50, height: 9 });
            assert!(matches!(heard(&updates), Update::WindowInput(WindowInput::Resize { width: 50, height: 9 })));
            assert_eq!(link.size(), (50, 9));
            assert!(link.take_redraw(), "a resize asks for a whole draw");

            // Lines it cannot read, and blank lines, are let go.
            c.writer.write_all(b"garbage\n\n{\"input\":\"explode\"}\n").unwrap();
            send(&mut c, &key('y'));
            assert!(matches!(heard(&updates), Update::WindowInput(got) if got == key('y')));

            // Closing the connection is the window gone, once.
            drop(c);
            assert!(matches!(heard(&updates), Update::WindowGone));
            assert!(!link.attached());
            assert!(updates.recv_timeout(Duration::from_millis(200)).is_err(), "nothing more");
            terminal.draw(|f| f.render_widget(Paragraph::new("to nobody"), f.area())).unwrap();
        });
    }

    /// A new `Attach` takes the screen: the window that had it is told over its own connection and
    /// what it sends after that, or its closing, is nobody's news.
    #[test]
    fn a_second_attach_takes_the_screen_and_the_first_window_is_not_gone() {
        within(Duration::from_secs(60), || {
            let name = unique_name();
            let (n, inbox) = inbox();
            let updates = window_loop(inbox, ControlResponse::Ok);
            let link = WindowLink::new();
            serve_with(&name, n, REPLY_TIMEOUT, Some(link.clone())).unwrap();
            let mut first = Client::new(&name);
            assert_eq!(first.ask(&attach(30, 4)), ControlResponse::Ok);
            assert!(matches!(heard(&updates), Update::WindowAttached { .. }));
            let mut second = Client::new(&name);
            assert_eq!(second.ask(&attach(60, 10)), ControlResponse::Ok);
            assert!(matches!(heard(&updates), Update::WindowAttached { .. }));
            assert_eq!(link.size(), (60, 10));
            assert_eq!(read_output(&mut first.reader).unwrap(), WindowOutput::Bye(Bye::OpenedElsewhere));
            send(&mut first, &key('x'));
            send(&mut second, &key('z'));
            assert!(matches!(heard(&updates), Update::WindowInput(got) if got == key('z')), "the first window's key was let go");
            drop(first);
            assert!(updates.recv_timeout(Duration::from_millis(200)).is_err(), "the first window closing is no news");
            assert!(link.attached(), "the second still has the screen");
            drop(second);
            assert!(matches!(heard(&updates), Update::WindowGone));
            assert!(updates.recv_timeout(Duration::from_millis(200)).is_err(), "nothing more");
        });
    }

    /// A player that serves no screen says so at once, without troubling its loop.
    #[test]
    fn a_player_with_no_screen_refuses_an_attach_at_once() {
        let name = unique_name();
        let (n, _inbox) = inbox(); // nobody reads it: a request that reached the loop would wait for the reply timeout
        serve_on(&name, n).unwrap();
        let mut c = Client::new(&name);
        let t = Instant::now();
        assert_eq!(c.ask(&attach(30, 4)), ControlResponse::Error { message: NO_SCREEN.into() });
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    }

    /// An `Attach` the player refuses (another build, a window of its own) changes nothing: the
    /// connection stays one of requests, and no screen is attached.
    #[test]
    fn an_attach_the_player_refuses_leaves_the_connection_as_it_was() {
        within(Duration::from_secs(60), || {
            let name = unique_name();
            let (n, inbox) = inbox();
            let updates = window_loop(inbox, ControlResponse::Error { message: OTHER_BUILD.into() });
            let link = WindowLink::new();
            serve_with(&name, n, REPLY_TIMEOUT, Some(link.clone())).unwrap();
            let mut c = Client::new(&name);
            assert_eq!(c.ask(&attach(30, 4)), ControlResponse::Error { message: OTHER_BUILD.into() });
            assert_eq!(c.ask(&ControlRequest::Pause), ControlResponse::Ok, "still a connection of requests");
            assert!(!link.attached());
            drop(c);
            assert!(updates.recv_timeout(Duration::from_millis(200)).is_err(), "no window update");
        });
    }

    /// The link a starting player is given is the one its pipe serves: a window attaches to it.
    #[test]
    fn a_starting_player_serves_the_window_link_it_is_given() {
        within(Duration::from_secs(60), || {
            let name = unique_name();
            let (n, inbox) = inbox();
            let updates = window_loop(inbox, ControlResponse::Ok);
            let link = WindowLink::new();
            let PlayerStart::Serving { serving, .. } = start_player_with(&name, &n, "b", link.clone(), Duration::ZERO) else { panic!("the pipe is free") };
            let mut c = Client::new(&name);
            assert_eq!(c.ask(&attach(30, 4)), ControlResponse::Ok);
            assert!(matches!(heard(&updates), Update::WindowAttached { .. }));
            assert!(link.attached());
            drop(c);
            assert!(matches!(heard(&updates), Update::WindowGone));
            serving.stop();
        });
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
        serve_with(&name, n, Duration::from_millis(100), None).unwrap();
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
        ControlResponse::HandedOver { songs, current: Some(0), position: 12.0, playing: false, volume: 40, plugin: Some("books".into()), queue_kept: false }
    }

    /// A hand-over the loop does not come to within the server's wait is dropped: the asker
    /// hears no, and the loop that comes to it later finds it given up, so the player plays on.
    /// One the loop took on before then is waited for, however long its answer takes.
    #[test]
    fn a_hand_over_the_loop_comes_to_too_late_is_dropped_and_one_it_took_on_is_answered() {
        let name = unique_name();
        let (n, inbox) = inbox(); // read by hand
        serve_with(&name, n, Duration::from_millis(100), None).unwrap();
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
        match start_player_with(&name, &n, "b", WindowLink::new(), Duration::from_secs(5)) {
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
        let started = start_player_with(&name, &n, "b", WindowLink::new(), Duration::from_secs(5));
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
            let started = start_player_with(&name, &n, "b", WindowLink::new(), Duration::from_secs(5));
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
        assert!(matches!(start_player_with(&name, &n, "0.2.2+1-2", WindowLink::new(), Duration::ZERO), PlayerStart::SameBuild));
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
        let started = start_player_with(&name, &n, "b", WindowLink::new(), Duration::from_millis(300));
        assert!(t.elapsed() >= Duration::from_millis(300), "{:?}", t.elapsed());
        assert!(matches!(&started, PlayerStart::Failed(why) if why == TOOK_OVER_WITHOUT_PIPE), "{started:?}");
    }

    /// Whether the player that handed over wrote its queue file reaches the player that took over:
    /// it leaves the file as it is only then (see [`crate::app::App::take_handed_over`]).
    #[test]
    fn a_hand_over_tells_the_player_that_took_over_whether_the_queue_file_was_kept() {
        for kept in [true, false] {
            let name = unique_name();
            let (n, its) = inbox();
            let answer = match handed_over() {
                ControlResponse::HandedOver { songs, current, position, playing, volume, plugin, .. } => ControlResponse::HandedOver { songs, current, position, playing, volume, plugin, queue_kept: kept },
                other => other,
            };
            let _looper = hand_over_loop(its, answer);
            let _serving = serve_on(&name, n).unwrap();
            let handed = hand_over(&name, "b").unwrap().expect("the player answered the hand-over");
            assert_eq!((handed.queue_kept, handed.started), (kept, false));
            assert_eq!(handed.plugin.as_deref(), Some("books"), "the rest of the answer is as it was");
        }
    }

    /// A player a window starts reads from its command line what the window gave it: the event to
    /// set once it serves the pipe, and the plugin mode the window opens in. The second is what lets
    /// a start straight into a plugin skip Apple Music's sign-in and sync, as it did before the window
    /// became a view of the player.
    #[test]
    fn a_player_reads_from_its_command_line_what_its_window_gave_it() {
        assert_eq!(player_args("ready-1", None), ["--headless", "--ready", "ready-1"]);
        assert_eq!(player_args("ready-1", Some("books")), ["--headless", "--ready", "ready-1", "--open", "books"]);
        assert_eq!(PlayerFlags::parse(&player_args("ready-1", Some("books"))), PlayerFlags { ready: Some("ready-1".into()), open: Some("books".into()), at_sign_in: false });
        assert_eq!(PlayerFlags::parse(&player_args("ready-1", None)), PlayerFlags { ready: Some("ready-1".into()), open: None, at_sign_in: false });
        // Started at sign-in (for claude.ai): quietly, and by nobody waiting for it.
        assert_eq!(PlayerFlags::parse(&["--headless".to_owned(), AT_SIGN_IN.to_owned()]), PlayerFlags { ready: None, open: None, at_sign_in: true });
        // A player started by hand, or for an AI client, has neither; a flag with nothing after it
        // is no flag.
        assert_eq!(PlayerFlags::parse(&["--headless".to_owned()]), PlayerFlags::default());
        assert_eq!(PlayerFlags::parse(&["--headless".to_owned(), "--open".to_owned()]), PlayerFlags::default());
    }

    /// A client that finds every instance of the pipe busy blocks until one is free, then connects:
    /// it neither gives up at once nor sleeps in a loop. A pipe nobody serves is `NotFound` at
    /// once, not after the wait.
    #[test]
    fn a_client_waits_for_a_busy_pipe_to_free_up_and_a_missing_one_is_not_waited_for() {
        use windows::Win32::System::Pipes::DisconnectNamedPipe;
        let name = unique_name();
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();

        let t = Instant::now();
        let missing = open_when_free(&name, 0).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound, "{missing}");
        assert!(t.elapsed() < Duration::from_millis(500), "a pipe nobody serves was waited for: {:?}", t.elapsed());

        // A pipe with one instance only, which the first client takes.
        let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT;
        // SAFETY: `wide` is NUL-terminated and outlives the call; the pipe has the default security.
        let server = unsafe { CreateNamedPipeW(PCWSTR(wide.as_ptr()), PIPE_ACCESS_DUPLEX, mode, 1, 4096, 4096, 0, None) };
        assert!(!server.is_invalid(), "{}", io::Error::last_os_error());
        // SAFETY: a valid handle we own from here on.
        let server = unsafe { OwnedHandle::from_raw_handle(server.0) };
        let first = open_pipe(&name, 0).expect("the first client connects");
        assert_eq!(open_pipe(&name, 0).unwrap_err().raw_os_error(), Some(ERROR_PIPE_BUSY), "the only instance is taken");

        // The server lets the first client go after a moment and listens again.
        let freeing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let handle = HANDLE(server.as_raw_handle());
            // SAFETY: a valid pipe handle that lives until this thread ends.
            let _ = unsafe { DisconnectNamedPipe(handle) };
            // SAFETY: the same handle; this returns once the second client has connected.
            let _ = unsafe { ConnectNamedPipe(handle, None) };
            server
        });
        let t = Instant::now();
        let second = open_when_free(&name, 0).expect("it connects once an instance is free");
        let took = t.elapsed();
        assert!(took >= Duration::from_millis(100) && took < Duration::from_millis(1500), "{took:?}");
        drop((first, second));
        drop(freeing.join().unwrap());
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

    /// Stands in for a player's loop of build `build` (None: one that does not say it) that answers a
    /// `NowPlaying` with `now` (as the player says it) and a hand-over with `no`, which keeps the pipe.
    fn playing_loop(inbox: Inbox, now: Option<NowPlaying>, build: Option<&'static str>, no: &'static str) -> std::thread::JoinHandle<()> {
        playing_loop_with_queue(inbox, now, build, no, Vec::new())
    }

    /// [`playing_loop`] that answers a `Queue` with `queue`, as the player does: the songs from the
    /// current one on, at most the limit.
    fn playing_loop_with_queue(inbox: Inbox, now: Option<NowPlaying>, build: Option<&'static str>, no: &'static str, queue: Vec<SongInfo>) -> std::thread::JoinHandle<()> {
        let (wake_tx, wake_rx) = mpsc::channel::<()>();
        inbox.set_waker(Arc::new(move || {
            let _ = wake_tx.send(());
        }));
        std::thread::spawn(move || {
            while wake_rx.recv_timeout(Duration::from_secs(10)).is_ok() {
                while let Some(u) = inbox.try_recv() {
                    match u {
                        Update::Control { request: ControlRequest::NowPlaying, reply } => {
                            let _ = reply.send(ControlResponse::NowPlaying { now: now.clone(), build: build.map(str::to_owned) });
                        }
                        Update::Control { request: ControlRequest::Queue { limit }, reply } if !queue.is_empty() => {
                            let _ = reply.send(ControlResponse::Queue { current: Some(0), songs: queue.iter().take(limit).cloned().collect() });
                        }
                        Update::Control { reply, .. } => {
                            let _ = reply.send(ControlResponse::Ok);
                        }
                        Update::HandOver { claim, reply, .. } if claim.take() => {
                            let _ = reply.send(ControlResponse::Error { message: no.into() });
                        }
                        _ => {}
                    }
                }
            }
        })
    }

    fn now(id: Option<&str>, state: &str) -> NowPlaying {
        NowPlaying {
            song: SongInfo { catalog_id: id.map(str::to_owned), name: "Song".into(), ..Default::default() },
            state: state.into(),
            position: 42.5,
            duration: 200.0,
            volume_percent: 50,
        }
    }

    /// A look at a player says what it plays, and asks and starts nothing where nobody serves the
    /// pipe.
    #[test]
    fn a_peek_reads_the_song_that_plays_and_a_missing_pipe_is_not_waited_for() {
        let t = Instant::now();
        assert_eq!(peek(&unique_name(), "b"), None);
        assert!(t.elapsed() < Duration::from_millis(500), "a pipe nobody serves was waited for: {:?}", t.elapsed());

        let name = unique_name();
        let (n, its) = inbox();
        let _looper = playing_loop(its, Some(now(Some("c3"), "playing")), Some("a"), SAME_BUILD);
        let _serving = serve_on(&name, n).unwrap();
        let Peeked { song, place, next } = peek(&name, "b").expect("it plays a song");
        assert_eq!((song.catalog_id.as_deref(), song.name.as_str(), place), (Some("c3"), "Song", 42.5));
        assert_eq!(next, None, "a player that cannot say what follows has no next song");
    }

    /// The song after the one that plays is looked at too, so a song that ends before the answer
    /// comes leaves the take-over a song prepared. A queue that has moved on to another song since
    /// the look at what plays (it ended between the two questions) is not that song's.
    #[test]
    fn a_peek_reads_the_song_after_it_too() {
        let song = |id: &str| SongInfo { catalog_id: Some(id.into()), name: id.into(), ..Default::default() };
        for (queue, next) in [(vec![song("c3"), song("c4"), song("c5")], Some("c4")), (vec![song("c3")], None), (vec![song("c4"), song("c5")], None)] {
            let name = unique_name();
            let (n, its) = inbox();
            let _looper = playing_loop_with_queue(its, Some(now(Some("c3"), "playing")), Some("a"), SAME_BUILD, queue.clone());
            let _serving = serve_on(&name, n).unwrap();
            let peeked = peek(&name, "b").expect("it plays a song");
            assert_eq!(peeked.next.as_ref().and_then(|s| s.catalog_id.as_deref()), next, "{queue:?}");
        }
    }

    /// Only a song that plays is news: paused, loading, stopped and nothing at all are not, and nor
    /// is an answer that is not a place.
    #[test]
    fn a_peek_finds_nothing_where_nothing_plays() {
        for state in ["paused", "loading", "stopped"] {
            let name = unique_name();
            let (n, its) = inbox();
            let _looper = playing_loop(its, Some(now(Some("c3"), state)), Some("a"), SAME_BUILD);
            let _serving = serve_on(&name, n).unwrap();
            assert_eq!(peek(&name, "b"), None, "{state}");
        }
        let name = unique_name();
        let (n, its) = inbox();
        let _looper = playing_loop(its, None, Some("a"), SAME_BUILD);
        let _serving = serve_on(&name, n).unwrap();
        assert_eq!(peek(&name, "b"), None, "no song");
    }

    /// A player that would refuse to hand over is not looked into: one of the asker's own build,
    /// and one that does not say its build (from before this look, or a window of its own, which
    /// refuses a hand-over whoever asks). Its song plays on, and nothing is prepared for it.
    #[test]
    fn a_peek_finds_nothing_at_a_player_that_would_refuse() {
        for (build, why) in [(Some("b"), "the same build"), (None, "no build said")] {
            let name = unique_name();
            let (n, its) = inbox();
            let _looper = playing_loop(its, Some(now(Some("c3"), "playing")), build, SAME_BUILD);
            let _serving = serve_on(&name, n).unwrap();
            assert_eq!(peek(&name, "b"), None, "{why}");
        }
        // The one rule, as the player's own answer to a hand-over follows it.
        assert!(hands_over_to(Some("a"), Some("b")));
        assert!(hands_over_to(None, Some("b")), "a player with no build hands over to a player that has one");
        assert!(!hands_over_to(Some("b"), Some("b")));
        assert!(!hands_over_to(Some("a"), None), "an asker with no build is refused");
        assert!(!hands_over_to(None, None));
    }

    /// A player whose loop does not come to the question is given [`PEEK_WAIT`] and no more: the
    /// start goes on without preparing.
    #[test]
    fn a_peek_gives_up_on_a_player_that_does_not_answer() {
        let name = unique_name();
        let (n, _its) = inbox(); // read by hand: never
        let _serving = serve_with(&name, n, REPLY_TIMEOUT, None).unwrap();
        let t = Instant::now();
        assert_eq!(peek(&name, "b"), None);
        let took = t.elapsed();
        assert!(took >= PEEK_WAIT && took < PEEK_WAIT + Duration::from_secs(1), "{took:?}");
    }

    /// The whole look is given [`PEEK_WAIT`], connecting included: a pipe whose every instance stays
    /// busy is not waited for the longer [`CONNECT_WAIT`] before the look's own time begins.
    #[test]
    fn a_peek_at_a_pipe_that_stays_busy_takes_peek_wait_in_all() {
        let name = unique_name();
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // A pipe with one instance only, which a client takes and keeps.
        let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT;
        // SAFETY: `wide` is NUL-terminated and outlives the call; the pipe has the default security.
        let server = unsafe { CreateNamedPipeW(PCWSTR(wide.as_ptr()), PIPE_ACCESS_DUPLEX, mode, 1, 4096, 4096, 0, None) };
        assert!(!server.is_invalid(), "{}", io::Error::last_os_error());
        // SAFETY: a valid handle we own from here on.
        let _server = unsafe { OwnedHandle::from_raw_handle(server.0) };
        let _taken = open_pipe(&name, 0).expect("the first client connects");
        assert_eq!(open_pipe(&name, 0).unwrap_err().raw_os_error(), Some(ERROR_PIPE_BUSY), "the only instance is taken");
        let t = Instant::now();
        assert_eq!(peek(&name, "b"), None);
        let took = t.elapsed();
        assert!(took >= PEEK_WAIT - Duration::from_millis(50) && took < PEEK_WAIT + Duration::from_millis(500), "{took:?}");
        assert!(took < CONNECT_WAIT, "{took:?}");
    }

    /// The start order: look at what plays, prepare that song, and only then ask. A player that keeps
    /// the pipe is asked after the song was prepared, and what the engine said comes back. (The
    /// integration tests stamp the order against a player that hands over.)
    #[test]
    fn a_player_that_plays_is_prepared_for_and_then_asked_and_what_the_engine_said_comes_back() {
        use crate::engine::{RecordingEngine, Waker};
        // A link that wakes the caller, as the real one does, and has the song prepared at once.
        struct Prepares {
            inner: RecordingEngine,
            waker: Option<Waker>,
        }
        impl EngineLink for Prepares {
            fn send(&mut self, cmd: Command) -> Result<()> {
                if let Command::Prefetch { catalog_ids, .. } = &cmd {
                    self.inner.events.extend(catalog_ids.iter().map(|id| Event::Prefetched { catalog_id: id.clone() }));
                    if let Some(wake) = &self.waker {
                        wake();
                    }
                }
                self.inner.send(cmd)
            }
            fn try_recv(&mut self) -> Option<Event> {
                self.inner.try_recv()
            }
            fn set_waker(&mut self, waker: Waker) -> bool {
                self.waker = Some(waker);
                true
            }
        }
        let prepare = [Command::Warm { catalog_id: "c3".into() }, Command::Prefetch { catalog_ids: vec!["c3".into()], from: Some(42.5), held: false }];
        // With no output chosen (no state file), and with one chosen in Settings.
        let state = state_with_output("prepared");
        for (path, output) in [(state.join("missing.json"), None), (state.join("state.json"), Some("{endpoint}"))] {
            let name = unique_name();
            let (n, its) = inbox();
            // A player of another build, that keeps the pipe all the same (it is "busy").
            let _looper = playing_loop(its, Some(now(Some("c3"), "playing")), Some("a"), NOT_HANDED_OVER);
            let _serving = serve_on(&name, n).unwrap();
            let mut engine = Prepares { inner: RecordingEngine::default(), waker: None };
            let (n, _starting) = inbox();
            let (started, heard) = start_player_prepared(&name, &n, "b", WindowLink::new(), &mut engine, &path);
            assert!(matches!(started, PlayerStart::Failed(_)), "it kept the pipe: {started:?}");
            // The song is prepared at the place it plays at there (the look at it said 42.5 s), on the
            // output chosen: the engine is told it first, so the song is built on it.
            let told = output.map(|device| Command::SetOutput { device: Some(device.to_owned()) });
            assert_eq!(engine.inner.sent, told.into_iter().chain(prepare.clone()).collect::<Vec<_>>(), "{output:?}");
            assert_eq!(heard, [Event::Prefetched { catalog_id: "c3".into() }]);
        }
        let _ = std::fs::remove_dir_all(&state);
    }

    /// What the other player handed over: three songs, the second playing at 42 s at 35 percent.
    fn handed_playing() -> HandedOver {
        let song = |id: &str| SongInfo { catalog_id: Some(id.into()), name: id.into(), ..Default::default() };
        HandedOver { songs: vec![song("c1"), song("c2"), song("c3")], current: Some(1), position: 42.5, playing: true, volume: 35, plugin: None, queue_kept: false, started: false }
    }

    /// The song is sent to the engine to play on when it is one that was prepared: at the volume it
    /// was heard at, then the Play at its place.
    #[test]
    fn a_song_that_was_prepared_is_sent_to_play_at_its_volume_and_place() {
        use crate::engine::RecordingEngine;
        let mut engine = RecordingEngine::default();
        let mut handed = handed_playing();
        play_prepared(&mut engine, &["c2".to_owned(), "c3".to_owned()], &mut handed);
        assert!(handed.started);
        assert_eq!(engine.sent, [Command::SetVolume { volume: 0.35 }, Command::Play { catalog_id: "c2".into(), position: Some(42.5) }]);

        // The song after it, prepared too, plays from the start when that is what came to be playing.
        let mut engine = RecordingEngine::default();
        let mut handed = HandedOver { current: Some(2), position: 0.0, ..handed_playing() };
        play_prepared(&mut engine, &["c2".to_owned(), "c3".to_owned()], &mut handed);
        assert!(handed.started);
        assert_eq!(engine.sent.last(), Some(&Command::Play { catalog_id: "c3".into(), position: None }));
    }

    /// Nothing is sent for a song nobody prepared, one that waits paused, a plugin's playing (which
    /// plays on its own way), or a volume that is not one. A link that cannot be sent to is not told
    /// it played.
    #[test]
    fn nothing_is_sent_to_play_for_what_was_not_prepared_or_is_not_playing() {
        use crate::engine::RecordingEngine;
        let prepared = ["c2".to_owned()];
        let cases = [
            ("not prepared", HandedOver { current: Some(0), ..handed_playing() }),
            ("no current song", HandedOver { current: None, ..handed_playing() }),
            ("past the queue", HandedOver { current: Some(9), ..handed_playing() }),
            ("paused", HandedOver { playing: false, ..handed_playing() }),
            ("a plugin plays", HandedOver { plugin: Some("books".into()), ..handed_playing() }),
            ("no such volume", HandedOver { volume: 101, ..handed_playing() }),
        ];
        for (why, mut handed) in cases {
            let mut engine = RecordingEngine::default();
            play_prepared(&mut engine, &prepared, &mut handed);
            assert!(!handed.started && engine.sent.is_empty(), "{why}: {:?}", engine.sent);
        }
        let mut engine = RecordingEngine { fail_with: Some("the engine is gone".into()), ..RecordingEngine::default() };
        let mut handed = handed_playing();
        play_prepared(&mut engine, &prepared, &mut handed);
        assert!(!handed.started, "a Play that could not be sent is the app's to send");
    }

    /// The hook runs the moment the hand-over answer arrives, while the other player still holds the
    /// pipe, and the starting player then serves the pipe once it is let go.
    #[test]
    fn the_hook_runs_as_the_answer_arrives_and_before_the_pipe_is_let_go() {
        within(Duration::from_secs(60), || {
            let name = unique_name();
            let (n, its) = inbox();
            let (wake_tx, wake_rx) = mpsc::channel::<()>();
            its.set_waker(Arc::new(move || {
                let _ = wake_tx.send(());
            }));
            let serving = serve_with(&name, n, REPLY_TIMEOUT, Some(WindowLink::new())).unwrap();
            let hold = Duration::from_millis(400);
            let old = std::thread::spawn(move || {
                // A player's loop: it hands over, and then takes its time to let the pipe go.
                while wake_rx.recv_timeout(Duration::from_secs(10)).is_ok() {
                    while let Some(u) = its.try_recv() {
                        match u {
                            Update::HandOver { claim, reply, .. } if claim.take() => {
                                let _ = reply.send(ControlResponse::HandedOver { songs: Vec::new(), current: None, position: 0.0, playing: false, volume: 50, plugin: None, queue_kept: false });
                            }
                            Update::HandOverSent => {
                                std::thread::sleep(hold);
                                serving.stop();
                                return;
                            }
                            _ => {}
                        }
                    }
                }
            });
            let (n, _starting) = inbox();
            let hooked = Arc::new(Mutex::new(None));
            let noted = Arc::clone(&hooked);
            let started = start_player_hooked(&name, &n, "b", WindowLink::new(), Duration::from_secs(10), move |handed| {
                handed.volume = 7;
                *noted.lock().unwrap() = Some(Instant::now());
            });
            let served = Instant::now();
            let PlayerStart::Serving { serving, handed } = started else { panic!("the starting player serves the pipe: {started:?}") };
            let hooked = hooked.lock().unwrap().expect("the hook ran");
            assert_eq!(handed.map(|h| h.volume), Some(7), "what the hook did to what was handed over is what comes back");
            assert!(served.duration_since(hooked) >= hold / 2, "the hook ran {:?} before the pipe was served", served.duration_since(hooked));
            old.join().unwrap();
            serving.stop();
        });
    }

    /// A folder of the test's own holding `state.json`, with an audio output chosen in Settings.
    fn state_with_output(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("prestissimo-control-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let choice = crate::output::Choice { id: "{endpoint}".into(), name: "Headphones".into() };
        crate::state::save_output(&dir.join("state.json"), Some(&choice)).unwrap();
        dir
    }

    /// What plays there is prepared only when it is a song with a catalogue id that the engine
    /// prepares ahead, at a player that will hand over: a plugin's book has no id, a station is
    /// prepared by its Play, a song that waits paused plays on no engine, and a player that would
    /// refuse (the same build, or one that does not say its build) keeps its song and answers
    /// as fast as it ever did, with no engine started for it.
    #[test]
    fn nothing_is_prepared_for_what_the_engine_does_not_prepare_ahead_or_a_player_that_would_refuse() {
        use crate::engine::RecordingEngine;
        let cases = [
            (None, "playing", Some("a")),
            (Some(""), "playing", Some("a")),
            (Some("  "), "playing", Some("a")),
            (Some("ra.1234"), "playing", Some("a")),
            (Some("c3"), "paused", Some("a")),
            (Some("c3"), "playing", Some("b")),
            (Some("c3"), "playing", None),
        ];
        // An output is chosen in Settings: it is not told to an engine that prepares nothing either.
        let saved = state_with_output("nothing");
        for (id, state, build) in cases {
            let name = unique_name();
            let (n, its) = inbox();
            let _looper = playing_loop(its, Some(now(id, state)), build, SAME_BUILD);
            let _serving = serve_on(&name, n).unwrap();
            let mut engine = RecordingEngine::default();
            let (n, _starting) = inbox();
            let t = Instant::now();
            let (started, heard) = start_player_prepared(&name, &n, "b", WindowLink::new(), &mut engine, &saved.join("state.json"));
            assert!(t.elapsed() < Duration::from_secs(2), "{id:?} {state} {build:?}: {:?}", t.elapsed());
            assert!(matches!(started, PlayerStart::SameBuild), "{id:?} {state} {build:?}: {started:?}");
            assert!(engine.sent.is_empty() && heard.is_empty(), "{id:?} {state} {build:?}: {:?}", engine.sent);
        }
        let _ = std::fs::remove_dir_all(&saved);
    }
}
