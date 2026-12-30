//! The window: `prestissimo` started with no subcommand. It is a view of the player and nothing
//! more. It opens no library, starts no engine and loads no plugin.
//!
//! [`run`] attaches to the player serving the control pipe ([`connect`]), starting one when none
//! runs: `prestissimo --headless --ready <event>`, detached, which sets the named event once it
//! serves the pipe (and `--open <plugin id>` when the window opens in a plugin's mode, so that
//! the player skips Apple Music's sign-in and sync, as a start straight into a plugin always
//! did). The window starts it first thing and takes the terminal (raw mode, the alternate screen,
//! no cursor) while it starts, then waits on the event and on the process, so that a player that
//! ends tells the window why. Nothing polls.
//!
//! A program that cannot load (a DLL it needs is missing, a file is damaged) fails before any of
//! its own code runs, so it cannot write a log or say anything: its exit code is all the window
//! has. The window reads it, as the player ends during its start or as the connection to it
//! closes, and says what it means and what to do ([`prestissimo_protocol::failure`], whose words
//! `prestissimo-mcp`, the icon by the clock and the installer use too).
//!
//! Attached, the connection carries the screen. Two threads, each asleep until there is work:
//! [`to_input`] turns the console's events into lines of JSON for the player, and the player's
//! frames are written to the terminal as they come. The window ends on the player's goodbye
//! ([`Bye`]) or when the connection ends, and gives the terminal back on every way out: a
//! [`RawScreen`] does it as it drops, and a panic hook does it before the panic's message is
//! printed.
//!
//! The player asks for a copy ([`WindowOutput::Copy`]) when it could not set the clipboard itself,
//! or when this window runs in another Windows session than the player (its `Attach` says which, and
//! each session has a clipboard of its own). The window writes it to its terminal as OSC 52
//! ([`osc52`]), on its own between two frames and never inside one, and the terminal sets the
//! clipboard if it allows that.
//!
//! The connection is opened for overlapped I/O ([`crate::control`]'s `Pipe`): a handle opened for
//! synchronous I/O would hold every key back while the window waits for the next frame.

use crate::build;
use crate::control::{self, BUSY_MESSAGE, EXIT_OLDER_WINDOW, EXIT_SAME_BUILD, HANDING_OVER, HAND_OVER_WAIT, PEEK_WAIT, PREPARE_WAIT, SHUTTING_DOWN};
use crate::control::{Pipe, PlayerProcess};
use crate::screen::OTHER_BUILD;
use crossterm::event::{Event as TermEvent, KeyCode as TermKeyCode, KeyEvent, KeyEventKind};
use prestissimo_protocol::control::{ControlRequest, ControlResponse};
use prestissimo_protocol::{failure, spawn};
use prestissimo_protocol::window::{osc52, read_output, Bye, Key, KeyCode, KeyKind, WindowInput, WindowOutput};
use std::io::{self, BufReader, Cursor, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{CreateEventW, GetExitCodeProcess, WaitForMultipleObjects};

/// How long the window waits, when the connection to a player closed with no word, or the player it
/// started was not at its pipe, for that player to be seen to end and say why in its exit code. The
/// process ends within a moment of its pipe closing (the system closes the pipe as it ends the
/// process); a process that has not ended by then was not what closed the connection.
const EXIT_READ_WAIT: Duration = Duration::from_secs(1);

/// How long the window waits for a player it started to serve the pipe: as long as the slowest
/// player, one that takes over from a player that plays. It looks at what that player plays
/// ([`PEEK_WAIT`]), prepares the song ([`PREPARE_WAIT`]) and waits for the other player to exit and
/// let the pipe go ([`HAND_OVER_WAIT`]). Two seconds are left to spare. A player that is not ready by
/// then is given up on.
pub const PLAYER_READY_WAIT: Duration = PEEK_WAIT.saturating_add(PREPARE_WAIT).saturating_add(HAND_OVER_WAIT).saturating_add(Duration::from_secs(2));
/// What the window says when another window took the screen.
pub const OPENED_ELSEWHERE: &str = "Prestissimo opened in another window.";
/// What the window says when a window from before the window became a view of the player holds the
/// pipe, when the player's end of the connection went with no goodbye, and when the player it
/// started was not ready in time. These are the words every part that reports a failure shares
/// ([`prestissimo_protocol::failure`]).
pub use prestissimo_protocol::failure::{DID_NOT_START, OLDER_WINDOW, STOPPED_UNEXPECTEDLY};
/// What the window says when a player of another build took over from its player (an update): the
/// music plays on in the new one, which this window cannot show.
pub const REPLACED_BY_A_NEWER_BUILD: &str = "Prestissimo was replaced by a newer build. Open it again.";

/// What the window says when the player is running but its loop never came to the window's
/// request.
pub const PLAYER_BUSY: &str = "Prestissimo's player is busy. Open Prestissimo again in a moment.";

/// The longest answer to an `Attach` the window reads: the player's answers are far shorter.
const MAX_ANSWER: usize = 1 << 20;

/// A player the window started: what it waits on.
#[derive(Debug)]
pub struct Started {
    /// A manual-reset event the player sets once it serves the pipe.
    pub ready: OwnedHandle,
    /// The player's process, from the spawn itself: it is signalled when the player exits, and its
    /// exit code says why ([`EXIT_SAME_BUILD`], [`EXIT_OLDER_WINDOW`]).
    pub process: OwnedHandle,
}

/// The window's end of an attached connection: what the player sends, and what the window sends.
pub struct Attached {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    /// The player's process, opened as the window attached, so that a player that ends with no
    /// goodbye (it crashed) is told by its exit code: a crash writes nothing to `headless.log`, and
    /// the id of a process that has ended may be given to another. None when it cannot be opened,
    /// or when the player is this process (a test's).
    pub(crate) player: Option<PlayerProcess>,
}

impl Attached {
    /// A connection with no process to read the exit code of: what a test's stand-in gives.
    pub fn new(reader: Box<dyn Read + Send>, writer: Box<dyn Write + Send>) -> Attached {
        Attached { reader, writer, player: None }
    }
}

impl std::fmt::Debug for Attached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Attached { .. }")
    }
}

