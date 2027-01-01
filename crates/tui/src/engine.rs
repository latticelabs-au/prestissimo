//! The link to the playback engine: [`EngineLink`], the real [`ProcessEngine`] that drives the
//! `prestissimo-engine serve` child process, and [`RecordingEngine`] for tests.
//!
//! An engine may exit by itself when idle (with Settings' warm-up off; with it on the link starts
//! every engine to stay up, [`ProcessEngine::staying_warm`]), and it ends on a fatal error or a
//! crash, so [`ProcessEngine`] starts it only when something has to play: a `Play` (or a `Warm`) on
//! a stopped engine starts a fresh one; other commands to a stopped engine are dropped (the volume
//! is remembered and replayed at the next start). The app learns that the
//! engine went away from its `Exiting` event, which this link synthesises if the process ends
//! without sending one, and that a fresh process took over from [`EngineLink::generation`]. An
//! engine that could not load (a DLL it needs is missing, a file is damaged) fails before any of its
//! own code runs, so it says nothing: the link reads its exit code, and the app is told why, in the
//! words of [`prestissimo_protocol::failure`], as a fatal error before the `Exiting`.
//!
//! [`prepare_song`] gets a link ready for one song, as a new build does before it takes over from a
//! player that plays it.
//!
//! Nothing here blocks the UI thread: starting the process (CreateProcess, rotating and opening
//! the log), writing its stdin, reading its stdout and finally reaping it all happen on threads
//! of their own. `send` only queues a line.
//!
//! Each line the engine writes to its stderr goes to the log after the time it came and the
//! engine's process id ([`stamp_lines`]), so the lines of engines that ran one after another, or
//! side by side (an old and a new player's in a take-over), can be told apart and timed.
//!
//! A hung engine (alive, but silent while it owes an answer) is killed by a watchdog thread per
//! process (see [`Watch`]): the `Exiting` the link then makes up says [`HUNG`], and the app's
//! restart-once logic takes it from there. What it owes: a first word after its start-up
//! ([`START_LIMIT`]), some answer to a Play ([`ANSWER_LIMIT`]), the start of a Play's song, or of
//! a song it says it loads with no Play, as for a seek that prepares the song again ([`PLAY_LIMIT`]),
//! positions while it plays ([`POSITION_LIMIT`]), and its end once it announced
//! its exit ([`EXIT_LIMIT`]). The watchdog sleeps without a deadline while nothing is due, so an
//! idle engine costs no wake-ups.

use prestissimo_protocol::{Command, Event};
use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Called from a background thread whenever an engine event is ready.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub trait EngineLink {
    fn send(&mut self, cmd: Command) -> Result<()>;
    /// The next event, without blocking.
    fn try_recv(&mut self) -> Option<Event>;
    /// Asks the link to call `waker` whenever an event becomes ready, so the UI loop can sleep
    /// until input or an event arrives. Returns false when the link cannot (the loop then polls
    /// `try_recv` at the tick rate while the engine is up).
    fn set_waker(&mut self, _waker: Waker) -> bool {
        false
    }
    /// Counts the engine processes the link has started. A change tells the app that a fresh
    /// process, which knows nothing of earlier commands such as Prefetch, took over (even when
    /// the old process's `Exiting` never reached the app).
    fn generation(&self) -> u64 {
        0
    }
    /// Whether the link plays on `device` already (None: the system default): it was told so, and
    /// tells every engine it starts. Telling it again changes nothing, and the app then sends
    /// nothing. False when the link does not know, so the app tells it.
    fn has_output(&self, _device: Option<&str>) -> bool {
        false
    }
    /// The person came back to the PC (it woke from sleep, say): a running engine renews at once the
    /// licences that ran out or came due meanwhile (`Command::PersonBack`). Nothing is started for
    /// it, and a link with no engine to tell does nothing.
    fn person_back(&mut self) {}
    /// Settings' warm-up changed while the player runs: every engine the link starts from now on
    /// stays up with nothing playing when `on`, and never exits on idle; off, it exits after its idle
    /// limit. A running engine is told too (`Command::StayWarm`). A link with no engines of its own
    /// to start does nothing.
    fn stay_warm(&mut self, _on: bool) {}
}

impl<T: EngineLink + ?Sized> EngineLink for Box<T> {
    fn send(&mut self, cmd: Command) -> Result<()> {
        (**self).send(cmd)
    }
    fn try_recv(&mut self) -> Option<Event> {
        (**self).try_recv()
    }
    fn set_waker(&mut self, waker: Waker) -> bool {
        (**self).set_waker(waker)
    }
    fn generation(&self) -> u64 {
        (**self).generation()
    }
    fn has_output(&self, device: Option<&str>) -> bool {
        (**self).has_output(device)
    }
    fn person_back(&mut self) {
        (**self).person_back()
    }
    fn stay_warm(&mut self, on: bool) {
        (**self).stay_warm(on)
    }
}

/// Records every command and hands out queued events: for tests and audio-less runs.
#[derive(Debug, Default)]
pub struct RecordingEngine {
    pub sent: Vec<Command>,
    pub events: VecDeque<Event>,
    /// When set, `send` fails with this message.
    pub fail_with: Option<String>,
    /// What [`EngineLink::generation`] reports: bump it to act out a fresh engine process.
    pub generation: u64,
    /// How many times the link was told the person came back ([`EngineLink::person_back`]).
    pub persons_back: usize,
    /// What the link was told of Settings' warm-up, in order ([`EngineLink::stay_warm`]).
    pub stay_warm: Vec<bool>,
}

impl RecordingEngine {
    pub fn take_sent(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.sent)
    }
}

impl EngineLink for RecordingEngine {
    fn send(&mut self, cmd: Command) -> Result<()> {
        if let Some(msg) = &self.fail_with {
            anyhow::bail!("{msg}");
        }
        self.sent.push(cmd);
        Ok(())
    }

