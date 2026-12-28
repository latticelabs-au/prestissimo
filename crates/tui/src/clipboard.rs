//! Putting text on the clipboard, and saying honestly how it went.
//!
//! A copy is [`copy`], run on a worker's thread (never the UI thread: Windows lets another program
//! hold the clipboard, and the write waits for it for up to a second). On Windows it writes
//! CF_UNICODETEXT through the Win32 clipboard API, in this process, as helix, yazi, television,
//! lazygit and arboard do: `OpenClipboard` retried with a backoff while another program has it
//! open, `EmptyClipboard`, `SetClipboardData` (the memory is freed on failure only: Windows owns it
//! after a success), and `CloseClipboard` always, whatever happens in between. Then it checks the
//! copy landed ([`copy_with`]): the clipboard's sequence number moved on, and the text reads back
//! the same.
//!
//! The write is made by a thread of its own, which holds a message-only window as the clipboard's
//! owner and pumps its messages for as long as the player runs (or until nothing can ask it for a
//! copy any more, [`thread::Queue`]). The owner stays after the write:
//! the programs that carry the clipboard to another machine (Remote Desktop, AnyDesk, TeamViewer,
//! Azure Virtual Desktop) skip a clipboard with no owner, and sample it some 230 ms after a write,
//! so a window destroyed at once would leave them nothing to forward. A program that empties the
//! clipboard while this window owns it sends the window a message and waits, so the thread answers
//! its messages even while it waits for the clipboard. The worker that asked waits for the thread,
//! never the UI thread.
//!
//! How it went is an [`Outcome`]. A write Windows took (its sequence number moved) is never sent to
//! the window as well, whether it reads back the same ([`Outcome::Copied`]), another program
//! changed the clipboard at once ([`Outcome::Replaced`]) or it could not be checked
//! ([`Outcome::Unverified`]): two writes close together make Remote Desktop's clipboard drop one,
//! and a program that listens to the clipboard, which is what keeps the read-back from being made,
//! is the very setting that rule is for. Only a write that did not happen ([`Outcome::Failed`]) is
//! asked of the window attached, if one is, as OSC 52 written by the window's own terminal
//! ([`finish`]), once. The status line says which way it went, and says "copied" only for a copy
//! that read back the same.
//!
//! The one exception is a window in another Windows session than the player's ([`Window::Elsewhere`]):
//! each session has a clipboard of its own, so what the player writes is not what that window's user
//! pastes from, and a write would only replace what the player's own session holds (a Remote Desktop
//! session's clipboard goes on to the machine at the other end). So the player does not write at all
//! when it knows of such a window ([`copy_for`], which answers [`Reason::OtherSession`]), and
//! [`finish`] asks that window whatever the outcome, which also covers a write that landed while
//! the window was attaching.
//!
//! A copy is made once or not at all, and what is said of it is true of what was done ([`thread`]):
//! one that the thread has not begun when the worker's wait runs out is cancelled, and the thread
//! leaves it, so a copy told as failed (and asked of the window) is never also made. One that the
//! thread has begun is waited for a little longer, and when it still has not answered it is
//! [`Outcome::Unverified`], which the window is never asked for.
//!
//! The logic (what an outcome is, what it says, when a copy goes to the window, how the thread is
//! started, asked, waited for and given up on) sits behind the [`Clipboard`] and [`thread::Os`]
//! traits, so tests run it on a fake clipboard and a fake thread. The Windows ones are the code at
//! the bottom of this file; elsewhere there is no clipboard, and every copy fails saying so.
//!
//! The text copied is the user's: it is never logged and never in a `Debug` form here.

use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

pub mod thread;

/// How long a copy waits for another program to let go of the clipboard, in all.
pub const OPEN_BUDGET: Duration = Duration::from_millis(1000);
/// How long reading the text back to check it waits for the clipboard: a program that listens to
/// the clipboard (a manager, Remote Desktop) opens it right after every write.
pub const READ_BACK_BUDGET: Duration = Duration::from_millis(250);
/// The first wait between two tries to open the clipboard, doubled each time up to [`LONGEST_WAIT`].
const FIRST_WAIT: Duration = Duration::from_millis(5);
const LONGEST_WAIT: Duration = Duration::from_millis(100);
/// Win32's `ERROR_ACCESS_DENIED`, which `OpenClipboard` answers while another program has the
/// clipboard open (and when the process has no access to it).
const ERROR_ACCESS_DENIED: u32 = 5;

/// How a copy went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Windows took the text, and it reads back the same.
    Copied,
    /// Windows took the text, and another program changed the clipboard at once: what it holds
    /// now is not this text.
    Replaced,
    /// Windows took the text (its sequence number moved), and the copy could not be checked: the
    /// failure is why. Nothing else is known to have changed the clipboard.
    Unverified(Failure),
    /// The text was not put on the clipboard.
    Failed(Failure),
}

impl Outcome {
    /// Whether Windows took the text ([`Outcome::Copied`], [`Outcome::Replaced`] by another program
    /// after it, or [`Outcome::Unverified`]): nothing is sent to a window then, since a second
    /// write close behind the first is what Remote Desktop's clipboard drops. The exception is a
    /// window in another Windows session ([`Window::Elsewhere`]), which [`finish`] asks anyway: the
    /// write went to the clipboard of the player's own session, which is not that window's.
    pub fn landed(&self) -> bool {
        !matches!(self, Outcome::Failed(_))
    }

    /// The outcome in plain words, for a status line and for the log.
    pub fn words(&self) -> String {
        match self {
            Outcome::Copied => "it was copied".into(),
            Outcome::Replaced => "another program replaced the clipboard at once".into(),
            Outcome::Unverified(failure) => format!("it was set, but could not be checked: {}", failure.words()),
            Outcome::Failed(failure) => failure.words(),
        }
    }
}

/// Why a text was not put on the clipboard (or could not be checked), and the Win32 error behind
/// it (0 when Windows gave none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub reason: Reason,
    pub code: u32,
}

/// What kept the text from the clipboard, or from being checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Another program had the clipboard open for the whole wait; `holder` is its program when
    /// Windows names one (`GetOpenClipboardWindow`, then its process).
    Busy { holder: Option<String> },
    /// This process may not use the clipboard at all (its window station has none): nothing
    /// waiting will change that.
    NoAccess,
    /// Windows had no memory for the text.
    OutOfMemory,
    /// Windows said it was set, and the sequence number did not move.
    Unchanged,
    /// There is no clipboard here (not Windows).
    Unavailable,
    /// The clipboard's thread did not answer in time.
    NoAnswer,
    /// The window attached runs in another Windows session than the player, which has a clipboard
    /// of its own: nothing was written (see [`copy_for`]).
    OtherSession,
    /// It read back as other text, and the sequence number shows nothing else changed it.
    ReadBackDiffers,
    /// It held no text when read back, and the sequence number shows nothing else changed it.
    ReadBackNoText,
    /// Another Win32 call refused: its name and Windows' own words for the error.
    Windows { call: &'static str, words: String },
}

impl Failure {
    pub fn new(reason: Reason, code: u32) -> Failure {
        Failure { reason, code }
    }

    /// The reason in plain words.
    pub fn words(&self) -> String {
        match &self.reason {
            Reason::Busy { holder: Some(program) } => format!("the clipboard is busy: {program} has it open"),
            Reason::Busy { holder: None } => "the clipboard is busy: another program has it open".into(),
            Reason::NoAccess => "this program has no access to the clipboard here".into(),
            Reason::OutOfMemory => "Windows has no memory left for it".into(),
            Reason::Unchanged => "Windows did not change the clipboard".into(),
            Reason::Unavailable => "there is no clipboard here".into(),
            Reason::NoAnswer => "the clipboard did not answer in time".into(),
            Reason::OtherSession => "the window and the player run in different Windows sessions, each with a clipboard of its own".into(),
            Reason::ReadBackDiffers => "it read back as other text, though nothing else changed the clipboard".into(),
            Reason::ReadBackNoText => "it held no text when read back, though nothing else changed the clipboard".into(),
            Reason::Windows { call, words } => format!("Windows refused ({call}: {words})"),
        }
    }
}