/// How [`connect`] ended.
#[derive(Debug)]
pub enum Outcome {
    /// The player showed its screen to this window: the connection is its screen now.
    Attached(Attached),
    /// A window from before the window became a view of the player holds the pipe, and refuses to
    /// hand over.
    OlderWindow,
    /// The player the window started did not serve the pipe in time.
    DidNotStart,
    /// The player the window started ended, with this exit code: before it served the pipe, or as
    /// the connection to it closed. The code says why a program that could not load ended
    /// ([`prestissimo_protocol::failure::player_exit_sentence`] has the words for it).
    PlayerExited(u32),
    /// The player's end of the connection closed before it answered the `Attach`: it died after it
    /// served the pipe (its library or engine would not open, say), and its words are in
    /// `headless.log`.
    Stopped,
    /// Anything else, as a sentence.
    Failed(String),
}

/// What one try at attaching came to.
enum Attach {
    Attached(Attached),
    /// No player to attach to: none serves the pipe, it is of another build, it cannot read the
    /// request (a player from before windows were views), or it is on its way out. A new player
    /// is what the window needs.
    Start,
    /// The player's loop did not come to the request in time.
    Busy,
    /// The player's end of the connection closed before it answered: it stopped.
    Stopped,
    /// The player said no, or could not be reached: why, as a sentence.
    Refused(String),
}

/// What the player's answer to an `Attach` means for the window.
fn classify(answer: ControlResponse) -> Result<(), Attach> {
    match answer {
        ControlResponse::Ok => Ok(()),
        ControlResponse::Error { message } => Err(match message.as_str() {
            m if m == OTHER_BUILD || m == SHUTTING_DOWN || m == HANDING_OVER || m.starts_with("malformed request") => Attach::Start,
            m if m == BUSY_MESSAGE => Attach::Busy,
            _ => Attach::Refused(message),
        }),
        other => Err(Attach::Refused(format!("Prestissimo's player answered something unexpected: {other:?}"))),
    }
}

/// The player serving `name` is asked to show its screen to this window (`build`, `size`, and the
/// plugin mode to open, if any).
fn attach(name: &str, build: &str, (width, height): (u16, u16), open: Option<&str>) -> Attach {
    let pipe = match control::open_screen(name) {
        Ok(pipe) => pipe,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Attach::Start,
        Err(e) => return Attach::Refused(format!("Prestissimo could not reach its player: {e}.")),
    };
    let request = ControlRequest::Attach { build: build.to_owned(), width, height, open: open.map(str::to_owned), session: crate::clipboard::session() };
    let mut line = serde_json::to_string(&request).expect("a request always encodes");
    line.push('\n');
    if let Err(e) = (&pipe).write_all(line.as_bytes()) {
        return Attach::Refused(format!("Prestissimo could not reach its player: {e}."));
    }
    let (answer, early) = match read_line(&pipe) {
        Ok(read) => read,
        // The pipe closed with no answer: the player ended as it was asked (see `Outcome::Stopped`).
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Attach::Stopped,
        Err(e) => return Attach::Refused(format!("Prestissimo could not read its player's answer: {e}.")),
    };
    let answer = std::str::from_utf8(&answer).map_err(io::Error::other).and_then(|text| prestissimo_protocol::decode::<ControlResponse>(text).map_err(io::Error::other));
    match answer.map_err(|e| Attach::Refused(format!("Prestissimo could not read its player's answer: {e}."))).map(classify) {
        Ok(Ok(())) => {
            // Opened now, while the player serves the pipe: it cannot be found once it has gone.
            let player = pipe.player();
            let pipe = Arc::new(pipe);
            Attach::Attached(Attached { reader: Box::new(Reader { pipe: Arc::clone(&pipe), early: Cursor::new(early) }), writer: Box::new(Writer(pipe)), player })
        }
        Ok(Err(not)) | Err(not) => not,
    }
}