    fn try_recv(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn person_back(&mut self) {
        self.persons_back += 1;
    }

    fn stay_warm(&mut self, on: bool) {
        self.stay_warm.push(on);
    }
}

/// Gets `engine` ready to play `catalog_id` at once: tells it the audio output chosen in Settings
/// (`output`, None for the system default, which needs no word), then sends it `Warm` (the protected
/// path's warm-up, at volume 0, which starts a stopped engine) and `Prefetch` (the stream, its
/// license and its first bytes), then reads what it says until it reports the song prepared, or
/// says it cannot, or `wait` is up. Returns the events read, in order, for the app that takes the
/// engine over to hear ([`crate::app::App::on_engine_event`]).
///
/// The output goes first so that the song is built on the output it plays on: the link keeps it
/// for the engine it starts and tells it before anything else ([`ProcessEngine`]), and the app,
/// which tells the link the same output once it has read Settings, finds the link has it already
/// ([`EngineLink::has_output`]) and sends nothing that would make the engine build the song again.
///
/// `from` is the place in the song, in seconds, that it plays at elsewhere: the engine builds the
/// song there, with its first bytes from there, so the Play that follows at about that place only
/// moves on a little, however far into the song it is. None builds it from its start. `next` is the
/// song that follows it there, when there is one: it is prepared from its start, after the first,
/// and is not waited for. It is not built: the Prefetch holds nothing (`held` is false), since the
/// Play follows at once and must not wait behind a second pipeline being built.
///
/// The `Prefetched` the wait ends on is normally that of the song at the place: an engine that
/// starts has its warm-up seed (kept by any engine that prepared a song from its start, the other
/// player's included), so its `Warm` prepares nothing, and only the `Prefetch` does. With no seed
/// (no engine of this user ever prepared a song from its start), the `Warm` prepares the song from
/// its start for its warm-up, and that preparation ends the wait. That is never slower than taking
/// over unprepared: the warm-up plays the song silently from its start, the Play takes it over when
/// its download reaches the place, and for a place it does not reach the preparation at the place
/// is under way by then.
///
/// This is what a new build does to take over from a player that plays that song (see
/// [`crate::control::start_player_prepared`]). It warms whatever Settings' warm-up says: the song
/// plays here in a moment, so the engine starts for it anyway, and the warm-up only does that work
/// before the song is asked for.
///
/// The wait sleeps until the link's waker says an event is ready, as the player's loop does. A link
/// that cannot wake the caller (see [`EngineLink::set_waker`]) is not waited on: what it has
/// ready is read once, and the call returns.
pub fn prepare_song<E: EngineLink + ?Sized>(engine: &mut E, catalog_id: &str, next: Option<&str>, from: Option<f64>, output: Option<&str>, wait: Duration) -> Vec<Event> {
    let deadline = Instant::now() + wait;
    let (wake, woken) = mpsc::channel::<()>();
    let wakes = engine.set_waker(Arc::new(move || {
        let _ = wake.send(());
    }));
    let mut heard = Vec::new();
    let told = output.map(|device| Command::SetOutput { device: Some(device.to_owned()) });
    let prefetch = Command::Prefetch { catalog_ids: std::iter::once(catalog_id).chain(next).map(str::to_owned).collect(), from, held: false };
    let prepare = [Command::Warm { catalog_id: catalog_id.to_owned() }, prefetch];
    for command in told.into_iter().chain(prepare) {
        if engine.send(command).is_err() {
            return heard;
        }
    }
    loop {
        while let Some(event) = engine.try_recv() {
            let done = match &event {
                Event::Prefetched { catalog_id: id } => id == catalog_id,
                // It cannot prepare this song, or any song, or has gone: waiting longer changes nothing.
                Event::Error { catalog_id: id, fatal, .. } => *fatal || id.as_deref().is_none_or(|id| id == catalog_id),
                Event::Exiting { .. } => true,
                _ => false,
            };
            heard.push(event);
            if done {
                return heard;
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if !wakes || left.is_zero() {
            return heard;
        }
        let _ = woken.recv_timeout(left);
    }
}

/// Engine log files rotate past this size, at spawn time.
const LOG_ROTATE_BYTES: u64 = 4 << 20;
/// How long an engine with its end of input (or that announced its exit) gets to exit by itself
/// before it is killed.
pub const EXIT_GRACE: Duration = Duration::from_millis(500);
/// How much longer than [`EXIT_GRACE`] dropping the link waits before it kills the engine itself
/// (only needed when the process thread is stuck writing to an engine that stopped reading).
pub const DROP_MARGIN: Duration = Duration::from_millis(250);
/// A Play to an engine that has spoken already, and no event at all within this, means a hung
/// engine. Generous: the engine answers a Play with Loading at once.
pub const ANSWER_LIMIT: Duration = Duration::from_secs(20);
/// A fresh engine's first word (Ready) comes after its start-up, which waits for the network: the
/// storefront check and, when the cached developer token is stale, a fresh one from the web
/// player's page and script (each request bounded at 30 s by prestissimo-apple, and the check made twice
/// then). Until it has said anything, this is its limit instead of [`ANSWER_LIMIT`].
pub const START_LIMIT: Duration = Duration::from_secs(180);
/// A Play's song starts (Playing), fails (Error), or waits for speakers (NoOutputDevice) within
/// this, Loading aside: preparing it takes at most about 110 s (stream lookup 30 s, playlist 30 s,
/// license request 15 s, license 30 s, key 5 s, each bounded), plus the pipeline's start.
/// Counted from the engine's first word for a Play that started it. A song the engine says it loads
/// with no Play (a seek before where it was built prepares it again) gets the same, from its Loading.
pub const PLAY_LIMIT: Duration = Duration::from_secs(150);
/// An engine whose last report was that it plays sends a Position four times a second: none for
/// this long means a hung engine.
pub const POSITION_LIMIT: Duration = Duration::from_secs(10);
/// An engine that announced its exit ends within this (it gives its own teardown 3 s), or it is
/// killed: an engine left running keeps PlayReady's display-polling thread with it.
pub const EXIT_LIMIT: Duration = Duration::from_secs(5);
/// The reason of the `Exiting` the link makes up for an engine its watchdog killed.
pub const HUNG: &str = "hung";
/// The reason of the `Exiting` the link makes up for an engine that ended with no word of its own
/// and that the watchdog did not kill: it crashed, or something outside ended it.
pub const ENDED: &str = "engine process ended";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long the watchdog lets an engine stay silent while it owes something.
#[derive(Clone, Copy, Debug)]
struct Limits {
    answer: Duration,
    start: Duration,
    play: Duration,
    position: Duration,
    exit: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { answer: ANSWER_LIMIT, start: START_LIMIT, play: PLAY_LIMIT, position: POSITION_LIMIT, exit: EXIT_LIMIT }
    }
}

#[cfg(test)]
impl Limits {
    /// Every limit `d` (the tests then lengthen the ones they do not test).
    fn all(d: Duration) -> Limits {
        Limits { answer: d, start: d, play: d, position: d, exit: d }
    }
}

/// The hung-engine watchdog of one engine process: what the engine owes and by when. The link
/// tells it what it sends ([`Watch::sent`], before the line goes out, so an answer can never
/// come first) and the reader what the engine says ([`Watch::heard`]); its thread
/// ([`Watch::run`]) sleeps on the condvar with a deadline while something is due, and without
/// one otherwise.
pub(crate) struct Watch {
    state: Mutex<WatchState>,
    cv: Condvar,
    limits: Limits,
    /// How often the watchdog thread woke up (the tests count them).
    wakes: AtomicU64,
}

#[derive(Debug, Default)]
struct WatchState {
    /// A Play (or a Warm that started the engine) went out and no event has come since: some
    /// event is due by then.
    answer_due: Option<Instant>,
    /// A Play went out (or the engine said it loads a song with no Play due: a Seek or a Resume that
    /// prepares it again, or its own start of the next song) and the song has neither started,
    /// failed, been paused nor found no speakers: that is due by then (the song's id alongside).
    play_due: Option<(Instant, String)>,
    /// The engine last reported that it plays: its next Position is due by then.
    position_due: Option<Instant>,
    /// The engine announced its exit: its output ends by then.
    exit_due: Option<Instant>,
    /// The engine has said something (so its start-up is over).
    spoke: bool,
    /// The deadline the watchdog thread sleeps towards; None while it sleeps without one (or
    /// has not started).
    sleeping_until: Option<Instant>,
    /// The process is gone or let go: the watchdog thread ends.
    finished: bool,
    /// The watchdog killed the engine for its silence.
    hung: bool,
}

impl WatchState {
    fn due(&self) -> Option<Instant> {
        [self.answer_due, self.play_due.as_ref().map(|(at, _)| *at), self.position_due, self.exit_due]
            .into_iter()
            .flatten()
            .min()
    }

    /// Whether an event about `id` (None: about the engine itself) answers the Play due.
    fn answers_play(&self, id: Option<&str>) -> bool {
        self.play_due.as_ref().is_some_and(|(_, asked)| id.is_none_or(|id| id == asked.as_str()))
    }
}

impl Watch {
    fn new(limits: Limits) -> Watch {
        Watch { state: Mutex::new(WatchState::default()), cv: Condvar::new(), limits, wakes: AtomicU64::new(0) }
    }

    /// Changes the state, then wakes the watchdog only if it must look sooner than it planned,
    /// stop waiting for a deadline that is gone, or leave. A deadline that only moved later (a
    /// Position while playing) it finds when it wakes at the earlier one.
    fn update(&self, change: impl FnOnce(&mut WatchState)) {
        let mut s = lock(&self.state);
        change(&mut s);
        let wake = s.finished
            || match (s.due(), s.sleeping_until) {
                (None, None) => false,
                (Some(due), Some(until)) => due < until,
                _ => true,
            };
        if wake {
            self.cv.notify_all();
        }
    }

    /// A command is about to go to the engine.
    pub(crate) fn sent(&self, cmd: &Command, now: Instant) {
        let Limits { answer, start, play, .. } = self.limits;
        let first_word = |s: &WatchState| now + if s.spoke { answer } else { start };
        match cmd {
            // Some event is due from the first one left unanswered; the song's start from the
            // latest Play (a new Play replaces the song being prepared).
            Command::Play { catalog_id, .. } => self.update(|s| {
                let due = first_word(s);
                s.answer_due.get_or_insert(due);
                // Before its first word the engine is still starting: the song's limit runs from
                // that word (see `heard`), so until then it is no sooner than start-up plus it.
                let play_due = now + play + if s.spoke { Duration::ZERO } else { start };
                s.play_due = Some((play_due, catalog_id.clone()));
            }),
            // A Warm that starts the engine is answered by its first word. To an engine that has
            // spoken it owes nothing: a warm-up that fails ends without a word.
            Command::Warm { .. } => self.update(|s| {
                if !s.spoke {
                    let due = first_word(s);
                    s.answer_due.get_or_insert(due);
                }
            }),
            // Positions stop after a Pause. A Stop also drops the song being prepared (and has
            // no answer); so does a Shutdown, answered by Exiting.
            Command::Pause => self.update(|s| s.position_due = None),
            Command::Stop | Command::Shutdown => self.update(|s| {
                s.position_due = None;
                s.play_due = None;
            }),
            _ => {}
        }
    }

    /// The engine said something.
    pub(crate) fn heard(&self, ev: &Event, now: Instant) {
        let Limits { play, position, exit, .. } = self.limits;
        self.update(|s| {
            if !s.spoke {
                s.spoke = true;
                // A Play that started the engine: its song is prepared only now that it is up.
                if let Some((due, _)) = s.play_due.as_mut() {
                    *due = now + play;
                }
            }
            s.answer_due = None;
            match ev {
                Event::Playing { catalog_id, .. } | Event::Position { catalog_id, .. } => {
                    s.position_due = Some(now + position);
                    if s.answers_play(Some(catalog_id.as_str())) {
                        s.play_due = None;
                    }
                }
                // About other songs: they leave playback as it was.
                Event::Prefetched { .. } | Event::Warmed { .. } => {}
                // Not playing (or not known to be: a harmless error leaves positions coming,
                // and the next one expects them again).
                Event::Paused { catalog_id, .. } | Event::Ended { catalog_id } => {
                    s.position_due = None;
                    if s.answers_play(Some(catalog_id.as_str())) {
                        s.play_due = None;
                    }
                }
                Event::Error { catalog_id, .. } => {
                    s.position_due = None;
                    if s.answers_play(catalog_id.as_deref()) {
                        s.play_due = None;
                    }
                }
                // Waiting for speakers is no hang, however long it takes.
                Event::NoOutputDevice => {
                    s.position_due = None;
                    s.play_due = None;
                }
                // Its output ends soon (an engine whose teardown hangs is killed).
                Event::Exiting { .. } => {
                    s.position_due = None;
                    s.play_due = None;
                    s.exit_due = Some(now + exit);
                }
                // Loading answers a Play at once, before any of the work: the song is still due. With
                // no Play due, the engine builds a song with no Play: a Seek or a Resume that prepares
                // it again, or its own start of the next song. That song's start is due as a Play's
                // is, so a build that hangs is caught there too.
                Event::Loading { catalog_id } => {
                    s.position_due = None;
                    if s.play_due.is_none() {
                        s.play_due = Some((now + play, catalog_id.clone()));
                    }
                }
                Event::Ready { .. } => s.position_due = None,
            }
        });
    }

    /// The process is gone or let go: the watchdog thread ends.
    pub(crate) fn finish(&self) {
        self.update(|s| s.finished = true);
    }

    /// Whether the watchdog killed the engine.
    pub(crate) fn hung(&self) -> bool {
        lock(&self.state).hung
    }

    #[cfg(test)]
    pub(crate) fn wakes(&self) -> u64 {
        self.wakes.load(Ordering::Relaxed)
    }

    /// When some answer is due, and when the asked song's start (the tests check the deadlines
    /// themselves, not only the kills they lead to).
    #[cfg(test)]
    fn deadlines(&self) -> (Option<Instant>, Option<Instant>) {
        let s = lock(&self.state);
        (s.answer_due, s.play_due.as_ref().map(|(at, _)| *at))
    }

    /// The watchdog thread: sleeps until something is due, and calls `kill` once the engine has
    /// stayed silent past it. Returns after the kill or when the process is finished.
    pub(crate) fn run(&self, kill: impl FnOnce()) {
        let mut s = lock(&self.state);
        loop {
            if s.finished {
                return;
            }
            let now = Instant::now();
            match s.due() {
                Some(due) if due <= now => {
                    s.hung = true;
                    s.finished = true;
                    drop(s);
                    kill();
                    return;
                }
                Some(due) => {
                    s.sleeping_until = Some(due);
                    s = match self.cv.wait_timeout(s, due - now) {
                        Ok((g, _)) => g,
                        Err(e) => e.into_inner().0,
                    };
                }
                None => {
                    s.sleeping_until = None;
                    s = self.cv.wait(s).unwrap_or_else(|e| e.into_inner());
                }
            }
            self.wakes.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// One protocol line, newline included.
fn line(cmd: &Command) -> String {
    let mut line = prestissimo_protocol::encode(cmd);
    line.push('\n');
    line
}

/// What to run.
struct Launch {
    program: PathBuf,
    args: Vec<OsString>,
    log: Option<PathBuf>,
    /// Each engine stays up with nothing playing (Settings' warm-up on): a paused song stays built at
    /// its place however long the pause, so Play resumes it at once. Read as each engine starts, and
    /// set by the link as the setting changes ([`EngineLink::stay_warm`]).
    stay_warm: AtomicBool,
}

/// The idle limit to give an engine: "0" (it never exits on idle) when it is to stay warm, unless
/// this process was started with `PRESTISSIMO_ENGINE_IDLE_SECS` already set (the tests that time
/// an idle exit set it), which the engine then inherits as it is. None: nothing is set.
fn idle_setting(stay_warm: bool, inherited: Option<&std::ffi::OsStr>) -> Option<&'static str> {
    (stay_warm && inherited.is_none()).then_some("0")
}

/// Whether a running engine is told of a change of Settings' warm-up ([`Command::StayWarm`]): not
/// when this process was started with `PRESTISSIMO_ENGINE_IDLE_SECS` set, whose limit its engines
/// keep, as they do as they start ([`idle_setting`]).
fn tells_stay_warm(inherited: Option<&std::ffi::OsStr>) -> bool {
    inherited.is_none()
}

impl Launch {
    /// The log, rotated when it grew past [`LOG_ROTATE_BYTES`], opened to append to. None when there
    /// is none, or it cannot be opened: the engine's stderr then goes nowhere.
    fn log_file(&self) -> Option<File> {
        let path = self.log.as_ref()?;
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_ROTATE_BYTES) {
            let _ = std::fs::rename(path, path.with_extension("log.1"));
        }
        OpenOptions::new().create(true).append(true).open(path).ok()
    }

    fn start(&self) -> Result<(Child, ChildStdin, ChildStdout)> {
        let log = self.log_file();
        let mut cmd = std::process::Command::new(&self.program);
        cmd.args(&self.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(if log.is_some() { Stdio::piped() } else { Stdio::null() });
        if let Some(idle) = idle_setting(self.stay_warm.load(Ordering::Relaxed), std::env::var_os("PRESTISSIMO_ENGINE_IDLE_SECS").as_deref()) {
            cmd.env("PRESTISSIMO_ENGINE_IDLE_SECS", idle);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // No console of its own: the engine never touches the terminal the TUI draws on.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().with_context(|| format!("starting the engine {}", self.program.display()))?;
        // The engine (and the protected audio process it starts) dies with this process, however
        // this process ends: a closed window, Ctrl+C, Task Manager. Music never outlives the app.
        #[cfg(windows)]
        tie_to_this_process(&child);
        if let (Some(log), Some(stderr)) = (log, child.stderr.take()) {
            // A pipe nobody reads would stop the engine at its next line, and a closed one would end
            // it: an engine whose lines cannot be read is not run.
            if let Err(e) = stamp_lines(stderr, log, child.id()) {
                reap(&mut child);
                anyhow::bail!("starting the engine {}: its log: {e}", self.program.display());
            }
        }
        match (child.stdin.take(), child.stdout.take()) {
            (Some(stdin), Some(stdout)) => Ok((child, stdin, stdout)),
            _ => {
                reap(&mut child);
                anyhow::bail!("starting the engine {}: no pipes to it", self.program.display())
            }
        }
    }
}

/// Waits for a child to exit (releasing its handle), killing it first if it is still running.
fn reap(child: &mut Child) {
    if !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = child.kill();
    }
    let _ = child.wait();
}

/// What to tell the user of an engine that could not be started. When Windows refused to create the
/// process (the file is damaged or for another kind of PC, a security program or a policy blocks it)
/// that is the words every part that reports a failure shares for the error, with what to do (see
/// [`prestissimo_protocol::failure::spawn_sentence`]), not the system's raw text and the install path,
/// which a notification from the icon would show. Any other failure is told as the link has it.
fn start_failure_words(error: &anyhow::Error) -> String {
    match error.root_cause().downcast_ref::<std::io::Error>() {
        Some(refused) => prestissimo_protocol::failure::spawn_error_sentence(refused),
        None => format!("{error:#}"),
    }
}

/// How long [`ended_with`] gives an engine whose output ended to be seen as ended: the system signals
/// a process a moment after it closes its pipes, and this is only a ceiling (the wait is on the
/// process, and ends as it ends).
const ENDED_WAIT: Duration = Duration::from_millis(100);

/// The exit code an engine left with by itself, as Windows has it, once its output has ended (a
/// program that could not load leaves with a code such as `0xC0000135`: see
/// [`prestissimo_protocol::failure`]). None when the link has let go of the process, or it is still
/// running after [`ENDED_WAIT`]. Nothing is killed or reaped here.
fn ended_with(child: &Mutex<Option<Child>>) -> Option<u32> {
    let mut slot = lock(child);
    let child = slot.as_mut()?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Threading::WaitForSingleObject;
        // SAFETY: the child's process handle, which lives as long as `child`; the call only waits.
        let _ = unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), ENDED_WAIT.as_millis() as u32) };
    }
    child.try_wait().ok().flatten().and_then(|status| status.code()).map(prestissimo_protocol::failure::code_from_i32)
}

/// One engine process, as the UI thread sees it.
struct Running {
    /// Lines for the process thread. Dropping it closes the engine's stdin once they are written.
    input: Option<Sender<String>>,
    /// False once the process announced its exit, its stdout closed, a write failed, or it could
    /// not be started.
    alive: Arc<AtomicBool>,
    /// The process once started, so dropping the link can kill it if its thread is stuck.
    child: Arc<Mutex<Option<Child>>>,
    /// Disconnects when the process thread has finished: the process has exited or was killed.
    done: Receiver<()>,
    /// Its hung-engine watchdog.
    watch: Arc<Watch>,
}

/// The thread that owns one engine process from start to reaping.
struct Process {
    launch: Arc<Launch>,
    generation: u64,
    tx: Sender<(u64, Event)>,
    waker: Arc<Mutex<Option<Waker>>>,
    alive: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    watch: Arc<Watch>,
}

