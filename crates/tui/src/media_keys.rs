//! The player's one message window, and what lives on its thread: media keys with the Windows
//! media overlay (System Media Transport Controls, SMTC), and the icon by the clock
//! ([`crate::tray`]).
//!
//! Keyboard media keys, Bluetooth headset buttons and the media controls of the Windows volume
//! flyout reach a desktop app only through SMTC, which Windows ties to a window. The console
//! window belongs to the terminal, not to prestissimo, so [`LazyMediaKeys::logging`] gives the
//! player a window of its own:
//! an invisible top-level tool window (never shown, no taskbar or Alt+Tab entry) of a class of
//! our own, `prestissimo-message-window`, on a thread of its own. The icon by the clock sends its
//! messages to the same window, and so does Explorer when it restarts (`TaskbarCreated`, which
//! only a top-level window hears), so there is one window and one thread for both. Button presses
//! reach the UI loop through the inbox as
//! [`Update::MediaKey`](crate::inbox::Update::MediaKey), whichever window has the focus (a game,
//! say), and what the icon's menu asks for as [`Update::Tray`](crate::inbox::Update::Tray).
//!
//! The other way, [`MediaKeys::update`] tells the overlay what is playing, and the icon's
//! tooltip with it. It is meant to be called on every pass of the UI loop and forwards only real
//! changes (see [`Dedup`]): a new song, a new state, or a position jump. While the status says
//! playing, the overlay moves the position along by itself. Between changes the thread sleeps in
//! `GetMessageW`: no polling, and no CPU while idle.
//!
//! The window and its thread start as the player starts ([`LazyMediaKeys::logging`]), but SMTC
//! does not: it comes up on the thread with the first song, so that a prestissimo session with
//! nothing in it (the headless player prestissimo-mcp starts to answer a player request such as what
//! is playing or the queue) never takes the keyboard's play/pause key from the app the user
//! paused. The icon is added when the player asks ([`MediaKeys::add_tray`]); keys that nobody asks
//! for one (a test's) put none up. The icon also says a failure of the player by a balloon when
//! asked ([`MediaKeys::notify`], through [`Balloons`] for whatever reports failures): once per
//! cause while the player runs, and never while a window is attached, which shows it on its status
//! line. It is one more message to the same window, and nothing runs while nothing fails.
//!
//! The window also hears when the person comes back to the PC (issue #101): the session unlocked
//! or connected to (`WM_WTSSESSION_CHANGE`, once the window is registered for it), the PC resumed
//! from sleep for them (`WM_POWERBROADCAST`), or the display came on (the console display's power
//! setting, which a Modern Standby PC changes instead of sleeping). [`Presence`] decides which of
//! these say so, and each reaches the loop as [`Update::PersonBack`](crate::inbox::Update::PersonBack):
//! a paused song is warmed for then. They are Windows' own messages to the window: nothing polls.
//!
//! Two failures are possible. The window cannot be created, or SMTC does not come up on the
//! thread afterwards (the first song never waits for SMTC): the thread hands the reason on, and
//! goes on with the icon. [`LazyMediaKeys::logging`] logs either: the player has no status line
//! that anybody reads.

use crate::inbox::Notifier;
use prestissimo_protocol::control::{NowPlaying, SongInfo};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A position further than this (seconds) from where the overlay has it (moved along in real
/// time while playing) is a jump, a seek say, and is forwarded.
pub const POSITION_JUMP: f64 = 2.0;
/// Durations closer than this (seconds) are the same: the engine's figure differs from the
/// catalogue's by a fraction of a second.
pub const DURATION_SLACK: f64 = 1.0;
/// How long dropping [`MediaKeys`] waits for its thread to leave the overlay and close its window
/// (normally about a millisecond). A thread stuck in a Windows call is left to the end of the
/// process instead of hanging the player after the terminal is restored, or keeping a headless
/// player (and its control pipe) alive.
pub const STOP_WAIT: Duration = Duration::from_secs(1);

/// The playback status the overlay shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Playing,
    Paused,
    Stopped,
}

impl Status {
    /// For a [`NowPlaying::state`]. A loading song shows as playing: Windows then turns the one
    /// play/pause key into Pause, which stops the load the way Space does.
    pub fn of(state: &str) -> Status {
        match state {
            "playing" | "loading" => Status::Playing,
            "paused" => Status::Paused,
            _ => Status::Stopped,
        }
    }
}

/// What the overlay shows for a song.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub status: Status,
    /// Seconds.
    pub position: f64,
    /// Seconds; 0 when unknown.
    pub duration: f64,
}

impl Shown {
    pub fn of(now: &NowPlaying) -> Shown {
        let duration = if now.duration > 0.0 { now.duration } else { now.song.duration_ms as f64 / 1000.0 };
        Shown {
            title: now.song.name.clone(),
            artist: now.song.artist.clone(),
            album: now.song.album.clone(),
            status: Status::of(&now.state),
            // NaN and negatives count as the start.
            position: now.position.max(0.0),
            duration,
        }
    }
}

/// Decides what reaches the overlay: one forward per real change (the song, the state, the
/// duration, or a position jump over [`POSITION_JUMP`]) and nothing for the 4 Hz progress ticks,
/// volume changes or redraws in between. Pure: the clock is a parameter.
#[derive(Debug, Default)]
pub struct Dedup {
    /// What the overlay was last given; None while it shows nothing.
    last: Option<Given>,
    /// The overlay may not show `last` (showing it failed): the next check forwards whatever it
    /// gets, changed or not.
    unsure: bool,
}

#[derive(Debug)]
struct Given {
    song: SongInfo,
    state: String,
    position: f64,
    duration: f64,
    at: Instant,
}

impl Given {
    fn differs(&self, now: &NowPlaying, at: Instant) -> bool {
        if self.song != now.song || self.state != now.state || (self.duration - now.duration).abs() > DURATION_SLACK {
            return true;
        }
        // Where the overlay has it by now: it moves the position along while playing.
        let mut expected = self.position;
        if self.state == "playing" {
            expected += at.saturating_duration_since(self.at).as_secs_f64();
        }
        (now.position - expected).abs() > POSITION_JUMP
    }
}

impl Dedup {
    /// What to forward for `now` at `at`: None when the overlay already shows it, `Some(None)` to
    /// clear the overlay, `Some(Some(shown))` for a change.
    pub fn check(&mut self, now: Option<&NowPlaying>, at: Instant) -> Option<Option<Shown>> {
        let unsure = std::mem::take(&mut self.unsure);
        let Some(now) = now else {
            let was_showing = self.last.take().is_some();
            return (was_showing || unsure).then_some(None);
        };
        if !unsure && self.last.as_ref().is_some_and(|given| !given.differs(now, at)) {
            return None;
        }
        self.last = Some(Given { song: now.song.clone(), state: now.state.clone(), position: now.position, duration: now.duration, at });
        Some(Some(Shown::of(now)))
    }

    /// The overlay failed to take the last forward and may show anything: the next
    /// [`check`](Dedup::check) forwards what it gets even when nothing changed, then dedups as
    /// before.
    pub fn resync(&mut self) {
        self.unsure = true;
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What Windows tells the message window that may mean the person is back at the PC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    /// `WM_WTSSESSION_CHANGE`, with its code (`WTS_SESSION_UNLOCK` and the like).
    Session(u32),
    /// The PC resumed from sleep because of the person (`PBT_APMRESUMESUSPEND`: Windows says it
    /// only for a wake the person made or came to, not for one on a timer with nobody there).
    Resumed,
    /// The console display's power state (`GUID_CONSOLE_DISPLAY_STATE`): 0 off, 1 on, 2 dimmed.
    Display(u32),
}

/// `WTS_CONSOLE_CONNECT`: the session was connected to at the PC's own console.
pub const WTS_CONSOLE_CONNECT: u32 = 1;
/// `WTS_REMOTE_CONNECT`: the session was connected to from another PC.
pub const WTS_REMOTE_CONNECT: u32 = 3;
/// `WTS_SESSION_UNLOCK`: the session was unlocked.
pub const WTS_SESSION_UNLOCK: u32 = 8;
/// The console display's state when it is on.
pub const DISPLAY_ON: u32 = 1;

/// Decides which of Windows' words say the person is back: the session unlocked or connected to,
/// the PC resumed for them, or the display came on from off or dimmed. The display's first word is
/// its state as the window registers for it (on, while the player starts), which says nothing.
/// Pure: what the display said last is all it keeps.
#[derive(Debug, Default)]
pub struct Presence {
    display: Option<u32>,
}

impl Presence {
    /// Whether `said` means the person is back.
    pub fn back(&mut self, said: Said) -> bool {
        match said {
            Said::Session(code) => matches!(code, WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT | WTS_SESSION_UNLOCK),
            Said::Resumed => true,
            Said::Display(state) => {
                let was = self.display.replace(state);
                state == DISPLAY_ON && was.is_some_and(|was| was != DISPLAY_ON)
            }
        }
    }
}

/// What the UI side and the window thread share.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    /// The window's raw handle while its thread runs it; None once it goes away, so that no
    /// message is ever posted to a handle Windows may have handed to another window since.
    window: Mutex<Option<isize>>,
    /// A wake-up is already queued: one message per burst of changes.
    pending: AtomicBool,
    /// The overlay did not take a change (showing it failed, or its wake-up was refused): the
    /// next [`MediaKeys::update`] forwards the current state again, changed or not. While a song
    /// plays that is the next tick; otherwise the next key or event.
    resync: AtomicBool,
    /// Changes the overlay took (for tests and diagnostics).
    applied: AtomicU64,
    /// SMTC did not come up on the thread: nothing more is forwarded for it.
    overlay_off: AtomicBool,
    /// The player asked for the icon by the clock ([`MediaKeys::add_tray`]), maybe before the
    /// window existed: the thread adds it as soon as it can, and again when Explorer restarts.
    tray_wanted: AtomicBool,
    /// An ask for the icon that the thread has not taken yet ([`Shared::take_tray_ask`]). An ask
    /// made as the window starts can be seen both by the thread's look at what was asked before its
    /// window existed and as the message it posted: whichever comes first takes it, and the other
    /// finds nothing to do, so the shell is asked once.
    tray_asked: AtomicBool,
    /// The icon shows. Changes of the tooltip are forwarded for it even while SMTC is off.
    tray_up: AtomicBool,
    /// The failures the icon has said ([`Shared::notify`]), each by its words: one is said once
    /// while the player runs, so a failure that comes again is not. A failure is here only once a
    /// balloon was shown for it. Locked before [`Shared::notices`] when both are.
    told: Mutex<HashSet<String>>,
    /// What the icon is to say by a balloon and has not yet, for the window's thread to take: it
    /// stays here while the icon does not show (Explorer is not up yet, the add was refused), until
    /// it does, and after the shell refused its balloon or one ahead of it, until the icon is added
    /// again or new words are asked.
    notices: Mutex<Notices>,
    /// Explorer's side of the icon; None is the real one. The tests give their own, so that none
    /// of them puts an icon in the real notification area.
    #[cfg(windows)]
    shell: Option<Arc<dyn crate::tray::Shell>>,
    /// For tests: SMTC "fails to come up" with this reason, before anything registers with it.
    #[cfg(test)]
    fail_overlay: Option<String>,
    /// For tests: run on the window's thread just after it publishes its window, before it says it is
    /// up and looks at what was asked before the window existed. An ask made here posts its message
    /// and is seen by that look as well.
    #[cfg(all(test, windows))]
    published: Option<Published>,
}