/// Reads up to the first newline: the line, and what came in the same reads after it (the start of
/// the screen, which follows the answer at once).
fn read_line(pipe: &Pipe) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut got = Vec::with_capacity(512);
    let mut buf = [0u8; 4096];
    loop {
        if let Some(end) = got.iter().position(|&b| b == b'\n') {
            let rest = got.split_off(end + 1);
            got.pop();
            return Ok((got, rest));
        }
        if got.len() > MAX_ANSWER {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "an answer longer than the longest allowed"));
        }
        match (&*pipe).read(&mut buf)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => got.extend_from_slice(&buf[..n]),
        }
    }
}

/// What the player sends: what came in with its answer first, then the connection.
struct Reader {
    pipe: Arc<Pipe>,
    early: Cursor<Vec<u8>>,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.early.read(buf)? {
            0 => (&*self.pipe).read(buf),
            n => Ok(n),
        }
    }
}

/// What the window sends.
struct Writer(Arc<Pipe>);

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self.0).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// What the wait for a player ended on.
#[derive(Debug)]
pub enum Waited {
    /// It serves the pipe.
    Ready,
    /// It ended with this exit code.
    Exited(u32),
    /// It did neither within the time.
    TimedOut,
    /// The wait itself failed.
    Failed,
}

/// Waits for the player to say it serves the pipe, or to end, until `deadline`. Asleep until one
/// of them happens. The wait is never short of the time: one that the system's clock ended a tick
/// early waits out the rest. Public for the real-program test (`tests/e2e_real_engine.rs`), which
/// starts a player of another build and waits for it as a window does.
pub fn wait_for(started: &Started, deadline: Instant) -> Waited {
    let handles = [HANDLE(started.ready.as_raw_handle()), HANDLE(started.process.as_raw_handle())];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        // Rounded up, at least 1, and short of INFINITE (`u32::MAX`).
        let millis = left.as_nanos().div_ceil(1_000_000).clamp(1, u128::from(u32::MAX - 1)) as u32;
        // SAFETY: two handles that live as long as `started`; the call only waits.
        let woke = unsafe { WaitForMultipleObjects(&handles, false, millis) };
        if woke == WAIT_OBJECT_0 {
            // Both can be signalled at once (a player that served and ended): the event wins.
            return Waited::Ready;
        } else if woke.0 == WAIT_OBJECT_0.0 + 1 {
            let mut code = 0u32;
            // SAFETY: a valid process handle and an out pointer to a local.
            return match unsafe { GetExitCodeProcess(handles[1], &mut code) } {
                Ok(()) => Waited::Exited(code),
                Err(_) => Waited::Failed,
            };
        } else if woke == WAIT_TIMEOUT {
            if Instant::now() < deadline {
                continue;
            }
            return Waited::TimedOut;
        } else {
            return Waited::Failed;
        }
    }
}

