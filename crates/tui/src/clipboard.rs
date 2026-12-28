//! Putting text on the clipboard, and saying honestly how it went.
//!
//! A copy is [`copy`], run on a worker's thread (never the UI thread: Windows lets another program
//! hold the clipboard, and the write waits for it for up to a second). On Windows it writes
//! CF_UNICODETEXT through the Win32 clipboard API, in this process, as helix, yazi, television,
//! lazygit and arboard do: a message-only window as the owner, `OpenClipboard` retried with a
//! backoff while another program has it open, `EmptyClipboard`, `SetClipboardData` (the memory is
//! freed on failure only: Windows owns it after a success), and `CloseClipboard` always, whatever
//! happens in between. Then it checks the copy landed ([`copy_with`]): the clipboard's sequence
//! number moved on, and the text reads back the same.
//!
//! How it went is an [`Outcome`]. Only [`Outcome::Copied`] and [`Outcome::Replaced`] mean the write
//! itself worked, and a copy that worked is never sent to the window as well: two writes close
//! together make Remote Desktop's clipboard drop one. A write that did not end in either (it failed,
//! or it could not be checked) is asked of the window attached, if one is, as OSC 52 written by the
//! window's own terminal ([`finish`]), once. The status line says which way it went.
//!
//! The logic (what an outcome is, what it says, when a copy goes to the window) sits behind the
//! [`Clipboard`] trait, so tests run it on a fake clipboard. The Windows one is the code at the
//! bottom of this file; elsewhere there is no clipboard, and every copy fails saying so.
//!
//! The text copied is the user's: it is never logged and never in a `Debug` form here.

use std::fmt;
use std::time::Duration;

/// How long a copy waits for another program to let go of the clipboard, in all.
pub const OPEN_BUDGET: Duration = Duration::from_millis(1000);
/// How long reading the text back to check it waits for the clipboard: a program that listens to
/// the clipboard (a manager, Remote Desktop) opens it right after every write.
pub const READ_BACK_BUDGET: Duration = Duration::from_millis(250);
/// The first wait between two tries to open the clipboard, doubled each time up to [`LONGEST_WAIT`].
const FIRST_WAIT: Duration = Duration::from_millis(5);
const LONGEST_WAIT: Duration = Duration::from_millis(100);

/// How a copy went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Windows took the text, and it reads back the same.
    Copied,
    /// Windows took the text, and another program changed the clipboard at once: what it holds
    /// now is not this text.
    Replaced,
    /// Windows took the text, and the clipboard could not be read back to check it.
    Unverified,
    /// The text was not put on the clipboard.
    Failed(Failure),
}

impl Outcome {
    /// Whether the write itself worked ([`Outcome::Copied`], or [`Outcome::Replaced`] by another
    /// program after it): nothing is sent to a window then.
    pub fn landed(&self) -> bool {
        matches!(self, Outcome::Copied | Outcome::Replaced)
    }

    /// The outcome in plain words, for a status line (after "Copying failed: ") and for the log.
    pub fn words(&self) -> String {
        match self {
            Outcome::Copied => "it was copied".into(),
            Outcome::Replaced => "another program replaced the clipboard at once".into(),
            Outcome::Unverified => "the clipboard could not be read back to check it".into(),
            Outcome::Failed(failure) => failure.words(),
        }
    }
}

/// Why a text was not put on the clipboard, and the Win32 error behind it (0 when Windows gave none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub reason: Reason,
    pub code: u32,
}

/// What kept the text from the clipboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Another program had the clipboard open for the whole wait; `holder` is its program when
    /// Windows names one (`GetOpenClipboardWindow`, then its process).
    Busy { holder: Option<String> },
    /// This process may not use the clipboard at all (its window station has none, or the sequence
    /// number was 0): nothing waiting will change that.
    NoAccess,
    /// Windows had no memory for the text.
    OutOfMemory,
    /// Windows said it was set, and the sequence number did not move.
    Unchanged,
    /// There is no clipboard here (not Windows).
    Unavailable,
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
            Reason::Windows { call, words } => format!("Windows refused ({call}: {words})"),
        }
    }
}