/// The words the icon is to say ([`Shared::notices`]), and whether a message was posted for some
/// that the window's thread has not looked at yet.
#[derive(Debug, Default)]
struct Notices {
    /// In the order they were asked.
    waiting: VecDeque<String>,
    /// Words were asked for since the thread last looked at what waits (with a message, if the
    /// window was up). Every look takes it. A look tries what waits from the front and stops at a
    /// balloon the shell refused, so words asked for before it are either tried by it or wait
    /// behind that balloon, untried, until the icon is added again or new words are asked. Either
    /// way their message then finds nothing to do, and the shell is not asked for them twice.
    asked: bool,
}

/// What a test runs on the window's thread as it publishes its window ([`Shared::published`]).
#[cfg(all(test, windows))]
struct Published(Box<dyn Fn(&Shared) + Send + Sync>);

#[cfg(all(test, windows))]
impl std::fmt::Debug for Published {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Published")
    }
}

impl Shared {
    /// For tests of the icon: the shell of the test, and no SMTC (a test never registers a media
    /// session).
    #[cfg(all(test, windows))]
    pub(crate) fn for_test(shell: Arc<dyn crate::tray::Shell>) -> Shared {
        Shared { shell: Some(shell), fail_overlay: Some("SMTC is not used by this test".into()), ..Shared::default() }
    }

    /// For tests: `run` is run on the window's thread just after it publishes its window, before it
    /// says it is up (so the start waits for it) and looks at what was asked before the window
    /// existed.
    #[cfg(all(test, windows))]
    pub(crate) fn on_published(self, run: impl Fn(&Shared) + Send + Sync + 'static) -> Shared {
        Shared { published: Some(Published(Box::new(run))), ..self }
    }

    /// Whether the window is up, for a test that asks while it starts.
    #[cfg(all(test, windows))]
    pub(crate) fn has_window(&self) -> bool {
        lock(&self.window).is_some()
    }

    /// Asks for the icon by the clock. It never waits: the window thread adds it, now if the
    /// window is up and as soon as it is otherwise.
    pub(crate) fn add_tray(&self) {
        self.tray_wanted.store(true, Ordering::Release);
        // The order matters: the thread sets its window and then takes this ask, so one of the two
        // sees the other (the window is set under the lock `post` takes). An ask made in between is
        // seen by both, and taken by whichever comes first.
        self.tray_asked.store(true, Ordering::Release);
        self.post(platform::WM_TRAY_ADD);
    }

    /// Takes the ask for the icon: true once per ask (or per asks that came together), for the
    /// first of the thread's look as its window comes up and the message the ask posted.
    fn take_tray_ask(&self) -> bool {
        self.tray_asked.swap(false, Ordering::AcqRel)
    }

    /// Asks the icon to say a failure of the player by a balloon: once per cause (the same words
    /// are never said twice while the player runs), and only while no window is attached (a window
    /// shows the failure on its status line). It never waits: the window thread shows it, now or as
    /// soon as the icon shows (a cause is used up only by a balloon that was shown). Words behind a
    /// balloon the shell refused wait with it, until the icon is added again or new words are
    /// asked. Whether the icon was newly asked: false for words that were said or already wait.
    pub(crate) fn notify(&self, text: &str, window_attached: bool) -> bool {
        if window_attached {
            return false;
        }
        {
            let told = lock(&self.told);
            let mut notices = lock(&self.notices);
            if told.contains(text) || notices.waiting.iter().any(|waiting| waiting == text) {
                return false;
            }
            notices.waiting.push_back(text.to_owned());
            // Under the same lock as the words: the thread's next look at what waits takes this ask
            // with them (and tries them, unless it stops at a refused balloon ahead of them), so
            // their message is taken once.
            notices.asked = true;
        }
        // No window yet: the thread takes what waits as its window comes up.
        self.post(platform::WM_TRAY_NOTICE);
        true
    }

    /// The words that wait to be said, the first of them: None when none wait. Looking takes the
    /// ask for all the words that came before ([`Notices::asked`]), not only the first: this look
    /// and the ones after it in `say_waiting` try them, unless the shell refuses a balloon ahead of
    /// them, and then they wait with it.
    fn waiting_notice(&self) -> Option<String> {
        let mut notices = lock(&self.notices);
        notices.asked = false;
        notices.waiting.front().cloned()
    }

    /// Takes the ask a `WM_TRAY_NOTICE` was posted for: false when a look at what waits came since,
    /// which tried its words or stopped at a refused balloon ahead of them.
    fn take_notice_ask(&self) -> bool {
        std::mem::take(&mut lock(&self.notices).asked)
    }

    /// A balloon was shown for `text`: its cause is used up. Marked said before it leaves the line, so
    /// a repeat that comes between finds it in one of the two.
    fn notice_said(&self, text: &str) {
        let mut told = lock(&self.told);
        let mut notices = lock(&self.notices);
        told.insert(text.to_owned());
        notices.waiting.retain(|waiting| waiting != text);
    }

    /// Why SMTC must fail to come up (tests only); None: bring it up.
    #[cfg(test)]
    fn overlay_fails(&self) -> Option<String> {
        self.fail_overlay.clone()
    }

    #[cfg(not(test))]
    fn overlay_fails(&self) -> Option<String> {
        None
    }

    /// Posts `msg` to the window; false when there is no window or its queue refused it.
    fn post(&self, msg: u32) -> bool {
        // Held while posting: the thread cannot let the window go meanwhile.
        let window = lock(&self.window);
        (*window).is_some_and(|w| platform::post(w, msg))
    }
}

/// The message window with the media keys, the media overlay and the icon by the clock, for as
/// long as this lives. Dropping it takes the icon away, takes prestissimo off the overlay and ends
/// the thread.
#[derive(Debug)]
pub struct MediaKeys {
    dedup: Mutex<Dedup>,
    tx: Sender<Option<Shown>>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    /// Disconnected once the thread has ended (its sender drops with the thread).
    done: Mutex<Receiver<()>>,
}

/// Where the thread sends why SMTC did not come up (called at most once, on that thread).
pub(crate) type Report = Box<dyn FnOnce(String) + Send>;

/// Starts the message window's thread for a test and waits until the window exists (a few
/// milliseconds: about 5 ms measured for a process's first window): presses arrive through
/// `notifier` as [`Update::MediaKey`](crate::inbox::Update::MediaKey). SMTC comes up on the thread
/// with the first song [`MediaKeys::update`] is given, and should it fail, the reason goes to
/// `report` (media keys then do nothing, and [`MediaKeys::update`] costs next to nothing). The
/// player starts them through [`LazyMediaKeys::logging`].
#[cfg(test)]
pub(crate) fn start_in(notifier: Notifier, report: Report, shared: Shared) -> anyhow::Result<MediaKeys> {
    start_in_shared(notifier, report, Arc::new(shared))
}

/// A report that says why SMTC did not come up as a message for the status line (a test's).
#[cfg(test)]
pub(crate) fn status_report(notifier: Notifier) -> Report {
    Box::new(move |why| notifier.send(crate::inbox::Update::Status(format!("Media keys are unavailable: {why}"))))
}

/// [`start_in`] with the shared state made first, so that something can be asked of the window
/// ([`Shared::add_tray`]) before it exists.
#[cfg(test)]
pub(crate) fn start_in_shared(notifier: Notifier, report: Report, shared: Arc<Shared>) -> anyhow::Result<MediaKeys> {
    let (mut keys, rx, done) = MediaKeys::unstarted(shared);
    keys.thread = Some(platform::spawn(notifier, rx, keys.shared.clone(), done, report)?);
    Ok(keys)
}

impl MediaKeys {
    /// The UI loop's side of the keys, with no thread yet: [`update`](MediaKeys::update) already
    /// forwards into the channel, and the thread, once it is made from the channel's other end and
    /// the sender that marks its end, shows what waits there as its window comes up. What a loop
    /// has to say before that is therefore never waited for.
    fn unstarted(shared: Arc<Shared>) -> (MediaKeys, Receiver<Option<Shown>>, Sender<()>) {
        let (tx, rx) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        (MediaKeys { dedup: Mutex::default(), tx, shared, thread: None, done: Mutex::new(done) }, rx, done_tx)
    }

    /// Media keys without a thread or a window, for tests of the loops: what
    /// [`update`](MediaKeys::update) forwards stays in the returned channel.
    #[cfg(test)]
    pub(crate) fn detached() -> (MediaKeys, Receiver<Option<Shown>>) {
        let (tx, rx) = mpsc::channel();
        let (_, done) = mpsc::channel();
        let keys = MediaKeys { dedup: Mutex::default(), tx, shared: Arc::new(Shared::default()), thread: None, done: Mutex::new(done) };
        (keys, rx)
    }

    /// The window's handle while its thread runs it (tests).
    #[cfg(all(test, windows))]
    pub(crate) fn window(&self) -> Option<isize> {
        *lock(&self.shared.window)
    }

    /// The next [`update`](MediaKeys::update) forwards the current state, changed or not (tests).
    #[cfg(all(test, windows))]
    pub(crate) fn resync_pending(&self) -> bool {
        self.shared.resync.load(Ordering::Acquire)
    }

    /// Asks for the icon by the clock, for the player's one message window (see
    /// [`Shared::add_tray`]). It never waits, and the loop is told when the icon shows
    /// ([`Update::TrayShown`](crate::inbox::Update::TrayShown)).
    pub fn add_tray(&self) {
        self.shared.add_tray();
    }

    /// Asks the icon to say a failure by a balloon (see [`Shared::notify`]). It never waits.
    pub fn notify(&self, text: &str, window_attached: bool) -> bool {
        self.shared.notify(text, window_attached)
    }