/// Attaches to the player serving the pipe `name`, a player of `build`, showing a screen of `size`
/// (and opening the plugin mode `open`, if given). With no player to attach to (none serves the
/// pipe, it is of another build, or it cannot read an `Attach`), it calls `start` once, which
/// starts a player and gives what to wait on, and waits at most `wait` for it:
/// - the player is ready, or exited with [`EXIT_SAME_BUILD`] (another player of this build serves
///   the pipe): it attaches again;
/// - it exited with [`EXIT_OLDER_WINDOW`] ([`Outcome::OlderWindow`]);
/// - it exited with any other code ([`Outcome::PlayerExited`]: a program that cannot load, a DLL
///   missing say, fails before any of its own code runs, so its exit code is all there is to say
///   why);
/// - the time ran out ([`Outcome::DidNotStart`]).
///
/// A player that serves the pipe and then ends before the window reaches it, or closes the
/// connection with no answer, is looked at too: its exit code, if it has ended, is the reason
/// ([`Outcome::PlayerExited`]), and if it has not, [`Outcome::DidNotStart`] and [`Outcome::Stopped`]
/// are all there is to say.
///
/// A player that runs but whose loop did not come to the `Attach` in time says it is busy, and an
/// `Attach` answered so never attaches: it is asked again, until `wait` is up ([`PLAYER_BUSY`]).
/// The player's own timeout paces that, so it never spins.
pub fn connect(name: &str, build: &str, size: (u16, u16), open: Option<&str>, start: &mut dyn FnMut() -> io::Result<Started>, wait: Duration) -> Outcome {
    let busy_until = Instant::now() + wait;
    loop {
        match attach(name, build, size, open) {
            Attach::Attached(attached) => return Outcome::Attached(attached),
            Attach::Start => break,
            Attach::Busy if Instant::now() < busy_until => {}
            Attach::Busy => return Outcome::Failed(PLAYER_BUSY.into()),
            Attach::Stopped => return Outcome::Stopped,
            Attach::Refused(why) => return Outcome::Failed(why),
        }
    }
    let mut started = match start() {
        Ok(started) => started,
        // Windows refused to create the process (a damaged file, a security program): the error's
        // number says why, in the words the other parts use.
        Err(e) => return Outcome::Failed(failure::spawn_error_sentence(&e)),
    };
    let deadline = Instant::now() + wait;
    // Whether the player that serves the pipe is the one just started: not when it found another
    // of its build serving, which is the one to attach to.
    let ours = match wait_for(&started, deadline) {
        Waited::Ready => true,
        Waited::Exited(code) if code == EXIT_SAME_BUILD as u32 => false,
        Waited::Exited(code) if code == EXIT_OLDER_WINDOW as u32 => return Outcome::OlderWindow,
        Waited::Exited(code) => return Outcome::PlayerExited(code),
        Waited::TimedOut | Waited::Failed => return Outcome::DidNotStart,
    };
    // The player serves the pipe, but its loop may not be at it yet: an answer that says it is
    // busy is asked again until the time is up.
    loop {
        match attach(name, build, size, open) {
            Attach::Attached(attached) => return Outcome::Attached(attached),
            Attach::Busy if Instant::now() < deadline => {}
            Attach::Busy => return Outcome::DidNotStart,
            Attach::Start if ours => return ended_or(&mut started, Outcome::DidNotStart),
            Attach::Start => return Outcome::DidNotStart,
            Attach::Stopped if ours => return ended_or(&mut started, Outcome::Stopped),
            Attach::Stopped => return Outcome::Stopped,
            Attach::Refused(why) => return Outcome::Failed(why),
        }
    }
}

/// The player the window started served the pipe and then was not there (the pipe was gone as the
/// window reached it) or closed its end of the connection before it answered: if it has ended, its
/// exit code is why (it crashed once it served the pipe, say), and the window says so; else it is
/// `otherwise`.
fn ended_or(started: &mut Started, otherwise: Outcome) -> Outcome {
    match spawn::exit_code(&mut started.process, EXIT_READ_WAIT) {
        Some(code) => Outcome::PlayerExited(code),
        None => otherwise,
    }
}

/// What the window says when the connection to the player closed with no goodbye: if the player has
/// ended by now, how (it crashed, say: its exit code says what happened, and a crash writes nothing
/// to `headless.log`), else only that it stopped.
fn lost_words(player: Option<&mut PlayerProcess>) -> String {
    match player.and_then(|player| player.exit_code(EXIT_READ_WAIT)) {
        Some(code) => failure::lost_player_sentence(code),
        None => STOPPED_UNEXPECTEDLY.to_owned(),
    }
}

/// A named manual-reset event, not set. A player started with its name sets it
/// ([`control::signal_ready`]). Public for the real-program test (`tests/e2e_real_engine.rs`).
pub fn named_event(name: &str) -> io::Result<OwnedHandle> {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call; the handle it returns is ours.
    let event = unsafe { CreateEventW(None, true, false, PCWSTR(wide.as_ptr())) }.map_err(io::Error::from)?;
    // SAFETY: a valid handle we own from here on.
    Ok(unsafe { OwnedHandle::from_raw_handle(event.0) })
}

/// A name for the event a player started now signals, which no other window's is.
fn ready_event_name() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("prestissimo-ready-{}-{}-{now}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

/// Starts the player: this program with `--headless --ready <a new named event>`, and `--open <a
/// plugin id>` when the window opens in that plugin's mode ([`control::player_args`]), through the
/// one way the player is started ([`spawn::spawn_detached`]). It inherits this process's
/// environment, so `PRESTISSIMO_DEMO` applies to a player started here. It runs from the program's
/// own folder, so it never holds one of the user's open.
pub fn start_player(open: Option<&str>) -> io::Result<Started> {
    let exe = std::env::current_exe()?;
    let name = ready_event_name();
    let ready = named_event(&name)?;
    let args = control::player_args(&name, open);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let spawned = spawn::spawn_detached(&exe, &args, exe.parent())?;
    Ok(Started { ready, process: spawned.process })
}

/// The terminal's mode, as the window takes it and gives it back. The real one is [`RealConsole`];
/// a test's counts.
pub trait Console: Send + Sync + 'static {
    /// Takes the terminal: raw mode, the alternate screen, no cursor. On an error it has left the
    /// terminal as it found it.
    fn enter(&self) -> io::Result<()>;
    /// Gives the terminal back as it was. Called once, and only after `enter` succeeded.
    fn restore(&self);
}