impl Process {
    fn emit(&self, ev: Event) {
        if self.tx.send((self.generation, ev)).is_ok() {
            wake(&self.waker);
        }
    }

    /// Reports a process that never got going, in the app's terms: no song can play (a fatal
    /// error: the app then starts nothing by itself until the user plays something), and there
    /// is no engine.
    fn failed(&self, message: String) {
        self.alive.store(false, Ordering::Release);
        self.watch.finish();
        self.emit(Event::Error { catalog_id: None, message, fatal: true });
        self.emit(Event::Exiting { reason: "the engine did not start".into() });
    }

    fn run(self, lines: Receiver<String>) {
        let (child, stdin, stdout) = match self.launch.start() {
            Ok(started) => started,
            Err(e) => return self.failed(start_failure_words(&e)),
        };
        let (exited_tx, exited) = mpsc::channel::<()>();
        // Kept before the reader starts: an engine that cannot load ends at once, and the reader,
        // as its output ends, reads how.
        *lock(&self.child) = Some(child);
        let reader = {
            let (generation, tx, waker, alive, watch, child) =
                (self.generation, self.tx.clone(), self.waker.clone(), self.alive.clone(), self.watch.clone(), self.child.clone());
            std::thread::Builder::new().name("engine-events".into()).spawn(move || {
                // An engine that could not load (a DLL it needs is missing, a file is damaged) fails
                // before any of its own code runs, so it cannot say why: its exit code is all there
                // is. Nothing can play until that is repaired, so it is a fatal error, in plain
                // words, as for an engine that did not start, and before the `Exiting`.
                let why_not_started = || {
                    let code = ended_with(&child).filter(|code| prestissimo_protocol::failure::cannot_start(*code))?;
                    Some(prestissimo_protocol::failure::exit_sentence(code))
                };
                read_events(stdout, generation, &tx, &alive, &waker, &watch, &why_not_started);
                drop(exited_tx);
            })
        };
        if let Err(e) = reader {
            if let Some(mut child) = lock(&self.child).take() {
                reap(&mut child);
            }
            return self.failed(format!("starting the engine reader: {e}"));
        }
        // The watchdog kills the engine should it fall silent while it owes an answer; the
        // reader then sees its output end and reports it hung. (Should its thread not start,
        // the engine runs unwatched, as before there was one: nothing to tell the user.)
        {
            let (watch, child) = (self.watch.clone(), self.child.clone());
            let _ = std::thread::Builder::new().name("engine-watchdog".into()).spawn(move || {
                watch.run(|| {
                    if let Some(c) = lock(&child).as_mut() {
                        let _ = c.kill();
                    }
                })
            });
        }
        // Until the link lets go of this process (a newer one took over, or the app is quitting)
        // or the engine stops taking input.
        write_commands(stdin, lines, &self.alive);
        // Its stdin is closed now, so the engine shuts down. Give it a moment, then make sure.
        let _ = exited.recv_timeout(EXIT_GRACE);
        let child = lock(&self.child).take();
        if let Some(mut child) = child {
            reap(&mut child);
        }
        self.watch.finish();
    }
}

/// `prestissimo-engine serve` as a child process: one JSON line per command on its stdin, its stdout lines
/// decoded as events, its stderr appended to a log file. Each process gets a thread that starts
/// it, writes its commands, and reaps it (killing it if it will not exit), plus a reader thread.
pub struct ProcessEngine {
    launch: Arc<Launch>,
    running: Option<Running>,
    /// Events tagged with the generation of the process that sent them; stale ones are dropped.
    tx: Sender<(u64, Event)>,
    rx: Receiver<(u64, Event)>,
    generation: u64,
    waker: Arc<Mutex<Option<Waker>>>,
    volume: Option<f64>,
    /// The output chosen, told to each process that starts (Some(None) is the default output).
    output: Option<Option<String>>,
    /// What each process's watchdog allows (shortened by the tests).
    limits: Limits,
}

impl ProcessEngine {
    /// `prestissimo-engine` next to the running executable, or `PRESTISSIMO_ENGINE` when set; stderr goes to
    /// `%LOCALAPPDATA%\prestissimo\engine.log`.
    pub fn new() -> Result<Self> {
        let program = match std::env::var_os("PRESTISSIMO_ENGINE") {
            Some(p) if !p.is_empty() => PathBuf::from(p),
            _ => std::env::current_exe()
                .context("locating the prestissimo executable")?
                .with_file_name(format!("prestissimo-engine{}", std::env::consts::EXE_SUFFIX)),
        };
        Ok(Self::with_command(program, vec!["serve".into()], Some(crate::state::local_dir().join("engine.log"))))
    }

    /// Any program speaking the engine protocol, with these arguments; `log` receives its stderr
    /// (discarded when None).
    pub fn with_command(program: impl Into<PathBuf>, args: Vec<OsString>, log: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel();
        ProcessEngine {
            launch: Arc::new(Launch { program: program.into(), args, log, stay_warm: AtomicBool::new(false) }),
            running: None,
            tx,
            rx,
            generation: 0,
            waker: Arc::new(Mutex::new(None)),
            volume: None,
            output: None,
            limits: Limits::default(),
        }
    }

    /// Tells the link the audio output saved in Settings (in the state file `state`), before it
    /// starts any engine: the first command of every engine it starts is then that output, so no
    /// song is ever built on another, whatever starts the engine (a Play or a Warm, an AI client's
    /// before the player's first frame, a take-over's). The player does this as it starts
    /// (`main.rs`). Nothing is told for the system default, which every engine starts on. Whether
    /// the output is there is the engine's to look at as it builds (crate::machine in
    /// prestissimo-engine): one that is not plays on the default meanwhile.
    pub fn with_saved_output(self, state: &Path) -> Self {
        self.with_output(crate::state::load_output(state))
    }

    /// [`ProcessEngine::with_saved_output`] with the output already read (None: the system
    /// default), as the player reads it with the rest of its state ([`crate::state::load_with_output`]).
    pub fn with_output(mut self, choice: Option<crate::output::Choice>) -> Self {
        if let Some(choice) = choice {
            self.output = Some(Some(choice.id));
        }
        self
    }

    /// Every engine this link starts stays up with nothing playing when `on` (Settings' warm-up, read
    /// from the state file as the player starts, `main.rs`): it never exits on idle, so a song
    /// paused for any length of time resumes at once. Off, an engine exits after its idle limit
    /// (600 s) as before. A change of the setting while the player runs comes through
    /// [`EngineLink::stay_warm`], which tells the engine running too.
    pub fn staying_warm(self, on: bool) -> Self {
        self.launch.stay_warm.store(on, Ordering::Relaxed);
        self
    }

    /// Shorter watchdog limits, so tests need not wait 20 s for a hung engine.
    #[cfg(test)]
    fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn program(&self) -> &Path {
        &self.launch.program
    }

    /// True while a child process is up (or starting) and has not announced its exit.
    pub fn is_running(&self) -> bool {
        self.running.as_ref().is_some_and(|r| r.alive.load(Ordering::Acquire))
    }

    /// Queues a line for the engine; false when its thread is gone (the process went away).
    fn write(&mut self, cmd: &Command) -> bool {
        let Some(r) = self.running.as_ref() else { return false };
        let ok = r.input.as_ref().is_some_and(|input| input.send(line(cmd)).is_ok());
        if !ok {
            r.alive.store(false, Ordering::Release);
        }
        ok
    }

    /// Starts a fresh engine process whose first command is `play` (a Play or a Warm). Returns at once: the process is started
    /// on its own thread, and a failure to start it arrives as an `Error` event.
    fn start(&mut self, play: &Command) -> Result<()> {
        // Letting go of the old process closes its input: its thread reaps it (killing it if it
        // lingers), off this thread.
        self.running = None;
        let (input, lines) = mpsc::channel::<String>();
        if let Some(volume) = self.volume {
            let _ = input.send(line(&Command::SetVolume { volume }));
        }
        if let Some(device) = self.output.clone() {
            let _ = input.send(line(&Command::SetOutput { device }));
        }
        // The answer is due from now: starting the process is part of answering.
        let watch = Arc::new(Watch::new(self.limits));
        watch.sent(play, Instant::now());
        let _ = input.send(line(play));
        let alive = Arc::new(AtomicBool::new(true));
        let child = Arc::new(Mutex::new(None));
        let (done_tx, done) = mpsc::channel::<()>();
        let process = Process {
            launch: self.launch.clone(),
            generation: self.generation + 1,
            tx: self.tx.clone(),
            waker: self.waker.clone(),
            alive: alive.clone(),
            child: child.clone(),
            watch: watch.clone(),
        };
        std::thread::Builder::new()
            .name("engine-process".into())
            .spawn(move || {
                process.run(lines);
                drop(done_tx);
            })
            .context("starting the engine thread")?;
        self.generation += 1;
        self.running = Some(Running { input: Some(input), alive, child, done, watch });
        Ok(())
    }
}

impl EngineLink for ProcessEngine {
    fn send(&mut self, cmd: Command) -> Result<()> {
        if let Command::SetVolume { volume } = cmd {
            self.volume = Some(volume);
        }
        if let Command::SetOutput { device } = &cmd {
            self.output = Some(device.clone());
        }
        if self.is_running() {
            // Before the line goes out, so the engine's answer cannot come first.
            if let Some(r) = &self.running {
                r.watch.sent(&cmd, Instant::now());
            }
            if self.write(&cmd) {
                return Ok(());
            }
        }
        match cmd {
            // A stopped engine, or one that exited between our check and the write: a Play
            // starts it, and so does a Warm (getting it ready before the first Play).
            Command::Play { .. } | Command::Warm { .. } => self.start(&cmd),
            // Nothing to pause, seek, warm or stop: the next Play starts from scratch.
            _ => Ok(()),
        }
    }

    fn try_recv(&mut self) -> Option<Event> {
        loop {
            let (generation, ev) = self.rx.try_recv().ok()?;
            if generation == self.generation {
                return Some(ev);
            }
        }
    }

    fn set_waker(&mut self, waker: Waker) -> bool {
        *lock(&self.waker) = Some(waker);
        true
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn has_output(&self, device: Option<&str>) -> bool {
        self.output.as_ref().is_some_and(|told| told.as_deref() == device)
    }

    fn person_back(&mut self) {
        // It owes no answer: the watchdog is not told. A stopped engine has no licence to renew.
        if self.is_running() {
            self.write(&Command::PersonBack);
        }
    }

    fn stay_warm(&mut self, on: bool) {
        let was = self.launch.stay_warm.swap(on, Ordering::Relaxed);
        // The engine running stays up from now on, or exits after its idle limit counted from now.
        if was != on && self.is_running() && tells_stay_warm(std::env::var_os("PRESTISSIMO_ENGINE_IDLE_SECS").as_deref()) {
            self.write(&Command::StayWarm { on });
        }
    }
}

impl Drop for ProcessEngine {
    fn drop(&mut self) {
        let Some(mut r) = self.running.take() else { return };
        if r.alive.load(Ordering::Acquire) {
            if let Some(input) = &r.input {
                let _ = input.send(line(&Command::Shutdown));
            }
        }
        // The process thread writes what is queued, then closes stdin: the engine sees end of
        // input even if Shutdown was lost. The thread gives it EXIT_GRACE to exit, then kills it;
        // wait for that, so no engine outlives us holding PlayReady and the audio device.
        drop(r.input.take());
        if let Err(RecvTimeoutError::Timeout) = r.done.recv_timeout(EXIT_GRACE + DROP_MARGIN) {
            // The thread is stuck writing to an engine that stopped reading: only a kill frees it.
            if let Some(mut child) = lock(&r.child).take() {
                let _ = child.kill();
            }
        }
    }
}

/// The writer: one line per command, in order, until the sender is dropped or a write fails.
/// Returning drops `stdin`, which closes the engine's input.
fn write_commands(mut stdin: ChildStdin, lines: Receiver<String>, alive: &AtomicBool) {
    for line in lines {
        if stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()).is_err() {
            alive.store(false, Ordering::Release);
            return;
        }
    }
}

/// Calls the waker kept in `waker`, if one was given: the one way the player's loop is woken, from
/// the engine's reader, the inbox's notifiers and the window's writer. It clones the waker out first,
/// so no lock is held while it runs.
pub(crate) fn wake(waker: &Mutex<Option<Waker>>) {
    let w = lock(waker).clone();
    if let Some(w) = w {
        w();
    }
}

/// The reader thread: one event per stdout line until end of file, each also told to the
/// process's watchdog. Lines that are not protocol events are skipped (they are no answer).
/// Ends with an `Exiting` event, synthesised when the engine sent none: [`HUNG`] when the
/// watchdog killed it. An engine that ended with no word and that was not killed is asked `why_not_started`
/// first, which may say that it never could start (see [`ended_with`]): that is a fatal error
/// before the `Exiting`, as one for an engine that did not start is.
pub(crate) fn read_events<R: Read>(
    out: R,
    generation: u64,
    tx: &Sender<(u64, Event)>,
    alive: &AtomicBool,
    waker: &Mutex<Option<Waker>>,
    watch: &Watch,
    why_not_started: &dyn Fn() -> Option<String>,
) {
    let mut reader = BufReader::with_capacity(16 << 10, out);
    let mut line = Vec::with_capacity(256);
    let mut announced = false;
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(text) = std::str::from_utf8(&line) else { continue };
        let Ok(ev) = prestissimo_protocol::decode::<Event>(text) else { continue };
        watch.heard(&ev, Instant::now());
        if matches!(ev, Event::Exiting { .. }) {
            announced = true;
            alive.store(false, Ordering::Release);
        }
        if tx.send((generation, ev)).is_err() {
            watch.finish();
            return;
        }
        wake(waker);
    }
    alive.store(false, Ordering::Release);
    watch.finish();
    if !announced {
        let hung = watch.hung();
        if let Some(message) = (!hung).then(why_not_started).flatten() {
            let _ = tx.send((generation, Event::Error { catalog_id: None, message, fatal: true }));
            wake(waker);
        }
        let reason = if hung { HUNG } else { ENDED };
        let _ = tx.send((generation, Event::Exiting { reason: reason.into() }));
        wake(waker);
    }
}