    /// Tells the overlay, and the icon's tooltip, what is playing (None: nothing). Cheap enough
    /// for every pass of the UI loop: it forwards only real changes (see [`Dedup`]), and a burst
    /// of them costs one wake-up of the window thread.
    pub fn update(&self, now: Option<&NowPlaying>) {
        // SMTC is off and no icon shows a tooltip: nothing here could be shown.
        if self.shared.overlay_off.load(Ordering::Relaxed) && !self.shared.tray_up.load(Ordering::Relaxed) {
            return;
        }
        let change = {
            let mut dedup = lock(&self.dedup);
            // A plain load first: the usual pass costs no read-modify-write.
            if self.shared.resync.load(Ordering::Relaxed) && self.shared.resync.swap(false, Ordering::AcqRel) {
                dedup.resync();
            }
            dedup.check(now, Instant::now())
        };
        let Some(change) = change else { return };
        if self.tx.send(change).is_err() {
            return; // the thread is gone
        }
        if !self.shared.pending.swap(true, Ordering::AcqRel) && !self.shared.post(platform::WM_SHOW) {
            self.shared.pending.store(false, Ordering::Release);
            // Without a window the thread is gone, or has not made it yet and then shows what
            // waits in the channel as its window comes up: nothing to do either way. A window
            // whose queue refused the wake-up gets the current state again on the next call.
            if lock(&self.shared.window).is_some() {
                self.shared.resync.store(true, Ordering::Release);
            }
        }
    }
}

impl Drop for MediaKeys {
    fn drop(&mut self) {
        let Some(thread) = self.thread.take() else { return };
        // WM_QUIT ends the thread's message loop; it then leaves the overlay and closes its window.
        let told = self.shared.post(platform::WM_QUIT);
        // A thread that could not be told is not waited for (it would never end), unless it is
        // ending by itself already (its window is gone); and none is waited for longer than
        // STOP_WAIT. A thread not joined is detached when its handle drops here, and the end of
        // the process ends it.
        if told || lock(&self.shared.window).is_none() {
            let done = self.done.get_mut().unwrap_or_else(|e| e.into_inner());
            if let Err(RecvTimeoutError::Disconnected) = done.recv_timeout(STOP_WAIT) {
                let _ = thread.join();
            }
        }
    }
}

/// What says a failure of the player by the icon by the clock, held apart from the keys (which the
/// loop owns): a clone of it goes to whatever reports failures. With no window thread to show it (the
/// keys did not start) it says nothing.
#[derive(Clone, Debug)]
pub struct Balloons(Option<Arc<Shared>>);

impl Balloons {
    /// Asks the icon for a balloon with `text` (see [`MediaKeys::notify`]): once per cause, and
    /// never while a window is attached. Whether it was asked.
    pub fn notify(&self, text: &str, window_attached: bool) -> bool {
        self.0.as_ref().is_some_and(|shared| shared.notify(text, window_attached))
    }
}

/// [`MediaKeys`] for the player's loop to call on every pass. The player's
/// ([`logging`](LazyMediaKeys::logging)) start with the player, window and all. SMTC comes up with
/// the first song, not before: until then prestissimo registers no media session that could take
/// the play/pause key from another app (see the module docs). Keys made with
/// [`new`](LazyMediaKeys::new) start only the first time something is in the player (a song
/// loading, playing, paused or stopped: [`App::now_playing`](crate::App::now_playing) is Some), as
/// the tests of the loop have them. Once started they stay up until dropped. A pass never waits
/// for the window's thread: what it says while the thread starts is kept for the window, which
/// shows it as it comes up.
pub struct LazyMediaKeys {
    state: Lazy,
}

enum Lazy {
    /// Not needed yet: how to start them.
    Waiting(Box<dyn FnOnce() -> anyhow::Result<MediaKeys>>),
    /// Starting on a thread of its own, so that the player does not wait for its window. The
    /// loop's side of the keys is made already: what [`MediaKeys::update`] and
    /// [`MediaKeys::add_tray`] are told meanwhile waits for the window as it comes up, and
    /// nothing waits for the thread, which gives its handle when the window exists. It says why
    /// a failed start failed, to the log.
    Starting { keys: MediaKeys, ready: Receiver<anyhow::Result<JoinHandle<()>>> },
    Running(MediaKeys),
    /// Starting failed: not tried again.
    Off,
}

impl Drop for LazyMediaKeys {
    fn drop(&mut self) {
        // Keys still starting end here, with their thread, and not on the thread that is starting
        // them: the end of the process may not wait for that one, and the icon must be taken away.
        // The thread is given to the keys, which end it as they drop.
        if let Lazy::Starting { keys, ready } = &mut self.state {
            if let Ok(Ok(thread)) = ready.recv_timeout(STOP_WAIT) {
                keys.thread = Some(thread);
            }
        }
    }
}

impl std::fmt::Debug for LazyMediaKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.state {
            Lazy::Waiting(_) => f.write_str("LazyMediaKeys(waiting)"),
            Lazy::Starting { .. } => f.write_str("LazyMediaKeys(starting)"),
            Lazy::Running(keys) => f.debug_tuple("LazyMediaKeys").field(keys).finish(),
            Lazy::Off => f.write_str("LazyMediaKeys(off)"),
        }
    }
}

impl LazyMediaKeys {
    /// Media keys that `start` starts when they are first needed.
    pub fn new(start: impl FnOnce() -> anyhow::Result<MediaKeys> + 'static) -> LazyMediaKeys {
        LazyMediaKeys { state: Lazy::Waiting(Box::new(start)) }
    }

    /// The player's (`prestissimo --headless`, which has no status line): the message window
    /// starts now, on a thread of its own so that nothing waits for it, and `log` gets one line
    /// for either failure, a failed start or SMTC not coming up on the thread with the first song,
    /// and the status line gets nothing. The icon by the clock is added when asked
    /// ([`add_tray`](LazyMediaKeys::add_tray)).
    pub fn logging(notifier: Notifier, log: impl Fn(&str) + Clone + Send + 'static) -> LazyMediaKeys {
        LazyMediaKeys::logging_in(notifier, log, Shared::default)
    }

    fn logging_in(notifier: Notifier, log: impl Fn(&str) + Clone + Send + 'static, shared: fn() -> Shared) -> LazyMediaKeys {
        LazyMediaKeys::starting(notifier, log, Arc::new(shared()))
    }

    /// [`logging`](LazyMediaKeys::logging) with the shared state made by the caller (the tests').
    pub(crate) fn starting(notifier: Notifier, log: impl Fn(&str) + Clone + Send + 'static, shared: Arc<Shared>) -> LazyMediaKeys {
        let (tx, ready) = mpsc::channel();
        let (keys, rx, done) = MediaKeys::unstarted(shared.clone());
        let start = move || {
            let report = {
                let log = log.clone();
                move |why: String| log(&format!("media keys are off: SMTC did not come up: {why}"))
            };
            let started = platform::spawn(notifier, rx, shared.clone(), done, Box::new(report)).inspect_err(|e| log(&format!("media keys are off: {e:#}")));
            // Nobody left to take it (the loop ended first): the window's thread ends here, with
            // its icon, and not with the end of the process.
            if let Err(mpsc::SendError(Ok(thread))) = tx.send(started) {
                shared.post(platform::WM_QUIT);
                let _ = thread.join();
            }
        };
        match std::thread::Builder::new().name("media-keys-start".into()).spawn(start) {
            Ok(_) => LazyMediaKeys { state: Lazy::Starting { keys, ready } },
            Err(_) => LazyMediaKeys { state: Lazy::Off },
        }
    }

    /// What says a failure by the icon by the clock, for whatever reports failures (see
    /// [`Balloons`]). Keys that did not start, and keys that start with the first song
    /// ([`new`](LazyMediaKeys::new)), have no icon to say it by.
    pub fn balloons(&self) -> Balloons {
        Balloons(match &self.state {
            Lazy::Running(keys) | Lazy::Starting { keys, .. } => Some(keys.shared.clone()),
            Lazy::Waiting(_) | Lazy::Off => None,
        })
    }

    /// Asks for the icon by the clock (see [`MediaKeys::add_tray`]); it never waits. Media keys
    /// that start with the first song ([`new`](LazyMediaKeys::new)) are not asked, and have no icon.
    pub fn add_tray(&self) {
        match &self.state {
            Lazy::Running(keys) | Lazy::Starting { keys, .. } => keys.add_tray(),
            Lazy::Waiting(_) | Lazy::Off => {}
        }
    }