/// This process's console.
pub struct RealConsole;

impl Console for RealConsole {
    fn enter(&self) -> io::Result<()> {
        use crossterm::cursor::Hide;
        use crossterm::event::EnableFocusChange;
        use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen};
        enable_raw_mode()?;
        // Writing a command to a console turns its escape sequences on: the player's frames are
        // written as they are. The terminal is asked to say when the window gains focus (the
        // console reports it whatever is asked, and a terminal that cannot just says nothing).
        if let Err(e) = crossterm::execute!(io::stdout(), EnterAlternateScreen, Hide, EnableFocusChange) {
            let _ = disable_raw_mode();
            return Err(e);
        }
        Ok(())
    }

    fn restore(&self) {
        use crossterm::cursor::Show;
        use crossterm::event::DisableFocusChange;
        use crossterm::terminal::{disable_raw_mode, LeaveAlternateScreen};
        let _ = crossterm::execute!(io::stdout(), DisableFocusChange, Show, LeaveAlternateScreen);
        let _ = disable_raw_mode();
    }
}

/// What a [`RawScreen`] and a panic hook share.
struct Shared<C> {
    console: C,
    state: AtomicU8,
}

impl<C: Console> Shared<C> {
    const FREE: u8 = 0;
    const TAKEN: u8 = 1;
    const GIVEN_BACK: u8 = 2;

    fn enter(&self) -> io::Result<()> {
        if self.state.load(Ordering::Acquire) != Self::FREE {
            return Ok(());
        }
        self.console.enter()?;
        self.state.store(Self::TAKEN, Ordering::Release);
        Ok(())
    }

    /// Gives the terminal back if it was taken and not given back yet: exactly once, whichever
    /// of the guard and the panic hook comes first.
    fn restore(&self) {
        if self.state.compare_exchange(Self::TAKEN, Self::GIVEN_BACK, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            self.console.restore();
        }
    }
}

/// The terminal, taken by the window and given back as this drops, on every way out (a panic
/// unwinding included).
pub struct RawScreen<C: Console> {
    shared: Arc<Shared<C>>,
}

impl<C: Console> RawScreen<C> {
    /// A guard over `console`, which it has not taken yet ([`RawScreen::enter`]).
    pub fn new(console: C) -> RawScreen<C> {
        RawScreen { shared: Arc::new(Shared { console, state: AtomicU8::new(Shared::<C>::FREE) }) }
    }

    /// Takes the terminal, once: taking it again does nothing.
    pub fn enter(&self) -> io::Result<()> {
        self.shared.enter()
    }

    /// Gives the terminal back now, if it was taken and not given back yet.
    pub fn restore(&self) {
        self.shared.restore();
    }

    /// What gives the terminal back, for a panic hook: it reaches the same once-only rule as this
    /// guard, so the terminal is never given back twice.
    pub fn restorer(&self) -> impl Fn() + Send + Sync + 'static {
        let shared = Arc::clone(&self.shared);
        move || shared.restore()
    }
}

impl<C: Console> Drop for RawScreen<C> {
    fn drop(&mut self) {
        self.shared.restore();
    }
}

/// The terminal's input: its events, one at a time.
pub trait Keys: Send + 'static {
    /// The next event; waits for one. An error means the console is gone.
    fn next(&mut self) -> io::Result<TermEvent>;
    /// Whether more input is already waiting behind the event just read.
    fn more_waiting(&mut self) -> bool;
}

/// This process's console input.
pub struct ConsoleKeys;

impl Keys for ConsoleKeys {
    fn next(&mut self) -> io::Result<TermEvent> {
        crossterm::event::read()
    }

    fn more_waiting(&mut self) -> bool {
        crossterm::event::poll(Duration::ZERO).unwrap_or(false)
    }
}

/// What the window reads and writes besides the connection.
pub struct Io {
    /// Where the player's frames go: the terminal.
    pub out: Box<dyn Write + Send>,
    /// The console's events.
    pub keys: Box<dyn Keys>,
    /// Where a closing sentence goes, once the terminal is back.
    pub said: Box<dyn Write + Send>,
}

/// How an attached window ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ending {
    /// The player's last word.
    Bye(Bye),
    /// The connection ended with no goodbye.
    Lost,
    /// The terminal could not be written to.
    ScreenGone,
    /// The console could not be read.
    InputGone,
    /// A thread panicked.
    Panicked,
    /// A thread ended with nothing to say (the player went; the other thread says how).
    Quiet,
}

/// Reports how a thread ended when it drops, a panic's unwinding included.
struct Report {
    to: Sender<Ending>,
    ending: Ending,
}

impl Drop for Report {
    fn drop(&mut self) {
        let _ = self.to.send(self.ending);
    }
}