/// The clipboard as a copy uses it, behind a trait so tests give it a fake.
pub trait Clipboard {
    /// The clipboard's sequence number, which moves on each time it changes. 0 when this process
    /// may not use the clipboard (or nothing has changed it yet in this window station).
    fn sequence(&mut self) -> u32;
    /// Replaces what the clipboard holds with `text`, waiting for another program to let go of it.
    fn set(&mut self, text: &str) -> Result<(), Failure>;
    /// The text the clipboard holds now (None when it holds none), or why it could not be read.
    fn get(&mut self) -> Result<Option<String>, Failure>;
}

/// Puts `text` on `clipboard` and checks it landed: the sequence number moved on, and the text
/// reads back the same.
///
/// - A sequence number of 0 before the write is not taken for no access: Microsoft says only that 0
///   is what a process without access gets, and a window station's counter can also be 0 until the
///   first change. The write is tried. It is no access when Windows refuses it for lack of access
///   while the number is 0, or when the number is still 0 after Windows took the text.
/// - A clipboard that cannot be read back, or reads back other text, is [`Outcome::Replaced`] only
///   when the sequence number moved again meanwhile (another program changed it). Otherwise nothing
///   else touched it and the copy is [`Outcome::Unverified`], with the reason.
pub fn copy_with(clipboard: &mut impl Clipboard, text: &str) -> Outcome {
    let before = clipboard.sequence();
    if let Err(failure) = clipboard.set(text) {
        // Windows refuses a process with no access to the clipboard with "access denied", the same
        // answer a busy clipboard gets: with the number at 0, and no program named as holding it,
        // it is the lack of access.
        let no_access = before == 0 && failure.code == ERROR_ACCESS_DENIED && !matches!(failure.reason, Reason::Busy { holder: Some(_) });
        return Outcome::Failed(if no_access { Failure::new(Reason::NoAccess, failure.code) } else { failure });
    }
    let set = clipboard.sequence();
    if set == 0 {
        return Outcome::Failed(Failure::new(Reason::NoAccess, 0));
    }
    if set == before {
        return Outcome::Failed(Failure::new(Reason::Unchanged, 0));
    }
    // A clipboard holds a string up to its first NUL.
    let stored = text.split('\0').next().unwrap_or_default();
    let read = clipboard.get();
    if matches!(&read, Ok(Some(held)) if held == stored) {
        return Outcome::Copied;
    }
    if clipboard.sequence() != set {
        return Outcome::Replaced;
    }
    Outcome::Unverified(match read {
        Ok(Some(_)) => Failure::new(Reason::ReadBackDiffers, 0),
        Ok(None) => Failure::new(Reason::ReadBackNoText, 0),
        Err(failure) => failure,
    })
}

/// The waits between tries to open the clipboard, for `budget` in all: 5 ms, doubling up to 100 ms
/// (Chromium and arboard retry from 5 ms), the last one cut to what is left.
pub fn waits(budget: Duration) -> impl Iterator<Item = Duration> {
    let mut next = FIRST_WAIT;
    let mut left = budget;
    std::iter::from_fn(move || {
        if left.is_zero() {
            return None;
        }
        let wait = next.min(left);
        left -= wait;
        next = (next * 2).min(LONGEST_WAIT);
        Some(wait)
    })
}

/// Tries `try_open` again, `wait`ing the [`waits`] of `budget` between tries, until it works or the
/// budget is spent: then `give_up` makes the failure from the last error. The Win32 calls are
/// passed in, so tests run the loop with none.
pub fn retry_open<T, E>(budget: Duration, mut try_open: impl FnMut() -> Result<T, E>, mut wait: impl FnMut(Duration), give_up: impl FnOnce(E) -> Failure) -> Result<T, Failure> {
    let mut waits = waits(budget);
    loop {
        let error = match try_open() {
            Ok(opened) => return Ok(opened),
            Err(error) => error,
        };
        match waits.next() {
            Some(pause) => wait(pause),
            None => return Err(give_up(error)),
        }
    }
}

/// What a clipboard that would not open for the whole wait comes to. `holder` is the program that
/// has it open, when Windows names one. `OpenClipboard` answers "access denied" both for a
/// clipboard another program has open and for one this process may not use; a program that opened
/// it with no window (`OpenClipboard(NULL)`, as PowerShell's `Set-Clipboard` and `clip.exe` do) has
/// no window for Windows to name, so with "access denied" and no holder the clipboard is busy with
/// a program Windows does not name. `other` makes the failure for any other error.
pub fn busy_or(code: u32, holder: Option<String>, other: impl FnOnce() -> Failure) -> Failure {
    match holder {
        Some(program) => Failure::new(Reason::Busy { holder: Some(program) }, code),
        None if code == ERROR_ACCESS_DENIED => Failure::new(Reason::Busy { holder: None }, code),
        None => other(),
    }
}

/// What a copy came to on a worker's thread, for the app to finish ([`finish`]). It carries the
/// text so the app can send it to the window; its `Debug` shows only lengths.
#[derive(Clone, PartialEq, Eq)]
pub struct Finished {
    text: String,
    outcome: Outcome,
    /// What the status line says when it was copied.
    said: String,
    /// What was copied, in words that follow "copy" ("the link", "the update command").
    what: String,
}

impl Finished {
    pub fn new(text: String, outcome: Outcome, said: impl Into<String>, what: impl Into<String>) -> Finished {
        Finished { text, outcome, said: said.into(), what: what.into() }
    }

    pub fn outcome(&self) -> &Outcome {
        &self.outcome
    }
}

impl fmt::Debug for Finished {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // What was copied is the user's, and `said` may carry it: only their lengths are shown.
        f.debug_struct("Finished")
            .field("text", &format_args!("{} bytes", self.text.len()))
            .field("outcome", &self.outcome)
            .field("said", &format_args!("{} bytes", self.said.len()))
            .field("what", &self.what)
            .finish()
    }
}

/// The window a copy may go to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    /// None is attached.
    None,
    /// One is attached, and the player's clipboard is the window's: it runs in the same Windows
    /// session, or one of them did not say which.
    Here,
    /// One is attached from another Windows session than the player's. Each session has its own
    /// clipboard, so what the player puts on its own is not the one the window's user pastes from:
    /// the player writes none for it ([`copy_for`]), and the window is asked.
    Elsewhere,
}

/// Finishes a copy and returns the status line for it.
///
/// - A write Windows took ([`Outcome::landed`]) is never sent to the window as well. The one
///   exception is a window in another Windows session ([`Window::Elsewhere`]): the player does not
///   write at all for one it knows of ([`copy_for`]), so a write that landed meets such a window
///   only when it attached while the write was made, and that write went to the clipboard of the
///   player's own session, which is not the window's.
/// - One that did not (it failed, or it reached another session's clipboard) is handed to
///   `to_window` when a window is attached, which asks that window's terminal to set the clipboard
///   (OSC 52): once. `to_window` says whether the window took it. The terminal only sets the
///   clipboard if it allows OSC 52, which nothing here can see, so the line says it was asked.
/// - The line puts what happened first and the reason after, since the status line is cut at the
///   window's width. It says "copied" only for [`Outcome::Copied`]: a copy that could not be
///   checked says so, in words of its own.
pub fn finish(done: Finished, window: Window, to_window: impl FnOnce(String) -> bool) -> String {
    let Finished { text, outcome, said, what } = done;
    let reaches_user = outcome.landed() && window != Window::Elsewhere;
    let sent = !reaches_user && window != Window::None && to_window(text);
    if sent {
        let reason = match &outcome {
            Outcome::Failed(failure) => failure.words(),
            _ => "the player's clipboard is in another Windows session than this window".into(),
        };
        return format!("Asked the terminal to copy {what} ({reason})");
    }
    match &outcome {
        _ if window == Window::Elsewhere && outcome.landed() => format!("Could not copy {what}: it went to the clipboard of the player's Windows session, which is not this window's"),
        Outcome::Copied => said,
        Outcome::Replaced => format!("Could not copy {what}: {}", outcome.words()),
        Outcome::Unverified(failure) => format!("{} was set on the clipboard but not checked: {}", capital(&what), failure.words()),
        Outcome::Failed(failure) => format!("Could not copy {what}: {}", failure.words()),
    }
}