    /// Takes the keys that were starting on their thread, if they are up now. Never waits: what
    /// the loop has to say meanwhile goes to the keys' channel, and the window shows it as it
    /// comes up.
    fn settle(&mut self) {
        let Lazy::Starting { ready, .. } = &self.state else { return };
        let started = match ready.try_recv() {
            Ok(started) => Some(started),
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        let Lazy::Starting { mut keys, .. } = std::mem::replace(&mut self.state, Lazy::Off) else { return };
        // A failed start was logged by the thread that made it: the keys stay off.
        if let Some(Ok(thread)) = started {
            keys.thread = Some(thread);
            self.state = Lazy::Running(keys);
        }
    }

    /// [`MediaKeys::update`], for every pass of a UI loop. While nothing is in the player and
    /// nothing has been, it does nothing at all (no media session, and for keys made with
    /// [`new`](LazyMediaKeys::new) no thread and no window); the first time something is, it starts
    /// the media keys and shows it. Returns
    /// why starting failed, once: the media keys then stay off.
    pub fn update(&mut self, now: Option<&NowPlaying>) -> Option<anyhow::Error> {
        self.settle();
        match &self.state {
            Lazy::Running(keys) | Lazy::Starting { keys, .. } => {
                keys.update(now);
                return None;
            }
            Lazy::Waiting(_) if now.is_some() => {}
            Lazy::Waiting(_) | Lazy::Off => return None,
        }
        let Lazy::Waiting(start) = std::mem::replace(&mut self.state, Lazy::Off) else { return None };
        match start() {
            Ok(keys) => {
                keys.update(now);
                self.state = Lazy::Running(keys);
                None
            }
            Err(e) => Some(e),
        }
    }

    /// The media keys once started; None before the first song (keys made with
    /// [`new`](LazyMediaKeys::new)), while they start, and after a failed start.
    pub fn running(&self) -> Option<&MediaKeys> {
        match &self.state {
            Lazy::Running(keys) => Some(keys),
            Lazy::Waiting(_) | Lazy::Starting { .. } | Lazy::Off => None,
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{lock, Report, Shared, Shown, Status};
    use super::{Presence, Said};
    use crate::inbox::{MediaKey, Notifier, Update};
    use crate::tray::{self, Click, Clicks, Icon, Shell};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
    use std::sync::{Arc, OnceLock};
    use std::thread::JoinHandle;
    use std::time::Instant;
    use windows::core::{w, GUID, HSTRING};
    use windows::Foundation::{TimeSpan, TypedEventHandler};
    use windows::Media::{
        MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls, SystemMediaTransportControlsButton,
        SystemMediaTransportControlsButtonPressedEventArgs, SystemMediaTransportControlsTimelineProperties,
    };
    use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Power::{RegisterPowerSettingNotification, UnregisterPowerSettingNotification, HPOWERNOTIFY, POWERBROADCAST_SETTING};
    use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
    use windows::Win32::System::WinRT::{ISystemMediaTransportControlsInterop, RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
    use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW, RegisterClassExW, RegisterWindowMessageW,
        TranslateMessage, DEVICE_NOTIFY_WINDOW_HANDLE, MSG, PBT_APMRESUMESUSPEND, PBT_POWERSETTINGCHANGE, WM_APP, WM_DPICHANGED, WM_POWERBROADCAST,
        WM_SETTINGCHANGE, WM_WTSSESSION_CHANGE, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    /// The console display's power setting: on, off or dimmed (`GUID_CONSOLE_DISPLAY_STATE`).
    const GUID_CONSOLE_DISPLAY_STATE: GUID = GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);

    pub(super) use windows::Win32::UI::WindowsAndMessaging::WM_QUIT;
    /// "Changes are waiting in the channel."
    pub(super) const WM_SHOW: u32 = WM_APP + 1;
    /// "The player asked for the icon."
    pub(super) const WM_TRAY_ADD: u32 = WM_APP + 2;
    /// What the shell sends the window for what happens to the icon (a click, the menu key).
    const WM_TRAY: u32 = WM_APP + 3;
    /// "Show the icon's menu now": a right click that came while the icon was in use, posted back
    /// to the window with the click's `wParam` (see [`State::show_menu`]).
    const WM_TRAY_MENU: u32 = WM_APP + 4;
    /// "The icon has a failure to say" (see [`Shared::notify`]).
    pub(super) const WM_TRAY_NOTICE: u32 = WM_APP + 5;
    /// "Ask Windows to say when the person comes back": posted by the thread to itself as it
    /// starts, so the asking comes after everything already queued (see [`run`]).
    const WM_PRESENCE: u32 = WM_APP + 6;

    pub(super) fn post(window: isize, msg: u32) -> bool {
        unsafe { PostMessageW(Some(HWND(window as *mut core::ffi::c_void)), msg, WPARAM(0), LPARAM(0)) }.is_ok()
    }

    /// `done` is dropped when the thread ends, however it ends. `report` gets why SMTC did not
    /// come up, should it not.
    pub(super) fn spawn(
        notifier: Notifier,
        rx: Receiver<Option<Shown>>,
        shared: Arc<Shared>,
        done: Sender<()>,
        report: Report,
    ) -> anyhow::Result<JoinHandle<()>> {
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new().name("media-keys".into()).spawn(move || {
            let _done = done;
            run(notifier, rx, &shared, ready_tx, report)
        })?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(thread),
            Ok(Err(e)) => {
                let _ = thread.join();
                anyhow::bail!("media keys: {e}")
            }
            Err(_) => {
                let _ = thread.join();
                anyhow::bail!("media keys: the thread stopped before its window existed")
            }
        }
    }

    fn run(notifier: Notifier, rx: Receiver<Option<Shown>>, shared: &Arc<Shared>, ready: SyncSender<Result<(), String>>, report: Report) {
        // A multithreaded apartment: SMTC calls the button handler on a thread of its choosing,
        // and nothing here needs a single-threaded one.
        let com = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
        // This thread's window, menu and icon are made for the display's real scaling: the icon
        // gets the size its display asks for, and the menu is drawn sharp. Only this thread is
        // affected, and an older Windows that does not know the setting just ignores it.
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        match create_window() {
            Ok(hwnd) => {
                let state = Rc::new(State::new(hwnd, notifier, rx, shared.clone(), report));
                STATE.with(|slot| *slot.borrow_mut() = Some(state.clone()));
                *lock(&shared.window) = Some(hwnd.0 as isize);
                #[cfg(test)]
                if let Some(published) = &shared.published {
                    (published.0)(shared.as_ref());
                }
                let _ = ready.send(Ok(()));
                drop(ready);
                // What was asked before the window existed: the channel's changes, the icon and the
                // failures to say. A request made after the window was set posts a message; one made
                // before it was set is seen here, as it is noted before the window is looked at. One
                // made in between is seen both here and as its message, and taken by whichever comes
                // first (the channel is drained, and each ask is taken once: the icon's by a swap,
                // a balloon's under the lock that holds its words), so it is done once.
                state.show();
                // (Adding the icon says what it was asked to say before the window existed.)
                if shared.take_tray_ask() {
                    state.add_tray();
                }
                if shared.take_notice_ask() {
                    state.show_notices();
                }
                // Windows is asked to say when the person comes back (see super::Presence) only
                // once the loop reaches this message, after what was queued as the thread started:
                // nothing slow comes between publishing the window and the look at what was asked
                // before it existed.
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_PRESENCE, WPARAM(0), LPARAM(0));
                }
                pump();
                state.stop_presence();
                // No message may reach the handle from now on.
                *lock(&shared.window) = None;
                STATE.with(|slot| slot.borrow_mut().take());
                // The icon goes and SMTC is left (and its handler removed) before the window does.
                drop(state);
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            Err(e) => {
                let _ = ready.send(Err(format!("creating its window failed: {e}")));
            }
        }
        if com {
            unsafe { RoUninitialize() };
        }
    }

    /// The class of the message window, registered once for the process (a later start finds it).
    fn register_class() -> bool {
        static REGISTERED: OnceLock<bool> = OnceLock::new();
        *REGISTERED.get_or_init(|| unsafe {
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(window_proc),
                hInstance: GetModuleHandleW(None).map(HINSTANCE::from).unwrap_or_default(),
                lpszClassName: w!("prestissimo-message-window"),
                ..Default::default()
            };
            RegisterClassExW(&class) != 0
        })
    }

    /// The window SMTC is tied to and the icon talks to, of a class of our own. It is never shown
    /// (no WS_VISIBLE, no ShowWindow), and as a tool window that cannot be activated it would
    /// stay out of the taskbar and Alt+Tab even if something showed it. It is a top-level window
    /// and not a message-only one: only top-level windows are told `TaskbarCreated`.
    fn create_window() -> windows::core::Result<HWND> {
        if !register_class() {
            return Err(windows::core::Error::from_thread());
        }
        unsafe {
            let instance = GetModuleHandleW(None).map(HINSTANCE::from).ok();
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("prestissimo-message-window"),
                w!("prestissimo"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                instance,
                None,
            )
        }
    }

    thread_local! {
        /// The thread's window's state, for its window procedure: one window per thread, and a
        /// window's messages are handled on its own thread.
        static STATE: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
    }

    /// Everything the window thread keeps. The window procedure takes a shared hold of it, and
    /// each part is behind its own cell, so that a handler that waits (the menu runs a message
    /// loop of its own) holds nothing another message needs.
    struct State {
        hwnd: HWND,
        notifier: Notifier,
        rx: Receiver<Option<Shown>>,
        shared: Arc<Shared>,
        /// SMTC's way of saying it did not come up: called at most once.
        report: RefCell<Option<Report>>,
        smtc: RefCell<Smtc>,
        /// Explorer's side: the icon's menu is shown through it (the tests choose without one).
        shell: Arc<dyn Shell>,
        icon: RefCell<Icon>,
        /// What the icon's menu offers for Play or Pause: what was last forwarded, if it plays.
        playing: Cell<bool>,
        /// The icon shows, as the loop was last told.
        told: Cell<bool>,
        /// What came while the icon was in the shell's hands.
        later: Later,
        clicks: RefCell<Clicks>,
        /// The menu is open: its own loop dispatches messages meanwhile, and none may open another.
        menu_open: Cell<bool>,
        /// The message Explorer broadcasts when its taskbar is made again.
        taskbar_created: u32,
        /// Which of Windows' words say the person is back.
        presence: RefCell<Presence>,
        /// Whether Windows was asked to say when the person comes back (see
        /// [`State::start_presence`]), and what it took: the session's changes (registered or not)
        /// and the display's power state (its handle, when registered). None until asked.
        presence_asked: Cell<Option<(bool, Option<HPOWERNOTIFY>)>>,
    }

    /// Messages about the icon that Windows sends (not posts) can arrive while the thread waits
    /// for Explorer inside a call that changes the icon: Windows hands them to the window
    /// procedure then. Each is noted here and done as soon as the icon is free again
    /// ([`State::catch_up`]), so that none is lost and none meets an icon that is in use.
    #[derive(Default)]
    struct Later {
        /// Explorer was restarted: add the icon again.
        restarted: Cell<bool>,
        /// The colours changed: the theme is read again.
        colours: Cell<bool>,
        /// The display's scaling changed: the image is loaded again.
        scale: Cell<bool>,
    }

    /// SMTC on the thread: not before the first song, and not again once it failed.
    enum Smtc {
        Waiting,
        Up(Overlay),
        Failed,
    }

    impl State {
        fn new(hwnd: HWND, notifier: Notifier, rx: Receiver<Option<Shown>>, shared: Arc<Shared>, report: Report) -> State {
            let shell = shell_of(&shared);
            let icon = Icon::new(hwnd, shell.clone(), WM_TRAY);
            State {
                hwnd,
                notifier,
                rx,
                shared,
                report: RefCell::new(Some(report)),
                smtc: RefCell::new(Smtc::Waiting),
                shell,
                icon: RefCell::new(icon),
                playing: Cell::new(false),
                told: Cell::new(false),
                later: Later::default(),
                clicks: RefCell::new(Clicks::new(tray::double_click_time())),
                menu_open: Cell::new(false),
                taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
                presence: RefCell::new(Presence::default()),
                presence_asked: Cell::new(None),
            }
        }

        /// What the window's messages do. None leaves a message to the system.
        fn message(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
            match msg {
                WM_SHOW => self.show(),
                // An ask taken already is not done again: by the look as the window came up, or for
                // words to say, by any look at what waits since they were asked.
                WM_TRAY_ADD => {
                    if self.shared.take_tray_ask() {
                        self.add_tray();
                    }
                }
                WM_TRAY_NOTICE => {
                    if self.shared.take_notice_ask() {
                        self.show_notices();
                    }
                }
                WM_TRAY => self.on_tray(wparam, lparam),
                WM_TRAY_MENU => self.show_menu(wparam, true),
                // Windows changed a setting: only the colours matter, and only for the icon.
                WM_SETTINGCHANGE => {
                    if names_colours(lparam) {
                        self.later.colours.set(true);
                        self.catch_up();
                    }
                    return None;
                }
                // The display's scaling changed: the icon is loaded again at the new size.
                WM_DPICHANGED => {
                    self.later.scale.set(true);
                    self.catch_up();
                    return None;
                }
                // The loop has reached the asking (see run): Windows is asked to say when the
                // person comes back.
                WM_PRESENCE => self.start_presence(),
                // The session changed (unlocked, connected to), or the power did (a resume, the
                // display on): the person may be back. The system's answer stands for both.
                WM_WTSSESSION_CHANGE => {
                    self.heard(Said::Session(wparam.0 as u32));
                    return None;
                }
                WM_POWERBROADCAST => {
                    if let Some(said) = power_said(wparam, lparam) {
                        self.heard(said);
                    }
                    return None;
                }
                // Explorer was restarted and knows none of its icons: the icon comes back (if the
                // player wanted one, and also when its first add found no taskbar).
                m if m != 0 && m == self.taskbar_created => {
                    if self.shared.tray_wanted.load(Ordering::Acquire) {
                        self.later.restarted.set(true);
                        self.catch_up();
                    }
                }
                _ => return None,
            }
            Some(LRESULT(0))
        }