/// Writes the player's frames to the terminal as they come, until its goodbye or the end of the
/// connection. A copy the player asks for is written as OSC 52, whole and on its own, after the
/// frame before it and before the one after.
fn show(reader: Box<dyn Read + Send>, out: &mut dyn Write) -> Ending {
    // One read takes a whole frame, header and all.
    let mut reader = BufReader::with_capacity(64 << 10, reader);
    loop {
        match read_output(&mut reader) {
            Ok(WindowOutput::Frame(bytes)) => {
                if out.write_all(&bytes).and_then(|()| out.flush()).is_err() {
                    return Ending::ScreenGone;
                }
            }
            Ok(WindowOutput::Copy(text)) => {
                if out.write_all(&osc52(&text)).and_then(|()| out.flush()).is_err() {
                    return Ending::ScreenGone;
                }
            }
            Ok(WindowOutput::Bye(why)) => return Ending::Bye(why),
            Err(_) => return Ending::Lost,
        }
    }
}

/// Sends the console's events to the player, one line each, until the console is gone or the
/// player is. A player that is gone says so on the other thread, which reads what it sent last
/// (a goodbye, say): this one never decides that.
fn send_keys(mut writer: Box<dyn Write + Send>, mut keys: Box<dyn Keys>) -> Ending {
    loop {
        let event = match keys.next() {
            Ok(event) => event,
            Err(_) => return Ending::InputGone,
        };
        let Some(input) = to_input(event, || keys.more_waiting()) else { continue };
        let mut line = serde_json::to_string(&input).expect("an input always encodes");
        line.push('\n');
        if writer.write_all(line.as_bytes()).is_err() {
            return Ending::Quiet;
        }
    }
}

/// An attached window: shows the player on the terminal until it ends.
fn relay(attached: Attached, mut out: Box<dyn Write + Send>, keys: Box<dyn Keys>) -> Ending {
    let Attached { reader, writer, .. } = attached;
    let (to, ends) = mpsc::channel();
    let output = Report { to: to.clone(), ending: Ending::Panicked };
    let input = Report { to, ending: Ending::Panicked };
    let spawned = std::thread::Builder::new().name("window-output".into()).spawn(move || {
        let mut report = output;
        report.ending = show(reader, &mut out);
    });
    if spawned.is_err() {
        return Ending::Panicked;
    }
    let spawned = std::thread::Builder::new().name("window-input".into()).spawn(move || {
        let mut report = input;
        report.ending = send_keys(writer, keys);
    });
    if spawned.is_err() {
        return Ending::Panicked;
    }
    loop {
        match ends.recv() {
            Ok(Ending::Quiet) => {}
            Ok(ending) => return ending,
            // Every thread has ended and none had a word to say.
            Err(_) => return Ending::Lost,
        }
    }
}

/// Says `text` on its own line, ignoring a terminal that cannot be written to.
fn say(said: &mut dyn Write, text: &str) {
    let _ = writeln!(said, "{text}");
}

/// The window, over what [`run`] gives it and a test replaces: `screen` (the terminal's mode),
/// `io`, `start` (starts a player), and `connect`, which attaches (see [`connect`]), calling the
/// `start` it is given when it needs a player. The terminal is taken as soon as the player has
/// been started, while it starts, and given back before anything is said. Returns the exit code.
pub fn run_on<C: Console>(
    screen: RawScreen<C>,
    io: Io,
    mut start: impl FnMut() -> io::Result<Started>,
    connect: impl FnOnce(&mut dyn FnMut() -> io::Result<Started>) -> Outcome,
) -> i32 {
    let Io { out, keys, mut said } = io;
    let outcome = {
        // The player first, then the terminal: the player takes its time while this does.
        let mut starting = || {
            let started = start()?;
            // A terminal that cannot be taken is told of below, whatever the player does.
            let _ = screen.enter();
            Ok(started)
        };
        connect(&mut starting)
    };
    let mut attached = match outcome {
        Outcome::Attached(attached) => match screen.enter() {
            Ok(()) => attached,
            Err(e) => {
                drop(screen);
                say(&mut *said, &format!("Prestissimo could not use this terminal: {e}."));
                return 1;
            }
        },
        Outcome::OlderWindow => return stop(screen, &mut *said, OLDER_WINDOW),
        Outcome::DidNotStart => return stop(screen, &mut *said, DID_NOT_START),
        Outcome::PlayerExited(code) => return stop(screen, &mut *said, &failure::player_exit_sentence(code)),
        Outcome::Stopped => return stop(screen, &mut *said, STOPPED_UNEXPECTEDLY),
        Outcome::Failed(why) => return stop(screen, &mut *said, &why),
    };
    // Kept past the relay, for a player that ends with no goodbye.
    let mut player = attached.player.take();
    let ending = relay(attached, out, keys);
    // The terminal is back before a word is said, so the words are seen.
    drop(screen);
    match ending {
        Ending::Bye(Bye::Quit) => 0,
        Ending::Bye(Bye::OpenedElsewhere) => {
            say(&mut *said, OPENED_ELSEWHERE);
            0
        }
        // The tab stays open to be read: a window that vanished in an update would look like a
        // crash, with the music still playing.
        Ending::Bye(Bye::Replaced) => {
            say(&mut *said, REPLACED_BY_A_NEWER_BUILD);
            1
        }
        Ending::Lost => {
            say(&mut *said, &lost_words(player.as_mut()));
            1
        }
        // The terminal or the console is gone, or a panic said its piece: nobody to tell.
        Ending::ScreenGone | Ending::InputGone | Ending::Panicked | Ending::Quiet => 1,
    }
}