/// `text` with its first letter in capitals.
fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// Whether the process's job limits the clipboard (a job can forbid reads and writes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    NotInJob,
    Allows,
    Forbids { read: bool, write: bool },
    Unknown,
}

impl Job {
    fn words(self) -> &'static str {
        match self {
            Job::NotInJob => "no job",
            Job::Allows => "a job that allows the clipboard",
            Job::Forbids { read: false, write: true } => "a job that forbids clipboard writes",
            Job::Forbids { read: true, write: false } => "a job that forbids clipboard reads",
            Job::Forbids { read: true, write: true } => "a job that forbids clipboard reads and writes",
            Job::Forbids { read: false, write: false } => "a job that allows the clipboard",
            Job::Unknown => "a job that could not be read",
        }
    }
}

/// Whether the window that owns the clipboard could be made: without it Windows refuses the write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerWindow {
    /// It was made.
    Made,
    /// The thread that makes it said it could not.
    NotMade,
    /// Not known: the thread did not answer in time (it may have made the window since), or no
    /// thread was asked.
    NotKnown,
}

impl OwnerWindow {
    fn words(self) -> &'static str {
        match self {
            OwnerWindow::Made => "owner window made",
            OwnerWindow::NotMade => "no owner window",
            OwnerWindow::NotKnown => "owner window not known",
        }
    }
}

/// What explains a copy that did not work, read from the process that tried: its window station
/// (each has a clipboard of its own), its session, the session of the window attached, whether the
/// owner window could be made, and its job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnosis {
    pub window_station: Option<String>,
    pub session: Option<u32>,
    /// The Windows session of the window attached, when one is and said ([`note_window_session`]).
    pub window_session: Option<u32>,
    pub owner_window: OwnerWindow,
    pub job: Job,
}

/// The one line `headless.log` gets for a copy that did not come out as [`Outcome::Copied`]: what
/// happened, the Win32 error, the window station, the session, the window's session, whether the
/// owner window was made and whether the job forbids clipboard writes. Never the text.
pub fn log_line(outcome: &Outcome, diagnosis: &Diagnosis) -> String {
    let (what, code) = match outcome {
        Outcome::Failed(failure) => (format!("the clipboard was not set: {}", failure.words()), failure.code),
        Outcome::Unverified(failure) => (format!("the clipboard was set but could not be checked: {}", failure.words()), failure.code),
        Outcome::Replaced => ("the clipboard was set and another program changed it at once".to_owned(), 0),
        Outcome::Copied => ("the clipboard was set and read back the same".to_owned(), 0),
    };
    let code = if code != 0 { format!("Win32 error {code}") } else { "no Win32 error".to_owned() };
    let station = diagnosis.window_station.as_deref().unwrap_or("not known");
    let number = |session: Option<u32>| session.map_or_else(|| "not known".to_owned(), |s| s.to_string());
    let owner = diagnosis.owner_window.words();
    format!(
        "{what}; {code}; window station {station}; session {}; attached window's session {}; {owner}; {}",
        number(diagnosis.session),
        number(diagnosis.window_session),
        diagnosis.job.words()
    )
}

/// What no window session being known is, in [`WINDOW_SESSION`].
const NO_SESSION: u32 = u32::MAX;
/// The Windows session of the window attached, for the log line of a copy that did not work: the
/// app notes it as a window attaches and goes ([`note_window_session`]), and the worker that
/// copies reads it.
static WINDOW_SESSION: AtomicU32 = AtomicU32::new(NO_SESSION);

/// Notes the Windows session of the window attached (None: none is, or it did not say).
pub fn note_window_session(session: Option<u32>) {
    WINDOW_SESSION.store(session.unwrap_or(NO_SESSION), Ordering::Relaxed);
}

/// The Windows session of the window attached, when one is and said.
#[cfg_attr(not(windows), allow(dead_code))]
fn window_session() -> Option<u32> {
    Some(WINDOW_SESSION.load(Ordering::Relaxed)).filter(|&session| session != NO_SESSION)
}

/// Makes a copy for the window the player has now. When that window runs in another Windows session
/// than the player ([`Window::Elsewhere`]) nothing is written: each session has a clipboard of its
/// own, so the player's is not the one that window's user pastes from, and the write would only
/// replace what the player's own session holds (a Remote Desktop session's clipboard goes on to the
/// machine at the other end). The copy comes to [`Reason::OtherSession`], which [`finish`] always
/// hands to the window. Otherwise `write` makes it, and says what is known of the owner window.
pub fn copy_for(window: Window, write: impl FnOnce() -> (Outcome, OwnerWindow)) -> (Outcome, OwnerWindow) {
    if window == Window::Elsewhere {
        return (Outcome::Failed(Failure::new(Reason::OtherSession, 0)), OwnerWindow::NotKnown);
    }
    write()
}

/// The window the app has for a copy: `attached` says whether one is, and `window_session` is
/// the session it said it runs in. The player's own is read here.
pub fn window_for(attached: bool, window_session: Option<u32>) -> Window {
    window_for_sessions(attached, window_session, session())
}

/// [`window_for`] with the player's session given: a window is [`Window::Elsewhere`] only when both
/// sessions are known and differ.
pub fn window_for_sessions(attached: bool, window_session: Option<u32>, player_session: Option<u32>) -> Window {
    match (attached, window_session, player_session) {
        (false, ..) => Window::None,
        (true, Some(window), Some(player)) if window != player => Window::Elsewhere,
        (true, ..) => Window::Here,
    }
}

#[cfg(windows)]
pub use win32::{copy, session};

/// The Windows session this process runs in (None when Windows will not say: always, off Windows).
#[cfg(not(windows))]
pub fn session() -> Option<u32> {
    None
}

/// Puts `text` on the clipboard, checks it, and logs one line to `headless.log` when it did not
/// come out as copied. Runs on a worker's thread: it can wait a second or two for another program.
#[cfg(not(windows))]
pub fn copy(text: &str) -> Outcome {
    let _ = text;
    Outcome::Failed(Failure::new(Reason::Unavailable, 0))
}

#[cfg(windows)]
mod win32 {
    use super::thread::{serve, Clips, Os, Queue, Request, Starter};
    use super::*;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::{mpsc, OnceLock};
    use std::time::Instant;
    use windows::core::{w, BOOL, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, WPARAM};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, GetOpenClipboardWindow, IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::JobObjects::{
        IsProcessInJob, JobObjectBasicUIRestrictions, QueryInformationJobObject, JOBOBJECT_BASIC_UI_RESTRICTIONS, JOB_OBJECT_UILIMIT_READCLIPBOARD, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::StationsAndDesktops::{GetProcessWindowStation, GetUserObjectInformationW, UOI_NAME};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowThreadProcessId, MsgWaitForMultipleObjects, PeekMessageW, PostMessageW, TranslateMessage, HWND_MESSAGE, MSG,
        PM_REMOVE, QS_ALLINPUT, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    };

    /// The clipboard format of UTF-16 text (`CF_UNICODETEXT`).
    const CF_UNICODETEXT: u32 = 13;
    const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
    const ERROR_OUTOFMEMORY: u32 = 14;
    /// Posted to the owner window to say a copy is waiting in the thread's queue.
    const WM_COPY_WAITING: u32 = WM_APP + 2;

    /// The Win32 error in an error `windows` returned (its HRESULT is the error with the Win32
    /// facility on it).
    fn code_of(e: &windows::core::Error) -> u32 {
        let hresult = e.code().0 as u32;
        if hresult & 0xFFFF_0000 == 0x8007_0000 {
            hresult & 0xFFFF
        } else {
            hresult
        }
    }