        /// Does what came while the icon was busy, if it is free now. Whoever holds the icon calls
        /// this when it is done, so a message that found it busy is not left.
        fn catch_up(&self) {
            loop {
                let Ok(mut icon) = self.icon.try_borrow_mut() else { return };
                let (restarted, colours, scale) = (self.later.restarted.take(), self.later.colours.take(), self.later.scale.take());
                if !(restarted || colours || scale) {
                    return;
                }
                if colours {
                    icon.theme_changed();
                }
                if scale {
                    icon.reload();
                }
                let added = restarted.then(|| icon.add_again());
                drop(icon);
                if let Some(added) = added {
                    self.tell(added);
                    // The icon is back: what it could not say while it was gone.
                    if added {
                        self.say_waiting();
                    }
                }
            }
        }

        /// Takes what waits in the channel: the latest change is what the icon's tooltip and the
        /// menu show, and what SMTC shows, which comes up with the first song.
        fn show(&self) {
            // Cleared before draining (and a swap, so the drain sees every change sent before
            // the flag was last set): a change sent after the drain posts a new wake-up.
            self.shared.pending.swap(false, Ordering::AcqRel);
            let Some(latest) = self.rx.try_iter().last() else { return };
            let tip = latest.as_ref().map_or_else(|| tray::tooltip(None), |s| tray::tooltip_of(&s.title, &s.artist));
            self.icon.borrow_mut().set_tip(&tip);
            self.catch_up();
            self.playing.set(latest.as_ref().is_some_and(|s| s.status == Status::Playing));
            let mut smtc = self.smtc.borrow_mut();
            if matches!(*smtc, Smtc::Waiting) && latest.is_some() {
                let made = match self.shared.overlay_fails() {
                    Some(why) => Err(why),
                    None => Overlay::new(self.hwnd, self.notifier.clone()).map_err(|e| e.to_string()),
                };
                *smtc = match made {
                    Ok(overlay) => Smtc::Up(overlay),
                    Err(why) => {
                        // Before the report, so that whoever hears it finds the flag set.
                        self.shared.overlay_off.store(true, Ordering::Release);
                        // To the status line, or to the headless player's log (see super::start).
                        if let Some(report) = self.report.borrow_mut().take() {
                            report(why);
                        }
                        Smtc::Failed
                    }
                };
            }
            if let Smtc::Up(overlay) = &mut *smtc {
                if overlay.show(latest.as_ref()).is_ok() {
                    self.shared.applied.fetch_add(1, Ordering::Relaxed);
                } else {
                    // The overlay may now show anything: the UI side sends the current state
                    // again on its next update, changed or not.
                    self.shared.resync.store(true, Ordering::Release);
                }
            }
        }

        /// The player asked for the icon.
        fn add_tray(&self) {
            let added = self.icon.borrow_mut().add();
            self.tell(added);
            // What was asked to be said while there was no icon.
            if added {
                self.say_waiting();
            }
            self.catch_up();
        }

        /// Says what the icon was asked to say, one balloon each, under the player's name, in the
        /// order it was asked. A balloon that could not be shown (the icon is not up, the shell
        /// refused) stays asked, with what comes after it, and is shown as the icon shows (see
        /// [`State::add_tray`]): the cause is used up only by a balloon that was shown. A balloon
        /// the shell takes may still not be seen (a quiet hour, an icon that is hidden): that is the
        /// shell's, and the failure is on the status line and in the log besides. Each look at what
        /// waits takes the asks for every word asked before it ([`super::Notices::asked`]): those
        /// it tries, and those left waiting behind a refused balloon, which are tried when the icon
        /// is added again or new words are asked. Their messages find nothing to do, so the shell
        /// is not asked for them a second time.
        fn say_waiting(&self) {
            while let Some(text) = self.shared.waiting_notice() {
                if !self.icon.borrow_mut().balloon(tray::BALLOON_TITLE, &text) {
                    return;
                }
                self.shared.notice_said(&text);
            }
        }

        /// The icon was asked to say a failure: says what waits, and does what came while the icon
        /// was busy.
        fn show_notices(&self) {
            self.say_waiting();
            self.catch_up();
        }

        /// Asks Windows to tell the window when the person comes back: the session's changes, and
        /// the display's power state. Either may be refused (no session service, say): the player
        /// then only hears less.
        fn start_presence(&self) {
            if self.presence_asked.get().is_some() {
                return;
            }
            let session = unsafe { WTSRegisterSessionNotification(self.hwnd, NOTIFY_FOR_THIS_SESSION) }.is_ok();
            let display = unsafe { RegisterPowerSettingNotification(HANDLE(self.hwnd.0), &GUID_CONSOLE_DISPLAY_STATE, DEVICE_NOTIFY_WINDOW_HANDLE) }.ok();
            self.presence_asked.set(Some((session, display)));
        }

        /// Takes back what [`State::start_presence`] asked of Windows, before the window goes.
        fn stop_presence(&self) {
            let Some((session, display)) = self.presence_asked.take() else { return };
            if let Some(display) = display {
                unsafe {
                    let _ = UnregisterPowerSettingNotification(display);
                }
            }
            if session {
                unsafe {
                    let _ = WTSUnRegisterSessionNotification(self.hwnd);
                }
            }
        }

        /// Tells the loop the person is back, when `said` means that (see [`Presence`]).
        fn heard(&self, said: Said) {
            if self.presence.borrow_mut().back(said) {
                self.notifier.send(Update::PersonBack);
            }
        }

        /// Tells the loop whether the icon shows, when that is not what it last heard.
        fn tell(&self, shown: bool) {
            // With SMTC off, a pass forwarded nothing while no icon showed (see
            // [`MediaKeys::update`]): as the icon comes up the next pass tells the window what is
            // heard, changed or not. Set before the flag the passes look at.
            if shown && !self.shared.tray_up.load(Ordering::Acquire) && self.shared.overlay_off.load(Ordering::Acquire) {
                self.shared.resync.store(true, Ordering::Release);
            }
            self.shared.tray_up.store(shown, Ordering::Release);
            if self.told.replace(shown) != shown {
                self.notifier.send(Update::TrayShown(shown));
            }
        }

        /// What the shell says happened to the icon (version 4: the event is the low word of
        /// `lParam`, and `wParam` is where it happened).
        fn on_tray(&self, wparam: WPARAM, lparam: LPARAM) {
            let Some(click) = tray::click((lparam.0 as u32) & 0xFFFF) else { return };
            if self.menu_open.get() || !self.clicks.borrow_mut().accept(click, Instant::now()) {
                return;
            }
            match click {
                Click::Open => self.notifier.send(Update::Tray(tray::TrayAction::Open)),
                Click::Menu => self.show_menu(wparam, false),
            }
        }

        /// Shows the icon's menu where the icon is, and tells the loop what was chosen. The menu
        /// runs a message loop of its own, so nothing is borrowed while it does.
        ///
        /// The shell may hand this thread a click while a call that changes the icon waits for
        /// Explorer (see [`Later`]), with the icon in use. The menu's loop would then run other
        /// handlers inside that call, so the click is posted back to the window instead
        /// (`deferred` says it was), and the menu opens as soon as the icon is free.
        fn show_menu(&self, wparam: WPARAM, deferred: bool) {
            if self.menu_open.get() {
                return;
            }
            let Ok(icon) = self.icon.try_borrow() else {
                if !deferred {
                    // SAFETY: a plain post to our own window.
                    unsafe {
                        let _ = PostMessageW(Some(self.hwnd), WM_TRAY_MENU, wparam, LPARAM(0));
                    }
                }
                return;
            };
            let at = icon.anchor(wparam.0);
            drop(icon);
            self.menu_open.set(true);
            let chosen = self.shell.choose(self.hwnd, self.playing.get(), at);
            self.menu_open.set(false);
            self.clicks.borrow_mut().menu_closed(Instant::now());
            if let Some(action) = chosen {
                self.notifier.send(Update::Tray(action));
            }
        }
    }

    impl Drop for State {
        fn drop(&mut self) {
            // As a player goes the icon must be taken away: the shell does not notice that a
            // process ended until the pointer passes over its icon.
            self.icon.get_mut().delete();
            self.shared.tray_up.store(false, Ordering::Release);
            // `smtc` drops after this: the overlay is left, and its handler removed.
        }
    }

    /// Explorer's side of the icon: the test's, or the real one.
    fn shell_of(shared: &Shared) -> Arc<dyn Shell> {
        shared.shell.clone().unwrap_or_else(tray::explorer)
    }

    /// What a `WM_POWERBROADCAST` says of the person: a resume they made or came to, or the
    /// display's new state. None for everything else.
    fn power_said(wparam: WPARAM, lparam: LPARAM) -> Option<Said> {
        match wparam.0 as u32 {
            PBT_APMRESUMESUSPEND => Some(Said::Resumed),
            PBT_POWERSETTINGCHANGE if lparam.0 != 0 => {
                let setting = lparam.0 as *const POWERBROADCAST_SETTING;
                // SAFETY: for this event `lParam` is a POWERBROADCAST_SETTING that lives for the call,
                // with `DataLength` bytes of data from `Data`; four are read only when it has four.
                unsafe {
                    if (*setting).PowerSetting != GUID_CONSOLE_DISPLAY_STATE || (*setting).DataLength < 4 {
                        return None;
                    }
                    let data = std::ptr::addr_of!((*setting).Data) as *const u32;
                    Some(Said::Display(data.read_unaligned()))
                }
            }
            _ => None,
        }
    }

    /// Whether Windows' "a setting changed" message says the colours did: its `lParam` names the
    /// area, as a string ("ImmersiveColorSet" is the light or dark choice).
    fn names_colours(lparam: LPARAM) -> bool {
        const NAME: &str = "ImmersiveColorSet";
        if lparam.0 == 0 {
            return false;
        }
        let at = lparam.0 as *const u16;
        // SAFETY: for this message `lParam` is NULL or a string that ends with a NUL and lives
        // for the call; at most one unit past the name is read.
        let name: Vec<u16> = (0..=NAME.len()).map(|i| unsafe { *at.add(i) }).take_while(|&unit| unit != 0).collect();
        name == NAME.encode_utf16().collect::<Vec<_>>()
    }