/// The clipboard as a copy uses it, behind a trait so tests give it a fake.
pub trait Clipboard {
    /// The clipboard's sequence number, which moves on each time it changes. 0 when this process
    /// may not use the clipboard.
    fn sequence(&mut self) -> u32;
    /// Replaces what the clipboard holds with `text`, waiting for another program to let go of it.
    fn set(&mut self, text: &str) -> Result<(), Failure>;
    /// The text the clipboard holds now (None when it holds none), or why it could not be read.
    fn get(&mut self) -> Result<Option<String>, Failure>;
}

/// Puts `text` on `clipboard` and checks it landed: the sequence number moved on, and the text
/// reads back the same. A clipboard that could not be read back is [`Outcome::Unverified`], unless
/// the sequence number moved again meanwhile, which is another program having replaced it.
pub fn copy_with(clipboard: &mut impl Clipboard, text: &str) -> Outcome {
    let before = clipboard.sequence();
    if before == 0 {
        return Outcome::Failed(Failure::new(Reason::NoAccess, 0));
    }
    if let Err(failure) = clipboard.set(text) {
        return Outcome::Failed(failure);
    }
    let set = clipboard.sequence();
    if set == before || set == 0 {
        return Outcome::Failed(Failure::new(Reason::Unchanged, 0));
    }
    // A clipboard holds a string up to its first NUL.
    let stored = text.split('\0').next().unwrap_or_default();
    match clipboard.get() {
        Ok(Some(read)) if read == stored => Outcome::Copied,
        Ok(_) => Outcome::Replaced,
        Err(_) if clipboard.sequence() != set => Outcome::Replaced,
        Err(_) => Outcome::Unverified,
    }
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

/// What a copy came to on a worker's thread, for the app to finish ([`finish`]). It carries the
/// text so the app can send it to the window; its `Debug` shows only lengths.
#[derive(Clone, PartialEq, Eq)]
pub struct Finished {
    text: String,
    outcome: Outcome,
    /// What the status line says when it landed.
    said: String,
    /// What the status line starts with when it did not ("Could not copy the link").
    failed: String,
}

impl Finished {
    pub fn new(text: String, outcome: Outcome, said: impl Into<String>, failed: impl Into<String>) -> Finished {
        Finished { text, outcome, said: said.into(), failed: failed.into() }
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
            .field("failed", &self.failed)
            .finish()
    }
}

/// Finishes a copy and returns the status line for it. A write that landed says what the caller
/// said. One that did not (it failed, or could not be checked) hands the text to `to_window` when a
/// window is attached, which asks that window's terminal to set the clipboard (OSC 52): once, and
/// never for a write that landed. `to_window` says whether the window took it. The line says which
/// way it went: the terminal only sets the clipboard if it allows OSC 52, which nothing here can see.
pub fn finish(done: Finished, window_attached: bool, to_window: impl FnOnce(String) -> bool) -> String {
    let Finished { text, outcome, said, failed } = done;
    let sent = !outcome.landed() && window_attached && to_window(text);
    match (&outcome, sent) {
        (Outcome::Copied, _) => said,
        (Outcome::Replaced, _) => format!("{failed}: {}", outcome.words()),
        (Outcome::Unverified, false) => format!("{said} (not checked: {})", outcome.words()),
        (Outcome::Unverified, true) => format!("{said} (not checked); also sent to the terminal, which sets the clipboard if it allows OSC 52"),
        (Outcome::Failed(_), false) => format!("{failed}: {}", outcome.words()),
        (Outcome::Failed(_), true) => format!("{failed} here ({}): sent to the terminal, which sets the clipboard if it allows OSC 52", outcome.words()),
    }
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

/// What explains a copy that did not work, read from the process that tried: its window station
/// (each has a clipboard of its own), its session, and its job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnosis {
    pub window_station: Option<String>,
    pub session: Option<u32>,
    pub job: Job,
}

/// The one line `headless.log` gets for a copy that failed or could not be checked: what happened,
/// the Win32 error, the window station, the session and whether the job forbids clipboard writes.
/// Never the text.
pub fn log_line(outcome: &Outcome, diagnosis: &Diagnosis) -> String {
    let code = match outcome {
        Outcome::Failed(failure) if failure.code != 0 => format!("Win32 error {}", failure.code),
        _ => "no Win32 error".to_owned(),
    };
    let station = diagnosis.window_station.as_deref().unwrap_or("not known");
    let session = diagnosis.session.map_or_else(|| "not known".to_owned(), |s| s.to_string());
    format!("the clipboard was not set: {}; {code}; window station {station}; session {session}; {}", outcome.words(), diagnosis.job.words())
}

#[cfg(windows)]
pub use win32::copy;

/// Puts `text` on the clipboard, checks it, and logs one line to `headless.log` when it did not
/// work. Runs on a worker's thread: it can wait up to a second for another program.
#[cfg(not(windows))]
pub fn copy(text: &str) -> Outcome {
    let _ = text;
    Outcome::Failed(Failure::new(Reason::Unavailable, 0))
}

#[cfg(windows)]
mod win32 {
    use super::*;
    use std::mem::size_of;
    use windows::core::{w, BOOL, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND};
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
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, GetWindowThreadProcessId, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE};

    /// The clipboard format of UTF-16 text (`CF_UNICODETEXT`).
    const CF_UNICODETEXT: u32 = 13;
    const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
    const ERROR_OUTOFMEMORY: u32 = 14;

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

    /// The clipboard of this process's window station, owned by a message-only window.
    struct Win32 {
        /// The owner: a window nobody sees, which exists for the write only. (Windows' own
        /// documentation says a null owner makes `SetClipboardData` fail, and a Cygwin report of
        /// 2026 found a real window fixed it.) None when it could not be made, or once the write is
        /// done: a null owner then, which is how the text is read back.
        owner: Option<HWND>,
    }

    impl Win32 {
        fn new() -> Win32 {
            // SAFETY: a message-only window of the system's STATIC class, made on this thread and
            // destroyed on it, in `drop`.
            let owner = unsafe {
                let instance = GetModuleHandleW(None).map(HINSTANCE::from).ok();
                CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, instance, None).ok()
            };
            Win32 { owner }
        }

        /// Opens the clipboard, trying again with a backoff while another program has it, for
        /// `budget` in all. The clipboard is closed when the guard goes.
        fn open(&self, budget: Duration) -> Result<Open, Failure> {
            let mut waits = waits(budget);
            loop {
                // SAFETY: opens the clipboard for this thread; `Open` closes it.
                let error = match unsafe { OpenClipboard(self.owner) } {
                    Ok(()) => return Ok(Open),
                    Err(e) => e,
                };
                let Some(wait) = waits.next() else {
                    let code = code_of(&error);
                    return Err(match holder() {
                        Some(program) => Failure::new(Reason::Busy { holder: Some(program) }, code),
                        // Windows does not say who: a program has it if one window has it open, and
                        // a refusal with no holder is a refusal of this process.
                        // SAFETY: a plain query.
                        None if unsafe { GetOpenClipboardWindow() }.is_ok() => Failure::new(Reason::Busy { holder: None }, code),
                        None => refused("OpenClipboard", &error),
                    });
                };
                std::thread::sleep(wait);
            }
        }
    }

    impl Win32 {
        /// Destroys the owner window, if it is still there. The clipboard keeps what it holds, with
        /// no owner.
        fn release_owner(&mut self) {
            if let Some(owner) = self.owner.take() {
                // SAFETY: the window this thread made.
                unsafe {
                    let _ = DestroyWindow(owner);
                }
            }
        }
    }

    impl Drop for Win32 {
        fn drop(&mut self) {
            self.release_owner();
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
            let written = {
                let _open = self.open(OPEN_BUDGET)?;
                write_unicode(&units)
                // The clipboard is closed here, before the owner goes.
            };
            // The text is on the clipboard for good (it was given whole, not to be rendered later),
            // so the owner has no more to do. Nothing pumps this thread's messages, and another
            // program that empties the clipboard while this window owns it sends it one and waits.
            self.release_owner();
            written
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

    /// What explains a copy that did not work, read from this process now.
    fn diagnose() -> Diagnosis {
        // SAFETY: plain queries into buffers of the sizes given.
        unsafe {
            let window_station = GetProcessWindowStation().ok().and_then(|station| {
                let mut name = [0u16; 256];
                let mut needed = 0u32;
                GetUserObjectInformationW(HANDLE(station.0), UOI_NAME, Some(name.as_mut_ptr().cast()), std::mem::size_of_val(&name) as u32, Some(&mut needed)).ok()?;
                let len = name.iter().position(|&u| u == 0).unwrap_or(name.len());
                Some(String::from_utf16_lossy(&name[..len]))
            });
            let mut id = 0u32;
            let session = ProcessIdToSessionId(GetCurrentProcessId(), &mut id).ok().map(|()| id);
            Diagnosis { window_station, session, job: job() }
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
    /// work. Runs on a worker's thread: it can wait up to a second for another program.
    pub fn copy(text: &str) -> Outcome {
        let outcome = copy_with(&mut Win32::new(), text);
        if matches!(outcome, Outcome::Failed(_) | Outcome::Unverified) {
            crate::state::log_headless(&log_line(&outcome, &diagnose()));
        }
        outcome
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The real clipboard, round trip: a hand run on a Windows PC (it replaces what the
        /// clipboard holds, and needs a desktop session where nothing else is writing to it).
        /// `.\build.ps1 test --release -p prestissimo-tui --lib clipboard '--' --ignored --nocapture`
        #[test]
        #[ignore = "writes the real clipboard: run by hand on Windows"]
        fn the_real_clipboard_round_trips_text() {
            use std::time::Instant;
            for text in ["https://music.apple.com/us/song/made-up/1", "caf\u{e9} \u{6f22}\u{5b57} \u{1f600} and a second line\r\nok"] {
                assert_eq!(copy(text), Outcome::Copied, "{text:?}");
                let mut clipboard = Win32::new();
                assert_eq!(clipboard.get().expect("it reads back"), Some(text.to_owned()));
            }
            // The clipboard is closed after a copy: the next one opens at once.
            let started = Instant::now();
            assert_eq!(copy("again"), Outcome::Copied);
            assert!(started.elapsed() < Duration::from_millis(500), "an in-process write takes well under a millisecond; this took {:?}", started.elapsed());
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
        /// Another program sets this at once (and the sequence number moves on).
        Replace(Option<String>),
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
            if let After::Replace(other) = self.after.clone() {
                self.held = other;
                self.sequence += 1;
            }
            Ok(())
        }
        fn get(&mut self) -> Result<Option<String>, Failure> {
            self.calls.borrow_mut().push("get");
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
    fn a_copy_that_cannot_be_read_back_is_unverified_and_is_not_landed() {
        let mut fake = Fake::new(10);
        fake.after = After::CannotRead;
        let outcome = copied_through(&mut fake, "the link");
        assert_eq!(outcome, Outcome::Unverified);
        assert!(!outcome.landed(), "the window is asked too");
    }

    #[test]
    fn a_sequence_number_of_zero_is_no_access_and_nothing_is_written() {
        let mut fake = Fake::new(0);
        let calls = fake.calls.clone();
        assert_eq!(copied_through(&mut fake, "the link"), Outcome::Failed(Failure::new(Reason::NoAccess, 0)));
        assert_eq!(*calls.borrow(), ["sequence"]);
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
        assert_eq!(words(Outcome::Unverified), "the clipboard could not be read back to check it");
        let failed = |reason| words(Outcome::Failed(Failure::new(reason, 5)));
        assert_eq!(failed(Reason::Busy { holder: Some("Ditto.exe".into()) }), "the clipboard is busy: Ditto.exe has it open");
        assert_eq!(failed(Reason::Busy { holder: None }), "the clipboard is busy: another program has it open");
        assert_eq!(failed(Reason::NoAccess), "this program has no access to the clipboard here");
        assert_eq!(failed(Reason::OutOfMemory), "Windows has no memory left for it");
        assert_eq!(failed(Reason::Unchanged), "Windows did not change the clipboard");
        assert_eq!(failed(Reason::Unavailable), "there is no clipboard here");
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

    fn done(outcome: Outcome) -> Finished {
        Finished::new("https://music.apple.com/us/song/x/1".into(), outcome, "Link copied: https://music.apple.com/us/song/x/1", "Could not copy the link")
    }

    /// What `finish` did: the status line, and the texts it handed to a window (which takes them
    /// when `takes`).
    fn finished(outcome: Outcome, attached: bool, takes: bool) -> (String, Vec<String>) {
        let sent = RefCell::new(Vec::new());
        let status = finish(done(outcome), attached, |text| {
            sent.borrow_mut().push(text);
            takes
        });
        (status, sent.into_inner())
    }

    #[test]
    fn a_copy_that_landed_says_so_and_never_goes_to_the_window() {
        let said = "Link copied: https://music.apple.com/us/song/x/1";
        assert_eq!(finished(Outcome::Copied, true, true), (said.to_owned(), vec![]));
        assert_eq!(finished(Outcome::Copied, false, true), (said.to_owned(), vec![]));
        // Replaced: the write worked, so the window is not asked, and the line is honest.
        let (status, sent) = finished(Outcome::Replaced, true, true);
        assert_eq!(status, "Could not copy the link: another program replaced the clipboard at once");
        assert!(sent.is_empty());
    }

    #[test]
    fn a_failed_copy_with_a_window_attached_goes_to_the_window_once_and_says_so() {
        let busy = Outcome::Failed(Failure::new(Reason::Busy { holder: Some("Ditto.exe".into()) }, 5));
        let (status, sent) = finished(busy.clone(), true, true);
        assert_eq!(sent, ["https://music.apple.com/us/song/x/1"], "the text, once");
        assert_eq!(
            status,
            "Could not copy the link here (the clipboard is busy: Ditto.exe has it open): sent to the terminal, which sets the clipboard if it allows OSC 52"
        );
        // A window that would not take it (it stopped reading) is told as failed.
        let (status, sent) = finished(busy.clone(), true, false);
        assert_eq!(sent.len(), 1, "it was tried");
        assert_eq!(status, "Could not copy the link: the clipboard is busy: Ditto.exe has it open");
    }

    #[test]
    fn a_failed_copy_with_no_window_says_it_failed_and_sends_nothing() {
        let (status, sent) = finished(Outcome::Failed(Failure::new(Reason::NoAccess, 0)), false, true);
        assert!(sent.is_empty(), "no window to send it to");
        assert_eq!(status, "Could not copy the link: this program has no access to the clipboard here");
    }

    #[test]
    fn a_copy_that_could_not_be_checked_is_honest_about_it_either_way() {
        let (status, sent) = finished(Outcome::Unverified, false, true);
        assert!(sent.is_empty());
        assert_eq!(status, "Link copied: https://music.apple.com/us/song/x/1 (not checked: the clipboard could not be read back to check it)");
        let (status, sent) = finished(Outcome::Unverified, true, true);
        assert_eq!(sent.len(), 1, "it is not known to have landed, so the window is asked too");
        assert_eq!(status, "Link copied: https://music.apple.com/us/song/x/1 (not checked); also sent to the terminal, which sets the clipboard if it allows OSC 52");
    }

    #[test]
    fn what_was_copied_is_never_in_a_debug() {
        let secret = Finished::new("claude mcp add --token hunter2".into(), Outcome::Copied, "The command hunter2 is on the clipboard", "Copying failed");
        let shown = format!("{secret:?} {:?}", vec![secret.clone()]);
        assert!(!shown.contains("hunter2") && !shown.contains("claude mcp"), "{shown}");
        assert!(shown.contains("30 bytes"), "{shown}");
    }

    #[test]
    fn the_log_line_has_the_error_the_station_the_session_and_the_job_and_never_the_text() {
        let diagnosis = Diagnosis { window_station: Some("WinSta0".into()), session: Some(1), job: Job::Forbids { read: false, write: true } };
        let busy = Outcome::Failed(Failure::new(Reason::Busy { holder: Some("Ditto.exe".into()) }, 5));
        assert_eq!(
            log_line(&busy, &diagnosis),
            "the clipboard was not set: the clipboard is busy: Ditto.exe has it open; Win32 error 5; window station WinSta0; session 1; a job that forbids clipboard writes"
        );
        let unknown = Diagnosis { window_station: None, session: None, job: Job::Unknown };
        assert_eq!(
            log_line(&Outcome::Unverified, &unknown),
            "the clipboard was not set: the clipboard could not be read back to check it; no Win32 error; window station not known; session not known; a job that could not be read"
        );
        for job in [Job::NotInJob, Job::Allows, Job::Forbids { read: true, write: false }, Job::Forbids { read: true, write: true }] {
            let line = log_line(&busy, &Diagnosis { job, ..diagnosis.clone() });
            assert!(line.ends_with(job.words()), "{line}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn there_is_no_clipboard_off_windows() {
        assert_eq!(copy("a"), Outcome::Failed(Failure::new(Reason::Unavailable, 0)));
    }
}