/// Writes each line the engine says on its stderr to its log, after the time it came ([`wall_clock`])
/// and the engine's process id, on a thread of its own that sleeps in its read until the next line
/// and ends with the engine's stderr. It reads to the end whatever the file does: a pipe nobody reads
/// would stop the engine at its next line.
fn stamp_lines(stderr: impl Read + Send + 'static, mut log: File, pid: u32) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("engine-log".into())
        .stack_size(64 << 10)
        .spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut line = Vec::with_capacity(256);
            loop {
                line.clear();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
                let text = String::from_utf8_lossy(&line);
                let _ = writeln!(log, "{}", stamped(SystemTime::now(), pid, text.trim_end_matches(['\r', '\n'])));
            }
        })
        .map(|_| ())
}

/// An engine's log line as the log has it: when it came, which engine said it, and what it said.
pub fn stamped(at: SystemTime, pid: u32, line: &str) -> String {
    format!("{} prestissimo-engine (pid {pid}): {line}", wall_clock(at))
}

/// `at` as a wall-clock time in UTC, to the millisecond: `2026-12-30T00:45:09.123Z`.
pub fn wall_clock(at: SystemTime) -> String {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    // The civil date of a day count (Howard Hinnant's civil_from_days): eras of 400 years, each
    // year from 1 March, so that a leap day ends its year.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z", rest / 3_600, rest % 3_600 / 60, rest % 60, since.subsec_millis())
}