    /// The window procedure. Everything is on the thread's own state; messages that come before
    /// it is set (the window's creation) and those it does not handle go to the system.
    unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let state = STATE.try_with(|slot| slot.borrow().clone()).ok().flatten();
        if let Some(state) = state {
            // A panic must not unwind into Windows: it ends the message instead.
            let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| state.message(msg, wparam, lparam)));
            if let Ok(Some(result)) = handled {
                return result;
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// The thread's message loop. Blocks until a message comes: a change to show, the icon, WM_QUIT,
    /// or system traffic. GetMessageW returns 0 for WM_QUIT and -1 on failure; both end it. Every
    /// message, ours too, goes to the window procedure: a message loop of its own (the icon's menu
    /// runs one) dispatches them the same way.
    fn pump() {
        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    /// The SMTC buttons prestissimo answers to.
    pub(super) fn media_key(button: SystemMediaTransportControlsButton) -> Option<MediaKey> {
        Some(match button {
            SystemMediaTransportControlsButton::Play => MediaKey::Play,
            SystemMediaTransportControlsButton::Pause => MediaKey::Pause,
            SystemMediaTransportControlsButton::Stop => MediaKey::Stop,
            SystemMediaTransportControlsButton::Next => MediaKey::Next,
            SystemMediaTransportControlsButton::Previous => MediaKey::Previous,
            _ => return None,
        })
    }

    /// SMTC time: 100 ns units. NaN and negatives count as 0.
    pub(super) fn span(seconds: f64) -> TimeSpan {
        TimeSpan { Duration: (seconds.max(0.0) * 10_000_000.0) as i64 }
    }

    fn timeline(position: f64, duration: f64) -> windows::core::Result<SystemMediaTransportControlsTimelineProperties> {
        let t = SystemMediaTransportControlsTimelineProperties::new()?;
        t.SetStartTime(span(0.0))?;
        t.SetEndTime(span(duration))?;
        t.SetPosition(span(if duration > 0.0 { position.min(duration) } else { position }))?;
        Ok(t)
    }

    struct Overlay {
        controls: SystemMediaTransportControls,
        token: i64,
        /// What the overlay shows now; None for nothing.
        on_screen: Option<Shown>,
    }

    impl Overlay {
        fn new(hwnd: HWND, notifier: Notifier) -> windows::core::Result<Overlay> {
            let interop = windows::core::factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
            let controls: SystemMediaTransportControls = unsafe { interop.GetForWindow(hwnd) }?;
            controls.SetIsPlayEnabled(true)?;
            controls.SetIsPauseEnabled(true)?;
            controls.SetIsStopEnabled(true)?;
            controls.SetIsNextEnabled(true)?;
            controls.SetIsPreviousEnabled(true)?;
            let handler = TypedEventHandler::<SystemMediaTransportControls, SystemMediaTransportControlsButtonPressedEventArgs>::new(
                move |_, args| {
                    if let Some(key) = args.as_ref().and_then(|a| a.Button().ok()).and_then(media_key) {
                        notifier.send(Update::MediaKey(key));
                    }
                    Ok(())
                },
            );
            let token = controls.ButtonPressed(&handler)?;
            let mut overlay = Overlay { controls, token, on_screen: None };
            overlay.show(None)?;
            overlay.controls.SetIsEnabled(true)?;
            Ok(overlay)
        }

        /// Shows a song (title, artist, album, status, timeline), or nothing: status Stopped and
        /// an empty display.
        fn show(&mut self, shown: Option<&Shown>) -> windows::core::Result<()> {
            // Forgotten until this succeeds: after a failure part way through, the next call
            // sets everything again, the display included.
            let before = self.on_screen.take();
            let c = &self.controls;
            let Some(s) = shown else {
                c.SetPlaybackStatus(MediaPlaybackStatus::Stopped)?;
                let d = c.DisplayUpdater()?;
                d.ClearAll()?;
                d.Update()?;
                c.UpdateTimelineProperties(&timeline(0.0, 0.0)?)?;
                return Ok(());
            };
            let same_song = before.as_ref().is_some_and(|o| o.title == s.title && o.artist == s.artist && o.album == s.album);
            if !same_song {
                let d = c.DisplayUpdater()?;
                d.SetType(MediaPlaybackType::Music)?;
                let m = d.MusicProperties()?;
                m.SetTitle(&HSTRING::from(s.title.as_str()))?;
                m.SetArtist(&HSTRING::from(s.artist.as_str()))?;
                m.SetAlbumTitle(&HSTRING::from(s.album.as_str()))?;
                d.Update()?;
            }
            // The position before the status: the overlay moves it along from the moment the
            // status says playing.
            c.UpdateTimelineProperties(&timeline(s.position, s.duration)?)?;
            c.SetPlaybackStatus(match s.status {
                Status::Playing => MediaPlaybackStatus::Playing,
                Status::Paused => MediaPlaybackStatus::Paused,
                Status::Stopped => MediaPlaybackStatus::Stopped,
            })?;
            self.on_screen = Some(s.clone());
            Ok(())
        }
    }

    impl Drop for Overlay {
        fn drop(&mut self) {
            let _ = self.controls.RemoveButtonPressed(self.token);
            let _ = self.controls.SetPlaybackStatus(MediaPlaybackStatus::Closed);
            let _ = self.controls.SetIsEnabled(false);
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::{Report, Shared, Shown};
    use crate::inbox::Notifier;
    use std::sync::mpsc::{Receiver, Sender};
    use std::sync::Arc;
    use std::thread::JoinHandle;

    pub(super) const WM_QUIT: u32 = 0x0012;
    pub(super) const WM_SHOW: u32 = 0x8001;
    pub(super) const WM_TRAY_ADD: u32 = 0x8002;
    pub(super) const WM_TRAY_NOTICE: u32 = 0x8003;

    pub(super) fn post(_window: isize, _msg: u32) -> bool {
        false
    }

    pub(super) fn spawn(
        _notifier: Notifier,
        _rx: Receiver<Option<Shown>>,
        _shared: Arc<Shared>,
        _done: Sender<()>,
        _report: Report,
    ) -> anyhow::Result<JoinHandle<()>> {
        anyhow::bail!("media keys need Windows")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(i: usize) -> SongInfo {
        SongInfo {
            catalog_id: Some(format!("c{i}")),
            name: format!("Song {i}"),
            artist: format!("Artist {}", i % 7),
            album: format!("Album {}", i / 10),
            duration_ms: 240_000,
            rating: None,
        }
    }

    fn np(song: &SongInfo, state: &str, position: f64) -> NowPlaying {
        NowPlaying { song: song.clone(), state: state.into(), position, duration: 240.0, volume_percent: 50 }
    }

    fn secs(t0: Instant, s: f64) -> Instant {
        t0 + Duration::from_secs_f64(s)
    }

    /// The session unlocked or connected to, a resume the person made, and the display coming on
    /// from off or dimmed each say the person is back; nothing else does. The display's first word
    /// (its state as the window registers) says nothing, and neither does staying on.
    #[test]
    fn the_person_is_back_on_an_unlock_a_connect_a_resume_or_the_display_coming_on() {
        let mut p = Presence::default();
        for code in [WTS_CONSOLE_CONNECT, WTS_REMOTE_CONNECT, WTS_SESSION_UNLOCK] {
            assert!(p.back(Said::Session(code)), "session code {code}");
        }
        // Disconnects, a logon, a logoff, a lock, the remote control codes.
        for code in [2, 4, 5, 6, 7, 9, 10, 11] {
            assert!(!p.back(Said::Session(code)), "session code {code}");
        }
        assert!(p.back(Said::Resumed));
        assert!(!p.back(Said::Display(DISPLAY_ON)), "the state as the window registers");
        assert!(!p.back(Said::Display(DISPLAY_ON)), "still on");
        assert!(!p.back(Said::Display(0)), "off");
        assert!(p.back(Said::Display(DISPLAY_ON)), "on again");
        assert!(!p.back(Said::Display(2)), "dimmed");
        assert!(p.back(Said::Display(DISPLAY_ON)), "on from dimmed");
        let mut first_off = Presence::default();
        assert!(!first_off.back(Said::Display(0)));
        assert!(first_off.back(Said::Display(DISPLAY_ON)), "the PC started with the display off, and it came on");
    }

    #[test]
    fn dedup_forwards_each_real_change_once() {
        let (a, b) = (song(1), song(2));
        let t0 = Instant::now();
        let mut d = Dedup::default();
        assert_eq!(d.check(None, t0), None, "the overlay starts empty");
        let first = d.check(Some(&np(&a, "loading", 0.0)), t0).expect("a new song");
        assert_eq!(first.as_ref().map(|s| (s.title.as_str(), s.status)), Some(("Song 1", Status::Playing)));
        assert_eq!(d.check(Some(&np(&a, "loading", 0.0)), secs(t0, 3.0)), None, "a long load is not a jump");
        assert!(d.check(Some(&np(&a, "playing", 0.0)), secs(t0, 3.0)).is_some(), "loading to playing");
        // The progress bar at 4 Hz, the volume, a report a second late: all things the overlay has.
        for i in 1..=40 {
            let mut n = np(&a, "playing", i as f64 * 0.25);
            n.volume_percent = (i * 2) as u8;
            assert_eq!(d.check(Some(&n), secs(t0, 3.0 + i as f64 * 0.25)), None, "tick {i}");
        }
        assert_eq!(d.check(Some(&np(&a, "playing", 9.0)), secs(t0, 13.0)), None, "a second behind is no jump");
        // Seeks, forward and back (the arrow keys move 5 s).
        let seek = d.check(Some(&np(&a, "playing", 40.0)), secs(t0, 13.0)).expect("a seek forward");
        assert_eq!(seek.map(|s| s.position), Some(40.0));
        assert!(d.check(Some(&np(&a, "playing", 35.25)), secs(t0, 13.25)).is_some(), "a seek back");
        // Paused for an hour: the position stays, and so does the overlay.
        let paused = d.check(Some(&np(&a, "paused", 36.0)), secs(t0, 14.0)).expect("paused");
        assert_eq!(paused.map(|s| s.status), Some(Status::Paused));
        assert_eq!(d.check(Some(&np(&a, "paused", 36.0)), secs(t0, 3614.0)), None);
        assert!(d.check(Some(&np(&a, "playing", 36.0)), secs(t0, 3614.0)).is_some(), "resumed");
        // The engine's duration replaces the catalogue's: a fraction of a second is the same.
        let mut n = np(&a, "playing", 36.5);
        n.duration = 240.4;
        assert_eq!(d.check(Some(&n), secs(t0, 3614.5)), None);
        n.duration = 200.0;
        assert!(d.check(Some(&n), secs(t0, 3614.5)).is_some(), "a different duration");
        // The next song, then nothing.
        assert!(d.check(Some(&np(&b, "loading", 0.0)), secs(t0, 3615.0)).is_some());
        assert_eq!(d.check(None, secs(t0, 3616.0)), Some(None), "cleared once");
        assert_eq!(d.check(None, secs(t0, 3617.0)), None);
        assert!(d.check(Some(&np(&b, "stopped", 0.0)), secs(t0, 3618.0)).is_some(), "a stopped song shows");
    }

    #[test]
    fn dedup_after_a_resync_forwards_the_next_state_once_even_unchanged() {
        let a = song(1);
        let t0 = Instant::now();
        let mut d = Dedup::default();
        assert!(d.check(Some(&np(&a, "playing", 5.0)), t0).is_some());
        assert_eq!(d.check(Some(&np(&a, "playing", 6.0)), secs(t0, 1.0)), None);
        // The overlay failed to take it: where the song is now goes again, once.
        d.resync();
        let again = d.check(Some(&np(&a, "playing", 7.0)), secs(t0, 2.0)).expect("forwarded again");
        assert_eq!(again.map(|s| (s.status, s.position)), Some((Status::Playing, 7.0)));
        assert_eq!(d.check(Some(&np(&a, "playing", 7.25)), secs(t0, 2.25)), None, "then dedup as before");
        // Nothing playing: a failed clear is sent again too.
        assert_eq!(d.check(None, secs(t0, 3.0)), Some(None));
        assert_eq!(d.check(None, secs(t0, 3.0)), None);
        d.resync();
        assert_eq!(d.check(None, secs(t0, 4.0)), Some(None), "the clear goes again");
        assert_eq!(d.check(None, secs(t0, 5.0)), None);
        // A resync then a real change: one forward, not two.
        d.resync();
        assert!(d.check(Some(&np(&a, "paused", 7.0)), secs(t0, 6.0)).is_some());
        assert_eq!(d.check(Some(&np(&a, "paused", 7.0)), secs(t0, 7.0)), None);
    }

    #[test]
    fn shown_maps_states_and_falls_back_to_the_catalogue_duration() {
        assert_eq!(Status::of("playing"), Status::Playing);
        assert_eq!(Status::of("loading"), Status::Playing);
        assert_eq!(Status::of("paused"), Status::Paused);
        assert_eq!(Status::of("stopped"), Status::Stopped);
        assert_eq!(Status::of("anything else"), Status::Stopped);
        let mut n = np(&song(3), "paused", f64::NAN);
        n.duration = 0.0;
        let s = Shown::of(&n);
        assert_eq!((s.title.as_str(), s.artist.as_str(), s.album.as_str()), ("Song 3", "Artist 3", "Album 0"));
        assert_eq!((s.status, s.position, s.duration), (Status::Paused, 0.0, 240.0));
    }

    #[test]
    fn a_50000_update_storm_forwards_once_per_real_change_and_stays_cheap() {
        // Largest plausible input: about 3.5 hours of playback at the 4 Hz tick, with a real
        // change every 1,000 updates (next song, seek, pause, resume), a report almost a second
        // off now and then, and the volume moving all the time.
        let songs: Vec<SongInfo> = (0..60).map(song).collect();
        let t0 = Instant::now();
        let mut d = Dedup::default();
        let (mut forwards, mut changes) = (0u32, 0u32);
        let (mut current, mut state, mut pos) = (0usize, "playing", 0.0f64);
        let started = Instant::now();
        for k in 0..50_000u64 {
            let at = t0 + Duration::from_millis(250 * k);
            let mut real = k == 0;
            if k > 0 && k % 1000 == 0 {
                real = true;
                match (k / 1000) % 4 {
                    0 => (current, pos) = (current + 1, 0.0),
                    1 => pos += 30.0,
                    2 => state = "paused",
                    _ => state = "playing",
                }
            } else if k > 0 && state == "playing" {
                pos += 0.25;
            }
            let late = if k % 7 == 3 { -0.9 } else { 0.0 };
            let now = NowPlaying {
                song: songs[current].clone(),
                state: state.into(),
                position: pos + late,
                duration: 3600.0,
                volume_percent: (k % 101) as u8,
            };
            forwards += d.check(Some(&now), at).is_some() as u32;
            changes += real as u32;
        }
        let took = started.elapsed();
        assert_eq!(changes, 50);
        assert_eq!(forwards, changes, "exactly one forward per real change");
        assert!(took < Duration::from_millis(250), "50,000 updates took {took:?}");
    }

    fn detached() -> (MediaKeys, Receiver<Option<Shown>>) {
        MediaKeys::detached()
    }

    /// [`MediaKeys`] whose thread is `body` (given the sender that marks its end) and that has
    /// no window, like a thread whose window is gone: dropping them waits for the thread.
    fn with_thread(body: impl FnOnce(Sender<()>) + Send + 'static) -> MediaKeys {
        let (tx, _) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let thread = std::thread::spawn(move || body(done_tx));
        MediaKeys { dedup: Mutex::default(), tx, shared: Arc::new(Shared::default()), thread: Some(thread), done: Mutex::new(done) }
    }

    #[test]
    fn dropping_waits_for_the_thread_at_most_stop_wait() {
        // A thread that ends at once (as the real one does on WM_QUIT) is joined at once.
        let ended = Arc::new(AtomicBool::new(false));
        let keys = {
            let ended = ended.clone();
            with_thread(move |_done| ended.store(true, Ordering::Release))
        };
        let t = Instant::now();
        drop(keys);
        let quick = t.elapsed();
        assert!(ended.load(Ordering::Acquire), "joined: the thread has finished");
        assert!(quick < Duration::from_millis(250), "drop took {quick:?}");
        // A thread stuck in a Windows call: dropping gives up after STOP_WAIT and leaves it.
        let (release, stuck) = mpsc::channel::<()>();
        let keys = with_thread(move |_done| {
            let _ = stuck.recv();
        });
        let t = Instant::now();
        drop(keys);
        let waited = t.elapsed();
        let _ = release.send(()); // lets the detached thread end
        assert!(waited >= STOP_WAIT && waited < STOP_WAIT + Duration::from_millis(250), "drop took {waited:?}");
    }

    #[test]
    fn lazy_media_keys_start_with_the_first_song_and_report_a_failed_start_once() {
        let starts = Arc::new(AtomicU64::new(0));
        let (keys, rx) = detached();
        let mut lazy = {
            let starts = starts.clone();
            LazyMediaKeys::new(move || {
                starts.fetch_add(1, Ordering::Relaxed);
                Ok(keys)
            })
        };
        // Largest plausible idle stretch: 50,000 loop passes with nothing in the player.
        let t = Instant::now();
        for _ in 0..50_000 {
            assert!(lazy.update(None).is_none());
        }
        let idle = t.elapsed();
        assert_eq!(starts.load(Ordering::Relaxed), 0, "nothing playing: no media session");
        assert!(lazy.running().is_none());
        assert!(idle < Duration::from_millis(50), "50,000 idle passes took {idle:?}");
        let now = np(&song(1), "loading", 0.0);
        assert!(lazy.update(Some(&now)).is_none());
        assert_eq!(starts.load(Ordering::Relaxed), 1, "started by the first song");
        assert!(lazy.running().is_some());
        assert_eq!(rx.try_iter().map(|s| s.map(|s| s.title)).collect::<Vec<_>>(), [Some("Song 1".to_string())], "and shown in the same call");
        lazy.update(Some(&now));
        lazy.update(None);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [None], "then every change, as MediaKeys::update");
        assert_eq!(starts.load(Ordering::Relaxed), 1);

        let mut failing = LazyMediaKeys::new(|| Err(anyhow::anyhow!("no window today")));
        assert!(failing.update(None).is_none(), "not tried while nothing plays");
        let err = failing.update(Some(&now)).expect("the first song tries, and says why it failed");
        assert!(format!("{err:#}").contains("no window today"), "{err:#}");
        assert!(failing.update(Some(&now)).is_none(), "reported once, not retried");
        assert!(failing.running().is_none());
    }

    #[test]
    fn a_song_given_while_the_keys_are_starting_is_forwarded_at_once_and_never_waited_for() {
        let (keys, rx) = detached();
        let (starter, ready) = mpsc::channel();
        let mut lazy = LazyMediaKeys { state: Lazy::Starting { keys, ready } };
        let now = np(&song(1), "playing", 0.0);
        // The starter says nothing until the end of the test: no pass may wait for it, however
        // early the first song comes (a hand-over has one on the first pass).
        let t = Instant::now();
        assert!(lazy.update(Some(&now)).is_none());
        let first = t.elapsed();
        assert!(first < Duration::from_millis(250), "the first song waited {first:?}");
        assert_eq!(rx.try_iter().map(|s| s.map(|s| s.title)).collect::<Vec<_>>(), [Some("Song 1".to_string())], "it waits in the channel for the window");
        assert!(lazy.running().is_none(), "still starting");
        lazy.update(Some(&now));
        assert_eq!(rx.try_iter().count(), 0, "and is not forwarded twice");
        // The thread says it is up: the next pass takes the keys over, with nothing sent again.
        starter.send(Ok(std::thread::spawn(|| {}))).unwrap();
        assert!(lazy.update(Some(&now)).is_none());
        assert!(lazy.running().is_some(), "the keys are up");
        assert_eq!(rx.try_iter().count(), 0, "nothing was lost or doubled by the change over");
        lazy.update(None);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [None], "from then on every change, as before");

        // A start that failed leaves the keys off, and a pass says nothing (the thread logged it).
        let (keys, _rx) = detached();
        let (starter, ready) = mpsc::channel();
        let mut failing = LazyMediaKeys { state: Lazy::Starting { keys, ready } };
        starter.send(Err(anyhow::anyhow!("no window today"))).unwrap();
        assert!(failing.update(Some(&now)).is_none());
        assert!(failing.running().is_none());
        assert!(failing.update(Some(&now)).is_none(), "not tried again");
    }

    #[test]
    fn update_on_every_loop_pass_forwards_only_changes_and_stays_cheap() {
        let (keys, rx) = detached();
        let songs: Vec<SongInfo> = (0..6).map(song).collect();
        keys.update(None);
        assert!(rx.try_recv().is_err(), "nothing playing at startup is what the overlay shows");
        // Largest plausible input: 50,000 loop passes (redraws, keys, ticks) over a paused song
        // that changes five times, as `App::now_playing` builds it each pass.
        let t = Instant::now();
        for k in 0..50_000usize {
            let now = np(&songs[k / 10_000], "paused", 12.0);
            keys.update(Some(&now));
        }
        keys.update(None);
        let took = t.elapsed();
        let got: Vec<Option<Shown>> = rx.try_iter().collect();
        assert_eq!(got.len(), 6, "five songs, then nothing");
        assert_eq!(got[4].as_ref().map(|s| s.title.as_str()), Some("Song 4"));
        assert_eq!(got[5], None);
        assert!(!keys.shared.pending.load(Ordering::Acquire), "no window to wake: the next change retries");
        assert!(took < Duration::from_millis(250), "50,000 updates took {took:?}");
        drop(keys); // no thread: returns at once
    }

    #[test]
    fn with_smtc_off_changes_still_go_on_for_an_icon_that_shows_and_for_nothing_else() {
        let (keys, rx) = detached();
        let now = np(&song(1), "playing", 0.0);
        // SMTC failed to come up and no icon shows a tooltip: there is nothing to show a change on.
        keys.shared.overlay_off.store(true, Ordering::Release);
        keys.update(Some(&now));
        keys.update(None);
        assert_eq!(rx.try_iter().count(), 0);
        // The icon shows: its tooltip follows what is heard, SMTC or not.
        keys.shared.tray_up.store(true, Ordering::Release);
        keys.update(Some(&now));
        assert_eq!(rx.try_iter().map(|s| s.map(|s| s.title)).collect::<Vec<_>>(), [Some("Song 1".to_string())]);
        // The icon is gone: nothing again.
        keys.shared.tray_up.store(false, Ordering::Release);
        keys.update(None);
        assert_eq!(rx.try_iter().count(), 0);
    }

    #[test]
    fn a_change_the_overlay_failed_to_take_is_forwarded_again_once() {
        let (keys, rx) = detached();
        let now = np(&song(1), "paused", 12.0);
        keys.update(Some(&now));
        keys.update(Some(&now));
        assert_eq!(rx.try_iter().count(), 1);
        // The window thread failed to show it: the same state goes again, once.
        keys.shared.resync.store(true, Ordering::Release);
        keys.update(Some(&now));
        keys.update(Some(&now));
        let again: Vec<Option<Shown>> = rx.try_iter().collect();
        assert_eq!(again.len(), 1, "{again:?}");
        assert_eq!(again[0].as_ref().map(|s| (s.title.as_str(), s.status, s.position)), Some(("Song 1", Status::Paused, 12.0)));
        assert!(!keys.shared.resync.load(Ordering::Acquire), "the flag was taken");
        // A clear the overlay failed to take goes again too.
        keys.update(None);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec![None]);
        keys.shared.resync.store(true, Ordering::Release);
        keys.update(None);
        keys.update(None);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec![None], "the clear goes again, once");
        // With no window to wake, a forward never asks for a resync: nothing could show it.
        keys.update(Some(&now));
        assert!(!keys.shared.resync.load(Ordering::Acquire));
        assert_eq!(rx.try_iter().count(), 1);
    }

    /// The real thread and its (hidden) window, with SMTC failing to come up before anything
    /// registers with it: no media session, nothing shown.
    #[cfg(windows)]
    fn smtc_fails() -> Shared {
        Shared { fail_overlay: Some("SMTC is not there today".into()), ..Shared::default() }
    }

    /// [`LazyMediaKeys::logging`], as `prestissimo --headless` starts them: the failure goes to its log
    /// (here a channel standing for headless.log), and nothing to the status line nobody reads.
    #[cfg(windows)]
    #[test]
    fn smtc_failing_after_start_reaches_the_headless_log_once() {
        let (n, inbox) = crate::inbox::inbox();
        let (log, logged) = mpsc::channel::<String>();
        let log = move |line: &str| {
            let _ = log.send(line.to_string());
        };
        let mut lazy = LazyMediaKeys::logging_in(n, log, smtc_fails);
        let t = Instant::now();
        assert!(lazy.update(Some(&np(&song(1), "paused", 0.0))).is_none(), "the first song is given at once: nothing waits for the window");
        let started = t.elapsed();
        let line = logged.recv_timeout(Duration::from_secs(5)).expect("the SMTC failure reaches the log");
        assert_eq!(line, "media keys are off: SMTC did not come up: SMTC is not there today");
        // The window came up, so start itself succeeded: a later pass takes the keys over.
        let deadline = Instant::now() + Duration::from_secs(5);
        while lazy.running().is_none() && Instant::now() < deadline {
            assert!(lazy.update(Some(&np(&song(1), "paused", 0.0))).is_none());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(lazy.running().is_some());
        // Largest plausible run after that: 50,000 loop passes, every one a change, each costing
        // next to nothing with the thread gone, and none reported again.
        let t = Instant::now();
        for k in 0..50_000usize {
            lazy.update(Some(&np(&song(k / 2), if k % 2 == 0 { "playing" } else { "paused" }, 0.0)));
        }
        let passes = t.elapsed();
        let t = Instant::now();
        drop(lazy);
        let dropped = t.elapsed();
        assert_eq!(logged.try_iter().collect::<Vec<_>>(), Vec::<String>::new(), "reported once");
        assert!(inbox.try_recv().is_none(), "nothing for a status line nobody reads");
        eprintln!("start {started:?}, 50,000 passes {passes:?}, drop {dropped:?}");
        assert!(started < Duration::from_millis(250), "start took {started:?}");
        assert!(passes < Duration::from_millis(250), "50,000 passes took {passes:?}");
        assert!(dropped < Duration::from_millis(250), "drop took {dropped:?}");
    }

    /// A report that says it as a message for the status line ([`status_report`]).
    #[cfg(windows)]
    #[test]
    fn smtc_failing_after_start_shows_on_the_status_line_through_start() {
        let (n, inbox) = crate::inbox::inbox();
        let keys = start_in(n.clone(), status_report(n), smtc_fails()).expect("the window came up");
        // SMTC comes up with the first song. The thread goes on after it failed (the icon lives
        // on it), so what is waited for is the report: dropping then waits for the thread to end,
        // which it does only after it has said why.
        keys.update(Some(&np(&song(1), "paused", 0.0)));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !keys.shared.overlay_off.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(keys);
        let updates: Vec<String> = std::iter::from_fn(|| inbox.try_recv())
            .map(|u| match u {
                crate::inbox::Update::Status(s) => s,
                other => format!("not a status: {other:?}"),
            })
            .collect();
        assert_eq!(updates, ["Media keys are unavailable: SMTC is not there today"]);
    }

    /// The message window starts with the player, and SMTC does not: with no song there is no
    /// media session, so nothing could take the play/pause key from another app.
    #[cfg(windows)]
    #[test]
    fn the_window_starts_with_no_song_and_smtc_waits_for_the_first_one() {
        let (n, inbox) = crate::inbox::inbox();
        let (log, logged) = mpsc::channel::<String>();
        let log = move |line: &str| {
            let _ = log.send(line.to_string());
        };
        let mut lazy = LazyMediaKeys::logging_in(n, log, smtc_fails);
        // Passes with nothing playing, the loop's first ones: the keys come up on their thread
        // without anything waiting for them, and SMTC (which here would fail loudly) is not tried.
        let t = Instant::now();
        for _ in 0..1_000 {
            assert!(lazy.update(None).is_none());
        }
        let passes = t.elapsed();
        let deadline = Instant::now() + Duration::from_secs(5);
        while lazy.running().is_none() && Instant::now() < deadline {
            assert!(lazy.update(None).is_none());
            std::thread::sleep(Duration::from_millis(5));
        }
        let keys = lazy.running().expect("the window came up with no song");
        assert!(lock(&keys.shared.window).is_some());
        assert!(!keys.shared.overlay_off.load(Ordering::Acquire), "SMTC was not tried");
        assert!(logged.recv_timeout(Duration::from_millis(100)).is_err(), "and nothing was said about it");
        assert!(passes < Duration::from_millis(250), "1,000 idle passes took {passes:?}");
        drop(lazy);
        assert!(inbox.try_recv().is_none());
        assert!(logged.try_recv().is_err());
    }

    #[cfg(windows)]
    #[test]
    fn smtc_buttons_map_to_media_keys_and_time_to_100_ns_units() {
        use crate::inbox::MediaKey;
        use windows::Media::SystemMediaTransportControlsButton as B;
        assert_eq!(platform::media_key(B::Play), Some(MediaKey::Play));
        assert_eq!(platform::media_key(B::Pause), Some(MediaKey::Pause));
        assert_eq!(platform::media_key(B::Stop), Some(MediaKey::Stop));
        assert_eq!(platform::media_key(B::Next), Some(MediaKey::Next));
        assert_eq!(platform::media_key(B::Previous), Some(MediaKey::Previous));
        for b in [B::Record, B::FastForward, B::Rewind, B::ChannelUp, B::ChannelDown] {
            assert_eq!(platform::media_key(b), None, "{b:?}");
        }
        assert_eq!(platform::span(1.5).Duration, 15_000_000);
        assert_eq!(platform::span(-3.0).Duration, 0);
        assert_eq!(platform::span(f64::NAN).Duration, 0);
    }

    /// Registers this test process with the Windows media overlay for a moment, in paused and
    /// stopped states only (a session that says it plays could take the media keys from another
    /// app meanwhile). It never presses a media key and never shows a window.
    #[cfg(windows)]
    #[test]
    #[ignore = "registers this process with the Windows media overlay for a moment"]
    fn smoke_start_update_and_drop_with_the_window_hidden() {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, IsWindowVisible, GWL_EXSTYLE, WS_EX_TOOLWINDOW};
        let (n, inbox) = crate::inbox::inbox();
        let t = Instant::now();
        let keys = start_in(n.clone(), status_report(n), Shared::default()).expect("media keys start");
        let started = t.elapsed();
        let window = (*lock(&keys.shared.window)).expect("the window exists once start returns");
        let hwnd = HWND(window as *mut core::ffi::c_void);

        // One change at a time, each waited for (bounded): `applied` counts only changes SMTC
        // took without an error, so reaching n proves every path so far ran on real SMTC.
        let applied = |n: u64| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while keys.shared.applied.load(Ordering::Relaxed) < n && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            keys.shared.applied.load(Ordering::Relaxed)
        };
        let (a, b) = (song(1), song(2));
        keys.update(Some(&np(&a, "paused", 10.0)));
        assert_eq!(applied(1), 1, "song a, paused: display, timeline and status, once SMTC is up");
        let ready = t.elapsed();
        keys.update(Some(&np(&a, "paused", 60.0)));
        assert_eq!(applied(2), 2, "a seek: the timeline only");
        keys.update(Some(&np(&b, "stopped", 0.0)));
        assert_eq!(applied(3), 3, "song b, stopped");
        keys.update(None);
        assert_eq!(applied(4), 4, "nothing playing: Stopped, an empty display and timeline");
        assert!(!keys.shared.resync.load(Ordering::Acquire), "no change failed");
        assert!(lock(&keys.shared.window).is_some(), "SMTC came up: the thread still runs");
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool(), "never shown");
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        assert_ne!(ex & WS_EX_TOOLWINDOW.0, 0, "no taskbar or Alt+Tab entry");

        let t = Instant::now();
        drop(keys);
        let stopped = t.elapsed();
        let updates: Vec<String> = std::iter::from_fn(|| inbox.try_recv()).map(|u| format!("{u:?}")).collect();
        assert!(updates.is_empty(), "no status (SMTC came up) and no media key: {updates:?}");
        eprintln!("start {started:?}, SMTC up and first change shown {ready:?}, drop {stopped:?}");
        assert!(started < Duration::from_millis(250), "start took {started:?}");
        assert!(stopped < Duration::from_secs(1), "drop took {stopped:?}");
    }
}