/// Gives the terminal back, says `text`, and the window's exit code for a start that came to
/// nothing.
fn stop<C: Console>(screen: RawScreen<C>, said: &mut dyn Write, text: &str) -> i32 {
    drop(screen);
    say(said, text);
    1
}

/// The window: attaches to the player, starting one when none runs, and shows it on this
/// terminal until it ends. Returns the exit code: 0 when the player quit or another window took
/// the screen, and 1 for anything that went wrong (a new build replacing the player included), so a
/// terminal that closes its tab on success leaves what went wrong to be read.
pub fn run(open: Option<String>) -> i32 {
    let size = match crossterm::terminal::size() {
        Ok(size) => size,
        Err(e) => {
            println!("Prestissimo needs a terminal to open in: {e}.");
            return 1;
        }
    };
    let screen = RawScreen::new(RealConsole);
    // A panic gives the terminal back before it says what happened, or its words are lost with
    // the alternate screen.
    let restore = screen.restorer();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        previous(info);
    }));
    let io = Io { out: Box::new(io::stdout()), keys: Box::new(ConsoleKeys), said: Box::new(io::stdout()) };
    let (name, build) = (prestissimo_protocol::control::pipe_name(), build::id());
    run_on(screen, io, || start_player(open.as_deref()), |start| connect(&name, build, size, open.as_deref(), start, PLAYER_READY_WAIT))
}

/// A terminal event as the player takes it, as a window's input. The Windows console delivers a
/// paste as key events, all at once: a Tab with more input already waiting right behind it
/// (`more_waiting`, asked only for a Tab) is part of a paste, not the user leaving the search box.
/// A Tab typed alone has nothing behind it yet (not even its own key release). Only the window's
/// console can tell, so the window works it out and sends it with the key. The window gaining
/// focus is the person coming back to it ([`WindowInput::Focused`]); losing it means nothing.
pub fn to_input(ev: TermEvent, more_waiting: impl FnOnce() -> bool) -> Option<WindowInput> {
    match ev {
        TermEvent::Key(k) => {
            let pasted = k.code == TermKeyCode::Tab && k.kind != KeyEventKind::Release && more_waiting();
            Some(WindowInput::Key(key(k, pasted)))
        }
        TermEvent::Resize(width, height) => Some(WindowInput::Resize { width, height }),
        TermEvent::FocusGained => Some(WindowInput::Focused),
        // The mouse, a paste as text and focus going elsewhere were never the player's.
        _ => None,
    }
}

