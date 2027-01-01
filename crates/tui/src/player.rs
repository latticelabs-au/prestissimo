//! The player's one loop. `prestissimo --headless` is the player: it plays, serves remote control
//! and runs the plugins whether or not a window is open, and it draws only while a window is
//! attached ([`crate::screen::WindowLink`]). A window is a view of it.
//!
//! The loop sleeps until something happens: the engine, the inbox (remote control, background
//! results, a plugin's traffic, and what the window sends: its keys and its size), or a timer that
//! is due. There are only four timers, and each is set only while it is needed: the progress tick
//! at 4 Hz while a song plays (the tick also notices an engine that dropped the song and keeps the
//! reported position current), the write of the saved state a second after it last changed
//! ([`SAVE_DELAY`]), the same wait for Apple Music's queue to be handed to the thread that keeps it
//! in its file ([`Keeper`]), and the idle exit. Idle, with the icon by the clock showing, there is
//! no timer at all and the loop never wakes.
//!
//! Each pass takes what is waiting, in this order: the engine's events, the inbox, the work
//! deferred to once per batch of input ([`App::prepare`]: the live search), the media overlay and
//! the plugins that watch what plays. Everything queued is handled before the next draw, so a
//! paste or a fast typist costs one search and one frame, not one per key. The pass then draws, but
//! only while a window is attached; with none, the dirty flag is only reset. A window that attaches,
//! or resizes, or fell behind (its frames were dropped, see [`crate::screen`]) is drawn whole:
//! the loop clears the screen and draws everything.
//!
//! Closing the window stops nothing: the window going is one more update ([`App::window_gone`]),
//! and the player plays on, unless Settings says closing the window quits Prestissimo. Nothing
//! the window had is dropped with it; a window that opens next finds the same pages, search
//! results and plugins as they were.
//!
//! The first pass is the first frame. What comes after it ([`Parts::after_first_pass`]) is the
//! plugins loading, and what a player of another build handed over, so that neither is on the
//! first frame's path. A window that started this player attaches as soon as it hears the pipe is
//! served ([`App::expect_window`]), which may be before the loop's first pass or just after it. The
//! loop answers its `Attach` in a pass, the connection's thread attaches the window a moment after,
//! and the frame is drawn at the pass that hears of it. So what comes after the first frame waits
//! for a window that is on its way ([`App::attach_pending`]), for at most [`ATTACH_WAIT`] (a window
//! that vanished on the way holds nothing back for long).
//!
//! The loop exits when the app quits, and (with no icon by the clock to quit it from) after
//! [`IDLE_EXIT`] with no window, nothing playing and no request. What plugins send never holds off
//! the idle exit ([`Inbox::take_activity`]): a plugin that publishes without end would otherwise
//! keep it running for good. The plugins hear Quit as it exits.
//!
//! A player of another build that starts takes over from this one (see
//! [`crate::control::start_player`]): the player answers with what it plays, goes quiet, and its
//! loop ends. It exits once the answer has reached the asker, its plugins quitting meanwhile. Once
//! its loop has ended, it takes no more requests: each is told at once that the player is shutting
//! down, so a player that asks to take over then waits for the pipe to free.
//!
//! [`Inbox::take_activity`]: crate::inbox::Inbox::take_activity

use crate::app::{App, PlayState};
use crate::catalog::Catalog;
use crate::engine::{EngineLink, Waker};
use crate::media_keys::LazyMediaKeys;
use crate::queue_file;
use crate::screen::WindowLink;
use crate::{state, ui, SAVE_DELAY, TICK};
use anyhow::Result;
use prestissimo_protocol::window::Bye;
use ratatui::backend::Backend;
use ratatui::Terminal;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A player with no icon by the clock exits after this long with no window, nothing playing and no
/// request: nobody could see it, or quit it.
pub const IDLE_EXIT: Duration = Duration::from_secs(15 * 60);

/// How long a player that is going waits for its goodbye to reach the window (a window that has
/// stopped reading is not waited for longer).
const GOODBYE_WAIT: Duration = Duration::from_millis(500);

/// How long what comes after the first frame ([`Parts::after_first_pass`]) waits for a window that
/// is on its way: one that started the player, or whose `Attach` the loop answered, and that has not
/// attached yet. It attaches within a moment of the pipe being served; only a window that vanished
/// on the way never does.
pub const ATTACH_WAIT: Duration = Duration::from_secs(1);

/// Why the loop ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// The app quit: `q`, Ctrl+C answered yes, the icon's Quit, or the window closing with
    /// Settings' "Keep playing when the window closes" off.
    Quit,
    /// No icon showed, and no window was open, nothing played and nobody asked for anything for
    /// the idle limit.
    Idle,
    /// A player of another build took over from this one (see [`App::handed_over`]).
    HandedOver,
}

/// What the loop is given besides the app and the terminal.
pub struct Parts<C, E> {
    /// What a window attaches to. The loop draws only while one is attached, and says goodbye
    /// through it as the player goes.
    pub link: WindowLink,
    /// Where the saved state (the volume, the view, Settings' choices) is written: once it stops
    /// changing, and as the player goes.
    pub state_path: Option<PathBuf>,
    /// Where Apple Music's queue is kept ([`crate::queue_file`]): written as it changes, off the
    /// loop's thread, and once more as the player goes. None keeps nothing (the demo, tests).
    pub queue_path: Option<PathBuf>,
    /// The media keys and the Windows media overlay, started with the first song (see
    /// [`LazyMediaKeys`]). They are dropped as the player goes.
    pub media_keys: Option<LazyMediaKeys>,
    /// Runs once, right after the loop's first frame: the first pass in which a window is drawn
    /// for, or the first pass when none is coming (a window the loop answered attaches a moment
    /// later, and is waited for, see [`ATTACH_WAIT`]). The plugins load here, and what a player of
    /// another build handed over is taken on.
    pub after_first_pass: Option<Box<dyn FnOnce(&mut App<C, E>)>>,
    /// Runs once, the moment the loop ends (the app quit, idled out or handed over), before the
    /// plugins quit and the engine shuts down: the claude.ai relay is told to stop here, and must
    /// not wait for it.
    pub on_loop_end: Option<Box<dyn FnOnce()>>,
}

/// What the loop did, for tests: frames drawn, wake-ups, progress ticks, state file writes, and
/// why it ended.
#[derive(Clone, Copy, Debug)]
struct LoopStats {
    frames: u64,
    wakes: u64,
    ticks: u64,
    saves: u64,
    exit: Exit,
}

/// Keeps Apple Music's queue in its file for the loop: it notes each pass whether the queue changed,
/// and once it has stopped changing for [`SAVE_DELAY`] hands a snapshot of it to the thread that
/// writes ([`queue_file::Writer`]). The loop pays for the stamp's two integers each pass and, a
/// second after a change, a pointer; nothing runs while the queue stays as it was.
struct Keeper {
    writer: Option<queue_file::Writer>,
    /// The stamp as of the last pass.
    seen: crate::app::QueueStamp,
    /// When the changes seen are handed over: a second after the last one.
    due: Option<Instant>,
}

impl Keeper {
    fn new(path: Option<PathBuf>) -> Keeper {
        Keeper { writer: path.map(|path| queue_file::Writer::new(path, state::log_headless)), seen: (0, 0), due: None }
    }

    /// Notes whether the queue changed: every change pushes the hand-over back.
    fn note<C: Catalog, E: EngineLink>(&mut self, app: &App<C, E>, now: Instant) {
        if self.writer.is_none() {
            return;
        }
        let stamp = app.queue_stamp();
        if stamp != self.seen {
            self.seen = stamp;
            self.due = app.queue_unkept().then(|| now + SAVE_DELAY);
        }
    }

    /// Hands over the queue if its time has come.
    fn hand_over_if_due<C: Catalog, E: EngineLink>(&mut self, app: &mut App<C, E>, now: Instant) {
        if self.due.is_some_and(|due| now >= due) {
            self.last(app);
        }
    }

    /// Whether there is a file to keep the queue in.
    fn keeps(&self) -> bool {
        self.writer.is_some()
    }

    /// Hands over the queue as it is now, unless it is as it was when last handed over. A player
    /// that handed over to another hands over its last state too, whole (the station, the shuffle
    /// order, repeat and the Autoplay songs a hand-over does not carry): the player that took over
    /// leaves the file as it is until its own queue changes ([`App::take_handed_over`]).
    fn last<C: Catalog, E: EngineLink>(&mut self, app: &mut App<C, E>) {
        self.due = None;
        let Some(writer) = self.writer.as_mut() else { return };
        if let Some(snapshot) = app.take_queue_snapshot() {
            writer.save(snapshot);
        }
    }

    /// Waits for what was handed over to be on disk.
    fn finish(self) {
        if let Some(writer) = self.writer {
            writer.finish();
        }
    }
}

/// How the loop is woken: by engine events, inbox updates and the window link, each through the
/// same waker (one wake message per burst). What the inbox brings, but for a plugin's own
/// traffic, holds off the idle exit (see [`crate::inbox::Inbox::take_activity`]).
struct Wiring {
    rx: Receiver<()>,
    pending: Arc<AtomicBool>,
    engine_wakes: bool,
}

fn wire<C: Catalog, E: EngineLink>(app: &mut App<C, E>, link: &WindowLink) -> Wiring {
    let (tx, rx) = mpsc::channel::<()>();
    let pending = Arc::new(AtomicBool::new(false));
    let waker: Waker = {
        let pending = pending.clone();
        Arc::new(move || {
            if !pending.swap(true, Ordering::AcqRel) {
                let _ = tx.send(());
            }
        })
    };
    if let Some(inbox) = app.inbox_ref() {
        inbox.set_waker(waker.clone());
    }
    link.set_waker(waker.clone());
    let engine_wakes = app.engine_mut().set_waker(waker);
    Wiring { rx, pending, engine_wakes }
}

/// Runs the player until the app quits or it has idled for [`IDLE_EXIT`], drawing on `terminal`
/// while a window is attached to `parts.link`. The terminal is the player's own, a ratatui
/// terminal on a [`crate::screen::WindowBackend`] over that link (a test's on a `TestBackend`).
/// Remote control reaches it through the app's inbox: set one with [`App::set_inbox`] and serve
/// the matching notifier with [`crate::control::start_player`].
///
/// As it goes, what goes with the loop is told ([`Parts::on_loop_end`]: the claude.ai relay), the
/// window attached is told ([`Bye::Quit`], or [`Bye::Replaced`] when a player of
/// another build took over), the state is written (unless the
/// player handed over: the player that took over keeps it), the terminal drops (a backend that
/// owns a console gives it back then, at once), the app drops (its engine shuts down and each
/// plugin hears Quit and gets its limit to finish) and the goodbye is let reach the window.
pub fn run<C: Catalog, E: EngineLink, B: Backend>(app: App<C, E>, terminal: Terminal<B>, parts: Parts<C, E>) -> Result<Exit>
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    run_for(app, terminal, parts, IDLE_EXIT)
}

/// [`run`], exiting idle after `idle_exit`.
fn run_for<C: Catalog, E: EngineLink, B: Backend>(mut app: App<C, E>, mut terminal: Terminal<B>, mut parts: Parts<C, E>, idle_exit: Duration) -> Result<Exit>
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    let wiring = wire(&mut app, &parts.link);
    let mut keeper = Keeper::new(parts.queue_path.take());
    let result = pass_loop(&mut app, &mut terminal, &wiring, &mut parts, idle_exit, &mut keeper).map(|stats| stats.exit);
    // What goes with the loop is told now (the claude.ai relay), not after the plugins have quit
    // and the engine has exited: the player that takes over starts its own.
    if let Some(end) = parts.on_loop_end.take() {
        end();
    }
    // The icon by the clock goes as the loop ends, not after the plugins have quit and the engine
    // has exited (which can take a few seconds): a player that quit shows no icon to click.
    drop(parts.media_keys.take());
    if let Some(due) = app.hand_over_due() {
        // It handed over to another player: its answer reaches the asker whole before the player
        // goes, at most until its limit. Its plugins quit meanwhile.
        loop {
            wiring.pending.store(false, Ordering::Release);
            if app.hand_over_sent() {
                break;
            }
            let now = Instant::now();
            if now >= due {
                break;
            }
            let _ = wiring.rx.recv_timeout(due - now);
        }
    }
    // It takes no more requests: one that comes while its plugins quit is told at once that it
    // is shutting down, so a player asking then waits for the pipe to free.
    app.close_inbox();
    // The player that took over keeps what is kept too: one that handed over saves nothing.
    if let (Some(path), false) = (parts.state_path.as_deref(), app.handed_over()) {
        let _ = state::save(path, &app.saved());
    }
    // The queue's last state is handed to the thread that writes it now, which writes while the
    // engine and the plugins shut down, and is waited for at the very end. A player that handed over
    // did so as its loop ended: this finds nothing more to write.
    keeper.last(&mut app);
    // Dropping the app drops the engine link, which shuts the engine down, and lets each plugin
    // finish within its limit. The goodbye is written meanwhile; this makes sure it is out.
    drop(terminal);
    drop(app);
    parts.link.wait_written(GOODBYE_WAIT);
    keeper.finish();
    result
}