/// Appends a line to a log file, best effort.
pub fn log_line(path: &Path, line: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

/// Puts `child` in this process's kill-on-close job: when this process ends, by any means, its
/// last handle to the job closes and Windows ends every process in it at once. Children the
/// engine starts (Media Foundation's protected audio process) join the job with it.
#[cfg(windows)]
pub(crate) fn tie_to_this_process(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    // One job for the whole process, never closed by hand: its handle closes when the process ends.
    static JOB: OnceLock<Option<isize>> = OnceLock::new();
    let job = JOB.get_or_init(|| {
        // SAFETY: creating an unnamed job and setting its limits; the handle is kept for good.
        unsafe {
            let job = CreateJobObjectW(None, windows::core::PCWSTR::null()).inspect_err(|e| {
                if std::env::var_os("PRESTISSIMO_JOB_DEBUG").is_some() {
                    eprintln!("creating the job: {e:?}");
                }
            }).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .ok()?;
            Some(job.0 as isize)
        }
    });
    if let Some(job) = job {
        // SAFETY: both handles are valid; a failure only means the engine is not tied (it still
        // stops when its command pipe closes).
        let tied = unsafe { AssignProcessToJobObject(HANDLE(*job as *mut std::ffi::c_void), HANDLE(child.as_raw_handle())) };
        if std::env::var_os("PRESTISSIMO_JOB_DEBUG").is_some() {
            eprintln!("tie engine {} to the job: {tied:?}", child.id());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    #[test]
    fn an_engine_that_stays_warm_is_told_never_to_idle_out_unless_a_limit_is_inherited() {
        assert_eq!(super::idle_setting(true, None), Some("0"), "warm-up on: it never idles out");
        assert_eq!(super::idle_setting(false, None), None, "warm-up off: its own 600 s");
        assert_eq!(super::idle_setting(true, Some(std::ffi::OsStr::new("15"))), None, "a limit set for this process is the engine's");
        assert!(super::tells_stay_warm(None));
        assert!(!super::tells_stay_warm(Some(std::ffi::OsStr::new("15"))), "nor is it changed while the engine runs");
    }

    fn counting_waker() -> (Arc<Mutex<Option<Waker>>>, Arc<AtomicUsize>) {
        let n = Arc::new(AtomicUsize::new(0));
        let c = n.clone();
        let w: Waker = Arc::new(move || {
            c.fetch_add(1, Ordering::Relaxed);
        });
        (Arc::new(Mutex::new(Some(w))), n)
    }

    /// A waker that signals a channel, for waiting on a real link's events.
    fn channel_waker(e: &mut ProcessEngine) -> Receiver<()> {
        let (tx, rx) = mpsc::channel::<()>();
        assert!(e.set_waker(Arc::new(move || {
            let _ = tx.send(());
        })));
        rx
    }

    /// Every event up to and including the next `Exiting`, waiting at most `limit`.
    fn until_exiting(e: &mut ProcessEngine, wakes: &Receiver<()>, limit: Duration) -> Vec<Event> {
        let mut got = Vec::new();
        let deadline = Instant::now() + limit;
        while !matches!(got.last(), Some(Event::Exiting { .. })) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(wakes.recv_timeout(left).is_ok(), "no Exiting from the engine; got {got:?}");
            while let Some(ev) = e.try_recv() {
                got.push(ev);
            }
        }
        got
    }

    /// A link that wakes the caller as an event is queued, as [`ProcessEngine`] does, for the waits
    /// on an engine's word. `says` queues an event from any thread; `looks` counts the reads.
    #[derive(Default)]
    struct Waking {
        sent: Vec<Command>,
        fail: bool,
        queue: Arc<Mutex<VecDeque<Event>>>,
        waker: Arc<Mutex<Option<Waker>>>,
        looks: Arc<AtomicUsize>,
    }

    impl Waking {
        /// What an engine saying `event` does, from wherever it runs: queue it, then wake whoever waits.
        fn says(&self) -> impl Fn(Event) + Send + 'static {
            let (queue, waker) = (self.queue.clone(), self.waker.clone());
            move |event| {
                queue.lock().unwrap().push_back(event);
                let wake = waker.lock().unwrap().clone();
                if let Some(wake) = wake {
                    wake();
                }
            }
        }
    }

    impl EngineLink for Waking {
        fn send(&mut self, cmd: Command) -> Result<()> {
            if self.fail {
                anyhow::bail!("gone");
            }
            self.sent.push(cmd);
            Ok(())
        }
        fn try_recv(&mut self) -> Option<Event> {
            self.looks.fetch_add(1, Ordering::SeqCst);
            self.queue.lock().unwrap().pop_front()
        }
        fn set_waker(&mut self, waker: Waker) -> bool {
            *self.waker.lock().unwrap() = Some(waker);
            true
        }
    }

    fn warm_and_prefetch(id: &str, from: Option<f64>) -> Vec<Command> {
        vec![Command::Warm { catalog_id: id.into() }, Command::Prefetch { catalog_ids: vec![id.into()], from, held: false }]
    }

    /// The song is prepared when the engine says so: Warm and Prefetch go, in that order, and what the
    /// engine said up to its word on the song is handed back, the rest left in its queue.
    #[test]
    fn a_song_is_prepared_when_the_engine_says_so() {
        let mut engine = Waking::default();
        let says = engine.says();
        let warmed = Event::Warmed { catalog_id: "7".into(), ms: 3000 };
        for event in [
            Event::Ready { startup_ms: 5 },
            // Another song's preparation is not this one's.
            Event::Prefetched { catalog_id: "8".into() },
            Event::Prefetched { catalog_id: "7".into() },
            warmed.clone(),
        ] {
            says(event);
        }
        let t = Instant::now();
        let heard = prepare_song(&mut engine, "7", None, Some(42.5), None, Duration::from_secs(5));
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        assert_eq!(engine.sent, warm_and_prefetch("7", Some(42.5)), "the song is prepared at the place it plays at elsewhere");
        assert_eq!(heard, [Event::Ready { startup_ms: 5 }, Event::Prefetched { catalog_id: "8".into() }, Event::Prefetched { catalog_id: "7".into() }]);
        assert_eq!(engine.queue.lock().unwrap().iter().cloned().collect::<Vec<_>>(), [warmed], "what came after is left for the app's loop");
    }

    /// The song that follows is prepared with it, in the one Prefetch after the song, and is not
    /// waited for: the wait ends on the first song's word.
    #[test]
    fn the_song_after_it_is_prepared_too_and_not_waited_for() {
        let mut engine = Waking::default();
        engine.says()(Event::Prefetched { catalog_id: "7".into() });
        let heard = prepare_song(&mut engine, "7", Some("8"), Some(42.5), None, Duration::from_secs(5));
        assert_eq!(heard, [Event::Prefetched { catalog_id: "7".into() }]);
        assert_eq!(engine.sent, [Command::Warm { catalog_id: "7".into() }, Command::Prefetch { catalog_ids: vec!["7".into(), "8".into()], from: Some(42.5), held: false }]);
    }

    /// The output chosen in Settings goes first, so the song is built on the output it plays on; the
    /// system default needs no word. A link the output cannot be told to is not sent the rest.
    #[test]
    fn the_output_chosen_goes_before_the_song_is_prepared() {
        let mut engine = Waking::default();
        engine.says()(Event::Prefetched { catalog_id: "7".into() });
        let heard = prepare_song(&mut engine, "7", None, Some(42.5), Some("{endpoint}"), Duration::from_secs(5));
        assert_eq!(heard, [Event::Prefetched { catalog_id: "7".into() }]);
        let mut sent = vec![Command::SetOutput { device: Some("{endpoint}".into()) }];
        sent.extend(warm_and_prefetch("7", Some(42.5)));
        assert_eq!(engine.sent, sent);

        let mut engine = Waking { fail: true, ..Waking::default() };
        assert!(prepare_song(&mut engine, "7", None, None, Some("{endpoint}"), Duration::from_secs(5)).is_empty());
        assert!(engine.sent.is_empty());
    }

    /// The link keeps the output it was told, for the engine it starts: it has that output, and no
    /// other, so the app need not tell it again. Before it is told, it does not say it has any.
    #[test]
    fn a_link_has_the_output_it_was_told() {
        let missing = std::env::temp_dir().join("prestissimo-test-no-such-engine.exe");
        let mut e = ProcessEngine::with_command(&missing, vec!["serve".into()], None);
        assert!(!e.has_output(None) && !e.has_output(Some("{a}")), "told nothing yet");
        e.send(Command::SetOutput { device: Some("{a}".into()) }).unwrap();
        assert!(!e.is_running(), "telling the output starts nothing");
        assert!(e.has_output(Some("{a}")));
        assert!(!e.has_output(Some("{b}")) && !e.has_output(None));
        e.send(Command::SetOutput { device: None }).unwrap();
        assert!(e.has_output(None) && !e.has_output(Some("{a}")));
        assert!(!RecordingEngine::default().has_output(None), "a link that keeps nothing says it has nothing");
    }

    /// An engine that cannot prepare the song, or has gone, is not waited on: nothing more would come.
    /// An error about another song is not about this one.
    #[test]
    fn a_song_the_engine_cannot_prepare_does_not_hold_the_wait_up() {
        let error = |catalog_id: Option<&str>, fatal: bool| Event::Error { catalog_id: catalog_id.map(str::to_owned), message: "no".into(), fatal };
        let ends = [error(Some("7"), false), error(None, false), error(Some("8"), true), Event::Exiting { reason: "idle".into() }];
        for event in ends {
            let mut engine = Waking::default();
            engine.says()(event.clone());
            let t = Instant::now();
            let heard = prepare_song(&mut engine, "7", None, None, None, Duration::from_secs(5));
            assert!(t.elapsed() < Duration::from_secs(1), "{event:?}: {:?}", t.elapsed());
            assert_eq!(heard, [event]);
        }
        let mut engine = Waking::default();
        engine.says()(error(Some("8"), false));
        let t = Instant::now();
        let heard = prepare_song(&mut engine, "7", None, None, None, Duration::from_millis(200));
        assert!(t.elapsed() >= Duration::from_millis(200), "an error about another song is no answer: {:?}", t.elapsed());
        assert_eq!(heard, [error(Some("8"), false)]);
    }

    /// An engine that says nothing is given the time and no more, and is slept on meanwhile: the wait
    /// does not poll it. One that cannot be sent to is not waited on at all.
    #[test]
    fn a_song_the_engine_never_answers_is_given_the_wait_and_no_more() {
        let mut engine = Waking::default();
        let looks = engine.looks.clone();
        let t = Instant::now();
        let heard = prepare_song(&mut engine, "7", None, None, None, Duration::from_millis(300));
        let took = t.elapsed();
        assert!(heard.is_empty());
        assert_eq!(engine.sent, warm_and_prefetch("7", None), "from its start when no place is given");
        assert!(took >= Duration::from_millis(300) && took < Duration::from_secs(2), "{took:?}");
        assert!(looks.load(Ordering::SeqCst) <= 3, "it slept until the time was up, not polled: {} looks", looks.load(Ordering::SeqCst));

        let mut engine = Waking { fail: true, ..Waking::default() };
        let t = Instant::now();
        assert!(prepare_song(&mut engine, "7", None, None, None, Duration::from_secs(5)).is_empty());
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    }

    /// An engine that wakes the app as an event comes is slept on until then: the wait neither polls
    /// nor outlasts the event.
    #[test]
    fn the_wait_for_a_song_sleeps_until_the_engine_wakes_it() {
        let mut engine = Waking::default();
        let (says, looks) = (engine.says(), engine.looks.clone());
        let saying = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            says(Event::Prefetched { catalog_id: "7".into() });
        });
        let t = Instant::now();
        let heard = prepare_song(&mut engine, "7", None, None, None, Duration::from_secs(10));
        let took = t.elapsed();
        saying.join().unwrap();
        assert_eq!(heard, [Event::Prefetched { catalog_id: "7".into() }]);
        assert!(took >= Duration::from_millis(300) && took < Duration::from_secs(2), "{took:?}");
        assert!(looks.load(Ordering::SeqCst) <= 4, "it slept until woken, not polled: {} looks", looks.load(Ordering::SeqCst));
    }

    /// A link that cannot wake the caller is not waited on and not polled: what it has ready is read
    /// once, and the call returns.
    #[test]
    fn a_link_that_cannot_wake_is_read_once_and_not_waited_on() {
        let mut engine = RecordingEngine::default();
        let t = Instant::now();
        assert!(prepare_song(&mut engine, "7", None, None, None, Duration::from_secs(5)).is_empty());
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        assert_eq!(engine.sent, warm_and_prefetch("7", None), "from its start when no place is given");

        // What it has ready is heard, up to its word on the song.
        let mut engine = RecordingEngine::default();
        engine.events.extend([Event::Ready { startup_ms: 1 }, Event::Prefetched { catalog_id: "7".into() }, Event::Warmed { catalog_id: "7".into(), ms: 5 }]);
        let heard = prepare_song(&mut engine, "7", None, None, None, Duration::from_secs(5));
        assert_eq!(heard, [Event::Ready { startup_ms: 1 }, Event::Prefetched { catalog_id: "7".into() }]);
        assert_eq!(engine.events.len(), 1);
    }

    #[test]
    fn reader_decodes_lines_skips_garbage_and_synthesises_exiting() {
        let input = b"{\"event\":\"ready\",\"startup_ms\":12}\nnot json\n\xff\xfe\n{\"event\":\"loading\",\"catalog_id\":\"1\"}\r\n";
        let (tx, rx) = mpsc::channel();
        let alive = AtomicBool::new(true);
        let (waker, wakes) = counting_waker();
        read_events(&input[..], 3, &tx, &alive, &waker, &Watch::new(Limits::default()), &|| None);
        let got: Vec<_> = rx.try_iter().collect();
        assert_eq!(
            got,
            vec![
                (3, Event::Ready { startup_ms: 12 }),
                (3, Event::Loading { catalog_id: "1".into() }),
                (3, Event::Exiting { reason: "engine process ended".into() }),
            ]
        );
        assert!(!alive.load(Ordering::Acquire));
        assert_eq!(wakes.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn reader_does_not_duplicate_a_real_exiting_event() {
        let input = b"{\"event\":\"exiting\",\"reason\":\"idle\"}\n";
        let (tx, rx) = mpsc::channel();
        let alive = AtomicBool::new(true);
        let (waker, _) = counting_waker();
        read_events(&input[..], 1, &tx, &alive, &waker, &Watch::new(Limits::default()), &|| None);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec![(1, Event::Exiting { reason: "idle".into() })]);
    }

    #[test]
    fn reader_handles_a_long_session_of_events_within_budget() {
        // Largest plausible input: a four-hour session of position updates at 4 Hz.
        let n = 4 * 60 * 60 * 4;
        let mut input = String::with_capacity(n * 80);
        for i in 0..n {
            input.push_str(&prestissimo_protocol::encode(&Event::Position {
                catalog_id: "1097863108".into(),
                position: i as f64 / 4.0,
                duration: 300.0,
            }));
            input.push('\n');
        }
        let (tx, rx) = mpsc::channel();
        let alive = AtomicBool::new(true);
        let (waker, _) = counting_waker();
        // With its watchdog running, as in a real link: a Position only moves the deadline later,
        // which must not wake the watchdog each time.
        let watch = Arc::new(Watch::new(Limits::default()));
        let killed = Arc::new(AtomicBool::new(false));
        let watchdog = {
            let (watch, killed) = (watch.clone(), killed.clone());
            std::thread::spawn(move || watch.run(|| killed.store(true, Ordering::Release)))
        };
        let t = Instant::now();
        read_events(input.as_bytes(), 1, &tx, &alive, &waker, &watch, &|| None);
        let took = t.elapsed();
        watchdog.join().unwrap();
        assert_eq!(rx.try_iter().count(), n + 1);
        assert!(took < Duration::from_millis(500), "decoding {n} events took {took:?}");
        assert!(!killed.load(Ordering::Acquire));
        assert!(watch.wakes() <= 3, "{n} positions woke the watchdog {} times", watch.wakes());
    }

    #[test]
    fn a_stopped_engine_only_starts_for_play_and_reports_a_failed_start_as_events() {
        let missing = std::env::temp_dir().join("prestissimo-test-no-such-engine.exe");
        let mut e = ProcessEngine::with_command(&missing, vec!["serve".into()], None);
        let wakes = channel_waker(&mut e);
        // None of these may try to start the (missing) engine.
        e.send(Command::SetVolume { volume: 0.4 }).unwrap();
        e.send(Command::SetOutput { device: Some("{endpoint}".into()) }).unwrap();
        e.send(Command::Pause).unwrap();
        e.send(Command::Prefetch { catalog_ids: vec!["1".into()], from: None, held: false }).unwrap();
        e.send(Command::Shutdown).unwrap();
        assert!(!e.is_running());
        assert_eq!(e.generation(), 0);
        assert_eq!(e.volume, Some(0.4));
        assert_eq!(e.output, Some(Some("{endpoint}".to_string())), "kept for the process that starts");
        // Play returns at once; the failure to start arrives as events.
        let t = Instant::now();
        e.send(Command::Play { catalog_id: "1".into(), position: None }).unwrap();
        let queued = t.elapsed();
        assert_eq!(e.generation(), 1);
        let got = until_exiting(&mut e, &wakes, Duration::from_secs(10));
        match &got[..] {
            [Event::Error { catalog_id: None, message, fatal: true }, Event::Exiting { .. }] => {
                // Windows would not start it (the file is not there): the words every part shares for
                // that, with the error's number, and not the path of the install.
                assert!(message.starts_with("Windows would not start Prestissimo (error "), "{message}");
                assert!(!message.contains("prestissimo-test-no-such-engine"), "{message}");
            }
            other => panic!("unexpected events {other:?}"),
        }
        assert!(!e.is_running());
        assert!(queued < Duration::from_millis(5), "Play on a stopped engine took {queued:?} on the calling thread");
    }

    /// A real child process: `cmd /C type file` prints canned events and exits, like an engine
    /// that plays a song to its end and then idles out. The next Play must start a new one.
    #[cfg(windows)]
    #[test]
    fn process_engine_reads_a_child_and_respawns_it_after_exit() {
        let dir = std::env::temp_dir().join(format!("prestissimo-engine-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("events.jsonl");
        std::fs::write(
            &script,
            "{\"event\":\"ready\",\"startup_ms\":5}\n{\"event\":\"ended\",\"catalog_id\":\"7\"}\n",
        )
        .unwrap();
        let log = dir.join("engine.log");
        let mut e = ProcessEngine::with_command(
            "cmd",
            vec!["/C".into(), "type".into(), script.clone().into_os_string()],
            Some(log.clone()),
        );
        let wakes = channel_waker(&mut e);
        e.send(Command::SetVolume { volume: 0.3 }).unwrap();

        for round in 0..2 {
            // The UI thread only queues the Play: process start and log rotation are elsewhere.
            let t = Instant::now();
            e.send(Command::Play { catalog_id: "7".into(), position: None }).unwrap();
            let queued = t.elapsed();
            let got = until_exiting(&mut e, &wakes, Duration::from_secs(10));
            let first_events = t.elapsed();
            eprintln!("round {round}: Play queued in {queued:?}, a real child started and ran to its end in {first_events:?}");
            assert!(queued < Duration::from_millis(5), "Play took {queued:?} on the calling thread");
            assert_eq!(
                got,
                vec![
                    Event::Ready { startup_ms: 5 },
                    Event::Ended { catalog_id: "7".into() },
                    Event::Exiting { reason: "engine process ended".into() },
                ],
                "round {round}"
            );
            assert!(!e.is_running());
            // Commands to the exited engine are dropped quietly.
            e.send(Command::Pause).unwrap();
        }
        assert_eq!(e.generation(), 2, "the second Play started a second process");
        drop(e);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A log line's time is the wall clock in UTC, to the millisecond, whatever the date.
    #[test]
    fn an_engine_log_line_says_when_it_came_and_which_engine_said_it() {
        let at = |secs: u64| UNIX_EPOCH + Duration::from_millis(secs * 1000 + 123);
        assert_eq!(wall_clock(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        assert_eq!(wall_clock(at(951_782_400)), "2000-02-29T00:00:00.123Z", "a leap day");
        assert_eq!(wall_clock(at(1_767_052_800)), "2025-12-30T00:00:00.123Z");
        assert_eq!(wall_clock(at(1_798_675_509)), "2026-12-31T00:05:09.123Z");
        assert_eq!(wall_clock(at(4_102_444_799)), "2099-12-31T23:59:59.123Z");
        assert_eq!(stamped(at(1_798_675_509), 4242, "seed warm-up done in 31 ms"), "2026-12-31T00:05:09.123Z prestissimo-engine (pid 4242): seed warm-up done in 31 ms");
    }

    /// What an engine says on its stderr reaches the log line by line, each after the time it came
    /// and the engine's process id (`cmd` stands in for an engine that logs two lines and exits).
    #[cfg(windows)]
    #[test]
    fn each_line_an_engine_logs_carries_the_time_and_its_process_id() {
        let dir = std::env::temp_dir().join(format!("prestissimo-engine-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = dir.join("engine.log");
        let args = ["/C", "echo", "one", "1>&2", "&", "echo", "two", "1>&2"].map(OsString::from).to_vec();
        let mut e = ProcessEngine::with_command("cmd", args, Some(log.clone()));
        let wakes = channel_waker(&mut e);
        e.send(play("1")).unwrap();
        until_exiting(&mut e, &wakes, Duration::from_secs(10));
        // The log's thread ends with the engine's stderr, a moment after the engine's output.
        let deadline = Instant::now() + Duration::from_secs(5);
        let text = loop {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            if text.lines().count() >= 2 || Instant::now() >= deadline {
                break text;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        let mut pids = Vec::new();
        for (line, said) in lines.iter().zip(["one", "two"]) {
            let (stamp, rest) = line.split_once(' ').unwrap_or_else(|| panic!("{line}"));
            assert!(stamp.len() == "2026-12-30T00:45:09.123Z".len() && stamp.as_bytes()[10] == b'T' && stamp.ends_with('Z'), "{line}");
            let rest = rest.strip_prefix("prestissimo-engine (pid ").unwrap_or_else(|| panic!("{line}"));
            let (pid, said_here) = rest.split_once("): ").unwrap_or_else(|| panic!("{line}"));
            assert_eq!(said_here.trim_end(), said, "{line}");
            pids.push(pid.parse::<u32>().unwrap_or_else(|_| panic!("{line}")));
        }
        assert_eq!(pids[0], pids[1], "one engine said both");
        assert_ne!(pids[0], std::process::id(), "the engine's own id, not the player's");
        drop(e);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An engine that could not load (`cmd` standing in for one that leaves with the code Windows
    /// gives a program whose DLL is missing) is a fatal error in plain words, before the `Exiting`
    /// the link makes up, as an engine that did not start is. One that leaves with an ordinary code
    /// or a crash says nothing more than that it ended.
    #[cfg(windows)]
    #[test]
    fn an_engine_that_could_not_load_is_a_fatal_error_in_plain_words() {
        use prestissimo_protocol::failure;
        let mut e = ProcessEngine::with_command("cmd", vec!["/C".into(), "exit -1073741515".into()], None);
        let wakes = channel_waker(&mut e);
        e.send(play("1")).unwrap();
        assert_eq!(
            until_exiting(&mut e, &wakes, Duration::from_secs(10)),
            vec![
                Event::Error { catalog_id: None, message: failure::MISSING_DLL.into(), fatal: true },
                Event::Exiting { reason: "engine process ended".into() },
            ]
        );
        drop(e);

        for code in [3, -1073741819] {
            let mut e = ProcessEngine::with_command("cmd", vec!["/C".into(), format!("exit {code}").into()], None);
            let wakes = channel_waker(&mut e);
            e.send(play("1")).unwrap();
            assert_eq!(until_exiting(&mut e, &wakes, Duration::from_secs(10)), vec![Event::Exiting { reason: "engine process ended".into() }], "{code}");
        }
    }

    /// An engine Windows would not create is told in the shared words for the error; any other
    /// failure to start keeps what the link said.
    #[test]
    fn an_engine_windows_would_not_start_is_told_in_the_shared_words() {
        use prestissimo_protocol::failure;
        let refused = |number: i32| anyhow::Error::new(std::io::Error::from_raw_os_error(number)).context("starting the engine C:\\x\\prestissimo-engine.exe");
        assert_eq!(start_failure_words(&refused(193)), failure::DAMAGED_FILE);
        // A security program that refuses a file is told to be allowed in Windows Security or itself.
        for number in [5, 225, 226] {
            assert_eq!(start_failure_words(&refused(number)), failure::ACCESS_DENIED, "{number}");
        }
        // Smart App Control or a policy is not: Smart App Control and App Control give the 45xx
        // numbers, group policy or AppLocker 1260, and a signature or hash that does not check 577.
        for number in [577, 1260, 4551, 4556, 4557, 4558, 4559, 4580, 4581, 4582] {
            assert_eq!(start_failure_words(&refused(number)), failure::POLICY_BLOCKED, "{number}");
        }
        assert!(start_failure_words(&refused(2)).starts_with("Windows would not start Prestissimo (error 2). "));
        let other = anyhow::anyhow!("starting the engine C:\\x\\prestissimo-engine.exe: no pipes to it");
        assert_eq!(start_failure_words(&other), "starting the engine C:\\x\\prestissimo-engine.exe: no pipes to it");
    }

    /// What says why an engine that ended could never start is asked only of one that ended with no
    /// word, and its words come before the `Exiting`.
    #[test]
    fn why_an_engine_could_not_start_is_asked_only_of_one_that_ended_with_no_word() {
        let (tx, rx) = mpsc::channel();
        let alive = AtomicBool::new(true);
        let (waker, _) = counting_waker();
        let why = || Some("A DLL that Prestissimo needs is missing.".to_owned());
        // No word at all: the reason, then the Exiting.
        read_events(&b""[..], 4, &tx, &alive, &waker, &Watch::new(Limits::default()), &why);
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            vec![
                (4, Event::Error { catalog_id: None, message: "A DLL that Prestissimo needs is missing.".into(), fatal: true }),
                (4, Event::Exiting { reason: "engine process ended".into() }),
            ]
        );
        assert!(!alive.load(Ordering::Acquire));
        // An engine that said it was exiting is not asked.
        let said = format!("{}\n", prestissimo_protocol::encode(&Event::Exiting { reason: "idle".into() }));
        read_events(said.as_bytes(), 5, &tx, &alive, &waker, &Watch::new(Limits::default()), &|| panic!("an engine that said it was exiting is not asked"));
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec![(5, Event::Exiting { reason: "idle".into() })]);
    }

    /// An engine that never reads its input and never exits (`ping` standing in for a hung
    /// engine) is killed when the link is dropped, within the grace period.
    #[cfg(windows)]
    #[test]
    fn dropping_the_link_kills_an_engine_that_will_not_exit() {
        let mut e = ProcessEngine::with_command("ping", vec!["-n".into(), "60".into(), "127.0.0.1".into()], None);
        e.send(Command::Play { catalog_id: "1".into(), position: None }).unwrap();
        let slot = e.running.as_ref().unwrap().child.clone();
        let deadline = Instant::now() + Duration::from_secs(10);
        let pid = loop {
            if let Some(c) = lock(&slot).as_ref() {
                break c.id();
            }
            assert!(Instant::now() < deadline, "the child never started");
            std::thread::sleep(Duration::from_millis(5));
        };
        let t = Instant::now();
        drop(e);
        let took = t.elapsed();
        assert!(took < EXIT_GRACE + DROP_MARGIN + Duration::from_millis(250), "drop took {took:?}");
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
            .expect("tasklist runs");
        let listed = String::from_utf8_lossy(&out.stdout);
        assert!(!listed.contains(&format!("\"{pid}\"")), "the engine {pid} is still running: {listed}");
    }

    // ---- the hung-engine watchdog ----

    fn play(id: &str) -> Command {
        Command::Play { catalog_id: id.into(), position: None }
    }

    fn position(at: f64) -> Event {
        Event::Position { catalog_id: "7".into(), position: at, duration: 200.0 }
    }

    #[test]
    fn the_watchdog_kills_only_past_a_deadline_and_never_wakes_while_nothing_is_due() {
        // The song's own start and the exit are tested elsewhere: long limits here.
        let limits = Limits { play: Duration::from_secs(60), exit: Duration::from_secs(60), ..Limits::all(Duration::from_millis(200)) };
        let watch = Arc::new(Watch::new(limits));
        let killed = Arc::new(Mutex::new(None::<Instant>));
        let dog = {
            let (watch, killed) = (watch.clone(), killed.clone());
            std::thread::spawn(move || watch.run(|| *lock(&killed) = Some(Instant::now())))
        };
        // Idle: nothing due, so not a single wake-up.
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(watch.wakes(), 0, "the watchdog woke with nothing due");

        // A Play answered in time, then a song reporting its positions in time: no kill, and
        // the watchdog wakes about once per limit, not once per Position.
        watch.sent(&play("7"), Instant::now());
        std::thread::sleep(Duration::from_millis(50));
        watch.heard(&Event::Loading { catalog_id: "7".into() }, Instant::now());
        watch.heard(&Event::Playing { catalog_id: "7".into(), position: 0.0, duration: 200.0, first_audio_ms: None }, Instant::now());
        let before = watch.wakes();
        for i in 0..40 {
            std::thread::sleep(Duration::from_millis(25));
            watch.heard(&position(i as f64 / 40.0), Instant::now());
            // Prefetch answers in between change nothing.
            watch.heard(&Event::Prefetched { catalog_id: "8".into() }, Instant::now());
        }
        let woke = watch.wakes() - before;
        assert!(woke <= 20, "40 positions woke the watchdog {woke} times");
        assert!(lock(&killed).is_none(), "a song reporting in time was taken for hung");

        // Paused: nothing due again; after settling, the watchdog does not wake at all.
        watch.sent(&Command::Pause, Instant::now());
        watch.heard(&Event::Paused { catalog_id: "7".into(), position: 1.0 }, Instant::now());
        std::thread::sleep(Duration::from_millis(50));
        let settled = watch.wakes();
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(watch.wakes(), settled, "the watchdog woke while the engine idled");
        assert!(lock(&killed).is_none());

        // A Play nobody answers: killed once the answer is overdue, not before.
        let asked = Instant::now();
        watch.sent(&play("8"), asked);
        // A second Play does not push the answer back (the song's start, for the latest Play,
        // is its own deadline).
        std::thread::sleep(Duration::from_millis(100));
        let again = Instant::now();
        watch.sent(&play("9"), again);
        assert_eq!(watch.deadlines(), (Some(asked + limits.answer), Some(again + limits.play)));
        dog.join().unwrap();
        let at = lock(&killed).expect("the silent engine was killed");
        assert!(at >= asked + limits.answer, "killed {:?} after the Play", at - asked);
        assert!(at < asked + limits.answer + Duration::from_millis(250), "killed only {:?} after the Play", at - asked);
        assert!(watch.hung());
    }

    #[test]
    fn a_position_overdue_while_playing_kills_but_stop_and_pause_expect_none() {
        let limits = Limits { position: Duration::from_millis(150), ..Limits::all(Duration::from_secs(60)) };
        for (stopped_by, killed_expected) in [(None, true), (Some(Command::Stop), false), (Some(Command::Pause), false)] {
            let watch = Arc::new(Watch::new(limits));
            let killed = Arc::new(AtomicBool::new(false));
            let dog = {
                let (watch, killed) = (watch.clone(), killed.clone());
                std::thread::spawn(move || watch.run(|| killed.store(true, Ordering::Release)))
            };
            watch.heard(&Event::Playing { catalog_id: "7".into(), position: 0.0, duration: 200.0, first_audio_ms: None }, Instant::now());
            if let Some(cmd) = &stopped_by {
                watch.sent(cmd, Instant::now());
            }
            std::thread::sleep(Duration::from_millis(450));
            assert_eq!(killed.load(Ordering::Acquire), killed_expected, "after {stopped_by:?}");
            watch.finish();
            dog.join().unwrap();
        }
    }

    #[test]
    fn a_plays_song_is_due_from_the_engines_first_word_until_it_starts_fails_or_finds_no_speakers() {
        let ms = Duration::from_millis;
        let limits = Limits { answer: ms(100), start: ms(1000), play: ms(300), position: ms(10_000), exit: ms(500) };
        let watch = Watch::new(limits);
        let t0 = Instant::now();
        let at = |n: u64| t0 + ms(n);
        // A Play that starts the engine: its first word is due after the start-up, and the song
        // no sooner than the start-up plus its own limit.
        watch.sent(&play("7"), t0);
        assert_eq!(watch.deadlines(), (Some(at(1000)), Some(at(1300))));
        // Ready: the song's limit runs from now. Loading (said at once) changes nothing, nor do
        // reports about another song still in flight.
        watch.heard(&Event::Ready { startup_ms: 900 }, at(900));
        assert_eq!(watch.deadlines(), (None, Some(at(1200))));
        watch.heard(&Event::Loading { catalog_id: "7".into() }, at(901));
        watch.heard(&Event::Position { catalog_id: "6".into(), position: 1.0, duration: 200.0 }, at(902));
        watch.heard(&Event::Error { catalog_id: Some("5".into()), message: "seek: busy".into(), fatal: false }, at(903));
        watch.heard(&Event::Prefetched { catalog_id: "8".into() }, at(904));
        assert_eq!(watch.deadlines(), (None, Some(at(1200))), "only the asked song's start answers the Play");
        // It starts.
        watch.heard(&Event::Playing { catalog_id: "7".into(), position: 0.0, duration: 200.0, first_audio_ms: None }, at(1000));
        assert_eq!(watch.deadlines(), (None, None));

        // To a running engine: an answer is due soon, the song a play limit on; each of these ends
        // the wait for the song.
        for (answer, what) in [
            (Event::Playing { catalog_id: "8".into(), position: 0.0, duration: 200.0, first_audio_ms: None }, "it plays"),
            (Event::Position { catalog_id: "8".into(), position: 0.5, duration: 200.0 }, "it kept playing"),
            (Event::Paused { catalog_id: "8".into(), position: 0.0 }, "it is paused"),
            (Event::Ended { catalog_id: "8".into() }, "it ended"),
            (Event::Error { catalog_id: Some("8".into()), message: "license HTTP 500".into(), fatal: false }, "it failed"),
            (Event::Error { catalog_id: None, message: "no sign-in".into(), fatal: true }, "nothing can play"),
            (Event::NoOutputDevice, "it waits for speakers, however long"),
            (Event::Exiting { reason: "shutdown".into() }, "the engine is leaving"),
        ] {
            watch.sent(&play("8"), at(2000));
            assert_eq!(watch.deadlines(), (Some(at(2100)), Some(at(2300))));
            watch.heard(&Event::Loading { catalog_id: "8".into() }, at(2001));
            assert_eq!(watch.deadlines(), (None, Some(at(2300))), "Loading is no start ({what})");
            watch.heard(&answer, at(2002));
            assert_eq!(watch.deadlines().1, None, "{what}");
        }
        // The user stops the load (or the app quits): nothing is due any more.
        for cmd in [Command::Stop, Command::Shutdown] {
            watch.sent(&play("9"), at(3000));
            watch.heard(&Event::Loading { catalog_id: "9".into() }, at(3001));
            watch.sent(&cmd, at(3002));
            assert_eq!(watch.deadlines(), (None, None), "{cmd:?}");
        }
        // A Warm to an engine that has spoken owes nothing (a warm-up can end without a word);
        // one that starts the engine owes its first word.
        watch.sent(&Command::Warm { catalog_id: "9".into() }, at(4000));
        assert_eq!(watch.deadlines(), (None, None));
        let fresh = Watch::new(limits);
        fresh.sent(&Command::Warm { catalog_id: "9".into() }, t0);
        assert_eq!(fresh.deadlines(), (Some(at(1000)), None));
    }

    /// A Loading with no Play due is a song the engine builds with no Play: a seek before where the
    /// playing song was built prepares it again, as does the Resume of a paused one, and the engine
    /// starts the next song by itself as one ends. Its start is due a play limit on, as a Play's is,
    /// and the same events end the wait. A Loading while a song is due changes that deadline in
    /// nothing.
    #[test]
    fn a_song_the_engine_loads_with_no_play_is_due_as_a_plays_song_is() {
        let ms = Duration::from_millis;
        let limits = Limits { answer: ms(100), start: ms(1000), play: ms(300), position: ms(10_000), exit: ms(500) };
        let watch = Watch::new(limits);
        let t0 = Instant::now();
        let at = |n: u64| t0 + ms(n);
        watch.heard(&Event::Ready { startup_ms: 1 }, t0);
        for (answer, what) in [
            (Event::Playing { catalog_id: "7".into(), position: 0.0, duration: 200.0, first_audio_ms: Some(5) }, "it plays"),
            (Event::Paused { catalog_id: "7".into(), position: 0.0 }, "it is paused before it is built"),
            (Event::Error { catalog_id: Some("7".into()), message: "license HTTP 500".into(), fatal: false }, "it failed"),
            (Event::NoOutputDevice, "it waits for speakers, however long"),
            (Event::Exiting { reason: "shutdown".into() }, "the engine is leaving"),
        ] {
            watch.heard(&Event::Playing { catalog_id: "7".into(), position: 83.0, duration: 200.0, first_audio_ms: None }, at(1000));
            assert_eq!(watch.deadlines(), (None, None));
            // Previous: a seek to 0:00, before where the song was built.
            watch.sent(&Command::Seek { position: 0.0 }, at(1001));
            watch.heard(&Event::Loading { catalog_id: "7".into() }, at(1002));
            assert_eq!(watch.deadlines(), (None, Some(at(1302))), "its start is due ({what})");
            watch.heard(&Event::Prefetched { catalog_id: "8".into() }, at(1100));
            watch.heard(&Event::Loading { catalog_id: "7".into() }, at(1200));
            assert_eq!(watch.deadlines(), (None, Some(at(1302))), "a second Loading moves nothing ({what})");
            watch.heard(&answer, at(1250));
            assert_eq!(watch.deadlines().1, None, "{what}");
        }
        // The user stops the load: nothing is due.
        watch.heard(&Event::Loading { catalog_id: "7".into() }, at(2000));
        watch.sent(&Command::Stop, at(2001));
        assert_eq!(watch.deadlines(), (None, None));
        // The Resume of a song paused before it was built loads it again: due from that Loading.
        watch.sent(&Command::Resume, at(3000));
        watch.heard(&Event::Loading { catalog_id: "7".into() }, at(3001));
        assert_eq!(watch.deadlines(), (None, Some(at(3301))));
        // A Play's song keeps its own deadline through a Loading about it, and about another song.
        watch.sent(&play("8"), at(4000));
        assert_eq!(watch.deadlines(), (Some(at(4100)), Some(at(4300))));
        watch.heard(&Event::Loading { catalog_id: "8".into() }, at(4001));
        watch.heard(&Event::Loading { catalog_id: "9".into() }, at(4002));
        assert_eq!(watch.deadlines(), (None, Some(at(4300))));
    }

    #[test]
    fn an_engine_that_announced_its_exit_is_killed_only_if_it_does_not_end() {
        let limits = Limits { exit: Duration::from_millis(200), ..Limits::all(Duration::from_secs(60)) };
        for ends in [true, false] {
            let watch = Arc::new(Watch::new(limits));
            let killed = Arc::new(Mutex::new(None::<Instant>));
            let dog = {
                let (watch, killed) = (watch.clone(), killed.clone());
                std::thread::spawn(move || watch.run(|| *lock(&killed) = Some(Instant::now())))
            };
            let said = Instant::now();
            watch.heard(&Event::Exiting { reason: "idle for 600 s".into() }, said);
            if ends {
                // Its output closes in time: the reader finishes the watch.
                std::thread::sleep(Duration::from_millis(50));
                watch.finish();
                dog.join().unwrap();
                assert!(lock(&killed).is_none(), "an engine that ended was killed");
                assert!(!watch.hung());
            } else {
                dog.join().unwrap();
                let at = lock(&killed).expect("an engine lingering after its Exiting is killed");
                assert!(at >= said + limits.exit && at < said + limits.exit + Duration::from_millis(250), "{:?}", at - said);
                assert!(watch.hung());
            }
        }
    }

    /// The commands a stand-in engine that says them back ([`stand_in_engine`]'s "tells-commands")
    /// was started with, by one Play.
    fn commands_an_engine_starts_with(e: &mut ProcessEngine) -> Vec<Command> {
        let wakes = channel_waker(e);
        e.send(play("7")).unwrap();
        until_exiting(e, &wakes, Duration::from_secs(20))
            .into_iter()
            .filter_map(|ev| match ev {
                Event::Error { message, .. } => prestissimo_protocol::decode::<Command>(&message).ok(),
                _ => None,
            })
            .collect()
    }

    /// The player's link is told the output saved in Settings as the player starts: every engine it
    /// starts, the first and one after an exit alike, hears that output before the command that
    /// started it, so its first song is built there. With nothing saved, nothing is told.
    #[test]
    fn every_engine_the_player_starts_hears_the_output_saved_first() {
        let dir = std::env::temp_dir().join(format!("prestissimo-saved-output-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = dir.join("state.json");
        crate::state::save_output(&state, Some(&crate::output::Choice { id: "{usb}".into(), name: "Headphones (USB)".into() })).unwrap();
        let mut e = stand_in("tells-commands", Limits::all(Duration::from_secs(20))).with_saved_output(&state);
        assert!(e.has_output(Some("{usb}")), "the app reading Settings later has nothing to tell it");
        for round in 0..2 {
            assert_eq!(commands_an_engine_starts_with(&mut e), [Command::SetOutput { device: Some("{usb}".into()) }, play("7")], "engine {round}");
        }
        let mut e = stand_in("tells-commands", Limits::all(Duration::from_secs(20))).with_saved_output(&dir.join("none.json"));
        assert!(!e.has_output(Some("{usb}")) && !e.has_output(None));
        assert_eq!(commands_an_engine_starts_with(&mut e), [play("7")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The person coming back, and Settings' warm-up changing while the player runs, reach the
    /// engine that runs as commands of their own, in order with the rest. The warm-up it has already
    /// is not told again, and with no engine running nothing is started for either: the next engine
    /// is started as the warm-up says by then.
    #[test]
    fn the_person_coming_back_and_the_warm_up_switch_reach_the_engine_that_runs() {
        if std::env::var_os("PRESTISSIMO_ENGINE_IDLE_SECS").is_some() {
            // A limit set for this process is its engines', and a change of the warm-up is not told.
            return;
        }
        let mut e = stand_in("echoes", Limits::all(Duration::from_secs(20))).staying_warm(true);
        e.person_back();
        e.stay_warm(false);
        assert!(!e.is_running(), "nothing is started for them");
        assert!(!e.launch.stay_warm.load(Ordering::Relaxed), "the next engine starts as the warm-up says now");
        let wakes = channel_waker(&mut e);
        let warm = Command::Warm { catalog_id: "7".into() };
        e.send(warm.clone()).unwrap();
        e.stay_warm(false);
        e.stay_warm(true);
        e.person_back();
        e.stay_warm(false);
        e.send(Command::Shutdown).unwrap();
        let told: Vec<Command> = until_exiting(&mut e, &wakes, Duration::from_secs(20))
            .into_iter()
            .filter_map(|ev| match ev {
                Event::Error { message, .. } => prestissimo_protocol::decode::<Command>(&message).ok(),
                _ => None,
            })
            .collect();
        assert_eq!(told, [warm, Command::StayWarm { on: true }, Command::PersonBack, Command::StayWarm { on: false }, Command::Shutdown]);
    }

    /// This test binary, run again as a stand-in engine in `mode` (see [`stand_in_engine`]),
    /// behind a link whose watchdog allows `limits`.
    fn stand_in(mode: &str, limits: Limits) -> ProcessEngine {
        let exe = std::env::current_exe().expect("the test binary");
        let args: Vec<OsString> = vec![
            "--exact".into(),
            "engine::tests::stand_in_engine".into(),
            "--nocapture".into(),
            "-q".into(),
            format!("stand-in={mode}").into(),
        ];
        ProcessEngine::with_command(exe, args, None).with_limits(limits)
    }

    /// Every event until one `stop` matches (included), waiting at most `limit`, with the time
    /// each was taken.
    fn events_until(
        e: &mut ProcessEngine,
        wakes: &Receiver<()>,
        limit: Duration,
        stop: impl Fn(&Event) -> bool,
    ) -> Vec<(Event, Instant)> {
        let mut got: Vec<(Event, Instant)> = Vec::new();
        let deadline = Instant::now() + limit;
        while !got.last().is_some_and(|(ev, _)| stop(ev)) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(wakes.recv_timeout(left).is_ok(), "nothing more from the engine; got {got:?}");
            while let Some(ev) = e.try_recv() {
                got.push((ev, Instant::now()));
            }
        }
        got
    }

    fn child_pid(e: &ProcessEngine) -> u32 {
        let slot = e.running.as_ref().unwrap().child.clone();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(c) = lock(&slot).as_ref() {
                return c.id();
            }
            assert!(Instant::now() < deadline, "the child never started");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(windows)]
    /// Whether process `pid` ends within `limit` (a kill or an exit is carried out on another thread).
    fn ended_within(pid: u32, limit: Duration) -> bool {
        let t = Instant::now();
        loop {
            if !still_running(pid) {
                return true;
            }
            if t.elapsed() >= limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn still_running(pid: u32) -> bool {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
            .expect("tasklist runs");
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    }

    /// Not a test of its own: the stand-in engine the watchdog tests start. Without a
    /// `stand-in=<mode>` argument (every normal run) it returns at once.
    #[test]
    fn stand_in_engine() {
        let Some(mode) = std::env::args().find_map(|a| a.strip_prefix("stand-in=").map(str::to_owned)) else {
            return;
        };
        let say = |ev: Event| {
            let mut out = std::io::stdout().lock();
            // A line of its own, whatever the test harness printed before it.
            let _ = writeln!(out, "\n{}", prestissimo_protocol::encode(&ev));
            let _ = out.flush();
        };
        let (tx, commands) = mpsc::channel::<Command>();
        std::thread::spawn(move || {
            for l in std::io::stdin().lock().lines() {
                let Ok(l) = l else { break };
                if let Ok(c) = prestissimo_protocol::decode::<Command>(&l) {
                    if tx.send(c).is_err() {
                        break;
                    }
                }
            }
        });
        let playing = |id: &str| Event::Playing { catalog_id: id.into(), position: 0.0, duration: 200.0, first_audio_ms: Some(5) };
        match mode.as_str() {
            // Takes its commands and never says a word, until its input closes.
            "silent" => for _ in commands {},
            // Says back each command it is given, as an error's words, up to the first Play or Warm,
            // then says it is exiting and ends: the commands an engine starts with.
            "tells-commands" => {
                say(Event::Ready { startup_ms: 1 });
                for c in commands {
                    let starts = matches!(c, Command::Play { .. } | Command::Warm { .. });
                    say(Event::Error { catalog_id: None, message: prestissimo_protocol::encode(&c), fatal: false });
                    if starts {
                        say(Event::Exiting { reason: "told".into() });
                        break;
                    }
                }
            }
            // Says back every command it is given, as an error's words, until a Shutdown, then says
            // it is exiting and ends.
            "echoes" => {
                say(Event::Ready { startup_ms: 1 });
                for c in commands {
                    let last = c == Command::Shutdown;
                    say(Event::Error { catalog_id: None, message: prestissimo_protocol::encode(&c), fatal: false });
                    if last {
                        say(Event::Exiting { reason: "told".into() });
                        break;
                    }
                }
            }
            // Plays the first song asked for, reports three positions, then falls silent while
            // staying alive.
            "hangs-playing" => {
                for c in &commands {
                    if let Command::Play { catalog_id, .. } = c {
                        say(Event::Ready { startup_ms: 1 });
                        say(Event::Loading { catalog_id: catalog_id.clone() });
                        say(playing(&catalog_id));
                        for i in 1..=3 {
                            std::thread::sleep(Duration::from_millis(20));
                            say(Event::Position { catalog_id: catalog_id.clone(), position: i as f64 * 0.25, duration: 200.0 });
                        }
                        break;
                    }
                }
                for _ in commands {}
            }
            // Starts on the first Play, says Loading, then falls silent while staying alive: a
            // preparation that hangs.
            "hangs-loading" => {
                if let Ok(Command::Play { catalog_id, .. }) = commands.recv() {
                    say(Event::Ready { startup_ms: 1 });
                    say(Event::Loading { catalog_id });
                }
                for _ in commands {}
            }
            // Plays the first song asked for, and on a Seek says it loads that song again (a seek
            // before where it was built), then falls silent while staying alive: that build hangs.
            "hangs-after-seek" => {
                if let Ok(Command::Play { catalog_id, .. }) = commands.recv() {
                    say(Event::Ready { startup_ms: 1 });
                    say(Event::Loading { catalog_id: catalog_id.clone() });
                    say(playing(&catalog_id));
                    for c in &commands {
                        if let Command::Seek { .. } = c {
                            say(Event::Loading { catalog_id });
                            break;
                        }
                    }
                }
                for _ in commands {}
            }
            // Starts on the first Play, says Loading and that there are no speakers, then waits
            // for them, silently, for as long as it takes.
            "waits-for-speakers" => {
                if let Ok(Command::Play { catalog_id, .. }) = commands.recv() {
                    say(Event::Ready { startup_ms: 1 });
                    say(Event::Loading { catalog_id });
                    say(Event::NoOutputDevice);
                }
                for _ in commands {}
            }
            // Says Ready and that it exits idle on its first command, then never ends (its
            // teardown hangs), output open, until its input closes.
            "lingers-after-exiting" => {
                if commands.recv().is_ok() {
                    say(Event::Ready { startup_ms: 1 });
                    say(Event::Exiting { reason: "idle for 1 s".into() });
                }
                for _ in commands {}
            }
            // Answers like a healthy engine: Ready at once (after 700 ms of start-up for
            // "slow-start"), Warmed for a Warm, Loading and Playing for a Play and then a
            // Position every 25 ms until a Pause (answered with Paused) or a Stop.
            "healthy" | "slow-start" => {
                if mode == "slow-start" {
                    std::thread::sleep(Duration::from_millis(700));
                }
                say(Event::Ready { startup_ms: 1 });
                let mut current: Option<String> = None;
                let mut at = 0.0;
                loop {
                    let next = if current.is_some() {
                        match commands.recv_timeout(Duration::from_millis(25)) {
                            Ok(c) => Some(c),
                            Err(RecvTimeoutError::Timeout) => None,
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    } else {
                        match commands.recv() {
                            Ok(c) => Some(c),
                            Err(_) => break,
                        }
                    };
                    match next {
                        None => {
                            at += 0.025;
                            let id = current.clone().unwrap_or_default();
                            say(Event::Position { catalog_id: id, position: at, duration: 200.0 });
                        }
                        Some(Command::Warm { catalog_id }) => say(Event::Warmed { catalog_id, ms: 1 }),
                        Some(Command::Play { catalog_id, .. }) => {
                            say(Event::Loading { catalog_id: catalog_id.clone() });
                            say(playing(&catalog_id));
                            current = Some(catalog_id);
                        }
                        Some(Command::Pause) => {
                            if let Some(id) = current.take() {
                                say(Event::Paused { catalog_id: id, position: at });
                            }
                        }
                        Some(Command::Stop) => current = None,
                        Some(Command::Shutdown) => {
                            say(Event::Exiting { reason: "shutdown".into() });
                            break;
                        }
                        Some(_) => {}
                    }
                }
            }
            other => panic!("unknown stand-in mode {other}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_silent_engine_that_owes_an_answer_is_killed_and_reported_hung() {
        // An engine that never says a word owes its first one by the start-up limit.
        let answer = Duration::from_millis(400);
        let mut e = stand_in("silent", Limits { start: answer, ..Limits::all(Duration::from_secs(60)) });
        let wakes = channel_waker(&mut e);
        for round in 1..=2u64 {
            let t = Instant::now();
            e.send(play("7")).unwrap();
            let pid = child_pid(&e);
            let got = events_until(&mut e, &wakes, Duration::from_secs(20), |ev| matches!(ev, Event::Exiting { .. }));
            let took = t.elapsed();
            let got: Vec<Event> = got.into_iter().map(|(ev, _)| ev).collect();
            assert_eq!(got, vec![Event::Exiting { reason: HUNG.into() }], "round {round}");
            assert!(took >= answer, "round {round}: killed after {took:?}, before the answer was due");
            assert!(took < answer + Duration::from_secs(3), "round {round}: killed only after {took:?}");
            assert!(!e.is_running());
            assert!(ended_within(pid, Duration::from_secs(5)), "round {round}: the hung engine {pid} is still running");
            // The next Play starts a fresh engine (the app's restart).
            assert_eq!(e.generation(), round);
        }
    }

    #[cfg(windows)]
    #[test]
    fn an_engine_that_stops_reporting_positions_while_playing_is_killed() {
        // Generous other limits: the stand-in's own start-up must not count as a hang here.
        let position = Duration::from_millis(500);
        let mut e = stand_in("hangs-playing", Limits { position, ..Limits::all(Duration::from_secs(10)) });
        let wakes = channel_waker(&mut e);
        e.send(play("7")).unwrap();
        let got = events_until(&mut e, &wakes, Duration::from_secs(30), |ev| matches!(ev, Event::Exiting { .. }));
        let events: Vec<&Event> = got.iter().map(|(ev, _)| ev).collect();
        assert_eq!(
            events,
            vec![
                &Event::Ready { startup_ms: 1 },
                &Event::Loading { catalog_id: "7".into() },
                &Event::Playing { catalog_id: "7".into(), position: 0.0, duration: 200.0, first_audio_ms: Some(5) },
                &Event::Position { catalog_id: "7".into(), position: 0.25, duration: 200.0 },
                &Event::Position { catalog_id: "7".into(), position: 0.5, duration: 200.0 },
                &Event::Position { catalog_id: "7".into(), position: 0.75, duration: 200.0 },
                &Event::Exiting { reason: HUNG.into() },
            ]
        );
        let last_position = got[5].1;
        let silence = got[6].1 - last_position;
        // The reader saw the last Position a little before this test took it.
        assert!(silence + Duration::from_millis(100) >= position, "killed {silence:?} after the last position");
        assert!(silence < position + Duration::from_secs(2), "killed only {silence:?} after the last position");
        assert!(!e.is_running());
    }

    #[cfg(windows)]
    #[test]
    fn an_idle_engine_is_never_killed_and_no_thread_wakes_for_it() {
        let position = Duration::from_millis(300);
        let mut e = stand_in("healthy", Limits { position, ..Limits::all(Duration::from_secs(10)) });
        let wakes = channel_waker(&mut e);
        e.send(Command::Warm { catalog_id: "7".into() }).unwrap();
        let got = events_until(&mut e, &wakes, Duration::from_secs(30), |ev| matches!(ev, Event::Warmed { .. }));
        let got: Vec<Event> = got.into_iter().map(|(ev, _)| ev).collect();
        assert_eq!(got, vec![Event::Ready { startup_ms: 1 }, Event::Warmed { catalog_id: "7".into(), ms: 1 }]);
        let watch = e.running.as_ref().unwrap().watch.clone();

        // Warm and idle, for five times the limit: not killed, no event, and neither the
        // watchdog nor the link's waker wakes once.
        let idle = |e: &mut ProcessEngine, what: &str| {
            // The watchdog settles first (its count stops moving: on a busy PC the wake that
            // clears the last answer due can come late), and wake-ups for events already taken
            // are let go.
            let mut before = watch.wakes();
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(100));
                let now = watch.wakes();
                if now == before {
                    break;
                }
                before = now;
            }
            while wakes.try_recv().is_ok() {}
            let before = watch.wakes();
            std::thread::sleep(position * 5);
            assert_eq!(watch.wakes(), before, "the watchdog woke while the engine idled ({what})");
            assert!(wakes.try_recv().is_err(), "the link woke the app while the engine idled ({what})");
            assert!(e.try_recv().is_none());
            assert!(e.is_running(), "an idle engine was killed ({what})");
        };
        idle(&mut e, "warm");

        // Playing, a Position every 25 ms: never killed, and the watchdog wakes about once per
        // limit, not once per Position.
        let before = watch.wakes();
        e.send(play("7")).unwrap();
        let t = Instant::now();
        let mut positions = 0u64;
        while t.elapsed() < position * 5 {
            if wakes.recv_timeout(Duration::from_millis(50)).is_ok() {
                while let Some(ev) = e.try_recv() {
                    assert!(!matches!(ev, Event::Exiting { .. }), "a healthy engine was killed");
                    positions += matches!(ev, Event::Position { .. }) as u64;
                }
            }
        }
        let woke = watch.wakes() - before;
        assert!(positions >= 20, "only {positions} positions");
        assert!(woke < positions / 2, "the watchdog woke {woke} times for {positions} positions");

        // Paused: idle again.
        e.send(Command::Pause).unwrap();
        let got = events_until(&mut e, &wakes, Duration::from_secs(10), |ev| matches!(ev, Event::Paused { .. }));
        assert!(got.iter().all(|(ev, _)| !matches!(ev, Event::Exiting { .. })));
        idle(&mut e, "paused");

        // A clean shutdown still works.
        let pid = child_pid(&e);
        drop(e);
        assert!(ended_within(pid, Duration::from_secs(5)), "the stand-in {pid} outlived the link");
    }

    #[cfg(windows)]
    #[test]
    fn a_play_whose_song_never_starts_is_killed_but_one_waiting_for_speakers_is_not() {
        // Loading, then nothing: the preparation hung. Killed a play limit after the engine's
        // first word, though it answered the Play at once.
        let play_limit = Duration::from_millis(500);
        let mut e = stand_in("hangs-loading", Limits { play: play_limit, ..Limits::all(Duration::from_secs(30)) });
        let wakes = channel_waker(&mut e);
        e.send(play("7")).unwrap();
        let pid = child_pid(&e);
        let got = events_until(&mut e, &wakes, Duration::from_secs(30), |ev| matches!(ev, Event::Exiting { .. }));
        let events: Vec<&Event> = got.iter().map(|(ev, _)| ev).collect();
        assert_eq!(
            events,
            vec![&Event::Ready { startup_ms: 1 }, &Event::Loading { catalog_id: "7".into() }, &Event::Exiting { reason: HUNG.into() }]
        );
        let silence = got[2].1 - got[1].1;
        assert!(silence + Duration::from_millis(100) >= play_limit, "killed {silence:?} after Loading");
        assert!(silence < play_limit + Duration::from_secs(2), "killed only {silence:?} after Loading");
        assert!(ended_within(pid, Duration::from_secs(5)), "the hung engine {pid} is still running");

        // No speakers: it may wait as long as it takes, and nothing wakes meanwhile.
        let play_limit = Duration::from_millis(300);
        let mut e = stand_in("waits-for-speakers", Limits { play: play_limit, ..Limits::all(Duration::from_secs(30)) });
        let wakes = channel_waker(&mut e);
        e.send(play("7")).unwrap();
        let got = events_until(&mut e, &wakes, Duration::from_secs(30), |ev| matches!(ev, Event::NoOutputDevice));
        assert_eq!(got.len(), 3, "{got:?}");
        let watch = e.running.as_ref().unwrap().watch.clone();
        std::thread::sleep(Duration::from_millis(100));
        while wakes.try_recv().is_ok() {}
        let before = watch.wakes();
        std::thread::sleep(play_limit * 5);
        assert!(e.try_recv().is_none(), "an engine waiting for speakers was taken for hung");
        assert!(e.is_running());
        assert_eq!(watch.wakes(), before, "the watchdog woke while the engine waited for speakers");
        let pid = child_pid(&e);
        drop(e);
        assert!(ended_within(pid, Duration::from_secs(5)));
    }

    #[cfg(windows)]
    #[test]
    fn a_song_a_seek_prepares_again_that_never_starts_is_killed() {
        // A seek before where the song was built: the engine says it loads the song again, with no
        // Play, and then nothing: that build hung. Killed a play limit after that Loading, as a
        // Play's would be.
        let play_limit = Duration::from_millis(500);
        let mut e = stand_in("hangs-after-seek", Limits { play: play_limit, ..Limits::all(Duration::from_secs(30)) });
        let wakes = channel_waker(&mut e);
        e.send(play("7")).unwrap();
        let pid = child_pid(&e);
        events_until(&mut e, &wakes, Duration::from_secs(30), |ev| matches!(ev, Event::Playing { .. }));
        e.send(Command::Seek { position: 0.0 }).unwrap();
        let got = events_until(&mut e, &wakes, Duration::from_secs(30), |ev| matches!(ev, Event::Exiting { .. }));
        let events: Vec<&Event> = got.iter().map(|(ev, _)| ev).collect();
        assert_eq!(events, vec![&Event::Loading { catalog_id: "7".into() }, &Event::Exiting { reason: HUNG.into() }]);
        let silence = got[1].1 - got[0].1;
        assert!(silence + Duration::from_millis(100) >= play_limit, "killed {silence:?} after Loading");
        assert!(silence < play_limit + Duration::from_secs(2), "killed only {silence:?} after Loading");
        assert!(ended_within(pid, Duration::from_secs(5)), "the hung engine {pid} is still running");
    }

    #[cfg(windows)]
    #[test]
    fn a_slow_start_is_not_taken_for_a_hang() {
        // Its first word comes 700 ms after it starts (plus the test binary's own start), far past
        // the answer limit but within the start-up limit.
        let mut e = stand_in(
            "slow-start",
            Limits { answer: Duration::from_millis(200), position: Duration::from_secs(5), ..Limits::all(Duration::from_secs(20)) },
        );
        let wakes = channel_waker(&mut e);
        let t = Instant::now();
        e.send(play("7")).unwrap();
        let got = events_until(&mut e, &wakes, Duration::from_secs(30), |ev| matches!(ev, Event::Playing { .. } | Event::Exiting { .. }));
        let events: Vec<Event> = got.into_iter().map(|(ev, _)| ev).collect();
        assert_eq!(
            events,
            vec![
                Event::Ready { startup_ms: 1 },
                Event::Loading { catalog_id: "7".into() },
                Event::Playing { catalog_id: "7".into(), position: 0.0, duration: 200.0, first_audio_ms: Some(5) },
            ]
        );
        assert!(t.elapsed() >= Duration::from_millis(700));
        assert!(e.is_running());
        e.send(Command::Pause).unwrap();
        let got = events_until(&mut e, &wakes, Duration::from_secs(10), |ev| matches!(ev, Event::Paused { .. } | Event::Exiting { .. }));
        assert!(matches!(got.last(), Some((Event::Paused { .. }, _))), "{got:?}");
    }

    #[cfg(windows)]
    #[test]
    fn an_engine_that_lingers_after_its_exiting_is_killed() {
        // It said Exiting, then its teardown hung with its output open: killed an exit limit
        // later, and the app hears no second Exiting.
        let exit = Duration::from_millis(400);
        let mut e = stand_in("lingers-after-exiting", Limits { exit, ..Limits::all(Duration::from_secs(30)) });
        let wakes = channel_waker(&mut e);
        e.send(Command::Warm { catalog_id: "7".into() }).unwrap();
        let pid = child_pid(&e);
        let got = events_until(&mut e, &wakes, Duration::from_secs(30), |ev| matches!(ev, Event::Exiting { .. }));
        let said = got.last().unwrap().1;
        let events: Vec<Event> = got.into_iter().map(|(ev, _)| ev).collect();
        assert_eq!(events, vec![Event::Ready { startup_ms: 1 }, Event::Exiting { reason: "idle for 1 s".into() }]);
        assert!(!e.is_running(), "an engine that announced its exit is not running for the app");
        let watch = e.running.as_ref().unwrap().watch.clone();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !watch.hung() {
            assert!(Instant::now() < deadline, "the lingering engine was never killed");
            std::thread::sleep(Duration::from_millis(10));
        }
        let killed = said.elapsed();
        assert!(killed + Duration::from_millis(100) >= exit, "killed {killed:?} after its Exiting");
        assert!(killed < exit + Duration::from_secs(2), "killed only {killed:?} after its Exiting");
        let gone = Instant::now() + Duration::from_secs(5);
        while still_running(pid) {
            assert!(Instant::now() < gone, "the lingering engine {pid} is still running");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(100));
        assert!(e.try_recv().is_none(), "a second Exiting reached the app");
    }
}