    /// A call that refused, in words.
    fn refused(call: &'static str, e: &windows::core::Error) -> Failure {
        let code = code_of(e);
        if code == ERROR_NOT_ENOUGH_MEMORY || code == ERROR_OUTOFMEMORY {
            return Failure::new(Reason::OutOfMemory, code);
        }
        let words = e.message();
        let words = words.trim();
        Failure::new(Reason::Windows { call, words: if words.is_empty() { format!("error {code}") } else { words.to_owned() } }, code)
    }

    /// The program that has the clipboard open right now, when Windows says: the owner of the window
    /// `GetOpenClipboardWindow` names, then that window's process. Its file name only.
    fn holder() -> Option<String> {
        // SAFETY: plain queries; every handle opened here is closed here.
        unsafe {
            let window = GetOpenClipboardWindow().ok()?;
            let mut pid = 0u32;
            if GetWindowThreadProcessId(window, Some(&mut pid)) == 0 || pid == 0 {
                return None;
            }
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut name = [0u16; 520];
            let mut len = name.len() as u32;
            let got = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut len);
            let _ = CloseHandle(process);
            got.ok()?;
            let path = String::from_utf16_lossy(&name[..(len as usize).min(name.len())]);
            let file = path.rsplit(['\\', '/']).next().unwrap_or(&path).trim();
            (!file.is_empty()).then(|| file.to_owned())
        }
    }

    /// Waits `pause`, answering this thread's messages meanwhile. A program that empties the
    /// clipboard while the owner window has it sends the window a message and waits for the answer,
    /// so a thread that only slept would hold that program up. A copy's wake-up message is let go:
    /// the queue of copies is read again after each one.
    fn pump(pause: Duration) {
        let until = Instant::now() + pause;
        let mut msg = MSG::default();
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            // SAFETY: waiting for and dispatching this thread's messages.
            unsafe {
                MsgWaitForMultipleObjects(None, false, left.as_millis().clamp(1, u32::MAX as u128) as u32, QS_ALLINPUT);
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message != WM_COPY_WAITING {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        }
    }

    /// The clipboard of this process's window station, owned by the clipboard thread's window.
    /// It lives on that thread only (a window belongs to the thread that made it).
    struct Win32 {
        /// The owner: a message-only window that stays for as long as the thread runs. (Windows'
        /// own documentation says a null owner makes `SetClipboardData` fail, a Cygwin report of
        /// 2026 found a real window fixed it, and the programs that carry the clipboard to another
        /// machine skip a clipboard with no owner.) It is also the window the read-back opens
        /// the clipboard with, not NULL.
        owner: HWND,
    }

    impl Win32 {
        /// Opens the clipboard for the owner window, trying again with a backoff while another
        /// program has it, for `budget` in all. The clipboard is closed when the guard goes.
        fn open(&self, budget: Duration) -> Result<Open, Failure> {
            retry_open(
                budget,
                // SAFETY: opens the clipboard for this thread; `Open` closes it.
                || unsafe { OpenClipboard(Some(self.owner)) }.map(|()| Open),
                pump,
                |error| busy_or(code_of(&error), holder(), || refused("OpenClipboard", &error)),
            )
        }
    }

    /// An open clipboard: closed when it goes, however the copy ends.
    struct Open;

    impl Drop for Open {
        fn drop(&mut self) {
            // SAFETY: the clipboard this thread opened.
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    /// Empties the open clipboard and puts `units` (UTF-16, NUL ended) on it as CF_UNICODETEXT.
    fn write_unicode(units: &[u16]) -> Result<(), Failure> {
        // SAFETY: the clipboard is open on this thread. The memory is ours until `SetClipboardData`
        // succeeds, and Windows' after: it is freed here on failure only.
        unsafe {
            EmptyClipboard().map_err(|e| refused("EmptyClipboard", &e))?;
            let memory = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of_val(units)).map_err(|e| refused("GlobalAlloc", &e))?;
            let at = GlobalLock(memory).cast::<u16>();
            if at.is_null() {
                let failure = refused("GlobalLock", &windows::core::Error::from_thread());
                let _ = GlobalFree(Some(memory));
                return Err(failure);
            }
            std::ptr::copy_nonoverlapping(units.as_ptr(), at, units.len());
            // Unlocking the last lock reports "no error", which the crate calls a failure.
            let _ = GlobalUnlock(memory);
            match SetClipboardData(CF_UNICODETEXT, Some(HANDLE(memory.0))) {
                Ok(_) => Ok(()),
                Err(e) => {
                    let failure = refused("SetClipboardData", &e);
                    let _ = GlobalFree(Some(memory));
                    Err(failure)
                }
            }
        }
    }

    impl Clipboard for Win32 {
        fn sequence(&mut self) -> u32 {
            // SAFETY: a plain query.
            unsafe { GetClipboardSequenceNumber() }
        }

        fn set(&mut self, text: &str) -> Result<(), Failure> {
            let units: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
            let _open = self.open(OPEN_BUDGET)?;
            // The owner window stays after this: the clipboard is closed as `_open` goes, and the
            // window is still its owner (only a program that empties the clipboard, or the
            // player's exit, ends that).
            write_unicode(&units)
        }

        fn get(&mut self) -> Result<Option<String>, Failure> {
            let _open = self.open(READ_BACK_BUDGET)?;
            // SAFETY: the clipboard is open on this thread; the memory is read while it is locked
            // and never past its size, and Windows keeps it.
            unsafe {
                if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
                    return Ok(None);
                }
                let data = GetClipboardData(CF_UNICODETEXT).map_err(|e| refused("GetClipboardData", &e))?;
                let memory = HGLOBAL(data.0);
                let at = GlobalLock(memory).cast::<u16>().cast_const();
                if at.is_null() {
                    return Err(refused("GlobalLock", &windows::core::Error::from_thread()));
                }
                let units = std::slice::from_raw_parts(at, GlobalSize(memory) / size_of::<u16>());
                let len = units.iter().position(|&u| u == 0).unwrap_or(units.len());
                let text = String::from_utf16_lossy(&units[..len]);
                let _ = GlobalUnlock(memory);
                Ok(Some(text))
            }
        }
    }

    /// Makes the window that owns the clipboard: a message-only window of the system's STATIC class,
    /// made on the calling thread.
    fn make_owner() -> Result<HWND, Failure> {
        // SAFETY: plain calls; the strings are static.
        unsafe {
            let instance = GetModuleHandleW(None).map(HINSTANCE::from).ok();
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, instance, None).map_err(|e| refused("CreateWindowExW", &e))
        }
    }

    /// The clipboard thread: it makes the owner window, says so, and then pumps messages for as
    /// long as the player runs. A message posted to the window means copies are waiting in the
    /// queue, which are made one by one ([`serve`]); every other message is the window's to answer.
    /// It looks at the queue once as it starts too: a worker that gave up on this thread as it
    /// announced has let go of its end, and no message will ever come for a window nothing knows.
    /// When the queue has no sender left ([`Queue::Disconnected`]) the thread stops, as it does for
    /// WM_QUIT: its window is destroyed, and a later copy starts another thread.
    fn run(copies: mpsc::Receiver<Request>, starter: Starter) {
        let owner = match make_owner() {
            Ok(owner) => owner,
            Err(failure) => return starter.failed(failure),
        };
        if !starter.announce(owner.0 as isize) {
            // Nobody waits for this thread any more (the copy that started it gave up on a slow
            // start): the window goes with it, so none is left with nobody to serve.
            // SAFETY: the window this thread made.
            unsafe {
                let _ = DestroyWindow(owner);
            }
            return;
        }
        let mut clipboard = Win32 { owner };
        let mut msg = MSG::default();
        let mut sendable = serve(&copies, &mut clipboard) == Queue::Open;
        while sendable {
            // SAFETY: an out pointer to a local; the message is dispatched as Windows expects.
            match unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 {
                // WM_QUIT, or an error: this thread stops, and the next copy starts another.
                0 | -1 => break,
                _ => {}
            }
            if msg.message == WM_COPY_WAITING {
                sendable = serve(&copies, &mut clipboard) == Queue::Open;
            } else {
                // SAFETY: the message came from this thread's queue.
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        // SAFETY: the window this thread made. This ends its ownership of the clipboard.
        unsafe {
            let _ = DestroyWindow(owner);
        }
    }

    /// Windows' threads and windows, for [`Clips`].
    struct Real;

    impl Os for Real {
        fn spawn(&self, copies: mpsc::Receiver<Request>, starter: Starter) -> std::io::Result<()> {
            std::thread::Builder::new().name("clipboard".into()).spawn(move || run(copies, starter)).map(|_| ())
        }

        fn wake(&self, window: isize) -> bool {
            // SAFETY: a post to a window that may be gone is harmless: it fails.
            unsafe { PostMessageW(Some(HWND(window as *mut c_void)), WM_COPY_WAITING, WPARAM(0), LPARAM(0)) }.is_ok()
        }
    }

    /// The clipboard thread, once a copy has started it. It runs until the player does.
    static CLIPS: Clips<Real> = Clips::new(Real);

    /// The Windows session this process runs in, read once (None when Windows will not say).
    pub fn session() -> Option<u32> {
        static SESSION: OnceLock<Option<u32>> = OnceLock::new();
        *SESSION.get_or_init(|| {
            let mut id = 0u32;
            // SAFETY: a plain query into a local.
            unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut id) }.ok().map(|()| id)
        })
    }

    /// What explains a copy that did not work, read from this process now. `owner_window` is
    /// what is known of the window that owns the clipboard.
    fn diagnose(owner_window: OwnerWindow) -> Diagnosis {
        // SAFETY: plain queries into buffers of the sizes given.
        unsafe {
            let window_station = GetProcessWindowStation().ok().and_then(|station| {
                let mut name = [0u16; 256];
                let mut needed = 0u32;
                GetUserObjectInformationW(HANDLE(station.0), UOI_NAME, Some(name.as_mut_ptr().cast()), std::mem::size_of_val(&name) as u32, Some(&mut needed)).ok()?;
                let len = name.iter().position(|&u| u == 0).unwrap_or(name.len());
                Some(String::from_utf16_lossy(&name[..len]))
            });
            Diagnosis { window_station, session: session(), window_session: window_session(), owner_window, job: job() }
        }
    }

    /// Whether this process's job, if it has one, forbids reading or writing the clipboard.
    fn job() -> Job {
        // SAFETY: plain queries into values of the sizes given.
        unsafe {
            let mut inside = BOOL(0);
            if IsProcessInJob(GetCurrentProcess(), None, &mut inside).is_err() {
                return Job::Unknown;
            }
            if !inside.as_bool() {
                return Job::NotInJob;
            }
            let mut limits = JOBOBJECT_BASIC_UI_RESTRICTIONS::default();
            // A null job is the job the calling process is in.
            if QueryInformationJobObject(None, JobObjectBasicUIRestrictions, (&mut limits as *mut JOBOBJECT_BASIC_UI_RESTRICTIONS).cast(), size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32, None).is_err() {
                return Job::Unknown;
            }
            let class = limits.UIRestrictionsClass.0;
            let (read, write) = (class & JOB_OBJECT_UILIMIT_READCLIPBOARD.0 != 0, class & JOB_OBJECT_UILIMIT_WRITECLIPBOARD.0 != 0);
            if read || write {
                Job::Forbids { read, write }
            } else {
                Job::Allows
            }
        }
    }

    /// Puts `text` on the clipboard, checks it, and logs one line to `headless.log` when it did not
    /// come out as copied (failed, could not be checked, or changed by another program at once).
    /// Writes nothing when the window attached is in another Windows session ([`copy_for`]). Runs
    /// on a worker's thread: it waits for the clipboard thread, which can wait a second or two for
    /// another program.
    pub fn copy(text: &str) -> Outcome {
        let window = window_for_sessions(true, window_session(), session());
        let (outcome, owner_window) = copy_for(window, || CLIPS.copy(text));
        if outcome != Outcome::Copied {
            crate::state::log_headless(&log_line(&outcome, &diagnose(owner_window)));
        }
        outcome
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::System::DataExchange::GetClipboardOwner;

        /// The real clipboard, round trip: a hand run on a Windows PC (it replaces what the
        /// clipboard holds, and needs a desktop session where nothing else is writing to it).
        /// `.\build.ps1 test --release -p prestissimo-tui --lib clipboard '--' --ignored --nocapture`
        #[test]
        #[ignore = "writes the real clipboard: run by hand on Windows"]
        fn the_real_clipboard_round_trips_text() {
            use std::time::Instant;
            for text in ["https://music.apple.com/us/song/made-up/1", "caf\u{e9} \u{6f22}\u{5b57} \u{1f600} and a second line\r\nok"] {
                // Copied means the clipboard's own sequence number moved and the text read back the same.
                assert_eq!(copy(text), Outcome::Copied, "{text:?}");
            }
            // The clipboard is closed after a copy: the next one opens at once.
            let started = Instant::now();
            assert_eq!(copy("again"), Outcome::Copied);
            assert!(started.elapsed() < Duration::from_millis(500), "an in-process write takes well under a millisecond; this took {:?}", started.elapsed());
        }

        /// The owner window outlives the write: the clipboard's owner is a window of this process
        /// right after the copy, and still after the 230 ms or so at which Azure Virtual Desktop's
        /// broker samples it, and while the thread answers a program that empties the clipboard.
        /// Run by hand like the one above.
        #[test]
        #[ignore = "writes the real clipboard: run by hand on Windows"]
        fn the_owner_window_is_still_there_after_the_copy() {
            let owner_is_ours = || {
                // SAFETY: plain queries.
                unsafe {
                    let Ok(owner) = GetClipboardOwner() else { return false };
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(owner, Some(&mut pid));
                    pid == GetCurrentProcessId()
                }
            };
            assert_eq!(copy("owned"), Outcome::Copied);
            assert!(owner_is_ours(), "a window of this process owns the clipboard at once");
            std::thread::sleep(Duration::from_millis(400));
            assert!(owner_is_ours(), "and it still does after 400 ms");
            // Another copy re-owns it, and the clipboard is not left held.
            assert_eq!(copy("owned again"), Outcome::Copied);
            assert!(owner_is_ours());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// What a fake clipboard does after the copy sets it.
    #[derive(Clone)]
    enum After {
        /// Nothing: it reads back what was set.
        Nothing,
        /// Another program sets this at once, after the copy has looked at the sequence number (which
        /// moves on).
        Replace(Option<String>),
        /// It reads back as this (None: no text), though nothing else touched it: the sequence
        /// number stays where the write left it.
        ReadsAs(Option<String>),
        /// Reading it back fails, and nothing else touches it.
        CannotRead,
        /// Reading it back fails because another program changed it (the sequence number moved on).
        CannotReadAfterAChange,
    }

    struct Fake {
        sequence: u32,
        /// What `set` answers.
        set_answer: Result<(), Failure>,
        /// Whether a `set` that worked moves the sequence number.
        moves: bool,
        after: After,
        held: Option<String>,
        calls: Rc<RefCell<Vec<&'static str>>>,
    }

    impl Fake {
        fn new(sequence: u32) -> Fake {
            Fake { sequence, set_answer: Ok(()), moves: true, after: After::Nothing, held: Some("what was there before".into()), calls: Rc::default() }
        }
    }

    impl Clipboard for Fake {
        fn sequence(&mut self) -> u32 {
            self.calls.borrow_mut().push("sequence");
            self.sequence
        }
        fn set(&mut self, text: &str) -> Result<(), Failure> {
            self.calls.borrow_mut().push("set");
            self.set_answer.clone()?;
            if self.moves {
                self.sequence += 2; // emptied, then set
            }
            self.held = Some(text.split('\0').next().unwrap().to_owned());
            if let After::Replace(other) | After::ReadsAs(other) = self.after.clone() {
                self.held = other;
            }
            Ok(())
        }
        fn get(&mut self) -> Result<Option<String>, Failure> {
            self.calls.borrow_mut().push("get");
            if matches!(self.after, After::Replace(_)) {
                // The other program's change came after the copy looked at the sequence number.
                self.sequence += 1;
            }
            match self.after {
                After::CannotRead => Err(Failure::new(Reason::Busy { holder: None }, 5)),
                After::CannotReadAfterAChange => {
                    self.sequence += 1;
                    Err(Failure::new(Reason::Busy { holder: Some("Ditto.exe".into()) }, 5))
                }
                _ => Ok(self.held.clone()),
            }
        }
    }

    fn copied_through(fake: &mut Fake, text: &str) -> Outcome {
        copy_with(fake, text)
    }

    #[test]
    fn a_copy_that_moved_the_sequence_and_reads_back_the_same_is_copied() {
        let mut fake = Fake::new(10);
        let calls = fake.calls.clone();
        assert_eq!(copied_through(&mut fake, "https://music.apple.com/us/song/x/1"), Outcome::Copied);
        assert_eq!(*calls.borrow(), ["sequence", "set", "sequence", "get"], "checked after the write, and only once");
        assert!(Outcome::Copied.landed());
    }

    #[test]
    fn text_in_any_script_and_with_a_nul_reads_back_as_copied() {
        for text in ["caf\u{e9}", "\u{6f22}\u{5b57}", "\u{1f600} \u{1f3b5}", "", "line one\r\nline two", "up to here\0and not past it"] {
            assert_eq!(copied_through(&mut Fake::new(1), text), Outcome::Copied, "{text:?}");
        }
    }

    #[test]
    fn a_clipboard_another_program_changed_at_once_is_replaced() {
        for other in [Some("something else".to_owned()), None] {
            let mut fake = Fake::new(10);
            fake.after = After::Replace(other.clone());
            let outcome = copied_through(&mut fake, "the link");
            assert_eq!(outcome, Outcome::Replaced, "{other:?}");
            assert!(outcome.landed(), "the write itself worked");
        }
        // Reading it back failed and the sequence number moved on: someone else changed it.
        let mut fake = Fake::new(10);
        fake.after = After::CannotReadAfterAChange;
        assert_eq!(copied_through(&mut fake, "the link"), Outcome::Replaced);
    }

    #[test]
    fn a_copy_that_cannot_be_read_back_is_unverified_with_the_reason_and_counts_as_landed() {
        let mut fake = Fake::new(10);
        fake.after = After::CannotRead;
        let outcome = copied_through(&mut fake, "the link");
        assert_eq!(outcome, Outcome::Unverified(Failure::new(Reason::Busy { holder: None }, 5)), "the read-back's own failure is kept");
        assert!(outcome.landed(), "Windows took it: the window is not asked as well");
    }

    /// Replaced needs evidence of another program: the sequence number moving. A read-back that
    /// differs (or finds no text) with the number where the write left it is something else, such
    /// as a job that forbids reads, and is told as that.
    #[test]
    fn a_read_back_that_differs_with_the_sequence_unmoved_is_unverified_and_not_replaced() {
        let mut fake = Fake::new(10);
        fake.after = After::ReadsAs(Some("something else".into()));
        assert_eq!(copied_through(&mut fake, "the link"), Outcome::Unverified(Failure::new(Reason::ReadBackDiffers, 0)));
        let mut fake = Fake::new(10);
        fake.after = After::ReadsAs(None);
        assert_eq!(copied_through(&mut fake, "the link"), Outcome::Unverified(Failure::new(Reason::ReadBackNoText, 0)));
    }

    #[test]
    fn a_sequence_number_of_zero_does_not_stop_the_write_being_tried() {
        // A fresh window station's counter is 0 until its first change: the write is made, moves it, and is checked.
        let mut fake = Fake::new(0);
        let calls = fake.calls.clone();
        assert_eq!(copied_through(&mut fake, "the link"), Outcome::Copied);
        assert_eq!(*calls.borrow(), ["sequence", "set", "sequence", "get"]);
    }

    #[test]
    fn no_access_is_a_zero_that_stays_zero_or_an_access_denied_at_zero() {
        // Windows took the text and the number is still 0: this process has no clipboard.
        let mut fake = Fake::new(0);
        fake.moves = false;
        let calls = fake.calls.clone();
        assert_eq!(copied_through(&mut fake, "the link"), Outcome::Failed(Failure::new(Reason::NoAccess, 0)));
        assert_eq!(*calls.borrow(), ["sequence", "set", "sequence"], "tried, and nothing to read back");
        // Windows refused with access denied while the number is 0 and no program has it open.
        let mut fake = Fake::new(0);
        fake.set_answer = Err(Failure::new(Reason::Busy { holder: None }, 5));
        assert_eq!(copied_through(&mut fake, "the link"), Outcome::Failed(Failure::new(Reason::NoAccess, 5)));
        // The same refusal with a program named as holding it is busy, whatever the number is.
        let busy = Failure::new(Reason::Busy { holder: Some("Ditto.exe".into()) }, 5);
        let mut fake = Fake::new(0);
        fake.set_answer = Err(busy.clone());
        assert_eq!(copied_through(&mut fake, "the link"), Outcome::Failed(busy));
        // And with a number above 0 it is busy too: a busy clipboard is not a missing one.
        let unnamed = Failure::new(Reason::Busy { holder: None }, 5);
        let mut fake = Fake::new(10);
        fake.set_answer = Err(unnamed.clone());
        assert_eq!(copied_through(&mut fake, "the link"), Outcome::Failed(unnamed));
    }

    #[test]
    fn a_write_that_fails_says_why_and_is_not_read_back() {
        let busy = Failure::new(Reason::Busy { holder: Some("Ditto.exe".into()) }, 5);
        let mut fake = Fake::new(10);
        fake.set_answer = Err(busy.clone());
        let calls = fake.calls.clone();
        assert_eq!(copied_through(&mut fake, "the link"), Outcome::Failed(busy));
        assert_eq!(*calls.borrow(), ["sequence", "set"]);
    }

    #[test]
    fn a_write_that_leaves_the_sequence_where_it_was_did_not_happen() {
        let mut fake = Fake::new(10);
        fake.moves = false;
        let calls = fake.calls.clone();
        assert_eq!(copied_through(&mut fake, "the link"), Outcome::Failed(Failure::new(Reason::Unchanged, 0)));
        assert!(!calls.borrow().contains(&"get"), "nothing to read back: it never changed");
    }

    #[test]
    fn every_outcome_has_its_words() {
        let words = |outcome: Outcome| outcome.words();
        assert_eq!(words(Outcome::Copied), "it was copied");
        assert_eq!(words(Outcome::Replaced), "another program replaced the clipboard at once");
        assert_eq!(words(Outcome::Unverified(Failure::new(Reason::ReadBackDiffers, 0))), "it was set, but could not be checked: it read back as other text, though nothing else changed the clipboard");
        let failed = |reason| words(Outcome::Failed(Failure::new(reason, 5)));
        assert_eq!(failed(Reason::Busy { holder: Some("Ditto.exe".into()) }), "the clipboard is busy: Ditto.exe has it open");
        assert_eq!(failed(Reason::Busy { holder: None }), "the clipboard is busy: another program has it open");
        assert_eq!(failed(Reason::NoAccess), "this program has no access to the clipboard here");
        assert_eq!(failed(Reason::OutOfMemory), "Windows has no memory left for it");
        assert_eq!(failed(Reason::Unchanged), "Windows did not change the clipboard");
        assert_eq!(failed(Reason::Unavailable), "there is no clipboard here");
        assert_eq!(failed(Reason::NoAnswer), "the clipboard did not answer in time");
        assert_eq!(failed(Reason::OtherSession), "the window and the player run in different Windows sessions, each with a clipboard of its own");
        assert_eq!(failed(Reason::ReadBackNoText), "it held no text when read back, though nothing else changed the clipboard");
        assert_eq!(failed(Reason::Windows { call: "EmptyClipboard", words: "Access is denied.".into() }), "Windows refused (EmptyClipboard: Access is denied.)");
    }

    #[test]
    fn the_waits_add_up_to_the_budget_and_start_small() {
        let all: Vec<_> = waits(OPEN_BUDGET).collect();
        assert_eq!(all[..6], [5, 10, 20, 40, 80, 100].map(Duration::from_millis), "a backoff from 5 ms to 100 ms");
        assert!(all.iter().all(|w| *w <= LONGEST_WAIT));
        assert_eq!(all.iter().sum::<Duration>(), OPEN_BUDGET, "about a second in all, and no more");
        assert_eq!(*all.last().unwrap(), Duration::from_millis(45), "the last one is what was left: 1000 - 155 - 8 x 100");
        assert_eq!(waits(Duration::ZERO).count(), 0);
        assert_eq!(waits(Duration::from_millis(3)).collect::<Vec<_>>(), [Duration::from_millis(3)]);
    }

    /// The open loop with no Win32 under it: `tries` fail with `error` before one works (never, for
    /// `None`). What it waited, how many times it tried, and what it came to.
    fn open_after(tries_failing: Option<u32>, budget: Duration, error: u32) -> (Result<&'static str, Failure>, Vec<Duration>, u32) {
        let (mut tried, mut waited) = (0, Vec::new());
        let result = retry_open(
            budget,
            || {
                tried += 1;
                match tries_failing {
                    Some(failing) if tried > failing => Ok("open"),
                    _ => Err(error),
                }
            },
            |pause| waited.push(pause),
            |last| Failure::new(Reason::Windows { call: "OpenClipboard", words: format!("error {last}") }, last),
        );
        (result, waited, tried)
    }

    #[test]
    fn the_open_loop_stops_at_the_first_try_that_works() {
        let (result, waited, tried) = open_after(Some(0), OPEN_BUDGET, 5);
        assert_eq!((result, waited.len(), tried), (Ok("open"), 0, 1), "no wait when it opens at once");
        let (result, waited, tried) = open_after(Some(3), OPEN_BUDGET, 5);
        assert_eq!((result, tried), (Ok("open"), 4));
        assert_eq!(waited, [5, 10, 20].map(Duration::from_millis), "one wait between two tries, doubling");
    }

    #[test]
    fn the_open_loop_gives_up_when_the_budget_is_spent_and_names_the_last_error() {
        let (result, waited, tried) = open_after(None, OPEN_BUDGET, 5);
        assert_eq!(result, Err(Failure::new(Reason::Windows { call: "OpenClipboard", words: "error 5".into() }, 5)));
        assert_eq!(waited.iter().sum::<Duration>(), OPEN_BUDGET, "it waited the whole budget and no more");
        assert_eq!(tried as usize, waited.len() + 1, "one more try after the last wait");
        // No budget: one try.
        let (result, waited, tried) = open_after(None, Duration::ZERO, 5);
        assert!(result.is_err() && waited.is_empty() && tried == 1);
    }

    #[test]
    fn a_clipboard_that_would_not_open_is_busy_with_the_program_windows_names_or_with_one_it_does_not() {
        let other = || Failure::new(Reason::Windows { call: "OpenClipboard", words: "x".into() }, 1400);
        // A holder Windows names.
        assert_eq!(busy_or(5, Some("Ditto.exe".into()), other), Failure::new(Reason::Busy { holder: Some("Ditto.exe".into()) }, 5));
        // Access denied and nobody named: a program that opened it with no window (PowerShell's
        // Set-Clipboard does), not a permissions problem of this process.
        assert_eq!(busy_or(5, None, other), Failure::new(Reason::Busy { holder: None }, 5));
        // Any other error is told as the call's own refusal.
        assert_eq!(busy_or(1400, None, other), other());
    }

    fn done(outcome: Outcome) -> Finished {
        Finished::new("https://music.apple.com/us/song/x/1".into(), outcome, "Link copied: https://music.apple.com/us/song/x/1", "the link")
    }

    /// What `finish` did: the status line, and the texts it handed to a window (which takes them
    /// when `takes`).
    fn finished(outcome: Outcome, window: Window, takes: bool) -> (String, Vec<String>) {
        let sent = RefCell::new(Vec::new());
        let status = finish(done(outcome), window, |text| {
            sent.borrow_mut().push(text);
            takes
        });
        (status, sent.into_inner())
    }

    fn busy() -> Failure {
        Failure::new(Reason::Busy { holder: Some("Ditto.exe".into()) }, 5)
    }

    #[test]
    fn a_copy_that_landed_says_so_and_never_goes_to_the_window() {
        let said = "Link copied: https://music.apple.com/us/song/x/1";
        for window in [Window::Here, Window::None] {
            assert_eq!(finished(Outcome::Copied, window, true), (said.to_owned(), vec![]));
        }
        // Replaced: the write worked, so the window is not asked, and the line is honest.
        let (status, sent) = finished(Outcome::Replaced, Window::Here, true);
        assert_eq!(status, "Could not copy the link: another program replaced the clipboard at once");
        assert!(sent.is_empty());
    }

    #[test]
    fn a_failed_copy_with_a_window_attached_goes_to_the_window_once_and_says_so_first() {
        let (status, sent) = finished(Outcome::Failed(busy()), Window::Here, true);
        assert_eq!(sent, ["https://music.apple.com/us/song/x/1"], "the text, once");
        assert_eq!(status, "Asked the terminal to copy the link (the clipboard is busy: Ditto.exe has it open)");
        // What happened is in the first 40 columns, where a narrow window still shows it.
        assert!(status.chars().take(40).collect::<String>().contains("terminal"), "{status}");
        // A window that would not take it (it stopped reading) is told as failed.
        let (status, sent) = finished(Outcome::Failed(busy()), Window::Here, false);
        assert_eq!(sent.len(), 1, "it was tried");
        assert_eq!(status, "Could not copy the link: the clipboard is busy: Ditto.exe has it open");
    }

    #[test]
    fn a_failed_copy_with_no_window_says_it_failed_and_sends_nothing() {
        let (status, sent) = finished(Outcome::Failed(Failure::new(Reason::NoAccess, 0)), Window::None, true);
        assert!(sent.is_empty(), "no window to send it to");
        assert_eq!(status, "Could not copy the link: this program has no access to the clipboard here");
    }

    /// Windows took the text but it could not be read back (a listener such as Remote Desktop has
    /// the clipboard open): the write is not sent to the window as well, which is the very setting
    /// where a second write close behind the first is dropped. The line never says "copied".
    #[test]
    fn a_copy_that_could_not_be_checked_is_not_sent_again_and_does_not_say_copied() {
        let unchecked = Outcome::Unverified(busy());
        for window in [Window::None, Window::Here] {
            let (status, sent) = finished(unchecked.clone(), window, true);
            assert!(sent.is_empty(), "Windows took it: the window is not asked as well ({window:?})");
            assert_eq!(status, "The link was set on the clipboard but not checked: the clipboard is busy: Ditto.exe has it open");
            assert!(!status.contains("copied") && !status.contains("https://"), "{status}");
        }
        // It starts with what is true of it, so a status line cut at 80 columns still says it.
        let (status, _) = finished(Outcome::Unverified(Failure::new(Reason::Windows { call: "GetClipboardData", words: "a long reason that runs past any width a window has".into() }, 1)), Window::Here, true);
        assert!(status.chars().take(60).collect::<String>().contains("not checked"), "{status}");
        // Each thing copied names itself: the line is not the caller's "copied" sentence.
        let update = Finished::new("x".into(), unchecked, "The update command is on the clipboard: paste it into PowerShell", "the update command");
        assert!(finish(update, Window::None, |_| true).starts_with("The update command was set on the clipboard but not checked"));
    }

    /// The window attached while a write was being made, and is in another Windows session than the
    /// player: what the player put on its own clipboard is not what the window's user pastes from, so
    /// the window's terminal is asked, whatever the outcome, and the line never says it was copied.
    /// (A window the player knows of in another session gets no write at all: `copy_for`.)
    #[test]
    fn a_window_in_another_session_is_asked_even_for_a_copy_that_landed() {
        for outcome in [Outcome::Copied, Outcome::Replaced, Outcome::Unverified(busy()), Outcome::Failed(busy())] {
            let (status, sent) = finished(outcome.clone(), Window::Elsewhere, true);
            assert_eq!(sent.len(), 1, "{outcome:?}");
            assert!(status.starts_with("Asked the terminal to copy the link ("), "{status}");
        }
        let (status, _) = finished(Outcome::Copied, Window::Elsewhere, true);
        assert_eq!(status, "Asked the terminal to copy the link (the player's clipboard is in another Windows session than this window)");
        // A window that would not take it: not told as copied.
        let (status, sent) = finished(Outcome::Copied, Window::Elsewhere, false);
        assert_eq!(sent.len(), 1);
        assert_eq!(status, "Could not copy the link: it went to the clipboard of the player's Windows session, which is not this window's");
    }

    /// A window in another Windows session has a clipboard of its own, so the player does not write
    /// its own (it would replace what its session holds, and Remote Desktop would carry that to the
    /// machine at the other end): the copy comes to `OtherSession` with no write made, and `finish`
    /// hands it to the window, once.
    #[test]
    fn a_window_in_another_session_gets_no_write_by_the_player_and_is_asked_once() {
        let written = RefCell::new(0);
        let write = || {
            *written.borrow_mut() += 1;
            (Outcome::Copied, OwnerWindow::Made)
        };
        let (outcome, owner) = copy_for(Window::Elsewhere, write);
        assert_eq!((outcome.clone(), owner), (Outcome::Failed(Failure::new(Reason::OtherSession, 0)), OwnerWindow::NotKnown));
        assert_eq!(*written.borrow(), 0, "nothing was written");
        assert!(!outcome.landed(), "so it goes on to the window");
        let (status, sent) = finished(outcome, Window::Elsewhere, true);
        assert_eq!(sent, ["https://music.apple.com/us/song/x/1"], "the text, once");
        assert_eq!(status, "Asked the terminal to copy the link (the window and the player run in different Windows sessions, each with a clipboard of its own)");
        // A window that would not take it is told as failed, with the reason.
        let (status, _) = finished(Outcome::Failed(Failure::new(Reason::OtherSession, 0)), Window::Elsewhere, false);
        assert_eq!(status, "Could not copy the link: the window and the player run in different Windows sessions, each with a clipboard of its own");
    }

    #[test]
    fn a_window_here_or_none_gets_the_players_write() {
        for window in [Window::Here, Window::None] {
            let written = RefCell::new(0);
            let (outcome, owner) = copy_for(window, || {
                *written.borrow_mut() += 1;
                (Outcome::Replaced, OwnerWindow::Made)
            });
            assert_eq!((outcome, owner, *written.borrow()), (Outcome::Replaced, OwnerWindow::Made, 1), "{window:?}: written once, and its outcome is kept");
        }
    }

    #[test]
    fn a_window_is_elsewhere_only_when_both_sessions_are_known_and_differ() {
        assert_eq!(window_for_sessions(false, Some(2), Some(1)), Window::None);
        assert_eq!(window_for_sessions(true, Some(1), Some(1)), Window::Here);
        assert_eq!(window_for_sessions(true, Some(2), Some(1)), Window::Elsewhere);
        assert_eq!(window_for_sessions(true, None, Some(1)), Window::Here, "a window that did not say");
        assert_eq!(window_for_sessions(true, Some(2), None), Window::Here, "a player that cannot read its own");
        assert_eq!(window_for_sessions(true, None, None), Window::Here);
    }

    #[test]
    fn what_was_copied_is_never_in_a_debug() {
        let secret = Finished::new("claude mcp add --token hunter2".into(), Outcome::Copied, "The command hunter2 is on the clipboard", "the command");
        let shown = format!("{secret:?} {:?}", vec![secret.clone()]);
        assert!(!shown.contains("hunter2") && !shown.contains("claude mcp"), "{shown}");
        assert!(shown.contains("30 bytes"), "{shown}");
    }

    fn diagnosis() -> Diagnosis {
        Diagnosis { window_station: Some("WinSta0".into()), session: Some(1), window_session: Some(2), owner_window: OwnerWindow::Made, job: Job::Forbids { read: false, write: true } }
    }

    #[test]
    fn the_log_line_has_the_error_the_station_the_sessions_the_owner_and_the_job_and_never_the_text() {
        let diagnosis = diagnosis();
        let failed = Outcome::Failed(busy());
        assert_eq!(
            log_line(&failed, &diagnosis),
            "the clipboard was not set: the clipboard is busy: Ditto.exe has it open; Win32 error 5; window station WinSta0; session 1; attached window's session 2; owner window made; a job that forbids clipboard writes"
        );
        let unknown = Diagnosis { window_station: None, session: None, window_session: None, owner_window: OwnerWindow::NotMade, job: Job::Unknown };
        assert_eq!(
            log_line(&Outcome::Failed(Failure::new(Reason::Windows { call: "CreateWindowExW", words: "no".into() }, 0)), &unknown),
            "the clipboard was not set: Windows refused (CreateWindowExW: no); no Win32 error; window station not known; session not known; attached window's session not known; no owner window; a job that could not be read"
        );
        for job in [Job::NotInJob, Job::Allows, Job::Forbids { read: true, write: false }, Job::Forbids { read: true, write: true }] {
            let line = log_line(&failed, &Diagnosis { job, ..diagnosis.clone() });
            assert!(line.ends_with(job.words()), "{line}");
        }
    }

    /// A thread that did not answer may have made its window since: the line says it is not known,
    /// not that there is none.
    #[test]
    fn the_log_line_says_when_the_owner_window_is_not_known() {
        let line = log_line(&Outcome::Failed(Failure::new(Reason::NoAnswer, 0)), &Diagnosis { owner_window: OwnerWindow::NotKnown, ..diagnosis() });
        assert!(line.contains("; owner window not known; "), "{line}");
        assert!(!line.contains("no owner window"), "{line}");
        for (owner, words) in [(OwnerWindow::Made, "owner window made"), (OwnerWindow::NotMade, "no owner window")] {
            assert!(log_line(&Outcome::Failed(busy()), &Diagnosis { owner_window: owner, ..diagnosis() }).contains(&format!("; {words}; ")));
        }
    }

    /// The line is worded by outcome: a copy that was set is never logged as "not set", and what the
    /// read-back's failure was (its Win32 error and the program that had the clipboard open) is kept.
    #[test]
    fn the_log_line_is_worded_by_outcome_and_keeps_the_read_backs_failure() {
        let diagnosis = diagnosis();
        let tail = "window station WinSta0; session 1; attached window's session 2; owner window made; a job that forbids clipboard writes";
        assert_eq!(
            log_line(&Outcome::Unverified(busy()), &diagnosis),
            format!("the clipboard was set but could not be checked: the clipboard is busy: Ditto.exe has it open; Win32 error 5; {tail}")
        );
        assert_eq!(
            log_line(&Outcome::Unverified(Failure::new(Reason::ReadBackDiffers, 0)), &diagnosis),
            format!("the clipboard was set but could not be checked: it read back as other text, though nothing else changed the clipboard; no Win32 error; {tail}")
        );
        assert_eq!(log_line(&Outcome::Replaced, &diagnosis), format!("the clipboard was set and another program changed it at once; no Win32 error; {tail}"));
        for outcome in [Outcome::Unverified(busy()), Outcome::Replaced] {
            assert!(!log_line(&outcome, &diagnosis).contains("was not set"), "{outcome:?}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn there_is_no_clipboard_off_windows() {
        assert_eq!(copy("a"), Outcome::Failed(Failure::new(Reason::Unavailable, 0)));
    }
}