fn pass_loop<B, C, E>(app: &mut App<C, E>, terminal: &mut Terminal<B>, w: &Wiring, parts: &mut Parts<C, E>, idle_exit: Duration, keeper: &mut Keeper) -> Result<LoopStats>
where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
    C: Catalog,
    E: EngineLink,
{
    let link = parts.link.clone();
    let state_path = parts.state_path.clone();
    // A hand-over says whether this player keeps the queue in a file ([`Keeper::last`] writes it).
    app.set_keeps_queue_file(keeper.keeps());
    let mut stats = LoopStats { frames: 0, wakes: 0, ticks: 0, saves: 0, exit: Exit::Quit };
    // What the state file holds, the state as last seen, and when to write it.
    let mut on_disk = app.saved();
    let mut seen = on_disk;
    let mut save_due: Option<Instant> = None;
    let mut next_tick: Option<Instant> = None;
    let mut idle_since: Option<Instant> = None;
    // Until when what comes after the first frame waits for a window that was answered.
    let mut attach_due: Option<Instant> = None;
    // Whether a window had the screen at the last pass: one that has it now and had not is
    // drawn whole, however its attaching came to the loop.
    let mut was_attached = false;
    loop {
        w.pending.store(false, Ordering::Release);
        app.poll_engine();
        app.poll_inbox();
        app.prepare();
        // After everything that can change what plays, so a change reaches the overlay in the
        // pass that made it (the loop may sleep for good after this pass).
        if let Some(keys) = parts.media_keys.as_mut() {
            if let Some(e) = keys.update(app.overlay_playing().as_ref()) {
                app.set_status(format!("Media keys are off: {e:#}"));
            }
        }
        // And to the plugins that watch what plays (an AI client's songs too).
        app.publish_playing();

        // A window that attached, resized or fell behind needs the whole screen: the terminal is
        // cleared, so that ratatui draws every cell, at the size the window has.
        let redraw = link.take_redraw();
        let attached = link.attached();
        if attached && (redraw || !was_attached) {
            terminal.clear()?;
            let (columns, rows) = link.size();
            app.resize(columns, rows);
        }
        was_attached = attached;
        // With no window nothing is drawn: the dirty flag is only reset. A window that attaches
        // is drawn whole.
        if app.take_dirty() && attached {
            terminal.draw(|f| ui::render(f, app))?;
            stats.frames += 1;
        }
        if app.should_quit() {
            // The window is told, and ends on it. It is told too when another player took over:
            // this one is going, and the window (of this build) cannot pair with the new one.
            let handed = app.handed_over();
            if handed {
                // The queue's last state goes to the thread that writes it now, as the answer goes
                // to the player that took over: the write runs while this player's plugins quit and
                // is waited for before the process ends, which that player waits for before it starts
                // (see [`crate::control::start_player`]).
                keeper.last(app);
            }
            link.bye(if handed { Bye::Replaced } else { Bye::Quit });
            stats.exit = if handed { Exit::HandedOver } else { Exit::Quit };
            return Ok(stats);
        }
        // A window that started this player, or that this pass answered, attaches a moment later,
        // and its frame is the first: until it has (or `ATTACH_WAIT` is up), the plugins wait.
        let waiting_for = (parts.after_first_pass.is_some() && app.attach_pending()).then(|| *attach_due.get_or_insert_with(|| Instant::now() + ATTACH_WAIT));
        let window_due = waiting_for.filter(|due| Instant::now() < *due);
        if window_due.is_none() {
            if let Some(first) = parts.after_first_pass.take() {
                // The first frame is out: now the plugins load, and what was handed over plays on.
                first(app);
                continue;
            }
        }
        if app.has_deferred() {
            // The frame is on screen; finish the rest of the work, then draw again.
            app.run_deferred();
            continue;
        }
        let now_saved = app.saved();
        if now_saved != seen {
            // Every change pushes the write back: it happens once the changes have stopped.
            seen = now_saved;
            save_due = (state_path.is_some() && seen != on_disk).then(|| Instant::now() + SAVE_DELAY);
        }

        let now = Instant::now();
        keeper.note(app, now);
        keeper.hand_over_if_due(app, now);
        // A window open, a plugin playing (through the player service, or its own audio), the
        // icon by the clock showing and the claude.ai relay running all count: nobody then needs
        // the player to exit.
        let busy = matches!(app.player().state, PlayState::Playing | PlayState::Loading) || app.plugin_heard() || attached || app.icon_shown() || app.relay_runs();
        let activity = app.inbox_ref().is_some_and(|inbox| inbox.take_activity());
        if busy || activity {
            idle_since = None;
        }
        if !busy && idle_since.is_none() {
            idle_since = Some(now);
        }
        let idle_due = idle_since.map(|t| t + idle_exit);
        if idle_due.is_some_and(|due| now >= due) {
            stats.exit = Exit::Idle;
            if let (Some(path), true) = (state_path.as_deref(), seen != on_disk) {
                let _ = state::save(path, &seen);
                stats.saves += 1;
            }
            return Ok(stats);
        }

        // Sleep until the engine or the inbox wakes us; while playing, at most until the next
        // tick; with a change to save, until it is due; with the Ctrl+C question open, until it
        // closes; and, with no icon, at most until the idle exit. A link that cannot wake us is
        // polled at the tick rate while its engine is up. Idle and saved, there is no timer at
        // all.
        let ticking = app.wants_tick() || (!w.engine_wakes && app.engine_alive());
        let tick_due = if ticking { Some(*next_tick.get_or_insert(now + TICK)) } else { None };
        if !ticking {
            next_tick = None;
        }
        let quit_due = app.quit_prompt_due();
        let first = match tick_due.into_iter().chain(save_due).chain(keeper.due).chain(idle_due).chain(quit_due).chain(window_due).min() {
            None => match w.rx.recv() {
                Ok(()) => true,
                Err(_) => return Ok(stats),
            },
            Some(due) => match w.rx.recv_timeout(due.saturating_duration_since(now)) {
                Ok(()) => true,
                Err(RecvTimeoutError::Timeout) => false,
                Err(RecvTimeoutError::Disconnected) => return Ok(stats),
            },
        };
        if first {
            stats.wakes += 1;
            while w.rx.try_recv().is_ok() {}
        } else {
            let now = Instant::now();
            app.expire_quit_prompt(now);
            if let Some(due) = tick_due.filter(|&due| now >= due) {
                next_tick = Some((due + TICK).max(now + TICK / 2));
                app.on_tick(now);
                stats.ticks += 1;
            }
            if save_due.is_some_and(|due| now >= due) {
                save_due = None;
                if let Some(path) = state_path.as_deref() {
                    let _ = state::save(path, &seen);
                    stats.saves += 1;
                }
                on_disk = seen;
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::FakeCatalog;
    use crate::control::serve_player_on;
    use crate::engine::RecordingEngine;
    use crate::inbox::{inbox, Notifier, Update};
    use crate::media_keys;
    use crate::pages::{BrowseRequest, HOME};
    use crate::plugins_dll::{start_window_plugins, PluginPlaces};
    use crate::screen::WindowBackend;
    use crate::state::Saved;
    use crate::{budget_lock, View};
    use crossterm::event::{KeyCode as TermKey, KeyEvent, KeyModifiers};
    use prestissimo_apple::browse::{Item, Page, Shelf};
    use prestissimo_apple::Song;
    use prestissimo_protocol::control::{ControlRequest, ControlResponse, SongInfo};
    use prestissimo_protocol::window::{read_output, Key, KeyCode, KeyKind, WindowInput, WindowOutput};
    use prestissimo_protocol::{Command, Event};
    use ratatui::backend::{ClearType, TestBackend, WindowSize};
    use ratatui::buffer::Cell;
    use ratatui::layout::{Position, Size};
    use std::cell::RefCell;
    use std::io::{BufRead, BufReader, Write};
    use std::rc::Rc;
    use std::sync::atomic::AtomicU64;

    type TestApp = App<FakeCatalog, RecordingEngine>;

    /// An idle limit no test comes to: the loop ends by what the test does.
    const NEVER: Duration = Duration::from_secs(3600);

    fn songs(n: usize) -> Vec<Song> {
        (0..n).map(|i| Song { catalog_id: Some(format!("c{i}")), name: format!("Song {i:03}"), duration_ms: 200_000, ..Default::default() }).collect()
    }

    fn info(i: usize) -> SongInfo {
        SongInfo { catalog_id: Some(format!("c{i}")), name: format!("Song {i:03}"), duration_ms: 200_000, ..Default::default() }
    }

    /// An app with ten songs and an inbox, as a player has it, and the notifier that feeds it.
    fn app_with_inbox(count: usize) -> (TestApp, Notifier) {
        app_saved(count, Saved::default())
    }

    fn app_saved(count: usize, saved: Saved) -> (TestApp, Notifier) {
        let mut app = App::new(FakeCatalog::new(songs(count)), RecordingEngine::default(), saved);
        let (n, inbox) = inbox();
        app.set_inbox(inbox);
        (app, n)
    }

    /// An app on the demo library of `count` songs, 200 by 60, as the window it is drawn for.
    fn demo_app(count: usize, saved: Saved) -> (TestApp, Notifier) {
        let mut app = App::new(FakeCatalog::demo(count), RecordingEngine::default(), saved);
        app.resize(200, 60);
        let (n, inbox) = inbox();
        app.set_inbox(inbox);
        (app, n)
    }

    fn terminal(width: u16, height: u16) -> Terminal<TestBackend> {
        Terminal::new(TestBackend::new(width, height)).unwrap()
    }

    fn parts<C, E>(link: &WindowLink) -> Parts<C, E> {
        Parts { link: link.clone(), state_path: None, queue_path: None, media_keys: None, after_first_pass: None, on_loop_end: None }
    }

    /// The loop as `run` runs it, without its end: what the app is left in can be looked at.
    fn drive<C: Catalog, E: EngineLink, B: Backend>(app: &mut App<C, E>, terminal: &mut Terminal<B>, mut parts: Parts<C, E>, idle: Duration) -> LoopStats
    where
        B::Error: std::error::Error + Send + Sync + 'static,
    {
        let w = wire(app, &parts.link);
        let mut keeper = Keeper::new(parts.queue_path.take());
        let stats = pass_loop(app, terminal, &w, &mut parts, idle, &mut keeper).unwrap();
        // As `run_for` ends it: the queue's last state is handed over, and waited for.
        keeper.last(app);
        keeper.finish();
        stats
    }

    fn key_input(code: KeyCode, modifiers: u8, pasted: bool) -> Update {
        Update::WindowInput(WindowInput::Key(Key { code, modifiers, kind: KeyKind::Press, pasted }))
    }

    /// A key typed in the window, as the pipe's connection hands it to the loop.
    fn press(n: &Notifier, code: KeyCode) {
        n.send(key_input(code, 0, false));
    }

    fn ctrl_c(n: &Notifier) {
        n.send(key_input(KeyCode::Char('c'), KeyModifiers::CONTROL.bits(), false));
    }

    /// Quit from the icon by the clock. A key press, `q` too, takes the status line before it acts
    /// ([`App::handle_key`]), so a test that looks at what the status line said ends the loop this
    /// way: nothing touches the status line on the way out.
    fn quit_from_icon(n: &Notifier) {
        n.send(Update::Tray(crate::tray::TrayAction::Quit));
    }

    /// Sends a request the way the pipe server does and waits for the answer.
    fn ask(n: &Notifier, request: ControlRequest) -> ControlResponse {
        let (reply, answer) = mpsc::channel();
        n.send(Update::Control { request, reply });
        answer.recv_timeout(Duration::from_secs(3)).expect("the loop answers")
    }

    /// [`RecordingEngine`] behind a link that, like `ProcessEngine`, can wake the loop: the loop
    /// then has no reason to poll it, and must tick only while a song plays.
    #[derive(Default)]
    struct WakingEngine {
        inner: RecordingEngine,
        waker: Option<Waker>,
    }

    impl EngineLink for WakingEngine {
        fn send(&mut self, cmd: Command) -> Result<()> {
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

    /// A backend that counts the frames drawn on it (on a `TestBackend` unless it wraps another),
    /// for a client that looks from another thread.
    struct Counting<B = TestBackend> {
        inner: B,
        frames: Arc<AtomicU64>,
    }

    impl Counting {
        fn terminal(width: u16, height: u16, frames: &Arc<AtomicU64>) -> Terminal<Counting> {
            Terminal::new(Counting { inner: TestBackend::new(width, height), frames: Arc::clone(frames) }).unwrap()
        }
    }

    impl<B: Backend> Backend for Counting<B> {
        type Error = B::Error;

        fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            self.inner.draw(content)
        }
        fn hide_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.hide_cursor()
        }
        fn show_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.show_cursor()
        }
        fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
            self.inner.get_cursor_position()
        }
        fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
            self.inner.set_cursor_position(position)
        }
        fn clear(&mut self) -> Result<(), Self::Error> {
            self.inner.clear()
        }
        fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
            self.inner.clear_region(clear_type)
        }
        fn size(&self) -> Result<Size, Self::Error> {
            self.inner.size()
        }
        fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
            self.inner.window_size()
        }
        fn flush(&mut self) -> Result<(), Self::Error> {
            self.frames.fetch_add(1, Ordering::Relaxed);
            self.inner.flush()
        }
    }

    /// What a window attached through the pipe does to the player, in the order the connection's
    /// thread does it: the link has the window, then the loop is told.
    fn attach(link: &WindowLink, n: &Notifier, out: impl Write + Send + 'static, (width, height): (u16, u16), open: Option<&str>) -> u64 {
        let id = link.attach(Box::new(out), width, height);
        n.send(Update::WindowAttached { open: open.map(str::to_owned), session: None });
        id
    }

    /// The window's connection ending: the loop is told when the link says it was the one attached.
    fn detach(link: &WindowLink, n: &Notifier, id: u64) {
        assert!(link.detach(id), "the window had the screen");
        n.send(Update::WindowGone);
    }

    /// The next frame the window would read, within a few seconds (a window that is sent nothing
    /// fails the test and does not hang it).
    fn read_frame(reader: &mut std::io::PipeReader) -> Vec<u8> {
        match read_within(reader) {
            Ok(WindowOutput::Frame(bytes)) => bytes,
            other => panic!("a frame was expected: {other:?}"),
        }
    }

    fn read_within(reader: &mut std::io::PipeReader) -> std::io::Result<WindowOutput> {
        let mut reader = reader.try_clone().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read_output(&mut reader));
        });
        rx.recv_timeout(Duration::from_secs(5)).expect("the window was sent nothing within 5 s")
    }

    /// The rows (counted from 1) the cursor was moved to in a frame.
    fn rows_drawn(frame: &[u8]) -> Vec<u16> {
        let mut rows = Vec::new();
        let mut at = 0;
        while let Some(i) = frame[at..].windows(2).position(|w| w == b"\x1b[") {
            let start = at + i + 2;
            let end = frame[start..].iter().position(|b| !(b.is_ascii_digit() || *b == b';')).map_or(frame.len(), |e| start + e);
            if frame.get(end) == Some(&b'H') {
                if let Some(row) = std::str::from_utf8(&frame[start..end]).ok().and_then(|p| p.split(';').next()).and_then(|r| r.parse().ok()) {
                    rows.push(row);
                }
            }
            at = start;
        }
        rows
    }

    // ---- the loop's own rules, as the window's loop had them ----

    #[test]
    fn a_burst_of_keys_costs_one_search_and_one_frame_and_idle_costs_nothing() {
        let (mut app, n) = demo_app(50_000, Saved::default());
        let link = WindowLink::attached_for_tests(200, 60);
        let mut term = terminal(200, 60);
        // Largest plausible burst: a 200-character paste typed as keys, already queued.
        let text: String = "midnight river golden heart electric blue ".repeat(5).chars().take(200).collect();
        press(&n, KeyCode::Char('/')); // into the search box (the app starts on the lists)
        for c in text.chars() {
            press(&n, KeyCode::Char(c));
        }
        let quitter = std::thread::spawn(move || {
            // Idle for a while: the loop must sleep, not tick or redraw.
            std::thread::sleep(Duration::from_millis(400));
            press(&n, KeyCode::Esc);
            press(&n, KeyCode::Char('q'));
        });
        let t = Instant::now();
        let stats = drive(&mut app, &mut term, parts(&link), NEVER);
        let took = t.elapsed();
        quitter.join().unwrap();
        assert_eq!(app.search_query(), text);
        assert_eq!(app.engine().sent.last(), Some(&Command::Shutdown));
        assert_eq!(stats.ticks, 0, "no timer while nothing plays: {stats:?}");
        assert!(stats.frames <= 4, "first frame, the burst, the quit: {stats:?}");
        assert!(stats.wakes <= 3, "{stats:?}");
        // 400 ms of idling plus the work itself.
        assert!(took < Duration::from_millis(400 + 250), "the loop took {took:?}");
    }

    /// The Ctrl+C question closes by itself when its two seconds are up: the loop wakes once at
    /// that moment (it has no timer otherwise), and the status line is clear again.
    #[test]
    fn the_ctrl_c_question_is_taken_off_the_screen_when_its_window_closes() {
        // Closing the window quits, here, so the loop ends with nothing typed that would clear the
        // status line itself.
        let (mut app, n) = demo_app(10, Saved { keep_playing: false, ..Saved::default() });
        let link = WindowLink::attached_for_tests(200, 60);
        let mut term = terminal(200, 60);
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            ctrl_c(&n);
            std::thread::sleep(crate::app::QUIT_CONFIRM + Duration::from_millis(500));
            n.send(Update::WindowGone);
        });
        let t = Instant::now();
        let stats = drive(&mut app, &mut term, parts(&link), NEVER);
        closer.join().unwrap();
        assert!(t.elapsed() >= crate::app::QUIT_CONFIRM, "it was open its whole window");
        assert_eq!(app.status(), None, "cleared by the wake at its deadline");
        assert_eq!(stats.ticks, 0, "and no timer ran: {stats:?}");
        assert!(stats.frames >= 3, "drawn first, with the question, then without it: {stats:?}");
    }

    /// A Tab that came inside a paste is a space in the search box, never a way out of it. (Which
    /// Tab did is the window's to say: the console tells it, and the key carries it.)
    #[test]
    fn a_pasted_tab_in_the_search_box_is_a_space_so_a_pasted_row_stays_text() {
        // A spreadsheet row pasted into the box, as the Windows console delivers it: its Tab is
        // a space, and the letters after it ('1', Space, 'r', 's', 'q') stay text.
        let (mut app, n) = demo_app(100, Saved::default());
        // No window is attached: its keys are handled all the same, and nothing is drawn.
        let link = WindowLink::new();
        let mut term = terminal(200, 60);
        press(&n, KeyCode::Char('/'));
        for c in "song".chars() {
            press(&n, KeyCode::Char(c));
        }
        n.send(key_input(KeyCode::Tab, 0, true));
        for c in "01 rsq".chars() {
            press(&n, KeyCode::Char(c));
        }
        let view = app.view();
        let (repeat, shuffle) = (app.queue().repeat(), app.queue().shuffle());
        let stats = drive(&mut app, &mut term, parts(&link), Duration::from_millis(100));
        assert_eq!(stats.exit, Exit::Idle);
        assert_eq!(app.search_query(), "song 01 rsq");
        assert!(app.search_focused(), "still in the box");
        assert!(!app.should_quit(), "q stayed text");
        assert_eq!(app.view(), view);
        assert_eq!((app.queue().repeat(), app.queue().shuffle()), (repeat, shuffle), "r and s stayed text");
        assert!(app.engine().sent.iter().all(|c| !matches!(c, Command::Play { .. } | Command::Pause | Command::Resume)), "Space stayed text");

        // A Tab typed alone leaves the box for the results, as Esc does.
        press(&n, KeyCode::Tab);
        drive(&mut app, &mut term, parts(&link), Duration::from_millis(100));
        assert!(!app.search_focused());
        assert_eq!(app.search_query(), "song 01 rsq");
    }

    #[test]
    fn enter_typed_ahead_with_the_query_plays_a_result_of_that_query() {
        let found = (0..100).map(|i| Song { catalog_id: Some(format!("c{i}")), name: format!("Song {i:03}"), ..Default::default() }).collect();
        let mut app = App::new(FakeCatalog::new(found), RecordingEngine::default(), Saved::default());
        app.resize(200, 60);
        let (n, inbox) = inbox();
        app.set_inbox(inbox);
        let link = WindowLink::attached_for_tests(200, 60);
        let mut term = terminal(200, 60);
        // The box shows the results of an earlier query, "song 04": Song 004 is selected.
        for c in "/song 04".chars() {
            app.handle_key(KeyEvent::new(TermKey::Char(c), KeyModifiers::NONE));
        }
        app.prepare();
        assert_eq!(app.search_results()[0].name, "Song 004");
        // One batch, as a paste or a fast typist delivers it: finish the query, Enter, leave, quit.
        for code in [KeyCode::Char('2'), KeyCode::Enter, KeyCode::Esc, KeyCode::Char('q')] {
            press(&n, code);
        }
        let stats = drive(&mut app, &mut term, parts(&link), NEVER);
        let plays: Vec<_> = app.engine().sent.iter().filter(|c| matches!(c, Command::Play { .. })).collect();
        assert_eq!(plays, [&Command::Play { catalog_id: "c42".into(), position: None }], "{stats:?}");
    }

    #[test]
    fn holding_a_volume_key_writes_the_state_file_once_after_the_keys_stop() {
        let dir = std::env::temp_dir().join(format!("prestissimo-save-test-{}", std::process::id()));
        let path = dir.join("state.json");
        let _ = std::fs::remove_dir_all(&dir);
        let (mut app, n) = demo_app(1000, Saved { volume: 0.5, view: View::Songs, ..Saved::default() });
        let link = WindowLink::attached_for_tests(200, 60);
        let mut term = terminal(200, 60);
        let presser = std::thread::spawn(move || {
            // Key repeat: ten presses 40 ms apart, each its own batch, then the keys stop.
            for _ in 0..10 {
                press(&n, KeyCode::Char('+'));
                std::thread::sleep(Duration::from_millis(40));
            }
            std::thread::sleep(SAVE_DELAY + Duration::from_millis(300));
            press(&n, KeyCode::Char('q'));
        });
        let t = Instant::now();
        let stats = drive(&mut app, &mut term, Parts { state_path: Some(path.clone()), ..parts(&link) }, NEVER);
        let took = t.elapsed();
        presser.join().unwrap();
        let on_disk = state::load(&path);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(stats.saves, 1, "one write once the keys stopped, not one per key: {stats:?}");
        assert_eq!(on_disk, Saved { volume: 1.0, view: View::Songs, ..Saved::default() });
        assert_eq!(stats.ticks, 0, "{stats:?}");
        assert!(stats.wakes <= 11, "one wake per key, none for timers: {stats:?}");
        assert!(took < Duration::from_millis(400 + 1000 + 300 + 300), "the loop took {took:?}");
    }

    #[test]
    fn while_playing_the_loop_ticks_at_4_hz() {
        let (mut app, n) = demo_app(100, Saved::default());
        let link = WindowLink::attached_for_tests(200, 60);
        let mut term = terminal(200, 60);
        let press_term = |app: &mut TestApp, code| app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        press_term(&mut app, TermKey::Esc);
        press_term(&mut app, TermKey::Char('5'));
        let i = app.catalog().all_songs().iter().position(|s| s.catalog_id.is_some()).unwrap();
        for _ in 0..i {
            press_term(&mut app, TermKey::Char('j'));
        }
        press_term(&mut app, TermKey::Enter);
        let id = app.queue().current().unwrap().catalog_id.clone().unwrap();
        app.engine_mut().events.push_back(Event::Playing { catalog_id: id, position: 0.0, duration: 200.0, first_audio_ms: None });
        let quitter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1100));
            press(&n, KeyCode::Char('q'));
        });
        let stats = drive(&mut app, &mut term, parts(&link), NEVER);
        quitter.join().unwrap();
        assert!((3..=5).contains(&stats.ticks), "about four ticks a second: {stats:?}");
        assert!(stats.frames > stats.ticks, "each tick moves the bar: {stats:?}");
    }

    /// Quits the loop when dropped (the search box must not have the focus, or `q` is typed
    /// into it), so a client that fails an assertion still ends the loop.
    struct QuitOnDrop(Notifier);

    impl Drop for QuitOnDrop {
        fn drop(&mut self) {
            if std::thread::panicking() {
                // Whatever has the focus now: leave the search box first.
                press(&self.0, KeyCode::Esc);
            }
            press(&self.0, KeyCode::Char('q'));
        }
    }

    /// Remote control (prestissimo-mcp) drives the loop through the inbox: an idle spell, then
    /// Play, Next and Pause, each answered before the next, then another idle spell and the end.
    /// With a window attached the end is `q`; with none it is the idle exit. Nothing else wakes
    /// the loop: the engine link can wake it, and a loading or paused song does not tick. With
    /// media keys, the client also checks after each answer that the overlay got the change before
    /// the loop slept again, and that it got nothing while idle. Returns the loop's stats, the
    /// starts of the media keys and what reached the overlay.
    fn media_session(windowed: bool, with_keys: bool) -> (LoopStats, u64, Vec<Option<media_keys::Shown>>) {
        let mut app = App::new(FakeCatalog::new(songs(10)), WakingEngine::default(), Saved::default());
        app.resize(200, 60);
        // Out of the search box (focused at start), so that `q` quits.
        app.handle_key(KeyEvent::new(TermKey::Esc, KeyModifiers::NONE));
        let (n, inbox) = inbox();
        app.set_inbox(inbox);
        let link = if windowed { WindowLink::attached_for_tests(200, 60) } else { WindowLink::new() };
        let mut term = terminal(200, 60);
        let starts = Arc::new(AtomicU64::new(0));
        let (keys, forwards) = media_keys::MediaKeys::detached();
        let lazy = {
            let starts = starts.clone();
            media_keys::LazyMediaKeys::new(move || {
                starts.fetch_add(1, Ordering::Relaxed);
                Ok(keys)
            })
        };
        /// Ends the loop if the client fails an assertion: with a window by quitting, with none by
        /// pausing the player (a loading song never idles out, and the loop would wait for good).
        struct EndIfPanicking(Notifier, bool);
        impl Drop for EndIfPanicking {
            fn drop(&mut self) {
                if self.1 {
                    QuitOnDrop(self.0.clone());
                } else if std::thread::panicking() {
                    let (reply, _) = mpsc::channel();
                    self.0.send(Update::Control { request: ControlRequest::Pause, reply });
                }
            }
        }
        let client = {
            let starts = starts.clone();
            std::thread::spawn(move || {
                let _end = EndIfPanicking(n.clone(), windowed);
                let mut shown = Vec::new();
                std::thread::sleep(Duration::from_millis(200));
                assert_eq!(starts.load(Ordering::Relaxed), 0, "nothing in the player: no media session");
                let play = ControlRequest::Play { songs: (0..10).map(info).collect(), start: 0 };
                for request in [play, ControlRequest::Next, ControlRequest::Pause] {
                    assert_eq!(ask(&n, request), ControlResponse::Ok);
                    if with_keys {
                        // Nothing wakes the loop again before this: a forward left for a later
                        // pass would not come in time (with a window there is none before the
                        // quit, with none the idle exit is well after).
                        shown.push(forwards.recv_timeout(Duration::from_millis(300)).expect("forwarded by the pass that made the change"));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                if windowed {
                    std::thread::sleep(Duration::from_millis(300));
                }
                (shown, forwards)
            })
        };
        let idle_exit = if windowed { NEVER } else { Duration::from_millis(700) };
        let t = Instant::now();
        let stats = drive(&mut app, &mut term, Parts { media_keys: with_keys.then_some(lazy), ..parts(&link) }, idle_exit);
        let took = t.elapsed();
        let (mut shown, forwards) = client.join().expect("the client's checks passed");
        // Whatever reached the overlay after the last change: the idle spell and the end.
        shown.extend(forwards.try_iter());
        if windowed {
            // 200 + 3 x 50 + 300 ms of waiting, plus the work itself.
            assert!(took < Duration::from_millis(650 + 350), "the session took {took:?}");
        } else {
            assert_eq!(stats.exit, Exit::Idle);
            // 200 + 3 x 50 ms of requests, then the idle limit after the pause, plus the work.
            assert!(took >= Duration::from_millis(300) + idle_exit && took < Duration::from_millis(350 + 300) + idle_exit, "{took:?}");
        }
        (stats, starts.load(Ordering::Relaxed), shown)
    }

    #[test]
    fn media_keys_start_with_the_first_song_and_get_each_change_in_the_pass_that_made_it() {
        use media_keys::Status;
        let (with, starts, shown) = media_session(true, true);
        let (without, _, _) = media_session(true, false);
        assert_eq!(starts, 1, "started once, by Play");
        let seen: Vec<_> = shown.iter().map(|s| s.as_ref().map(|s| (s.title.as_str(), s.status))).collect();
        assert_eq!(seen, [Some(("Song 000", Status::Playing)), Some(("Song 001", Status::Playing)), Some(("Song 001", Status::Paused))], "one forward per change, none while idle");
        // The overlay costs the loop nothing: three requests and the quit, no timer.
        assert_eq!((with.wakes, with.ticks), (4, 0), "{with:?}");
        assert_eq!((with.wakes, with.ticks), (without.wakes, without.ticks), "with {with:?}, without {without:?}");
    }

    /// The same with no window open (the player AI clients start): the overlay is kept in step as
    /// well, and the one wake is for each request.
    #[test]
    fn media_keys_get_each_change_with_no_window_too() {
        use media_keys::Status;
        let (with, starts, shown) = media_session(false, true);
        let (without, _, _) = media_session(false, false);
        assert_eq!(starts, 1, "started once, by Play");
        let seen: Vec<_> = shown.iter().map(|s| s.as_ref().map(|s| (s.title.as_str(), s.status))).collect();
        assert_eq!(seen, [Some(("Song 000", Status::Playing)), Some(("Song 001", Status::Playing)), Some(("Song 001", Status::Paused))], "one forward per change, none while idle");
        // The overlay costs the loop nothing: one wake per request, no timer.
        assert_eq!((with.wakes, with.ticks), (3, 0), "{with:?}");
        assert_eq!((with.wakes, with.ticks), (without.wakes, without.ticks), "with {with:?}, without {without:?}");
    }

    // ---- the loop's own rules, as the headless loop had them ----

    #[test]
    fn idle_it_sleeps_without_a_timer_and_exits_after_the_idle_limit() {
        let (mut app, _n) = app_with_inbox(10);
        let link = WindowLink::new();
        let mut term = terminal(200, 60);
        let t = Instant::now();
        let stats = drive(&mut app, &mut term, parts(&link), Duration::from_millis(300));
        let took = t.elapsed();
        assert_eq!(stats.exit, Exit::Idle);
        assert_eq!((stats.wakes, stats.ticks, stats.saves), (0, 0, 0), "no wake-up at all while idle: {stats:?}");
        assert!(took >= Duration::from_millis(300) && took < Duration::from_millis(300 + 250), "{took:?}");
    }

    #[test]
    fn requests_are_answered_and_hold_off_the_idle_exit() {
        let (mut app, n) = app_with_inbox(10);
        let link = WindowLink::new();
        let mut term = terminal(200, 60);
        let client = std::thread::spawn(move || {
            let mut answers = Vec::new();
            for _ in 0..3 {
                std::thread::sleep(Duration::from_millis(150));
                answers.push(ask(&n, ControlRequest::SetVolume { percent: 70 }));
            }
            answers.push(ask(&n, ControlRequest::NowPlaying));
            answers
        });
        let dir = std::env::temp_dir().join(format!("prestissimo-player-test-{}", std::process::id()));
        let path = dir.join("state.json");
        let _ = std::fs::remove_dir_all(&dir);
        let t = Instant::now();
        let stats = drive(&mut app, &mut term, Parts { state_path: Some(path.clone()), ..parts(&link) }, Duration::from_millis(300));
        let took = t.elapsed();
        let answers = client.join().unwrap();
        let on_disk = state::load(&path);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(answers, [ControlResponse::Ok, ControlResponse::Ok, ControlResponse::Ok, ControlResponse::NowPlaying { now: None, build: None }]);
        assert_eq!(app.volume_percent(), 70);
        assert_eq!(on_disk.volume, 0.7, "the volume is written when the player exits");
        assert_eq!(stats.exit, Exit::Idle);
        assert_eq!(stats.ticks, 0, "{stats:?}");
        // Three requests 150 ms apart, then 300 ms of idling after the last one.
        assert!(took >= Duration::from_millis(450 + 300) && took < Duration::from_millis(450 + 300 + 300), "{took:?}");
    }

    #[test]
    fn a_link_that_cannot_wake_it_is_polled_at_4_hz_and_playing_never_idles_out() {
        let (mut app, n) = app_with_inbox(10);
        let link = WindowLink::new();
        let mut term = terminal(200, 60);
        assert_eq!(app.handle_control(ControlRequest::Play { songs: (0..10).map(info).collect(), start: 0 }), ControlResponse::Ok);
        app.engine_mut().events.push_back(Event::Playing { catalog_id: "c0".into(), position: 0.0, duration: 200.0, first_audio_ms: None });
        let client = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1100));
            ask(&n, ControlRequest::Pause)
        });
        let t = Instant::now();
        // An idle limit far shorter than the song: playing is never idle.
        let stats = drive(&mut app, &mut term, parts(&link), Duration::from_millis(200));
        let took = t.elapsed();
        assert_eq!(client.join().unwrap(), ControlResponse::Ok);
        assert_eq!(stats.exit, Exit::Idle);
        // About four ticks a second while playing (the fake engine cannot wake the loop, so it
        // is polled at the same rate while up: the 200 ms of idling add a tick or so).
        assert!((4..=6).contains(&stats.ticks), "{stats:?}");
        assert!(took >= Duration::from_millis(1100 + 200) && took < Duration::from_millis(1100 + 200 + 400), "{took:?}");
        let np = app.now_playing().unwrap();
        assert_eq!(np.state, "paused");
        assert!(np.position > 0.5, "the tick moved the reported position on: {np:?}");
        assert_eq!(app.engine().sent.last(), Some(&Command::Pause));
    }

    #[test]
    fn with_a_link_that_wakes_it_it_ticks_only_while_playing() {
        let mut app = App::new(FakeCatalog::new(songs(10)), WakingEngine::default(), Saved::default());
        let (n, inbox) = inbox();
        app.set_inbox(inbox);
        let link = WindowLink::new();
        let mut term = terminal(200, 60);
        let w = wire(&mut app, &link);
        assert!(w.engine_wakes && app.engine().waker.is_some());
        assert_eq!(app.handle_control(ControlRequest::Play { songs: (0..10).map(info).collect(), start: 0 }), ControlResponse::Ok);
        app.engine_mut().inner.events.push_back(Event::Playing { catalog_id: "c0".into(), position: 0.0, duration: 200.0, first_audio_ms: None });
        let client = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            ask(&n, ControlRequest::Pause)
        });
        let t = Instant::now();
        // Paused for the whole idle limit, with the engine still up.
        let stats = pass_loop(&mut app, &mut term, &w, &mut parts(&link), Duration::from_millis(1000), &mut Keeper::new(None)).unwrap();
        let took = t.elapsed();
        assert_eq!(client.join().unwrap(), ControlResponse::Ok);
        assert_eq!(stats.exit, Exit::Idle);
        assert_eq!(app.player().state, PlayState::Paused);
        assert!(app.engine_alive(), "the engine is up while paused: the case a needless tick would show in");
        assert_eq!(app.engine().inner.sent.last(), Some(&Command::Pause));
        // 600 ms of playing make two ticks (at 250 and 500 ms). A loop that also ticked while
        // paused with a live engine would add four more over the 1 s of idling.
        assert!((1..=3).contains(&stats.ticks), "no tick while paused: {stats:?}");
        assert!(took >= Duration::from_millis(600 + 1000) && took < Duration::from_millis(600 + 1000 + 400), "{took:?}");
    }

    #[test]
    fn a_50k_song_play_request_is_answered_within_budget() {
        let (mut app, n) = app_with_inbox(10);
        let link = WindowLink::new();
        let mut term = terminal(200, 60);
        // Largest plausible request: a whole 50,000-song library played from the top.
        let songs: Vec<SongInfo> = (0..50_000).map(info).collect();
        let client = std::thread::spawn(move || {
            let t = Instant::now();
            let answer = ask(&n, ControlRequest::Play { songs, start: 0 });
            let took = t.elapsed();
            let queue = ask(&n, ControlRequest::Queue { limit: 500 });
            // The fake engine never reports the song started, so it would load forever (and a
            // loading player never idles out): a pause stops the load.
            let paused = ask(&n, ControlRequest::Pause);
            (answer, took, queue, paused)
        });
        let stats = drive(&mut app, &mut term, parts(&link), Duration::from_millis(200));
        let (answer, took, queue, paused) = client.join().unwrap();
        assert_eq!(answer, ControlResponse::Ok);
        assert!(took < Duration::from_millis(250), "a 50,000-song Play took {took:?}");
        match queue {
            ControlResponse::Queue { current: Some(0), songs } => assert_eq!(songs.len(), 500),
            other => panic!("{other:?}"),
        }
        assert_eq!(paused, ControlResponse::Ok);
        assert_eq!(stats.exit, Exit::Idle);
        assert_eq!(app.queue().len(), 50_000);
    }

    /// An in-process plugin slow to quit: its drop sleeps for the time it holds.
    struct SlowToQuit(Duration);

    impl crate::inproc::Plugin for SlowToQuit {
        fn title(&self) -> &str {
            "Slow"
        }
        fn id(&self) -> &str {
            "slow"
        }
        fn attach(&mut self, _mailbox: crate::inproc::Mailbox) {}
        fn open(&mut self) {}
        fn close(&mut self) {}
        fn holds_audio(&self) -> bool {
            false
        }
        fn key(&mut self, _key: KeyEvent) -> crate::inproc::Reply {
            crate::inproc::Reply::Ignored
        }
        fn message(&mut self, _message: Box<dyn std::any::Any + Send>) {}
        fn draw(&self, _buf: &mut ratatui::buffer::Buffer, _area: ratatui::layout::Rect, _now: Instant) {}
        fn now_playing(&self, _now: Instant) -> Option<crate::inproc::NowPlaying> {
            None
        }
        fn command(&mut self, _command: crate::inproc::Command) -> Result<(), String> {
            Ok(())
        }
    }

    impl Drop for SlowToQuit {
        fn drop(&mut self) {
            std::thread::sleep(self.0);
        }
    }

    /// Once its loop has ended, the player takes no more requests: one that comes while its
    /// plugins quit is told at once that it is shutting down (a player asking to take over then
    /// waits for the pipe to free), rather than left waiting for an answer that never comes.
    #[test]
    fn a_request_that_comes_as_it_exits_is_told_at_once_that_it_is_shutting_down() {
        let (mut app, n) = app_with_inbox(10);
        app.add_plugin(Box::new(SlowToQuit(Duration::from_millis(600))), &n);
        let client = std::thread::spawn(move || {
            // The loop idles out at 200 ms; the plugin takes until about 800 ms to quit.
            std::thread::sleep(Duration::from_millis(400));
            let (reply, answer) = mpsc::channel();
            let t = Instant::now();
            n.send(Update::Control { request: ControlRequest::NowPlaying, reply });
            (answer.recv_timeout(Duration::from_secs(2)), t.elapsed())
        });
        let link = WindowLink::new();
        let terminal = Terminal::new(WindowBackend::new(link.clone())).unwrap();
        let t = Instant::now();
        let exit = run_for(app, terminal, parts(&link), Duration::from_millis(200)).unwrap();
        let exited = t.elapsed();
        let (answered, waited) = client.join().unwrap();
        assert_eq!(exit, Exit::Idle);
        assert!(exited >= Duration::from_millis(800), "the plugin held the exit up: {exited:?}");
        assert!(matches!(answered, Err(RecvTimeoutError::Disconnected)), "{answered:?}");
        assert!(waited < Duration::from_millis(50), "told at once, while the player was still exiting: {waited:?}");
    }

    /// What goes with the loop (the claude.ai relay) is told as the loop ends, however it ends,
    /// before the plugins quit: a player that quits, idles out or hands over stops its relay at
    /// once, and the player that takes over starts its own.
    #[test]
    fn what_goes_with_the_loop_is_told_as_it_ends_before_the_plugins_quit() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum End {
            Quit,
            Idle,
            HandedOver,
        }
        for end in [End::Quit, End::Idle, End::HandedOver] {
            let (mut app, n) = app_with_inbox(10);
            app.set_headless();
            app.set_build("a");
            app.add_plugin(Box::new(SlowToQuit(Duration::from_millis(400))), &n);
            let told: Arc<std::sync::Mutex<Vec<Instant>>> = Arc::default();
            let recorded = Arc::clone(&told);
            let link = WindowLink::new();
            let terminal = Terminal::new(WindowBackend::new(link.clone())).unwrap();
            let asker = match end {
                End::Quit => {
                    quit_from_icon(&n);
                    None
                }
                End::Idle => None,
                End::HandedOver => {
                    let n = n.clone();
                    Some(std::thread::spawn(move || {
                        let (reply, answer) = mpsc::channel();
                        n.send(Update::HandOver { claim: crate::control::HandOverClaim::new(), build: Some("b".into()), reply });
                        let answer = answer.recv_timeout(Duration::from_secs(5)).expect("the loop answers");
                        assert!(matches!(answer, ControlResponse::HandedOver { .. }), "{answer:?}");
                        n.send(Update::HandOverSent);
                    }))
                }
            };
            let parts = Parts { on_loop_end: Some(Box::new(move || recorded.lock().unwrap().push(Instant::now()))), ..parts(&link) };
            let t = Instant::now();
            let exit = run_for(app, terminal, parts, Duration::from_millis(150)).unwrap();
            let exited = Instant::now();
            if let Some(asker) = asker {
                asker.join().unwrap();
            }
            let told = told.lock().unwrap().clone();
            assert_eq!(told.len(), 1, "told once ({end:?})");
            let expected = match end {
                End::Quit => Exit::Quit,
                End::Idle => Exit::Idle,
                End::HandedOver => Exit::HandedOver,
            };
            assert_eq!(exit, expected);
            // The plugin takes 400 ms to quit, and that comes after.
            assert!(exited.duration_since(told[0]) >= Duration::from_millis(350), "told before the plugins quit ({end:?}): {:?}", exited.duration_since(told[0]));
            let limit = if end == End::Idle { Duration::from_millis(150 + 150) } else { Duration::from_millis(150) };
            assert!(told[0].duration_since(t) < limit, "told as the loop ended ({end:?}): {:?}", told[0].duration_since(t));
        }
    }

    /// A player whose icon could not be added exits idle, but not while it runs the claude.ai
    /// relay: it is there for claude.ai, as a player with an icon is there for whoever clicks it.
    #[test]
    fn a_player_that_runs_the_relay_never_exits_idle() {
        let (mut app, n) = app_with_inbox(10);
        let relay = Arc::new(AtomicBool::new(true));
        let running = Arc::clone(&relay);
        app.set_relay_running(move || running.load(Ordering::SeqCst));
        let link = WindowLink::new();
        let mut term = terminal(120, 40);
        let ends = {
            let relay = Arc::clone(&relay);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                // relay.json goes, and with it the relay; the loop hears of it at its next wake.
                relay.store(false, Ordering::SeqCst);
                n.send(Update::Status("the relay stopped".into()));
            })
        };
        let t = Instant::now();
        let stats = drive(&mut app, &mut term, parts(&link), Duration::from_millis(100));
        let took = t.elapsed();
        ends.join().unwrap();
        assert_eq!(stats.exit, Exit::Idle);
        assert!(took >= Duration::from_millis(550), "it idled out while the relay ran: {took:?}");
        assert!(stats.wakes <= 3, "no timer while it waited: {stats:?}");
    }

    /// `prestissimo connect claude-web` asks the player to start its claude.ai relay: the loop
    /// hands the request to what starts it, which never waits, and answers Ok. A player that runs
    /// none (the demo) says so.
    #[test]
    fn a_request_to_start_the_relay_reaches_its_starter_through_the_loop() {
        let (mut app, n) = app_with_inbox(10);
        let started = Arc::new(AtomicU64::new(0));
        let count = Arc::clone(&started);
        app.set_relay_starter(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let link = WindowLink::new();
        let mut term = terminal(120, 40);
        let client = std::thread::spawn(move || {
            let answers = [ask(&n, ControlRequest::StartRelay), ask(&n, ControlRequest::StartRelay)];
            quit_from_icon(&n);
            answers
        });
        let stats = drive(&mut app, &mut term, parts(&link), NEVER);
        assert_eq!(client.join().unwrap(), [ControlResponse::Ok, ControlResponse::Ok]);
        assert_eq!(started.load(Ordering::SeqCst), 2, "asked twice: the relay's host runs one relay however often it is asked");
        assert_eq!(stats.exit, Exit::Quit);

        let (mut demo, _) = app_with_inbox(10);
        assert_eq!(demo.handle_control(ControlRequest::StartRelay), ControlResponse::Error { message: crate::app::NO_RELAY.into() });
    }

    /// A plugins folder for a test, under the temp folder, with a copy of the stand-in plugin's
    /// DLL (built by cargo beside this test program) for each id. A DLL stays loaded until the
    /// test program exits, so a folder an earlier run left is emptied first, or another one taken.
    fn plugins_folder(name: &str, ids: &[&str]) -> std::path::PathBuf {
        let base = std::env::temp_dir().join("prestissimo-player-plugins");
        let mut root = base.join(name);
        let _ = std::fs::remove_dir_all(&root);
        if root.exists() {
            root = base.join(format!("{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
        }
        let dll = std::env::current_exe().unwrap().parent().unwrap().join("prestissimo_plugin_fixture.dll");
        for id in ids {
            let dir = root.join("plugins").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            let manifest = format!(
                "id = \"{id}\"\nname = \"Stand-in {id}\"\nversion = \"1.0.0\"\napi = 1\nauthor = \"latticelabs-au\"\ndescription = \"A stand-in\"\nrepository = \"https://github.com/latticelabs-au/prestissimo\"\nmode = true\n"
            );
            std::fs::write(dir.join("manifest.toml"), manifest).unwrap();
            std::fs::copy(&dll, dir.join(format!("{id}.dll"))).unwrap();
        }
        root
    }

    fn places(root: &std::path::Path) -> PluginPlaces {
        PluginPlaces { folder: Some(root.join("plugins")), state: root.join("state.json"), log: root.join("plugins.log"), data: None }
    }

    /// The player serves the control pipe, so it runs the plugins folder's plugins. It skips a
    /// folder's plugin with the id of one it has already. What plugins send wakes it and is
    /// handled, but never holds off the idle exit, and they hear Quit as it exits.
    #[test]
    fn it_runs_the_plugins_and_what_they_send_never_holds_off_the_idle_exit() {
        use crate::plugin_bridge::TuiBridge;
        use crate::plugins_dll::add_dll_plugins;
        use prestissimo_pluginhost::Bridge;

        let root = plugins_folder("idle", &["fixture", "slow"]);
        let (mut app, n) = app_with_inbox(10);
        app.set_headless();
        // The player has a plugin with the id `slow` already.
        app.add_plugin(Box::new(SlowToQuit(Duration::ZERO)), &n);
        let failed = add_dll_plugins(&mut app, &n, &places(&root));
        assert_eq!(failed, Ok(vec!["Stand-in slow: Prestissimo already has a plugin with the id slow, so this one was skipped.".to_string()]));
        assert_eq!(app.plugin_ids().collect::<Vec<_>>(), ["slow", "fixture"]);

        // The plugin's threads publish without end, as a plugin with a clock on its screen would.
        let stop = Arc::new(AtomicBool::new(false));
        let publisher = {
            let (stop, bridge) = (Arc::clone(&stop), TuiBridge::new(n.clone()));
            std::thread::spawn(move || {
                let mut i = 0u64;
                while !stop.load(Ordering::Acquire) {
                    i += 1;
                    bridge.screen(1, prestissimo_plugin::Screen { header: Some(format!("{i}")), ..Default::default() });
                    bridge.notice(1, format!("notice {i}"));
                    std::thread::sleep(Duration::from_millis(20));
                }
            })
        };
        let link = WindowLink::new();
        let mut term = terminal(200, 60);
        let t = Instant::now();
        let stats = drive(&mut app, &mut term, parts(&link), Duration::from_millis(300));
        let took = t.elapsed();
        stop.store(true, Ordering::Release);
        publisher.join().unwrap();
        assert_eq!(stats.exit, Exit::Idle);
        assert!(stats.wakes >= 5, "what the plugin sent was handled: {stats:?}");
        assert!(took >= Duration::from_millis(300) && took < Duration::from_millis(300 + 250), "{took:?}");

        // As the player exits, the plugin hears Quit.
        drop(app);
        let log = std::fs::read_to_string(root.join("plugins.log")).unwrap();
        assert!(log.contains(r#" fixture: event {"kind":"started"}"#), "{log}");
        assert!(log.contains(r#" fixture: event {"kind":"quit"}"#), "{log}");
    }

    /// With no window open no mode is on screen, so nobody could answer a plugin's question: it
    /// hears no at once, even a plugin with a mode.
    #[test]
    fn a_question_in_a_headless_player_is_answered_no_at_once() {
        use crate::plugin_bridge::TuiBridge;
        use crate::plugins_dll::add_dll_plugins;
        use prestissimo_pluginhost::Bridge;

        let root = plugins_folder("asks", &["fixture"]);
        let (mut app, n) = app_with_inbox(10);
        app.set_headless();
        assert_eq!(add_dll_plugins(&mut app, &n, &places(&root)), Ok(Vec::new()));
        // The stand-in asks, as its call to the host does.
        TuiBridge::new(n.clone()).ask(0, "remove".into(), "Remove this book?".into());
        app.poll_inbox();
        let answered = r#" fixture: event {"kind":"answer","value":{"id":"remove","yes":false}}"#;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let log = std::fs::read_to_string(root.join("plugins.log")).unwrap_or_default();
            if log.contains(answered) {
                break;
            }
            assert!(Instant::now() < deadline, "no answer in the log: {log}");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(app);
    }

    /// With a window open the question waits for its mode, as it does in a window of its own: the
    /// status line says where it is asked.
    #[test]
    fn a_question_with_a_window_open_waits_for_its_mode() {
        use crate::plugin_bridge::TuiBridge;
        use crate::plugins_dll::add_dll_plugins;
        use prestissimo_pluginhost::Bridge;

        let root = plugins_folder("waits", &["fixture"]);
        let (mut app, n) = app_with_inbox(10);
        app.set_headless();
        assert_eq!(add_dll_plugins(&mut app, &n, &places(&root)), Ok(Vec::new()));
        app.window_attached(None);
        TuiBridge::new(n.clone()).ask(0, "remove".into(), "Remove this book?".into());
        app.poll_inbox();
        assert_eq!(app.status(), Some("Stand-in fixture asks a question in its mode: Remove this book?"));
        // The window closes: a question asked from now on is answered no.
        app.window_gone();
        TuiBridge::new(n.clone()).ask(0, "again".into(), "Remove it again?".into());
        app.poll_inbox();
        let answered = r#" fixture: event {"kind":"answer","value":{"id":"again","yes":false}}"#;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let log = std::fs::read_to_string(root.join("plugins.log")).unwrap_or_default();
            if log.contains(answered) {
                break;
            }
            assert!(Instant::now() < deadline, "no answer in the log: {log}");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(app);
    }

    // ---- one loop for a player with and without a window ----

    /// Closing the window stops nothing: the song plays on, the engine is sent no Stop, Pause,
    /// Play or Shutdown, the app does not quit, and the frames stop.
    #[test]
    fn closing_the_window_stops_nothing() {
        let (mut app, n) = app_with_inbox(10);
        app.set_headless();
        assert_eq!(app.handle_control(ControlRequest::Play { songs: (0..10).map(info).collect(), start: 0 }), ControlResponse::Ok);
        app.on_engine_event(Event::Playing { catalog_id: "c0".into(), position: 0.0, duration: 200.0, first_audio_ms: None });
        assert_eq!(app.player().state, PlayState::Playing);
        app.engine_mut().take_sent();
        let frames = Arc::new(AtomicU64::new(0));
        let mut term = Counting::terminal(200, 60, &frames);
        let link = WindowLink::new();
        let client = {
            let (link, counted) = (link.clone(), Arc::clone(&frames));
            std::thread::spawn(move || {
                let id = attach(&link, &n, std::io::sink(), (200, 60), None);
                // Playing ticks at 4 Hz, and each tick moves the bar: frames while the window is there.
                std::thread::sleep(Duration::from_millis(600));
                let while_open = counted.load(Ordering::Relaxed);
                detach(&link, &n, id);
                std::thread::sleep(Duration::from_millis(100));
                let at_close = counted.load(Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(800));
                let later = counted.load(Ordering::Relaxed);
                // Pausing ends the playing, so that the loop idles out.
                assert_eq!(ask(&n, ControlRequest::Pause), ControlResponse::Ok);
                (while_open, at_close, later)
            })
        };
        let stats = drive(&mut app, &mut term, parts(&link), Duration::from_millis(300));
        let (while_open, at_close, later) = client.join().unwrap();
        assert!(while_open >= 2, "the window was drawn for while it was there: {while_open}");
        assert_eq!(at_close, later, "no frame after the window went, though the song kept ticking: {stats:?}");
        assert!(stats.ticks >= 5, "it played on: {stats:?}");
        assert!(!app.should_quit());
        let sent = &app.engine().sent;
        // The only Pause is the one this test asked for, after the window had been gone a while.
        assert_eq!(sent.iter().filter(|c| matches!(c, Command::Pause)).count(), 1, "{sent:?}");
        assert!(sent.iter().all(|c| !matches!(c, Command::Stop | Command::Play { .. } | Command::Resume | Command::Shutdown)), "{sent:?}");
        assert_eq!(stats.exit, Exit::Idle);
    }

    #[test]
    fn with_keep_playing_off_closing_the_window_quits() {
        let (mut app, n) = app_saved(10, Saved { keep_playing: false, ..Saved::default() });
        app.set_headless();
        assert_eq!(app.handle_control(ControlRequest::Play { songs: (0..10).map(info).collect(), start: 0 }), ControlResponse::Ok);
        app.on_engine_event(Event::Playing { catalog_id: "c0".into(), position: 0.0, duration: 200.0, first_audio_ms: None });
        let link = WindowLink::new();
        let mut term = terminal(200, 60);
        let client = {
            let link = link.clone();
            std::thread::spawn(move || {
                let id = attach(&link, &n, std::io::sink(), (200, 60), None);
                std::thread::sleep(Duration::from_millis(150));
                detach(&link, &n, id);
            })
        };
        // Playing never idles out: the window going is what ends it.
        let stats = drive(&mut app, &mut term, parts(&link), NEVER);
        client.join().unwrap();
        assert_eq!(stats.exit, Exit::Quit);
        assert!(app.should_quit());
        assert_eq!(app.engine().sent.last(), Some(&Command::Shutdown));
    }

    /// The warm-up is the attach's own: no key is typed (a key warms a stopped engine too), and
    /// the window going is what ends the loop, so the Warm in what was sent can only be from the
    /// attach, in the pass that took it.
    #[test]
    fn a_window_attaching_warms_an_engine_that_exited() {
        for (warm_up, warms) in [(true, true), (false, false)] {
            let (mut app, n) = app_saved(10, Saved { warm_up, keep_playing: false, ..Saved::default() });
            app.set_headless();
            assert!(!app.engine_alive(), "the engine has exited");
            app.engine_mut().take_sent();
            let link = WindowLink::new();
            let mut term = terminal(200, 60);
            let client = {
                let link = link.clone();
                std::thread::spawn(move || {
                    let id = attach(&link, &n, std::io::sink(), (200, 60), None);
                    std::thread::sleep(Duration::from_millis(100));
                    detach(&link, &n, id);
                })
            };
            let stats = drive(&mut app, &mut term, parts(&link), NEVER);
            client.join().unwrap();
            assert_eq!(stats.exit, Exit::Quit, "the window going quit it, with Keep playing off");
            let sent = &app.engine().sent;
            let warm = sent.iter().position(|c| matches!(c, Command::Warm { .. }));
            let shutdown = sent.iter().position(|c| matches!(c, Command::Shutdown)).expect("it quit");
            assert_eq!(warm.is_some(), warms, "warm-up {warm_up}: {sent:?}");
            if let Some(warm) = warm {
                assert!(warm < shutdown, "warmed as the window attached: {sent:?}");
                assert_eq!(sent[warm], Command::Warm { catalog_id: "c0".into() });
            }
        }
    }

    /// A window that attaches at another size is drawn whole at that size: the screen is cleared
    /// and every row is drawn, and the window that had the screen is told.
    #[test]
    fn attaching_at_another_size_draws_everything_at_that_size() {
        let (mut app, n) = demo_app(100, Saved { view: View::Songs, ..Saved::default() });
        app.set_headless();
        let link = WindowLink::new();
        let mut term = Terminal::new(WindowBackend::new(link.clone())).unwrap();
        let client = {
            let link = link.clone();
            std::thread::spawn(move || {
                let (mut first, out) = std::io::pipe().unwrap();
                attach(&link, &n, out, (80, 24), None);
                let small = read_frame(&mut first);
                let (mut second, out) = std::io::pipe().unwrap();
                attach(&link, &n, out, (160, 50), None);
                // The first window is told to go, after whatever it had not read.
                loop {
                    match read_within(&mut first).expect("the first window hears from the player") {
                        WindowOutput::Frame(_) => {}
                        other => {
                            assert_eq!(other, WindowOutput::Bye(prestissimo_protocol::window::Bye::OpenedElsewhere));
                            break;
                        }
                    }
                }
                let big = read_frame(&mut second);
                press(&n, KeyCode::Esc);
                press(&n, KeyCode::Char('q'));
                (small, big)
            })
        };
        let stats = drive(&mut app, &mut term, parts(&link), NEVER);
        let (small, big) = client.join().unwrap();
        assert!(small.windows(4).any(|w| w == b"\x1b[2J"), "the first frame clears the screen: it is the whole screen");
        assert!(big.windows(4).any(|w| w == b"\x1b[2J"), "so does the one at the new size: {stats:?}");
        let (small_rows, big_rows) = (rows_drawn(&small), rows_drawn(&big));
        assert!(small_rows.iter().all(|&r| r <= 24), "nothing below 24 rows in a window of 24: {small_rows:?}");
        assert!(big_rows.iter().all(|&r| r <= 50), "nothing below 50 rows in a window of 50: {big_rows:?}");
        assert!(big_rows.iter().any(|&r| r > 24), "and the rows below the old size are drawn: {big_rows:?}");
        assert_eq!(app.rows(), crate::ui::list_rows(50), "the app lists as many rows as the window has");
    }

    #[test]
    fn a_tiny_or_huge_window_draws_without_panic() {
        let (mut app, n) = demo_app(100, Saved { view: View::Songs, ..Saved::default() });
        app.set_headless();
        let link = WindowLink::new();
        let mut term = Terminal::new(WindowBackend::new(link.clone())).unwrap();
        let client = {
            let link = link.clone();
            std::thread::spawn(move || {
                let (mut reader, out) = std::io::pipe().unwrap();
                // The window reads what it is sent, so what is drawn at each size goes through.
                std::thread::spawn(move || while read_output(&mut reader).is_ok() {});
                let id = attach(&link, &n, out, (1, 1), None);
                // A minimised console reports zeros; a huge one is bounded by the link.
                for (width, height) in [(0, 0), (500, 200), (1, 1), (0, 10), (10, 0), (0, 0), (30, 10)] {
                    std::thread::sleep(Duration::from_millis(40));
                    link.resize(id, width, height);
                    n.send(Update::WindowInput(WindowInput::Resize { width, height }));
                }
                std::thread::sleep(Duration::from_millis(40));
                // A window may attach at zero too.
                let (mut reader, out) = std::io::pipe().unwrap();
                std::thread::spawn(move || while read_output(&mut reader).is_ok() {});
                attach(&link, &n, out, (0, 0), None);
                std::thread::sleep(Duration::from_millis(40));
                press(&n, KeyCode::Esc);
                press(&n, KeyCode::Char('q'));
            })
        };
        let stats = drive(&mut app, &mut term, parts(&link), NEVER);
        client.join().unwrap();
        assert_eq!(stats.exit, Exit::Quit);
        assert!(stats.frames >= 3, "{stats:?}");
    }

    /// With the icon by the clock showing, nobody needs the player to exit, and it never does: it
    /// sleeps with no timer at all, however long it idles.
    #[test]
    fn with_the_icon_shown_it_never_exits_idle_and_never_wakes() {
        let (mut app, n) = app_saved(10, Saved { keep_playing: false, ..Saved::default() });
        app.set_icon_shown(true);
        let link = WindowLink::new();
        let mut term = terminal(200, 60);
        let client = std::thread::spawn(move || {
            // Three times the idle limit, with the loop asleep.
            std::thread::sleep(Duration::from_millis(600));
            // One thing wakes it, and ends it: a window that attaches and goes, with closing the
            // window quitting here.
            n.send(Update::WindowGone);
        });
        let t = Instant::now();
        let stats = drive(&mut app, &mut term, parts(&link), Duration::from_millis(200));
        let took = t.elapsed();
        client.join().unwrap();
        assert_eq!(stats.exit, Exit::Quit, "it did not idle out");
        assert!(took >= Duration::from_millis(600), "it was still running at 600 ms: {took:?}");
        assert_eq!((stats.wakes, stats.ticks, stats.saves), (1, 0, 0), "asleep until the one update: {stats:?}");
    }

    /// A player started for an AI client, with an output chosen in Settings: the client's Play comes
    /// over the pipe before the loop's first pass, so before the plugins load. The output was read as
    /// the player started (right after the app is built, as `main.rs` does), so the engine hears it
    /// before that Play, once, and what loads after the first pass sends it no more and moves
    /// nothing. Before, the output was read only as the plugins loaded, and the song played on the
    /// default output throughout.
    #[test]
    fn a_play_before_the_first_pass_plays_on_the_output_saved() {
        let dir = std::env::temp_dir().join(format!("prestissimo-first-pass-output-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = dir.join("state.json");
        crate::state::save_output(&state, Some(&crate::output::Choice { id: "{usb}".into(), name: "Headphones (USB)".into() })).unwrap();
        let (mut app, n) = app_with_inbox(10);
        app.set_output_state(state);
        let (reply, answer) = mpsc::channel();
        n.send(Update::Control { request: ControlRequest::Play { songs: (0..10).map(info).collect(), start: 0 }, reply });
        let at_first_pass: Arc<std::sync::Mutex<Vec<Command>>> = Arc::default();
        let after = {
            let (seen, n) = (Arc::clone(&at_first_pass), n.clone());
            Box::new(move |app: &mut TestApp| {
                *seen.lock().unwrap() = app.engine_mut().sent.clone();
                quit_from_icon(&n);
            })
        };
        let link = WindowLink::new();
        let mut term = terminal(80, 24);
        drive(&mut app, &mut term, Parts { after_first_pass: Some(after), ..parts(&link) }, NEVER);
        assert_eq!(answer.recv_timeout(Duration::from_secs(1)).unwrap(), ControlResponse::Ok);
        let sent = at_first_pass.lock().unwrap().clone();
        let output = sent.iter().position(|c| *c == Command::SetOutput { device: Some("{usb}".into()) }).expect("the output was told");
        let play = sent.iter().position(|c| matches!(c, Command::Play { catalog_id, .. } if catalog_id == "c0")).expect("the Play went before the first pass ended");
        assert!(output < play, "the output before the Play: {sent:?}");
        let all = app.engine_mut().take_sent();
        assert_eq!(all.iter().filter(|c| matches!(c, Command::SetOutput { .. })).count(), 1, "told once: {all:?}");
        assert_eq!(all.iter().filter(|c| matches!(c, Command::Play { .. })).count(), 1, "the song was not moved: {all:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A window that is attached from the start has its frame drawn before the plugins load.
    #[test]
    fn plugins_load_after_the_first_frame() {
        let (mut app, n) = demo_app(10, Saved { keep_playing: false, ..Saved::default() });
        let frames = Arc::new(AtomicU64::new(0));
        let mut term = Counting::terminal(200, 60, &frames);
        // A window is attached from the start.
        let link = WindowLink::attached_for_tests(200, 60);
        let runs = Arc::new(AtomicU64::new(0));
        let drawn = Arc::new(AtomicU64::new(u64::MAX));
        let after = {
            let (frames, runs, drawn) = (Arc::clone(&frames), Arc::clone(&runs), Arc::clone(&drawn));
            Box::new(move |_: &mut TestApp| {
                runs.fetch_add(1, Ordering::Relaxed);
                drawn.store(frames.load(Ordering::Relaxed), Ordering::Relaxed);
            })
        };
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            n.send(Update::WindowGone);
        });
        drive(&mut app, &mut term, Parts { after_first_pass: Some(after), ..parts(&link) }, NEVER);
        closer.join().unwrap();
        assert_eq!(runs.load(Ordering::Relaxed), 1, "once");
        assert_eq!(drawn.load(Ordering::Relaxed), 1, "after the first frame, and before any other");
    }

    /// The cold open as it really goes: the window that started the player attaches through the
    /// pipe as soon as it is served, `delay` after the loop has started or, with none, before its
    /// first pass. The loop answers it in a pass, and the connection's thread attaches the window a
    /// moment after, so its frame is drawn at the pass that hears of it. The plugins wait for that
    /// frame: without it they would load in the first pass and the window would be drawn only after
    /// them. `expected` is what a player that a window started says of it
    /// ([`App::expect_window`]).
    fn cold_open_draws_before_the_plugins_load(expected: bool, delay: Option<Duration>) {
        let name = unique_pipe_name();
        let link = WindowLink::new();
        let (n, inbox) = inbox();
        let serving = serve_player_on(&name, n.clone(), link.clone()).expect("serving the pipe");
        let (frame_read, first_frame) = mpsc::channel();
        let window = {
            let name = name.clone();
            std::thread::spawn(move || {
                std::thread::sleep(delay.unwrap_or_default());
                let pipe = connect(&name);
                let mut reader = BufReader::new(pipe.try_clone().unwrap());
                let mut writer = pipe;
                let mut attach = serde_json::to_string(&ControlRequest::Attach { build: "b".into(), width: 200, height: 60, open: None, session: None }).unwrap();
                attach.push('\n');
                writer.write_all(attach.as_bytes()).unwrap();
                let mut answer = String::new();
                reader.read_line(&mut answer).unwrap();
                assert_eq!(serde_json::from_str::<ControlResponse>(&answer).unwrap(), ControlResponse::Ok, "{answer:?}");
                match read_output(&mut reader).unwrap() {
                    WindowOutput::Frame(bytes) => assert!(!bytes.is_empty()),
                    other => panic!("{other:?}"),
                }
                let _ = frame_read.send(());
                let mut line = serde_json::to_string(&WindowInput::Key(Key { code: KeyCode::Char('q'), modifiers: 0, kind: KeyKind::Press, pasted: false })).unwrap();
                line.push('\n');
                writer.write_all(line.as_bytes()).unwrap();
                loop {
                    match read_output(&mut reader).unwrap() {
                        WindowOutput::Frame(_) | WindowOutput::Copy(_) => {}
                        WindowOutput::Bye(why) => return why,
                    }
                }
            })
        };
        if delay.is_none() {
            // The window's request is in the inbox before the loop's first pass.
            let t = Instant::now();
            while inbox.queued() == 0 {
                assert!(t.elapsed() < Duration::from_secs(10), "the window's Attach never came");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let mut app = App::new(FakeCatalog::demo(10), RecordingEngine::default(), Saved::default());
        app.resize(200, 60);
        app.set_inbox(inbox);
        app.set_headless();
        app.set_build("b");
        if expected {
            app.expect_window();
        }
        let frames = Arc::new(AtomicU64::new(0));
        let mut term = Terminal::new(Counting { inner: WindowBackend::new(link.clone()), frames: Arc::clone(&frames) }).unwrap();
        let (runs, drawn) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(u64::MAX)));
        let after = {
            let (frames, runs, drawn) = (Arc::clone(&frames), Arc::clone(&runs), Arc::clone(&drawn));
            Box::new(move |_: &mut TestApp| {
                runs.fetch_add(1, Ordering::Relaxed);
                drawn.store(frames.load(Ordering::Relaxed), Ordering::Relaxed);
            })
        };
        let stats = drive(&mut app, &mut term, Parts { after_first_pass: Some(after), ..parts(&link) }, NEVER);
        assert_eq!(window.join().unwrap(), prestissimo_protocol::window::Bye::Quit);
        first_frame.recv_timeout(Duration::from_secs(5)).expect("the window read its first frame");
        assert_eq!(stats.exit, Exit::Quit);
        assert_eq!(runs.load(Ordering::Relaxed), 1, "once");
        assert!(drawn.load(Ordering::Relaxed) >= 1, "the window was drawn before the plugins loaded: {} frames", drawn.load(Ordering::Relaxed));
        serving.stop();
    }

    /// The window's `Attach` is in the inbox before the loop's first pass.
    #[test]
    fn a_window_that_attached_before_the_first_pass_is_drawn_before_the_plugins_load() {
        cold_open_draws_before_the_plugins_load(true, None);
        cold_open_draws_before_the_plugins_load(false, None);
    }

    /// The window comes after the loop's first pass (a busy machine, a window that was slow to
    /// hear the pipe is served): the player was started by it, so the plugins wait for it all the
    /// same.
    #[test]
    fn a_window_that_started_the_player_and_attaches_after_the_first_pass_is_drawn_before_the_plugins_load() {
        cold_open_draws_before_the_plugins_load(true, Some(Duration::from_millis(300)));
    }

    /// A window the loop answered that never attaches (it vanished between the answer and the
    /// attaching) holds the plugins back for [`ATTACH_WAIT`] and no longer.
    #[test]
    fn a_window_that_never_attaches_holds_the_plugins_back_only_for_the_wait() {
        let (ready, is_ready) = mpsc::channel();
        let (ran, after_wait) = mpsc::channel();
        let player = std::thread::spawn(move || {
            let (mut app, n) = app_with_inbox(10);
            app.set_headless();
            app.set_build("b");
            ready.send(n).unwrap();
            let link = WindowLink::new();
            let mut term = terminal(200, 60);
            let after = Box::new(move |_: &mut TestApp| {
                let _ = ran.send(Instant::now());
            });
            drive(&mut app, &mut term, Parts { after_first_pass: Some(after), ..parts(&link) }, NEVER)
        });
        let n = is_ready.recv_timeout(Duration::from_secs(5)).unwrap();
        // The loop answers: from then on it waits for a window that does not come.
        let t = Instant::now();
        assert_eq!(ask(&n, ControlRequest::Attach { build: "b".into(), width: 80, height: 24, open: None, session: None }), ControlResponse::Ok);
        let ran_at = after_wait.recv_timeout(ATTACH_WAIT + Duration::from_secs(5)).expect("the plugins loaded after the wait");
        let waited = ran_at.duration_since(t);
        assert!(waited >= ATTACH_WAIT - Duration::from_millis(100), "they waited for the window: {waited:?}");
        assert!(waited < ATTACH_WAIT + Duration::from_secs(3), "and no longer: {waited:?}");
        press(&n, KeyCode::Char('q'));
        assert_eq!(player.join().unwrap().exit, Exit::Quit);
    }

    /// An app that is quitting tells a window that asks to attach that it is shutting down, and a
    /// window it answered `Ok` is pending until it attaches.
    #[test]
    fn a_quitting_player_refuses_an_attach_and_an_answered_window_is_pending_until_it_attaches() {
        let (mut app, _n) = app_with_inbox(3);
        app.set_build("b");
        let attach = |build: &str| ControlRequest::Attach { build: build.into(), width: 80, height: 24, open: None, session: None };
        assert_eq!(app.handle_control(attach("other")), ControlResponse::Error { message: crate::screen::OTHER_BUILD.into() });
        assert!(!app.attach_pending(), "a window of another build is not waited for");
        assert_eq!(app.handle_control(attach("b")), ControlResponse::Ok);
        assert!(app.attach_pending());
        app.window_attached(None);
        assert!(!app.attach_pending(), "attached");
        app.on_engine_event(Event::Ready { startup_ms: 1 });
        app.window_input(WindowInput::Key(Key { code: KeyCode::Char('q'), modifiers: 0, kind: KeyKind::Press, pasted: false }));
        assert!(app.should_quit());
        assert_eq!(app.handle_control(attach("b")), ControlResponse::Error { message: crate::control::SHUTTING_DOWN.into() });
        assert!(!app.attach_pending(), "a window refused is not waited for");
    }

    /// The window that has the screen is told when a player of another build took over, not that
    /// the player quit: it says so and stays open to be read.
    #[test]
    fn a_player_that_handed_over_says_so_to_its_window() {
        let (mut app, n) = app_with_inbox(10);
        app.set_headless();
        app.set_build("a");
        let (reader, writer) = std::io::pipe().unwrap();
        let link = WindowLink::new();
        let id = link.attach(Box::new(writer), 120, 40);
        let mut term = terminal(120, 40);
        n.send(Update::WindowAttached { open: None, session: None });
        let asker = {
            let n = n.clone();
            std::thread::spawn(move || {
                let (reply, answer) = mpsc::channel();
                let claim = crate::control::HandOverClaim::new();
                n.send(Update::HandOver { claim, build: Some("b".into()), reply });
                let answer = answer.recv_timeout(Duration::from_secs(5)).expect("the loop answers");
                assert!(matches!(answer, ControlResponse::HandedOver { .. }), "{answer:?}");
            })
        };
        let stats = drive(&mut app, &mut term, parts(&link), NEVER);
        asker.join().unwrap();
        assert_eq!(stats.exit, Exit::HandedOver);
        let mut reader = reader;
        let last = loop {
            match read_within(&mut reader).expect("the window is told") {
                WindowOutput::Frame(_) | WindowOutput::Copy(_) => {}
                WindowOutput::Bye(why) => break why,
            }
        };
        assert_eq!(last, prestissimo_protocol::window::Bye::Replaced);
        let _ = link.detach(id);
    }

    /// An engine another thread feeds events to and wakes the loop for, as the real link does.
    #[derive(Clone, Default)]
    struct Feed(Arc<std::sync::Mutex<(std::collections::VecDeque<Event>, Option<Waker>)>>);

    impl Feed {
        fn push(&self, event: Event) {
            let waker = {
                let mut state = self.0.lock().unwrap();
                state.0.push_back(event);
                state.1.clone()
            };
            if let Some(wake) = waker {
                wake();
            }
        }
    }

    struct Fed(Feed);

    impl EngineLink for Fed {
        fn send(&mut self, _cmd: Command) -> Result<()> {
            Ok(())
        }
        fn try_recv(&mut self) -> Option<Event> {
            (self.0).0.lock().unwrap().0.pop_front()
        }
        fn set_waker(&mut self, waker: Waker) -> bool {
            (self.0).0.lock().unwrap().1 = Some(waker);
            true
        }
    }

    /// A window that stops reading never holds up the loop. While the writer is stuck in its write,
    /// the loop handles 1,000 engine events and remote requests, each answered within its budget,
    /// and every frame it cannot send is dropped. Once the window reads again, it is sent the whole
    /// screen. (screen.rs holds the backend's own draw calls to the same.)
    #[test]
    fn a_window_that_stops_reading_never_holds_up_the_loop_and_gets_a_whole_redraw_when_it_reads() {
        let feed = Feed::default();
        let link = WindowLink::new();
        let (ready, is_ready) = mpsc::channel();
        let player = {
            let (feed, link) = (feed.clone(), link.clone());
            std::thread::spawn(move || {
                let mut app = App::new(FakeCatalog::demo(1_000), Fed(feed), Saved { view: View::Songs, ..Saved::default() });
                app.resize(200, 60);
                let (n, inbox) = inbox();
                app.set_inbox(inbox);
                app.set_headless();
                assert_eq!(app.handle_control(ControlRequest::Play { songs: (0..10).map(info).collect(), start: 0 }), ControlResponse::Ok);
                app.on_engine_event(Event::Playing { catalog_id: "c0".into(), position: 0.0, duration: 200.0, first_audio_ms: None });
                ready.send(n).unwrap();
                let mut term = Terminal::new(WindowBackend::new(link.clone())).unwrap();
                drive(&mut app, &mut term, parts(&link), NEVER)
            })
        };
        let n = is_ready.recv_timeout(Duration::from_secs(5)).unwrap();
        // A window whose end of the connection nobody reads: the pipe fills, and the writer stays in its write.
        let (reader, writer) = std::io::pipe().unwrap();
        let id = attach(&link, &n, writer, (200, 60), None);
        let mut slowest = Duration::ZERO;
        let all = Instant::now();
        for i in 0..1_000u32 {
            // An engine event that moves the bar, a key that moves the cursor, and a request.
            feed.push(Event::Position { catalog_id: "c0".into(), position: f64::from(i), duration: 200.0 });
            press(&n, KeyCode::Down);
            let t = Instant::now();
            assert!(matches!(ask(&n, ControlRequest::NowPlaying), ControlResponse::NowPlaying { .. }));
            slowest = slowest.max(t.elapsed());
        }
        let all = all.elapsed();
        eprintln!("1,000 events, keys and requests with a window that never reads: {all:?} in all, the slowest request {slowest:?}");
        assert!(slowest < Duration::from_millis(500), "a request waited {slowest:?} for the loop");
        assert!(all < Duration::from_secs(20), "1,000 rounds took {all:?}");

        // It reads again: it gets the frame in hand, then the whole screen (cleared first).
        let reading = std::thread::spawn(move || {
            let mut reader = reader;
            let mut clears = 0;
            while let Ok(WindowOutput::Frame(bytes)) = read_output(&mut reader) {
                clears += bytes.windows(4).filter(|w| *w == b"\x1b[2J").count();
                if clears >= 2 {
                    return clears;
                }
            }
            clears
        });
        // The loop is woken for it when the writer has caught up: no key is needed.
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(reading.join().unwrap());
        });
        let clears = finished.recv_timeout(Duration::from_secs(10)).expect("the window was sent the whole screen once it read");
        assert!(clears >= 2, "the attach's whole draw, then the whole redraw after the frames that were dropped: {clears}");
        press(&n, KeyCode::Char('q'));
        let stats = player.join().unwrap();
        assert_eq!(stats.exit, Exit::Quit);
        let _ = link.detach(id);
    }

    /// A made-up Home page, with a shelf of songs.
    fn home_page() -> Page {
        let items = (0..3).map(|i| Item::Song(Song { catalog_id: Some(format!("h{i}")), name: format!("Home Song {i}"), artist: "Made Up Artist".into(), duration_ms: 180_000, ..Default::default() })).collect();
        Page { title: "Home".into(), shelves: vec![Shelf { title: "Top Picks".into(), items }], ..Page::default() }
    }

    /// What the window has asked the player's sources for since it started.
    #[derive(Default)]
    struct Asked {
        pages: Rc<RefCell<Vec<BrowseRequest>>>,
        searches: Rc<RefCell<Vec<String>>>,
        albums: Rc<RefCell<Vec<String>>>,
    }

    /// Nothing the last window left is dropped: a window that opens after one closed finds the
    /// same pages as they were, and the player asks Apple Music for none of it again.
    #[test]
    fn a_new_window_after_one_closed_refetches_nothing() {
        let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved { view: View::Home, ..Saved::default() });
        let (n, inbox) = inbox();
        app.set_inbox(inbox);
        app.set_headless();
        let asked = Asked::default();
        {
            let log = Rc::clone(&asked.pages);
            app.set_browse_source(move |request| log.borrow_mut().push(request));
            let log = Rc::clone(&asked.searches);
            app.set_catalog_search(move |query| log.borrow_mut().push(query));
            let log = Rc::clone(&asked.albums);
            app.set_album_fetcher(move |id| log.borrow_mut().push(id));
        }
        assert_eq!(*asked.pages.borrow(), [BrowseRequest::Page(HOME.into())], "Home is asked for once, as it opens");
        let link = WindowLink::new();
        let mut term = Terminal::new(WindowBackend::new(link.clone())).unwrap();
        let client = {
            let link = link.clone();
            std::thread::spawn(move || {
                // The browse source answers.
                n.send(Update::Page { key: HOME.into(), page: Ok(home_page()) });
                let (mut first, out) = std::io::pipe().unwrap();
                let id = attach(&link, &n, out, (200, 60), None);
                let one = read_frame(&mut first);
                detach(&link, &n, id);
                std::thread::sleep(Duration::from_millis(100));
                let (mut second, out) = std::io::pipe().unwrap();
                attach(&link, &n, out, (200, 60), None);
                let two = read_frame(&mut second);
                press(&n, KeyCode::Esc);
                press(&n, KeyCode::Char('q'));
                (one, two)
            })
        };
        drive(&mut app, &mut term, parts(&link), NEVER);
        let (one, two) = client.join().unwrap();
        assert_eq!(*asked.pages.borrow(), [BrowseRequest::Page(HOME.into())], "no page was asked for again");
        assert!(asked.searches.borrow().is_empty(), "no catalogue search: {:?}", asked.searches.borrow());
        assert!(asked.albums.borrow().is_empty(), "no album fetched: {:?}", asked.albums.borrow());
        // (The words of a title are apart in a frame: a blank between them is not drawn.)
        assert!(String::from_utf8_lossy(&one).contains("Picks"), "the page is on the first window");
        // Each first frame clears the screen once (the first window's size is not the one the
        // terminal was made at, which asks for a second clear that has nothing to do).
        let clears = |frame: &[u8]| frame.windows(4).filter(|w| *w == b"\x1b[2J").count();
        assert_eq!((clears(&one), clears(&two)), (1, 1), "the screen is cleared once for each window");
        assert_eq!(one, two, "and the second window's first frame is the same screen");
    }

    /// `prestissimo <plugin id>` asks for a mode at attach, before the plugins have loaded (they
    /// load after the first frame): the mode opens once its plugin is up.
    #[test]
    fn a_plugin_mode_named_at_attach_opens_once_its_plugin_has_loaded() {
        let root = plugins_folder("opens", &["fixture"]);
        let (mut app, n) = demo_app(10, Saved { keep_playing: false, ..Saved::default() });
        app.set_headless();
        // Asked for at attach, before the loop's first pass.
        n.send(Update::WindowAttached { open: Some("fixture".into()), session: None });
        let link = WindowLink::attached_for_tests(200, 60);
        let mut term = terminal(200, 60);
        let after = {
            let (n, root) = (n.clone(), root.clone());
            Box::new(move |app: &mut TestApp| {
                assert!(app.open_plugin_screen().is_none(), "no plugin is loaded, so no mode is open yet");
                start_window_plugins(app, &n, &places(&root), None, None);
            })
        };
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            n.send(Update::WindowGone);
        });
        drive(&mut app, &mut term, Parts { after_first_pass: Some(after), ..parts(&link) }, NEVER);
        closer.join().unwrap();
        assert_eq!(app.open_plugin_screen().map(|p| p.id().to_owned()), Some("fixture".to_owned()), "its mode is on screen");
    }

    fn unique_pipe_name() -> String {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        format!(r"\\.\pipe\prestissimo-player-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
    }

    /// Opens the pipe as a client, retrying while every instance is busy (the server opens the
    /// next one right after each connection).
    fn connect(name: &str) -> std::fs::File {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match std::fs::OpenOptions::new().read(true).write(true).open(name) {
                Ok(f) => return f,
                Err(e) if e.raw_os_error() == Some(231) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
                Err(e) => panic!("connecting to {name}: {e}"),
            }
        }
    }

    /// A key from the window to its redrawn frame back, through the real control pipe, at 50,000
    /// songs: the budget a key has in the window itself (16 ms), with the pipe's two hops and the
    /// writer thread in it.
    #[test]
    fn a_key_through_the_pipe_redraws_within_16ms_at_50000_songs() {
        let name = unique_pipe_name();
        let link = WindowLink::new();
        let (n, inbox) = inbox();
        let serving = serve_player_on(&name, n.clone(), link.clone()).expect("serving the pipe");
        // The loop, on its thread: an app is not Send, so it is made there.
        let player = {
            let link = link.clone();
            std::thread::spawn(move || {
                let mut app = App::new(FakeCatalog::demo(50_000), RecordingEngine::default(), Saved { view: View::Songs, ..Saved::default() });
                app.set_inbox(inbox);
                app.set_headless();
                app.set_build("b");
                let terminal = Terminal::new(WindowBackend::new(link.clone())).unwrap();
                run(app, terminal, Parts { link, state_path: None, queue_path: None, media_keys: None, after_first_pass: None, on_loop_end: None })
            })
        };
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            let pipe = connect(&name);
            let mut reader = BufReader::new(pipe.try_clone().unwrap());
            let mut writer = pipe;
            let mut attach = serde_json::to_string(&ControlRequest::Attach { build: "b".into(), width: 200, height: 60, open: None, session: None }).unwrap();
            attach.push('\n');
            writer.write_all(attach.as_bytes()).unwrap();
            let mut answer = String::new();
            reader.read_line(&mut answer).unwrap();
            assert_eq!(serde_json::from_str::<ControlResponse>(&answer).unwrap(), ControlResponse::Ok, "{answer:?}");
            // The first frame: the whole screen.
            match read_output(&mut reader).unwrap() {
                WindowOutput::Frame(bytes) => assert!(!bytes.is_empty()),
                other => panic!("{other:?}"),
            }
            let mut send = |code: KeyCode| {
                let mut line = serde_json::to_string(&WindowInput::Key(Key { code, modifiers: 0, kind: KeyKind::Press, pasted: false })).unwrap();
                line.push('\n');
                writer.write_all(line.as_bytes()).unwrap();
            };
            // One key at a time, as a hand on the keyboard: each is answered by its frame. A few
            // first, which the budget does not count: the first draws find cold caches.
            for _ in 0..3 {
                send(KeyCode::Down);
                assert!(matches!(read_output(&mut reader).unwrap(), WindowOutput::Frame(_)));
                std::thread::sleep(Duration::from_millis(30));
            }
            let _budget = budget_lock();
            let mut took = Vec::new();
            for _ in 0..50 {
                let t = Instant::now();
                send(KeyCode::Down);
                match read_output(&mut reader).unwrap() {
                    WindowOutput::Frame(_) => took.push(t.elapsed()),
                    other => panic!("{other:?}"),
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            send(KeyCode::Char('q'));
            // The player says goodbye, and the window ends on it.
            loop {
                match read_output(&mut reader).unwrap() {
                    WindowOutput::Frame(_) | WindowOutput::Copy(_) => {}
                    WindowOutput::Bye(why) => {
                        assert_eq!(why, prestissimo_protocol::window::Bye::Quit);
                        break;
                    }
                }
            }
            let _ = done.send(took);
        });
        let took = finished.recv_timeout(Duration::from_secs(60)).expect("the window finished its keys within 60 s");
        assert_eq!(player.join().unwrap().unwrap(), Exit::Quit);
        serving.stop();
        let mut sorted = took.clone();
        sorted.sort();
        eprintln!("a key through the pipe: median {:?}, slowest {:?}", sorted[sorted.len() / 2], sorted[sorted.len() - 1]);
        for (i, t) in took.iter().enumerate() {
            assert!(*t < Duration::from_millis(16), "key {i} took {t:?} to its frame");
        }
    }

    /// A copy to the clipboard that did not land, finished while a window is attached, reaches that
    /// window's connection as its own `Copy` message through the whole player: the worker's update,
    /// the app, the link and the writer thread. The text goes once, and the status line says the
    /// terminal was asked. With no window attached the status line says it failed, and nothing is
    /// written anywhere.
    #[test]
    fn a_copy_the_clipboard_could_not_make_reaches_the_window_as_a_copy_message() {
        use crate::clipboard::{Failure, Finished, Outcome as Clip, Reason};
        let url = "https://music.apple.com/us/song/made-up/1";
        let busy = || Clip::Failed(Failure::new(Reason::Busy { holder: Some("Ditto.exe".into()) }, 5));
        let copy = |outcome| Update::Copied(Finished::new(url.into(), outcome, format!("Link copied: {url}"), "the link"));
        let leave_search = |app: &mut TestApp| app.handle_key(KeyEvent::new(TermKey::Esc, KeyModifiers::NONE));

        // With a window attached: the copy goes down its connection, and nothing else does. Each
        // case ends the loop from the icon, not with `q`: any key takes the status line before it
        // acts, and the status line is what is looked at.
        let (mut app, n) = app_with_inbox(10);
        leave_search(&mut app);
        let link = WindowLink::new();
        {
            let link = link.clone();
            app.set_window_copier(move |text| link.send_copy(text));
        }
        let (mut reader, writer) = std::io::pipe().unwrap();
        attach(&link, &n, writer, (200, 60), None);
        n.send(copy(busy()));
        let mut term = terminal(200, 60);
        let client = {
            let n = n.clone();
            std::thread::spawn(move || {
                let got = read_within(&mut reader);
                quit_from_icon(&n);
                got
            })
        };
        drive(&mut app, &mut term, parts(&link), NEVER);
        assert_eq!(client.join().unwrap().unwrap(), WindowOutput::Copy(url.into()));
        assert_eq!(app.status(), Some("Asked the terminal to copy the link (the clipboard is busy: Ditto.exe has it open)"));

        // A copy that landed is never sent: nothing comes down the connection but the goodbye.
        let (mut app, n) = app_with_inbox(10);
        leave_search(&mut app);
        let link = WindowLink::new();
        {
            let link = link.clone();
            app.set_window_copier(move |text| link.send_copy(text));
        }
        let (mut reader, writer) = std::io::pipe().unwrap();
        attach(&link, &n, writer, (200, 60), None);
        n.send(copy(Clip::Copied));
        quit_from_icon(&n);
        drive(&mut app, &mut term, parts(&link), NEVER);
        assert_eq!(app.status(), Some(format!("Link copied: {url}").as_str()));
        assert_eq!(read_within(&mut reader).unwrap(), WindowOutput::Bye(prestissimo_protocol::window::Bye::Quit), "no copy before the goodbye");

        // With no window attached: it says it failed, and nothing is sent.
        let (mut app, n) = app_with_inbox(10);
        leave_search(&mut app);
        app.set_headless();
        let link = WindowLink::new();
        let asked = Rc::new(RefCell::new(0));
        {
            let asked = asked.clone();
            app.set_window_copier(move |_| {
                *asked.borrow_mut() += 1;
                true
            });
        }
        n.send(copy(busy()));
        quit_from_icon(&n);
        drive(&mut app, &mut term, parts(&link), NEVER);
        assert_eq!(*asked.borrow(), 0, "no window to ask");
        assert_eq!(app.status(), Some("Could not copy the link: the clipboard is busy: Ditto.exe has it open"));

        // A copy Windows took but could not read back is not sent either, and is not said to be copied.
        let (mut app, n) = app_with_inbox(10);
        leave_search(&mut app);
        let link = WindowLink::new();
        {
            let link = link.clone();
            app.set_window_copier(move |text| link.send_copy(text));
        }
        let (mut reader, writer) = std::io::pipe().unwrap();
        attach(&link, &n, writer, (200, 60), None);
        n.send(copy(Clip::Unverified(Failure::new(Reason::Busy { holder: Some("mstsc.exe".into()) }, 5))));
        quit_from_icon(&n);
        drive(&mut app, &mut term, parts(&link), NEVER);
        assert_eq!(app.status(), Some("The link was set on the clipboard but not checked: the clipboard is busy: mstsc.exe has it open"));
        assert_eq!(read_within(&mut reader).unwrap(), WindowOutput::Bye(prestissimo_protocol::window::Bye::Quit), "no copy before the goodbye");
    }

    // ---- Apple Music's queue, kept between runs ----

    fn queue_dir(what: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("prestissimo-queue-loop-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// The length and current song of the queue the file holds, if it holds one.
    fn kept(path: &std::path::Path) -> Option<(usize, Option<usize>)> {
        match queue_file::read(path) {
            queue_file::Read::Restored(r) => Some((r.queue.len(), r.queue.pos())),
            _ => None,
        }
    }

    #[test]
    fn the_queue_is_kept_a_second_after_it_changes_and_once_more_as_the_player_goes() {
        let dir = queue_dir("kept");
        let path = dir.join("queue.json");
        let (mut app, n) = app_with_inbox(10);
        let link = WindowLink::new();
        let mut term = terminal(200, 60);
        let client = {
            let path = path.clone();
            std::thread::spawn(move || {
                assert_eq!(ask(&n, ControlRequest::Play { songs: (0..10).map(info).collect(), start: 2 }), ControlResponse::Ok);
                std::thread::sleep(SAVE_DELAY / 2);
                let early = path.exists();
                std::thread::sleep(SAVE_DELAY + Duration::from_millis(500));
                let mid = kept(&path);
                // One more change, and the player goes before the delay is up.
                assert_eq!(ask(&n, ControlRequest::Next), ControlResponse::Ok);
                quit_from_icon(&n);
                (early, mid)
            })
        };
        drive(&mut app, &mut term, Parts { queue_path: Some(path.clone()), ..parts(&link) }, NEVER);
        let (early, mid) = client.join().unwrap();
        let end = kept(&path);
        let tmp = path.with_extension("json.tmp").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!early, "not before the queue has stopped changing for a moment");
        assert_eq!(mid, Some((10, Some(2))), "a second after it changed");
        assert_eq!(end, Some((10, Some(3))), "what the player leaves it in is kept as it goes");
        assert!(!tmp);
    }

    #[test]
    fn a_queue_that_does_not_change_is_not_written_again() {
        let dir = queue_dir("quiet");
        let path = dir.join("queue.json");
        let (mut app, n) = app_with_inbox(10);
        let link = WindowLink::new();
        let mut term = terminal(200, 60);
        // The queue is on disk already and the app knows it, as after a restore.
        assert_eq!(app.handle_control(ControlRequest::Play { songs: (0..10).map(info).collect(), start: 0 }), ControlResponse::Ok);
        let snapshot = app.take_queue_snapshot().unwrap();
        queue_file::save(&path, &snapshot).unwrap();
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        app.engine_mut().events.push_back(Event::Paused { catalog_id: "c0".into(), position: 3.0 });
        let client = std::thread::spawn(move || {
            // Volume and a pause are not the queue's: a moment later the player goes.
            assert_eq!(ask(&n, ControlRequest::SetVolume { percent: 40 }), ControlResponse::Ok);
            std::thread::sleep(SAVE_DELAY + Duration::from_millis(400));
            quit_from_icon(&n);
        });
        drive(&mut app, &mut term, Parts { queue_path: Some(path.clone()), ..parts(&link) }, NEVER);
        client.join().unwrap();
        let after = std::fs::metadata(&path).unwrap().modified().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(before, after, "the file was not written again, not after the delay and not as the player went");
    }

    #[test]
    fn a_player_that_handed_over_writes_its_last_queue_whole_and_says_so() {
        for keeps in [true, false] {
            let dir = queue_dir(if keeps { "handed" } else { "handed-none" });
            let path = dir.join("queue.json");
            let (mut app, n) = app_with_inbox(10);
            app.set_rows(10);
            // The songs list, where `s` shuffles: the order a hand-over does not carry.
            app.handle_key(KeyEvent::new(TermKey::Char('5'), KeyModifiers::NONE));
            app.prepare();
            assert_eq!(app.handle_control(ControlRequest::Play { songs: (0..10).map(info).collect(), start: 2 }), ControlResponse::Ok);
            app.handle_key(KeyEvent::new(TermKey::Char('s'), KeyModifiers::NONE));
            app.prepare();
            assert!(app.queue().shuffle());
            app.set_headless();
            app.set_build("a");
            let link = WindowLink::new();
            let mut term = terminal(120, 40);
            // Asked at once: the queue changed less than a second ago, and the write is not due.
            let asker = std::thread::spawn(move || {
                let (reply, answer) = mpsc::channel();
                n.send(Update::HandOver { claim: crate::control::HandOverClaim::new(), build: Some("b".into()), reply });
                answer.recv_timeout(Duration::from_secs(5)).expect("the loop answers")
            });
            let stats = drive(&mut app, &mut term, Parts { queue_path: keeps.then(|| path.clone()), ..parts(&link) }, NEVER);
            let answer = asker.join().unwrap();
            let file = queue_file::read(&path);
            let _ = std::fs::remove_dir_all(&dir);
            assert_eq!(stats.exit, Exit::HandedOver);
            match answer {
                ControlResponse::HandedOver { queue_kept, songs, .. } => assert_eq!((queue_kept, songs.len()), (keeps, 10), "the answer says whether the queue was written"),
                other => panic!("{other:?}"),
            }
            match (keeps, file) {
                (true, queue_file::Read::Restored(r)) => assert_eq!((r.queue.len(), r.queue.pos(), r.queue.shuffle()), (10, app.queue().pos(), true), "what the player that took over leaves as it is: the queue as it was, with its modes"),
                (false, queue_file::Read::Missing) => {}
                (keeps, file) => panic!("keeps {keeps}: {file:?}"),
            }
        }
    }

    #[test]
    fn a_kept_queue_read_on_its_own_thread_is_taken_in_without_holding_the_warm_up_back() {
        let dir = queue_dir("restore");
        let path = dir.join("queue.json");
        let mut q = crate::queue::Queue::default();
        q.replace(songs(10), &mut crate::rng::Rng::new(1));
        q.jump(4);
        queue_file::save(&path, &queue_file::Snapshot { queue: q.parts(), station: None, live: Vec::new() }).unwrap();
        let (mut app, n) = app_with_inbox(10);
        app.enable_auto_warm();
        let warms = |app: &TestApp| -> Vec<Command> { app.engine().sent.iter().filter(|c| matches!(c, Command::Warm { .. })).cloned().collect() };
        assert_eq!(warms(&app), [Command::Warm { catalog_id: "c0".into() }], "warmed at once, before the queue has been read");
        // The engine is up before the queue comes: the loop takes its events first.
        app.engine_mut().events.push_back(Event::Ready { startup_ms: 900 });
        let link = WindowLink::attached_for_tests(200, 60);
        let mut term = terminal(200, 60);
        {
            let n = n.clone();
            queue_file::restore_in_background(path.clone(), |_| {}, move |found| n.send(Update::QueueRestored(found.map(Box::new))));
        }
        let quitter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            quit_from_icon(&n);
        });
        drive(&mut app, &mut term, parts(&link), NEVER);
        quitter.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(warms(&app), [Command::Warm { catalog_id: "c0".into() }], "no second warm-up for the queue's song");
        let held: Vec<&Command> = app.engine().sent.iter().filter(|c| matches!(c, Command::Prefetch { catalog_ids, from: Some(f), held: true } if catalog_ids.first().map(String::as_str) == Some("c4") && *f == 0.0)).collect();
        assert!(!held.is_empty(), "the engine is sent the queue's song to build, paused at its start: {:?}", app.engine().sent);
        assert_eq!((app.queue().len(), app.queue().pos()), (10, Some(4)));
        assert_eq!((app.player().state, app.player().position), (PlayState::Paused, 0.0));
        let buf = term.backend().buffer();
        let screen: String = (0..60).map(|y| (0..200).map(|x| buf[(x, y)].symbol()).collect::<String>()).collect::<Vec<_>>().join("\n");
        assert!(screen.contains("Song 004"), "the play bar names the song it is on:\n{screen}");
    }

    #[test]
    fn a_damaged_kept_queue_is_ignored_with_one_line_and_the_engine_warms_as_before() {
        let dir = queue_dir("damaged");
        let path = dir.join("queue.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, b"{\"version\": 1, \"songs\": [").unwrap();
        let (mut app, n) = app_with_inbox(10);
        app.enable_auto_warm();
        let link = WindowLink::new();
        let mut term = terminal(200, 60);
        let lines = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        {
            let (n, lines) = (n.clone(), lines.clone());
            queue_file::restore_in_background(path.clone(), move |line| lines.lock().unwrap().push(line.to_owned()), move |found| n.send(Update::QueueRestored(found.map(Box::new))));
        }
        let quitter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            quit_from_icon(&n);
        });
        drive(&mut app, &mut term, parts(&link), NEVER);
        quitter.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let said = lines.lock().unwrap().clone();
        assert_eq!(said.len(), 1, "one line in headless.log: {said:?}");
        assert!(said[0].contains("ignored") && !said[0].contains('\n'));
        assert!(app.queue().is_empty());
        let warms: Vec<Command> = app.engine().sent.iter().filter(|c| matches!(c, Command::Warm { .. })).cloned().collect();
        assert_eq!(warms, [Command::Warm { catalog_id: "c0".into() }], "the first song of the library, as before");
    }
}