fn key(k: KeyEvent, pasted: bool) -> Key {
    let code = match k.code {
        TermKeyCode::Backspace => KeyCode::Backspace,
        TermKeyCode::Enter => KeyCode::Enter,
        TermKeyCode::Left => KeyCode::Left,
        TermKeyCode::Right => KeyCode::Right,
        TermKeyCode::Up => KeyCode::Up,
        TermKeyCode::Down => KeyCode::Down,
        TermKeyCode::Home => KeyCode::Home,
        TermKeyCode::End => KeyCode::End,
        TermKeyCode::PageUp => KeyCode::PageUp,
        TermKeyCode::PageDown => KeyCode::PageDown,
        TermKeyCode::Tab => KeyCode::Tab,
        TermKeyCode::BackTab => KeyCode::BackTab,
        TermKeyCode::Delete => KeyCode::Delete,
        TermKeyCode::Insert => KeyCode::Insert,
        TermKeyCode::F(n) => KeyCode::F(n),
        TermKeyCode::Char(c) => KeyCode::Char(c),
        TermKeyCode::Esc => KeyCode::Esc,
        TermKeyCode::CapsLock => KeyCode::CapsLock,
        TermKeyCode::ScrollLock => KeyCode::ScrollLock,
        TermKeyCode::NumLock => KeyCode::NumLock,
        TermKeyCode::PrintScreen => KeyCode::PrintScreen,
        TermKeyCode::Pause => KeyCode::Pause,
        TermKeyCode::Menu => KeyCode::Menu,
        TermKeyCode::KeypadBegin => KeyCode::KeypadBegin,
        // Media and modifier keys alone mean nothing to the player.
        _ => KeyCode::Null,
    };
    let kind = match k.kind {
        KeyEventKind::Press => KeyKind::Press,
        KeyEventKind::Repeat => KeyKind::Repeat,
        KeyEventKind::Release => KeyKind::Release,
    };
    Key { code, modifiers: k.modifiers.bits(), kind, pasted }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process that ends with `code` (or is about to), as a player that crashed does.
    fn exited_with(code: i32) -> PlayerProcess {
        let child = std::process::Command::new("cmd").args(["/C", &format!("exit {code}")]).spawn().expect("starting cmd");
        PlayerProcess::of(OwnedHandle::from(child))
    }

    /// A player that was attached and then ended with no goodbye is told by how it ended: a crash by
    /// its own words (not by a log it never wrote), an ordinary end or one that has not happened by
    /// the log, and one nobody could open the process of as before.
    #[test]
    fn a_player_that_ended_with_no_goodbye_is_told_by_its_exit_code() {
        let code = |code: u32| lost_words(Some(&mut exited_with(code as i32)));
        assert_eq!(code(failure::STATUS_ACCESS_VIOLATION), failure::CRASHED);
        assert_eq!(code(failure::STATUS_DLL_NOT_FOUND), failure::MISSING_DLL);
        assert_eq!(code(0), STOPPED_UNEXPECTEDLY);
        assert_eq!(code(1), STOPPED_UNEXPECTEDLY);
        assert!(code(101).starts_with("Prestissimo stopped with code 0x00000065. "));
        assert_eq!(lost_words(None), STOPPED_UNEXPECTEDLY, "no process to ask");
        // A process that runs (an event nothing sets stands in) is only one that stopped answering,
        // and is not waited on for long.
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.expect("an event");
        // SAFETY: a valid handle we own from here on.
        let mut running = PlayerProcess::of(unsafe { OwnedHandle::from_raw_handle(event.0) });
        let t = Instant::now();
        assert_eq!(lost_words(Some(&mut running)), STOPPED_UNEXPECTEDLY);
        assert!(t.elapsed() < EXIT_READ_WAIT + Duration::from_secs(2), "{:?}", t.elapsed());
    }

    /// A copy the player asks for is written to the terminal as OSC 52, on its own: after the frame
    /// before it and before the one after, never inside either.
    #[test]
    fn a_copy_is_written_to_the_terminal_as_osc_52_between_frames() {
        let mut wire = Vec::new();
        for message in [
            WindowOutput::Frame(b"\x1b[2Jone".to_vec()),
            WindowOutput::Copy("https://music.apple.com/us/song/x/1".into()),
            WindowOutput::Frame(b"\x1b[Htwo".to_vec()),
        ] {
            prestissimo_protocol::window::write_output(&mut wire, &message).unwrap();
        }
        let mut terminal = Vec::new();
        assert_eq!(show(Box::new(Cursor::new(wire)), &mut terminal), Ending::Lost, "the stream ends after the last message");
        assert_eq!(terminal, b"\x1b[2Jone\x1b]52;c;aHR0cHM6Ly9tdXNpYy5hcHBsZS5jb20vdXMvc29uZy94LzE=\x1b\\\x1b[Htwo");
    }

    /// A terminal that cannot be written to ends the window, for a copy as for a frame.
    #[test]
    fn a_copy_that_cannot_be_written_ends_the_window() {
        struct Gone;
        impl Write for Gone {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut wire = Vec::new();
        prestissimo_protocol::window::write_output(&mut wire, &WindowOutput::Copy("a".into())).unwrap();
        assert_eq!(show(Box::new(Cursor::new(wire)), &mut Gone), Ending::ScreenGone);
    }

    /// What the player's answer to an `Attach` means for a window: a player of another build, one
    /// that cannot read the request, and one on its way out are each replaced by a new player;
    /// a busy one is asked again; anything else is the answer.
    #[test]
    fn the_answer_to_an_attach_says_whether_a_new_player_is_needed() {
        let error = |message: &str| ControlResponse::Error { message: message.into() };
        assert!(matches!(classify(ControlResponse::Ok), Ok(())));
        for starts in [OTHER_BUILD, SHUTTING_DOWN, HANDING_OVER, "malformed request: unknown variant `attach`, expected one of `now_playing`"] {
            assert!(matches!(classify(error(starts)), Err(Attach::Start)), "{starts}");
        }
        assert!(matches!(classify(error(BUSY_MESSAGE)), Err(Attach::Busy)));
        assert!(matches!(classify(error(control::NO_SCREEN)), Err(Attach::Refused(why)) if why == control::NO_SCREEN));
        assert!(matches!(classify(ControlResponse::NowPlaying { now: None, build: None }), Err(Attach::Refused(_))));
    }
}
