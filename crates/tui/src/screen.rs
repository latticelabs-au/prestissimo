//! The window attached to the player: what the player draws into, and how the drawing gets there.
//!
//! The window is a view of the player (see [`prestissimo_protocol::window`]). The player draws with
//! ratatui as it always has, on a [`WindowBackend`] instead of a terminal, and the window's
//! terminal plays what it is sent. A [`WindowLink`] joins the two: the control pipe's connection
//! for a window attaches to it, and the player's loop draws through it.
//!
//! The loop never waits on the window. Each attach gets a writer thread, and a frame passes to it
//! through a slot that holds one. The loop only swaps the slot; the writer thread alone writes to
//! the connection. ratatui sends only what changed since the last frame, so a frame the window
//! never got cannot simply be skipped. A frame that finds one waiting that the writer has not taken
//! yet (it has not been scheduled, the window is not behind) is added to its end, which is exact.
//! A frame that finds the writer in the middle of a write with a frame waiting behind it drops both
//! frames and asks for a whole redraw ([`WindowLink::take_redraw`]): the window is falling behind,
//! and the loop then clears the screen and draws all of it. The loop is woken for that
//! ([`WindowLink::set_waker`]) as soon as no write is under way: by the writer when a window that
//! fell behind has caught up, and by the drop itself when the writer holds no frame, so the window
//! is not left on a stale screen until the next key.
//!
//! The backend always writes ANSI. crossterm decides between ANSI and console calls by the state of
//! the process's console, and the player has none that it may use, so the backend asks crossterm
//! for each command's ANSI text and writes that, whatever the console is.
//!
//! A player that is told another window took the screen, or is quitting, says so first
//! ([`Bye`]); the window ends on it. The player sends nothing after it, but does not close the
//! window's connection: the thread that reads the window's input waits in that read, so the window
//! must exit on the goodbye and not wait for the end of its input.
//!
//! A frame is a stream of terminal bytes, and the window writes each one to its terminal as it
//! comes. A frame too big for one message ([`MAX_FRAME`]) goes as several, so a screen is never
//! lost for its size.
//!
//! A copy ([`WindowLink::send_copy`]) is the one message that is not a frame: text for the window's
//! terminal to put on the clipboard (OSC 52). It waits in a queue of its own beside the frame's
//! slot, so a frame that is dropped, or added to another, never takes a copy with it, and the writer
//! sends it between messages, never inside one.
//!
//! What the window sends back is a key, its new size, or that it gained focus ([`WindowInput`]).
//! The player turns a key back into the event crossterm reported for it ([`key_event`]), so a key
//! means what it means in a terminal of its own.

use crate::engine::{wake, Waker};
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::style::{Attribute, Color as Term, Colors, SetAttribute, SetColors, SetUnderlineColor};
use crossterm::terminal::{Clear, ClearType as TermClear};
use crossterm::Command;
use crossterm::event::{KeyCode as TermKeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use prestissimo_protocol::window::{write_output, Bye, Key, KeyCode, KeyKind, WindowOutput, MAX_COPY, MAX_FRAME};
use ratatui::backend::{Backend, ClearType, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use ratatui::style::{Color, Modifier};
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// What a player answers an `Attach` from a window of another build.
pub const OTHER_BUILD: &str = "This Prestissimo is another build.";

/// The widest screen a window may ask for, in columns. A window's size comes from outside, and the
/// player draws on a buffer of that many cells, so it is bounded.
pub const MAX_COLUMNS: u16 = 1000;
/// The tallest screen a window may ask for, in rows.
pub const MAX_ROWS: u16 = 400;

/// The size before any window has attached.
const DEFAULT_SIZE: (u16, u16) = (80, 24);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn clamp((width, height): (u16, u16)) -> (u16, u16) {
    (width.min(MAX_COLUMNS), height.min(MAX_ROWS))
}

/// The one window attached to the player, if any. Clones share it: the control pipe's connection
/// for the window attaches to it, and the player's loop draws through a [`WindowBackend`] on it.
#[derive(Clone)]
pub struct WindowLink(Arc<Shared>);

struct Shared {
    state: Mutex<State>,
    /// A whole redraw is wanted: a window attached or resized, or a frame was dropped.
    redraw: AtomicBool,
    /// Wakes the player's loop (see [`WindowLink::set_waker`]); the writer threads hold it too.
    waker: Arc<Mutex<Option<Waker>>>,
}

struct State {
    next_id: u64,
    /// The window's size in cells: the attached window's, and the last one's when none is.
    size: (u16, u16),
    window: Option<Window>,
    /// The window [`WindowLink::bye`] said goodbye to, for [`WindowLink::wait_written`].
    farewell: Option<Arc<Slot>>,
}

struct Window {
    id: u64,
    /// None for a window that discards its frames ([`WindowLink::attached_for_tests`]).
    slot: Option<Arc<Slot>>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        let window = lock(&self.state).window.take();
        if let Some(slot) = window.and_then(|w| w.slot) {
            slot.close();
        }
    }
}

/// How a frame fared on its way to the writer.
enum Offer {
    /// It waits for the writer.
    Sent,
    /// The slot was full and the frame could not join the one that waits: both are dropped. When
    /// `writer_idle`, the writer holds no frame (it has not taken the first yet), so no write will
    /// end and wake the loop: the caller does.
    Dropped { writer_idle: bool },
    /// Nobody will write it: the window is gone or was told goodbye.
    Closed,
}

/// Where a frame waits for the writer thread: one message at a time.
struct Slot {
    state: Mutex<SlotState>,
    /// A message waits, or the slot closed: for the writer.
    to_write: Condvar,
    /// The writer finished what it was writing: for [`WindowLink::wait_written`].
    idle: Condvar,
    waker: Arc<Mutex<Option<Waker>>>,
}

/// How many copies may wait for a window that has stopped reading. A copy is the user's own act,
/// so more than this means the window is stuck, and the copy is told as failed.
const MAX_WAITING_COPIES: usize = 8;

#[derive(Default)]
struct SlotState {
    next: Option<WindowOutput>,
    /// Texts for the window's terminal to copy ([`WindowLink::send_copy`]), in order. Never
    /// dropped with a frame: only the window going away drops them.
    copies: VecDeque<String>,
    /// The writer holds a message and is writing it.
    writing: bool,
    /// No more messages are taken: the writer ends after the one waiting, if it is a goodbye.
    closed: bool,
    /// A frame was dropped while the writer was in the middle of a write, and the window has not
    /// caught up since: the writer wakes the loop when it has. (A frame dropped while the writer
    /// holds none is told to the loop by the drop itself, see [`Offer::Dropped`].)
    dropped: bool,
}

impl Slot {
    fn new(waker: Arc<Mutex<Option<Waker>>>) -> Slot {
        Slot { state: Mutex::new(SlotState::default()), to_write: Condvar::new(), idle: Condvar::new(), waker }
    }

    /// Puts a frame in the slot. A frame that finds one waiting that the writer has not taken yet
    /// is added to its end, up to `limit` bytes: the writer has not been scheduled yet, the window
    /// is not behind, and ratatui's diffs follow on from each other, so the two are exactly what
    /// the window would have been sent one after the other (a whole-screen redraw is many times
    /// the bytes for the terminal to parse, on the key path). When the writer is in the middle of a
    /// write, or the two would pass `limit`, the frame and the one that waits are dropped.
    fn offer(&self, frame: Vec<u8>, limit: usize) -> Offer {
        let mut slot = lock(&self.state);
        if slot.closed {
            return Offer::Closed;
        }
        let writing = slot.writing;
        if let Some(WindowOutput::Frame(waiting)) = slot.next.as_mut() {
            if !writing && waiting.len().saturating_add(frame.len()) <= limit {
                waiting.extend_from_slice(&frame);
                return Offer::Sent;
            }
        }
        if slot.next.is_some() {
            // With a write under way, its end wakes the loop (see `write_to_window`). With none,
            // nothing is left to end, and the caller wakes the loop now: nothing is owed after it.
            let writer_idle = !slot.writing;
            slot.dropped = !writer_idle;
            // Freed once the lock is let go.
            let waiting = slot.next.take();
            drop(slot);
            drop(waiting);
            return Offer::Dropped { writer_idle };
        }
        slot.next = Some(WindowOutput::Frame(frame));
        slot.dropped = false;
        drop(slot);
        self.to_write.notify_one();
        Offer::Sent
    }

    /// A goodbye in place of whatever frame waits, and then nothing more: the writer ends after it.
    /// A copy that waits still goes first.
    fn say(&self, why: Bye) {
        let mut slot = lock(&self.state);
        if slot.closed {
            return;
        }
        let waiting = slot.next.replace(WindowOutput::Bye(why));
        slot.closed = true;
        drop(slot);
        drop(waiting);
        self.to_write.notify_one();
    }

    /// A copy for the window's terminal, behind the ones that wait. False when it cannot go: the
    /// window is gone or was told goodbye, the text is over [`MAX_COPY`], or [`MAX_WAITING_COPIES`]
    /// wait already.
    fn copy(&self, text: String) -> bool {
        if text.len() > MAX_COPY {
            return false;
        }
        let mut slot = lock(&self.state);
        if slot.closed || slot.copies.len() >= MAX_WAITING_COPIES {
            return false;
        }
        slot.copies.push_back(text);
        drop(slot);
        self.to_write.notify_one();
        true
    }

    /// The window is gone: what waits is dropped and the writer ends. A goodbye that waits still goes.
    fn close(&self) {
        let mut slot = lock(&self.state);
        slot.closed = true;
        let copies = std::mem::take(&mut slot.copies);
        let waiting = match slot.next {
            Some(WindowOutput::Bye(_)) => None,
            _ => slot.next.take(),
        };
        drop(slot);
        drop(waiting);
        drop(copies);
        self.to_write.notify_one();
        self.idle.notify_all();
    }

    fn wait_idle(&self, deadline: Instant) -> bool {
        let mut slot = lock(&self.state);
        loop {
            if slot.next.is_none() && slot.copies.is_empty() && !slot.writing {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            slot = self.idle.wait_timeout(slot, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Wakes the player's loop, if it has given a waker. Never called with a lock of the link or a
    /// slot held.
    fn wake_loop(&self) {
        wake(&self.waker);
    }
}

/// The front of `bytes` that goes in one message of at most `limit` bytes: the whole of it when it
/// fits, else up to the last escape sequence that starts in its final 64 bytes (the next piece
/// starts with a whole sequence), else up to the last character boundary.
fn cut(bytes: &[u8], limit: usize) -> usize {
    if bytes.len() <= limit {
        return bytes.len();
    }
    // A sequence the player writes is far shorter than that.
    let from = limit.saturating_sub(64);
    if let Some(i) = bytes[from..limit].iter().rposition(|&b| b == 0x1b) {
        if from + i > 0 {
            return from + i;
        }
    }
    let mut at = limit;
    while at > 0 && bytes[at] & 0xC0 == 0x80 {
        at -= 1;
    }
    // Never nothing: a piece of no length would not end.
    at.max(1)
}

/// `bytes` in pieces of at most `limit` bytes each, cut by [`cut`].
fn pieces(bytes: &[u8], limit: usize) -> impl Iterator<Item = &[u8]> {
    let mut rest = bytes;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let (piece, after) = rest.split_at(cut(rest, limit));
        rest = after;
        Some(piece)
    })
}

/// Writes one message and flushes it. A frame over [`MAX_FRAME`] goes as several: the window writes
/// the frames to its terminal in order as it reads them, so where a screen is cut does not show.
/// Even the biggest screen allowed ([`MAX_COLUMNS`] by [`MAX_ROWS`]) can pass that, in colour, and
/// a frame that cannot be written must not be taken for a broken connection.
fn write_message(out: &mut impl Write, message: &WindowOutput) -> io::Result<()> {
    match message {
        WindowOutput::Frame(bytes) if bytes.len() > MAX_FRAME => {
            for piece in pieces(bytes, MAX_FRAME) {
                write_output(out, &WindowOutput::Frame(piece.to_vec()))?;
            }
        }
        other => write_output(out, other)?,
    }
    out.flush()
}

/// The writer thread of one attach: the only one that writes to the window's connection. It takes
/// each message from the slot (a copy that waits before a frame) and writes it, and ends after a
/// goodbye, a failed write, or the slot's closing.
fn write_to_window(slot: Arc<Slot>, mut out: Box<dyn Write + Send>) {
    loop {
        let message = {
            let mut state = lock(&slot.state);
            loop {
                if let Some(text) = state.copies.pop_front() {
                    state.writing = true;
                    break WindowOutput::Copy(text);
                }
                if let Some(message) = state.next.take() {
                    state.writing = true;
                    break message;
                }
                if state.closed {
                    drop(state);
                    slot.idle.notify_all();
                    return;
                }
                state = slot.to_write.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        let goodbye = matches!(message, WindowOutput::Bye(_));
        let written = write_message(&mut out, &message).is_ok();
        drop(message);
        let caught_up = {
            let mut state = lock(&slot.state);
            state.writing = false;
            if !written {
                // The window is gone, or its connection broke: nothing more is sent, and nobody asks
                // for redraws for a screen that cannot take them. The connection's own thread
                // notices and detaches.
                state.closed = true;
                state.next = None;
                state.copies.clear();
            }
            let caught_up = written && !state.closed && state.next.is_none() && state.dropped;
            if caught_up {
                state.dropped = false;
            }
            caught_up
        };
        slot.idle.notify_all();
        if caught_up {
            slot.wake_loop();
        }
        if goodbye || !written {
            return;
        }
    }
}

impl WindowLink {
    /// A link with no window attached.
    pub fn new() -> WindowLink {
        WindowLink(Arc::new(Shared {
            state: Mutex::new(State { next_id: 1, size: DEFAULT_SIZE, window: None, farewell: None }),
            redraw: AtomicBool::new(false),
            waker: Arc::new(Mutex::new(None)),
        }))
    }

    /// A link with a window attached that discards every frame, for tests of the player's loop.
    pub fn attached_for_tests(width: u16, height: u16) -> WindowLink {
        let link = WindowLink::new();
        {
            let mut state = lock(&link.0.state);
            let id = state.next_id;
            state.next_id += 1;
            state.size = clamp((width, height));
            state.window = Some(Window { id, slot: None });
        }
        link.0.redraw.store(true, Ordering::Release);
        link
    }

    /// Attaches a window: `out` is its connection, and `width` and `height` its size in cells. The
    /// window that had the screen is sent [`Bye::OpenedElsewhere`] and is drawn for no more; it must
    /// end on that, as after [`WindowLink::bye`], for this link does not close its connection. The
    /// player draws the whole screen next ([`WindowLink::take_redraw`]). Returns the window's id,
    /// for [`WindowLink::detach`] and [`WindowLink::resize`].
    pub fn attach(&self, out: Box<dyn Write + Send>, width: u16, height: u16) -> u64 {
        let slot = Arc::new(Slot::new(Arc::clone(&self.0.waker)));
        let writer = Arc::clone(&slot);
        if std::thread::Builder::new().name("window-writer".into()).spawn(move || write_to_window(writer, out)).is_err() {
            // No thread to write with: this window is shown nothing, as one that stopped reading.
            slot.close();
        }
        self.install(slot, width, height)
    }

    /// Makes the window whose frames wait in `slot` the one attached, at this size. The one that
    /// had the screen is sent [`Bye::OpenedElsewhere`], and a whole draw is wanted.
    fn install(&self, slot: Arc<Slot>, width: u16, height: u16) -> u64 {
        let (id, before) = {
            let mut state = lock(&self.0.state);
            let id = state.next_id;
            state.next_id += 1;
            state.size = clamp((width, height));
            let before = state.window.replace(Window { id, slot: Some(slot) });
            (id, before)
        };
        self.0.redraw.store(true, Ordering::Release);
        if let Some(slot) = before.and_then(|w| w.slot) {
            slot.say(Bye::OpenedElsewhere);
        }
        id
    }

    /// The window `id` is gone (its connection ended). True when it was the one attached: nothing
    /// is drawn for it any more. False when it had been replaced already, or told goodbye.
    pub fn detach(&self, id: u64) -> bool {
        let window = {
            let mut state = lock(&self.0.state);
            if state.window.as_ref().is_some_and(|w| w.id == id) {
                state.window.take()
            } else {
                None
            }
        };
        match window {
            Some(window) => {
                if let Some(slot) = window.slot {
                    slot.close();
                }
                true
            }
            None => false,
        }
    }

    /// Whether a window has the screen.
    pub fn attached(&self) -> bool {
        lock(&self.0.state).window.is_some()
    }

    /// Whether the window `id` is the one that has the screen: what a window sends after another
    /// took it is nobody's.
    pub fn has_screen(&self, id: u64) -> bool {
        lock(&self.0.state).window.as_ref().is_some_and(|w| w.id == id)
    }

    /// The window's size in cells (its last size when none is attached), at most
    /// [`MAX_COLUMNS`] by [`MAX_ROWS`].
    pub fn size(&self) -> (u16, u16) {
        lock(&self.0.state).size
    }

    /// The window `id` is now this big. Only the window that has the screen is heard. The player
    /// draws the whole screen next.
    pub fn resize(&self, id: u64, width: u16, height: u16) {
        {
            let mut state = lock(&self.0.state);
            if !state.window.as_ref().is_some_and(|w| w.id == id) {
                return;
            }
            state.size = clamp((width, height));
        }
        self.0.redraw.store(true, Ordering::Release);
    }

    /// Whether a whole redraw is wanted, once: after an attach, a resize, or a frame that was
    /// dropped. The loop then clears the terminal (so ratatui draws every cell) and draws.
    pub fn take_redraw(&self) -> bool {
        self.0.redraw.swap(false, Ordering::AcqRel)
    }

    /// Says goodbye to the window attached, if any, and lets it go: it is sent `why`, and nothing
    /// after it. The window must end on the goodbye: its connection is not closed from here. The
    /// thread that reads the window's input waits in that read and cannot be woken to close it, so
    /// the connection stays open until the window closes its end, and a window that does not close
    /// keeps that thread and a pipe instance. Returns at once; the goodbye is written by the
    /// window's writer thread ([`WindowLink::wait_written`] waits for it).
    pub fn bye(&self, why: Bye) {
        let mut state = lock(&self.0.state);
        let Some(slot) = state.window.take().and_then(|w| w.slot) else { return };
        state.farewell = Some(Arc::clone(&slot));
        drop(state);
        slot.say(why);
    }

    /// Waits until the writer has written what waits for it, at most `within`, as a player that is
    /// about to exit does so that its goodbye is not lost. False when it ran out: a window that
    /// has stopped reading.
    pub fn wait_written(&self, within: Duration) -> bool {
        let (window, farewell) = {
            let state = lock(&self.0.state);
            (state.window.as_ref().and_then(|w| w.slot.clone()), state.farewell.clone())
        };
        let deadline = Instant::now() + within;
        window.into_iter().chain(farewell).all(|slot| slot.wait_idle(deadline))
    }

    /// What wakes the player's loop when a window that fell behind needs a whole redraw and no
    /// frame will be sent to ask for it: from the writer's thread when the window has caught up, and
    /// from the loop's own when a frame is dropped with no write under way. Without it the redraw is
    /// left until the next key. It posts to the loop's inbox and never waits.
    pub fn set_waker(&self, waker: Waker) {
        *lock(&self.0.waker) = Some(waker);
    }

    /// Hands `text` to the window attached, for its terminal to put on the clipboard ([`osc52`]
    /// written by the window, outside the frames). It waits in a queue of its own, so a frame that
    /// is dropped never takes it along, and never waits for the window: one push, never a write.
    /// False when no window will be sent it: none is attached, it is gone or told goodbye, the text
    /// is over [`MAX_COPY`], or the window has stopped reading with copies waiting. (A window made
    /// by [`WindowLink::attached_for_tests`] takes it and discards it, as it does frames.)
    ///
    /// [`osc52`]: prestissimo_protocol::window::osc52
    pub fn send_copy(&self, text: String) -> bool {
        let state = lock(&self.0.state);
        match state.window.as_ref() {
            None => false,
            Some(Window { slot: None, .. }) => text.len() <= MAX_COPY,
            Some(Window { slot: Some(slot), .. }) => slot.copy(text),
        }
    }

    /// Hands a frame to the writer: one swap of the slot (or a frame added to the one that waits),
    /// never a write.
    fn send_frame(&self, frame: Vec<u8>) {
        self.send_frame_within(frame, MAX_FRAME);
    }

    /// [`WindowLink::send_frame`], adding to a frame that waits only up to `limit` bytes.
    fn send_frame_within(&self, frame: Vec<u8>, limit: usize) {
        let offer = {
            let state = lock(&self.0.state);
            let Some(slot) = state.window.as_ref().and_then(|w| w.slot.as_ref()) else { return };
            slot.offer(frame, limit)
        };
        if let Offer::Dropped { writer_idle } = offer {
            self.0.redraw.store(true, Ordering::Release);
            if writer_idle {
                // The loop draws on, and finds the whole redraw asked for. Waking it posts to its
                // inbox and never waits, so the loop's own thread may do it.
                wake(&self.0.waker);
            }
        }
    }

    /// Whether a frame waits for the writer to take it.
    #[cfg(test)]
    fn queued(&self) -> bool {
        let slot = lock(&self.0.state).window.as_ref().and_then(|w| w.slot.clone());
        slot.is_some_and(|slot| lock(&slot.state).next.is_some())
    }
}

impl Default for WindowLink {
    fn default() -> WindowLink {
        WindowLink::new()
    }
}

impl fmt::Debug for WindowLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowLink").field("attached", &self.attached()).field("size", &self.size()).finish()
    }
}

/// The ratatui backend the player draws on. It writes ANSI into a frame, and [`Backend::flush`]
/// hands the frame to the writer thread of the window attached ([`WindowLink`]). Its size is the
/// window's. A frame with nothing in it (ratatui found no difference, and the cursor is as it was)
/// is not sent.
///
/// After [`WindowLink::take_redraw`] the loop must clear the terminal, as ratatui's way of drawing
/// everything again: that also makes the backend forget what it knows of the window's cursor.
///
/// A frame clears the window's screen once at most. ratatui clears again when the window's size
/// changed since it last drew (the clear the loop asks for, then the one a new size brings), and
/// again when the window got narrower; a clear that follows another with nothing drawn between is
/// not sent.
pub struct WindowBackend {
    link: WindowLink,
    /// The ANSI text of the draw in progress.
    frame: Vec<u8>,
    /// Whether the window's cursor is shown, when known.
    cursor_shown: Option<bool>,
    /// Where the window's cursor is, when known.
    cursor_at: Option<Position>,
    /// Whether the draw in progress clears the whole screen and has drawn nothing since: the
    /// window's screen is blank at that point of the frame, and a second clear would do nothing.
    blank: bool,
}

impl WindowBackend {
    pub fn new(link: WindowLink) -> WindowBackend {
        WindowBackend { link, frame: Vec::new(), cursor_shown: None, cursor_at: None, blank: false }
    }
}

/// A `fmt::Write` that appends to bytes.
struct Bytes<'a>(&'a mut Vec<u8>);

impl fmt::Write for Bytes<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

/// Appends a command's ANSI text. This is `Command::write_ansi`, which holds no console state, and
/// not `queue!`, which on Windows picks console calls when it finds the console unfit for ANSI.
fn put(out: &mut Vec<u8>, command: impl Command) {
    // Appending to bytes cannot fail.
    let _ = command.write_ansi(&mut Bytes(out));
}

/// The attributes ratatui has, with the ones that switch them on.
const ATTRIBUTES: [(Modifier, Attribute); 9] = [
    (Modifier::BOLD, Attribute::Bold),
    (Modifier::DIM, Attribute::Dim),
    (Modifier::ITALIC, Attribute::Italic),
    (Modifier::UNDERLINED, Attribute::Underlined),
    (Modifier::SLOW_BLINK, Attribute::SlowBlink),
    (Modifier::RAPID_BLINK, Attribute::RapidBlink),
    (Modifier::REVERSED, Attribute::Reverse),
    (Modifier::HIDDEN, Attribute::Hidden),
    (Modifier::CROSSED_OUT, Attribute::CrossedOut),
];

fn term_color(color: Color) -> Term {
    match color {
        Color::Reset => Term::Reset,
        Color::Black => Term::Black,
        Color::Red => Term::DarkRed,
        Color::Green => Term::DarkGreen,
        Color::Yellow => Term::DarkYellow,
        Color::Blue => Term::DarkBlue,
        Color::Magenta => Term::DarkMagenta,
        Color::Cyan => Term::DarkCyan,
        Color::Gray => Term::Grey,
        Color::DarkGray => Term::DarkGrey,
        Color::LightRed => Term::Red,
        Color::LightGreen => Term::Green,
        Color::LightYellow => Term::Yellow,
        Color::LightBlue => Term::Blue,
        Color::LightMagenta => Term::Magenta,
        Color::LightCyan => Term::Cyan,
        Color::White => Term::White,
        Color::Rgb(r, g, b) => Term::Rgb { r, g, b },
        Color::Indexed(i) => Term::AnsiValue(i),
    }
}

impl Backend for WindowBackend {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut content = content.peekable();
        if content.peek().is_none() {
            return Ok(());
        }
        self.blank = false;
        let out = &mut self.frame;
        let (mut fg, mut bg, mut underline) = (Color::Reset, Color::Reset, Color::Reset);
        let mut modifier = Modifier::empty();
        let mut last: Option<(u16, u16)> = None;
        for (x, y, cell) in content {
            // The cursor moves along by itself after a cell. Anywhere else it is moved, and after
            // a wide character too, so a terminal that counts it differently cannot shift the line.
            if !matches!(last, Some((lx, ly)) if ly == y && lx.checked_add(1) == Some(x)) {
                put(out, MoveTo(x, y));
            }
            last = Some((x, y));
            if cell.modifier != modifier {
                // Everything off, then what this cell has: the colours go with it.
                put(out, SetAttribute(Attribute::Reset));
                (fg, bg, underline) = (Color::Reset, Color::Reset, Color::Reset);
                for (flag, attribute) in ATTRIBUTES {
                    if cell.modifier.contains(flag) {
                        put(out, SetAttribute(attribute));
                    }
                }
                modifier = cell.modifier;
            }
            if cell.fg != fg || cell.bg != bg {
                put(out, SetColors(Colors::new(term_color(cell.fg), term_color(cell.bg))));
                (fg, bg) = (cell.fg, cell.bg);
            }
            if cell.underline_color != underline {
                put(out, SetUnderlineColor(term_color(cell.underline_color)));
                underline = cell.underline_color;
            }
            out.extend_from_slice(cell.symbol().as_bytes());
        }
        // The window's pen is left as it was found, so the next frame starts clean.
        if modifier != Modifier::empty() || fg != Color::Reset || bg != Color::Reset || underline != Color::Reset {
            put(out, SetAttribute(Attribute::Reset));
            if underline != Color::Reset {
                put(out, SetUnderlineColor(Term::Reset));
            }
        }
        // Where the cursor ended up is the last cell's, which terminals disagree on for wide ones.
        self.cursor_at = None;
        Ok(())
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        if self.cursor_shown != Some(false) {
            put(&mut self.frame, Hide);
            self.cursor_shown = Some(false);
        }
        Ok(())
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        if self.cursor_shown != Some(true) {
            put(&mut self.frame, Show);
            self.cursor_shown = Some(true);
        }
        Ok(())
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        Ok(self.cursor_at.unwrap_or(Position::ORIGIN))
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        let position = position.into();
        if self.cursor_at != Some(position) {
            put(&mut self.frame, MoveTo(position.x, position.y));
            self.cursor_at = Some(position);
        }
        Ok(())
    }

    fn clear(&mut self) -> io::Result<()> {
        self.clear_region(ClearType::All)
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        let region = match clear_type {
            ClearType::All => TermClear::All,
            ClearType::AfterCursor => TermClear::FromCursorDown,
            ClearType::BeforeCursor => TermClear::FromCursorUp,
            ClearType::CurrentLine => TermClear::CurrentLine,
            ClearType::UntilNewLine => TermClear::UntilNewLine,
        };
        let whole = matches!(clear_type, ClearType::All);
        // A whole clear of a screen this frame has already cleared, and drawn nothing on since,
        // changes nothing in the window: it is left out.
        if !(whole && self.blank) {
            put(&mut self.frame, Clear(region));
        }
        self.cursor_at = None;
        if whole {
            // A whole clear is where a window that attached, or fell behind, starts again.
            self.cursor_shown = None;
            self.blank = true;
        }
        Ok(())
    }

    fn size(&self) -> io::Result<Size> {
        let (width, height) = self.link.size();
        Ok(Size::new(width, height))
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        Ok(WindowSize { columns_rows: self.size()?, pixels: Size::new(0, 0) })
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.frame.is_empty() {
            return Ok(());
        }
        // The next frame is about as long as this one. It clears the screen if it needs to: this
        // one may never reach the window.
        self.blank = false;
        let next = Vec::with_capacity(self.frame.len().min(1 << 20));
        self.link.send_frame(std::mem::replace(&mut self.frame, next));
        Ok(())
    }
}

/// A key the window sent, as the event crossterm reports for the same press.
pub fn key_event(key: Key) -> KeyEvent {
    let code = match key.code {
        KeyCode::Backspace => TermKeyCode::Backspace,
        KeyCode::Enter => TermKeyCode::Enter,
        KeyCode::Left => TermKeyCode::Left,
        KeyCode::Right => TermKeyCode::Right,
        KeyCode::Up => TermKeyCode::Up,
        KeyCode::Down => TermKeyCode::Down,
        KeyCode::Home => TermKeyCode::Home,
        KeyCode::End => TermKeyCode::End,
        KeyCode::PageUp => TermKeyCode::PageUp,
        KeyCode::PageDown => TermKeyCode::PageDown,
        KeyCode::Tab => TermKeyCode::Tab,
        KeyCode::BackTab => TermKeyCode::BackTab,
        KeyCode::Delete => TermKeyCode::Delete,
        KeyCode::Insert => TermKeyCode::Insert,
        KeyCode::F(n) => TermKeyCode::F(n),
        KeyCode::Char(c) => TermKeyCode::Char(c),
        KeyCode::Null => TermKeyCode::Null,
        KeyCode::Esc => TermKeyCode::Esc,
        KeyCode::CapsLock => TermKeyCode::CapsLock,
        KeyCode::ScrollLock => TermKeyCode::ScrollLock,
        KeyCode::NumLock => TermKeyCode::NumLock,
        KeyCode::PrintScreen => TermKeyCode::PrintScreen,
        KeyCode::Pause => TermKeyCode::Pause,
        KeyCode::Menu => TermKeyCode::Menu,
        KeyCode::KeypadBegin => TermKeyCode::KeypadBegin,
    };
    let kind = match key.kind {
        KeyKind::Press => KeyEventKind::Press,
        KeyKind::Repeat => KeyEventKind::Repeat,
        KeyKind::Release => KeyEventKind::Release,
    };
    KeyEvent::new_with_kind(code, KeyModifiers::from_bits_truncate(key.modifiers), kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use prestissimo_protocol::window::{read_output, Bye, WindowOutput};
    use ratatui::backend::TestBackend;
    use ratatui::style::{Color, Modifier, Style};
    use ratatui::text::Span;
    use ratatui::widgets::Paragraph;
    use ratatui::Terminal;
    use std::io::{self, ErrorKind, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    fn pipe() -> (std::io::PipeReader, std::io::PipeWriter) {
        std::io::pipe().unwrap()
    }

    /// The next message the window would read, within a few seconds (a window that is sent nothing
    /// fails the test and does not hang it). An error is the end of the connection.
    fn read_one(reader: &mut std::io::PipeReader) -> io::Result<WindowOutput> {
        let mut reader = reader.try_clone().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read_output(&mut reader));
        });
        rx.recv_timeout(Duration::from_secs(5)).expect("the window was sent nothing within 5 s")
    }

    fn frame_text(reader: &mut std::io::PipeReader) -> String {
        match read_one(reader) {
            Ok(WindowOutput::Frame(bytes)) => String::from_utf8(bytes).expect("a frame is UTF-8 here"),
            other => panic!("a frame was expected: {other:?}"),
        }
    }

    fn terminal(link: &WindowLink) -> Terminal<WindowBackend> {
        Terminal::new(WindowBackend::new(link.clone())).unwrap()
    }

    /// What the window has been sent so far, kept in memory.
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Sink {
        fn len(&self) -> usize {
            self.0.lock().unwrap().len()
        }
    }

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A window that has stopped reading: each write waits at the gate until the test opens it,
    /// and what got through is kept.
    #[derive(Clone)]
    struct Gate {
        open: Arc<(Mutex<bool>, Condvar)>,
        through: Arc<Mutex<Vec<u8>>>,
    }

    impl Gate {
        fn closed() -> Gate {
            Gate { open: Arc::new((Mutex::new(false), Condvar::new())), through: Arc::default() }
        }
        fn open(&self) {
            *self.open.0.lock().unwrap() = true;
            self.open.1.notify_all();
        }
        fn through(&self) -> Vec<u8> {
            self.through.lock().unwrap().clone()
        }
    }

    impl Write for Gate {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut open = self.open.0.lock().unwrap();
            while !*open {
                open = self.open.1.wait(open).unwrap();
            }
            drop(open);
            self.through.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A window whose end of the connection is gone.
    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Plays terminal bytes onto a grid as a terminal would: moves, clears and prints, each
    /// character taking as many columns as it is wide. Colours and the cursor's look are skipped.
    fn play(ansi: &str, width: usize, height: usize) -> Vec<Vec<char>> {
        let blank = vec![vec![' '; width]; height];
        let mut grid = blank.clone();
        let (mut row, mut col) = (0usize, 0usize);
        let mut chars = ansi.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                assert_eq!(chars.next(), Some('['), "only CSI sequences are sent");
                let mut params = String::new();
                let last = loop {
                    let c = chars.next().expect("a sequence that ends");
                    if ('@'..='~').contains(&c) {
                        break c;
                    }
                    params.push(c);
                };
                match last {
                    'H' => {
                        let mut at = params.split(';').map(|n| n.parse::<usize>().unwrap_or(1));
                        row = at.next().unwrap_or(1) - 1;
                        col = at.next().unwrap_or(1) - 1;
                    }
                    'J' if params == "2" => grid = blank.clone(),
                    _ => {}
                }
            } else if !c.is_control() {
                if row < height && col < width {
                    grid[row][col] = c;
                }
                col += Span::raw(c.to_string()).width();
            }
        }
        grid
    }

    /// Frames that change every cell, so each one is a full screen of bytes.
    fn draw_full(terminal: &mut Terminal<WindowBackend>, i: usize) {
        terminal
            .draw(|f| {
                let area = f.area();
                let buf = f.buffer_mut();
                for y in 0..area.height {
                    for x in 0..area.width {
                        buf[(x, y)].set_char((b'a' + ((i + x as usize + y as usize) % 26) as u8) as char);
                    }
                }
            })
            .unwrap();
    }

    /// Waits until the writer has taken what waits for it.
    fn wait_until_taken(link: &WindowLink) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while link.queued() {
            assert!(Instant::now() < deadline, "the writer never took the frame");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_frame_reaches_the_window_as_ansi() {
        let (mut reader, writer) = pipe();
        let link = WindowLink::new();
        link.attach(Box::new(writer), 40, 5);
        let mut terminal = terminal(&link);
        terminal.draw(|f| f.render_widget(Paragraph::new("hello"), f.area())).unwrap();
        let text = frame_text(&mut reader);
        assert!(text.contains("hello"), "{text:?}");
        assert!(text.contains("\x1b["), "cursor moves and colours are escape sequences: {text:?}");
    }

    /// A whole redraw clears the window's screen once. The loop clears the terminal for it, and
    /// ratatui clears again when the window is not the size it last drew at (and once more when
    /// the window is narrower): what follows the first clear, with nothing drawn between, is not
    /// sent. A frame is its own: the one after has its clear too.
    #[test]
    fn a_whole_redraw_clears_the_screen_once_at_any_size() {
        let clears = |text: &str| text.matches("\x1b[2J").count();
        // The terminal is made at the link's size before a window attaches (80 by 24): the window
        // is the same size, wider, taller, narrower and shorter.
        for (width, height) in [(80, 24), (200, 60), (80, 40), (30, 5), (40, 24)] {
            let (mut reader, writer) = pipe();
            let link = WindowLink::new();
            let mut terminal = terminal(&link);
            link.attach(Box::new(writer), width, height);
            assert!(link.take_redraw(), "an attach asks for a whole draw");
            terminal.clear().unwrap();
            terminal.draw(|f| f.render_widget(Paragraph::new("hello"), f.area())).unwrap();
            let text = frame_text(&mut reader);
            assert!(text.contains("hello"), "{width}x{height}: {text:?}");
            assert_eq!(clears(&text), 1, "{width}x{height}: {text:?}");
        }

        let (mut reader, writer) = pipe();
        let link = WindowLink::new();
        link.attach(Box::new(writer), 40, 5);
        let mut backend = WindowBackend::new(link);
        let cell = Cell::new("x");
        backend.clear_region(ClearType::All).unwrap();
        backend.clear_region(ClearType::All).unwrap();
        backend.draw(std::iter::once((0, 0, &cell))).unwrap();
        // Something was drawn since the clear: this one is sent.
        backend.clear_region(ClearType::All).unwrap();
        backend.flush().unwrap();
        let text = frame_text(&mut reader);
        assert_eq!(clears(&text), 2, "{text:?}");
        backend.clear_region(ClearType::All).unwrap();
        backend.clear_region(ClearType::All).unwrap();
        backend.flush().unwrap();
        let text = frame_text(&mut reader);
        assert_eq!(clears(&text), 1, "the frame after has its own clear: {text:?}");
        // Other clears are never left out.
        backend.clear_region(ClearType::All).unwrap();
        backend.clear_region(ClearType::CurrentLine).unwrap();
        backend.flush().unwrap();
        let text = frame_text(&mut reader);
        assert_eq!((clears(&text), text.matches("\x1b[2K").count()), (1, 1), "{text:?}");
    }

    #[test]
    fn wide_characters_reach_the_window_intact() {
        let (mut reader, writer) = pipe();
        let link = WindowLink::new();
        link.attach(Box::new(writer), 20, 2);
        let line = "漢字 song 🎵|";
        let mut ours = terminal(&link);
        ours.draw(|f| f.render_widget(Paragraph::new(line), f.area())).unwrap();
        let text = frame_text(&mut reader);
        for each in ["漢", "字", "song", "🎵", "|"] {
            assert!(text.contains(each), "{each} is in the frame: {text:?}");
        }
        // The column the bar lands in, as the window's terminal plays the frame, is the column
        // the buffer ratatui draws into has it in.
        let mut theirs = Terminal::new(TestBackend::new(20, 2)).unwrap();
        theirs.draw(|f| f.render_widget(Paragraph::new(line), f.area())).unwrap();
        let buffer = theirs.backend().buffer();
        let want = (0..20).find(|&x| buffer[(x, 0)].symbol() == "|").expect("the bar is drawn");
        let grid = play(&text, 20, 2);
        assert_eq!(grid[0].iter().position(|&c| c == '|'), Some(want as usize), "{text:?}");
        assert_eq!(grid[0].iter().position(|&c| c == '字'), Some(2));
        assert_eq!(grid[0].iter().position(|&c| c == '🎵'), Some(10));
    }

    #[test]
    fn a_window_that_stops_reading_never_holds_up_drawing() {
        // A reader that never reads: the pipe fills at the first frame and the writer stays in its write.
        let (reader, writer) = pipe();
        let link = WindowLink::new();
        let id = link.attach(Box::new(writer), 200, 60);
        assert!(link.take_redraw(), "an attach asks for a whole draw");
        let mut terminal = terminal(&link);
        let (mut slowest, all) = (Duration::ZERO, Instant::now());
        for i in 0..1000 {
            let t = Instant::now();
            draw_full(&mut terminal, i);
            slowest = slowest.max(t.elapsed());
        }
        let all = all.elapsed();
        eprintln!("1,000 full 200x60 frames to a window that never reads: {all:?} in all, the slowest {slowest:?}");
        assert!(slowest < Duration::from_millis(50), "one draw took {slowest:?}");
        assert!(all < Duration::from_secs(2), "1,000 draws took {all:?}");
        assert!(link.take_redraw(), "the frames it could not send are made up by a whole redraw");
        // Reading again lets the writer finish what it was in the middle of.
        let reading = std::thread::spawn(move || {
            let mut reader = reader;
            let mut frames = 0;
            while let Ok(WindowOutput::Frame(_)) = read_output(&mut reader) {
                frames += 1;
            }
            frames
        });
        assert!(link.wait_written(Duration::from_secs(10)), "the writer caught up once the window read");
        assert!(link.detach(id));
        assert!(reading.join().unwrap() >= 1, "the window got the frames that were not dropped");
    }

    #[test]
    fn a_window_that_catches_up_wakes_the_loop_for_the_whole_redraw() {
        let gate = Gate::closed();
        let link = WindowLink::new();
        link.attach(Box::new(gate.clone()), 200, 60);
        let woken = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&woken);
        link.set_waker(Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        }));
        assert!(link.take_redraw(), "an attach asks for a whole draw");
        let mut terminal = terminal(&link);
        draw_full(&mut terminal, 0);
        wait_until_taken(&link); // the writer is in the middle of it, at the gate
        draw_full(&mut terminal, 1); // waits in the slot
        assert!(!link.take_redraw(), "nothing was dropped yet");
        draw_full(&mut terminal, 2); // finds the slot full: both are dropped
        assert!(!link.queued(), "neither frame waits");
        assert_eq!(woken.load(Ordering::SeqCst), 0, "a window that is not reading wakes nobody");
        gate.open();
        let deadline = Instant::now() + Duration::from_secs(10);
        while woken.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the loop was never woken after the window caught up");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(link.wait_written(Duration::from_secs(5)));
        assert_eq!(woken.load(Ordering::SeqCst), 1, "one wake for the one drop");
        assert!(link.take_redraw(), "the dropped frames ask for a whole draw");
        assert!(!link.take_redraw(), "once");
        // Only the frame it was in the middle of reached the window.
        let sent = gate.through();
        let mut all = io::Cursor::new(&sent);
        let mut frames = 0;
        while read_output(&mut all).is_ok() {
            frames += 1;
        }
        assert_eq!(frames, 1, "the two dropped frames never went");
    }

    /// A link with a window attached whose writer thread has not started: nothing takes what is
    /// put in the slot, as when a busy machine takes milliseconds to run a thread that was woken.
    fn attach_with_no_writer_yet(link: &WindowLink, width: u16, height: u16) -> u64 {
        link.install(Arc::new(Slot::new(Arc::clone(&link.0.waker))), width, height)
    }

    /// A waker that counts its calls.
    fn counting(link: &WindowLink) -> Arc<AtomicUsize> {
        let woken = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&woken);
        link.set_waker(Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        }));
        woken
    }

    /// The bytes that wait in the slot, taken as the writer takes them.
    fn take_waiting(link: &WindowLink) -> Option<Vec<u8>> {
        let slot = lock(&link.0.state).window.as_ref().and_then(|w| w.slot.clone())?;
        let waiting = lock(&slot.state).next.take();
        match waiting {
            Some(WindowOutput::Frame(bytes)) => Some(bytes),
            _ => None,
        }
    }

    /// The writer has not been scheduled when the loop draws a second frame (Enter's frame, then the
    /// deferred fill's; a batch of keys, then the deferred work): the window is not behind, so the
    /// second frame goes at the end of the first, as the window would have been sent them one after
    /// the other, and nothing is dropped and no whole redraw asked for.
    #[test]
    fn a_frame_drawn_before_the_writer_took_the_last_joins_it_and_nothing_is_dropped() {
        let (apart, together) = (WindowLink::new(), WindowLink::new());
        attach_with_no_writer_yet(&apart, 200, 60);
        attach_with_no_writer_yet(&together, 200, 60);
        let woken = counting(&together);
        assert!(apart.take_redraw() && together.take_redraw(), "an attach asks for a whole draw");
        let (mut one, mut two) = (terminal(&apart), terminal(&together));
        // What the window is sent as the writer takes each frame as it comes.
        draw_full(&mut one, 0);
        let first = take_waiting(&apart).expect("the first frame waited");
        draw_full(&mut one, 1);
        let second = take_waiting(&apart).expect("the second frame waited");
        // The writer has taken neither: the two are one message, the same bytes in the same order.
        draw_full(&mut two, 0);
        draw_full(&mut two, 1);
        assert_eq!(take_waiting(&together), Some([first, second].concat()));
        assert_eq!(woken.load(Ordering::SeqCst), 0, "nothing was dropped, so nothing is owed a wake");
        assert!(!together.take_redraw(), "and no whole redraw is asked for");
    }

    #[test]
    fn a_frame_dropped_while_the_writer_holds_none_wakes_the_loop_at_once() {
        let link = WindowLink::new();
        attach_with_no_writer_yet(&link, 200, 60);
        let woken = counting(&link);
        assert!(link.take_redraw(), "an attach asks for a whole draw");
        // Two frames of 100 bytes do not fit in 150: the second finds the slot full.
        link.send_frame_within(vec![b'a'; 100], 150); // waits in the slot: the writer has not taken it
        assert!(link.queued());
        assert!(!link.take_redraw(), "nothing was dropped yet");
        assert_eq!(woken.load(Ordering::SeqCst), 0);
        link.send_frame_within(vec![b'b'; 100], 150); // both are dropped, and no write is in hand
        assert!(!link.queued(), "neither frame waits");
        assert_eq!(woken.load(Ordering::SeqCst), 1, "no write will end to wake the loop, so the drop does");
        assert!(link.take_redraw(), "the dropped frames ask for a whole draw");
        assert!(!link.take_redraw(), "once");
        // The whole draw that follows waits for the writer as any frame, with no wake of its own.
        link.send_frame_within(vec![b'c'; 100], 150);
        assert!(link.queued());
        assert_eq!(woken.load(Ordering::SeqCst), 1);
        assert!(!link.take_redraw());
    }

    #[test]
    fn a_frame_dropped_while_the_writer_is_writing_wakes_the_loop_once_it_has_caught_up() {
        // The same drop, with the writer in the middle of a write: it wakes the loop at the end of
        // that write and not before (a_window_that_catches_up_wakes_the_loop_for_the_whole_redraw
        // holds the other half), so the wake is never owed twice.
        let gate = Gate::closed();
        let link = WindowLink::new();
        link.attach(Box::new(gate.clone()), 200, 60);
        let woken = counting(&link);
        assert!(link.take_redraw());
        let mut terminal = terminal(&link);
        draw_full(&mut terminal, 0);
        wait_until_taken(&link);
        draw_full(&mut terminal, 1);
        draw_full(&mut terminal, 2);
        assert_eq!(woken.load(Ordering::SeqCst), 0, "the writer is busy: it will say when it is done");
        assert!(link.take_redraw());
        gate.open();
        assert!(link.wait_written(Duration::from_secs(5)));
        let deadline = Instant::now() + Duration::from_secs(5);
        while woken.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the loop was never woken");
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(woken.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_frame_too_big_for_one_message_goes_in_pieces_and_the_window_is_kept() {
        let sink = Sink::default();
        let link = WindowLink::new();
        link.attach(Box::new(sink.clone()), 40, 5);
        assert!(link.take_redraw());
        let unit = "\x1b[1;1H漢字 song 🎵\x1b[38;5;1m|";
        let big = unit.repeat(MAX_FRAME / unit.len() + 100);
        assert!(big.len() > MAX_FRAME);
        link.send_frame(big.clone().into_bytes());
        wait_until_taken(&link); // the writer has it in hand, so the next frame waits in the slot as any
        // The window is still there afterwards, and the next frame reaches it.
        let mut terminal = terminal(&link);
        terminal.draw(|f| f.render_widget(Paragraph::new("after"), f.area())).unwrap();
        assert!(link.wait_written(Duration::from_secs(30)));
        let sent = sink.0.lock().unwrap().clone();
        let mut all = io::Cursor::new(&sent);
        let mut frames = Vec::new();
        while let Ok(WindowOutput::Frame(bytes)) = read_output(&mut all) {
            frames.push(bytes);
        }
        let after = String::from_utf8(frames.pop().expect("the frame after the big one")).unwrap();
        assert!(after.contains("after"), "the frame after the big one was sent: {after:?}");
        assert!(frames.len() >= 2, "{} pieces", frames.len());
        for piece in &frames {
            assert!(piece.len() <= MAX_FRAME);
            assert!(std::str::from_utf8(piece).is_ok(), "a piece is cut between characters");
        }
        assert!(frames.concat() == big.as_bytes(), "every byte of the screen reached the window, in order");
        assert!(link.attached(), "a big frame does not close the window");
        assert!(!link.take_redraw(), "and does not drop a frame");
    }

    #[test]
    fn a_frame_is_cut_between_escape_sequences_and_between_characters() {
        let text = "\x1b[1;1H漢字 song 🎵\x1b[38;5;1m|".repeat(20);
        for limit in 30..=200 {
            let pieces: Vec<&[u8]> = pieces(text.as_bytes(), limit).collect();
            assert_eq!(pieces.concat(), text.as_bytes());
            for (i, piece) in pieces.iter().enumerate() {
                assert!(!piece.is_empty() && piece.len() <= limit, "limit {limit}: a piece of {}", piece.len());
                assert!(std::str::from_utf8(piece).is_ok(), "limit {limit}: {piece:?}");
                assert!(i == 0 || piece.starts_with(b"\x1b["), "limit {limit}: a piece starts inside a sequence: {piece:?}");
            }
        }
        // With no escape sequence to cut at, the cut falls between characters.
        let wide = "漢字🎵é".repeat(100);
        for limit in 4..=50 {
            let pieces: Vec<&[u8]> = pieces(wide.as_bytes(), limit).collect();
            assert_eq!(pieces.concat(), wide.as_bytes());
            assert!(pieces.iter().all(|p| !p.is_empty() && p.len() <= limit && std::str::from_utf8(p).is_ok()), "limit {limit}");
        }
        assert_eq!(pieces(b"short", 100).collect::<Vec<_>>(), [b"short".as_slice()]);
        assert_eq!(pieces(b"", 100).count(), 0);
    }

    #[test]
    fn a_second_window_takes_the_screen_and_the_first_is_told() {
        let (mut first, w1) = pipe();
        let (mut second, w2) = pipe();
        let link = WindowLink::new();
        let a = link.attach(Box::new(w1), 80, 24);
        let b = link.attach(Box::new(w2), 100, 30);
        assert_ne!(a, b);
        assert_eq!(read_one(&mut first).unwrap(), WindowOutput::Bye(Bye::OpenedElsewhere));
        assert_eq!(read_one(&mut first).unwrap_err().kind(), ErrorKind::UnexpectedEof, "then its connection ends");
        assert!(link.attached(), "the screen is the second window's");
        assert_eq!(link.size(), (100, 30));
        assert!(!link.detach(a), "the first is gone already: it was not the window");
        assert!(link.attached());
        let mut terminal = terminal(&link);
        terminal.draw(|f| f.render_widget(Paragraph::new("second"), f.area())).unwrap();
        assert!(frame_text(&mut second).contains("second"));
        assert!(link.detach(b));
        assert!(!link.detach(b), "once");
        assert!(!link.attached());
    }

    #[test]
    fn the_size_is_the_windows() {
        let (_reader, writer) = pipe();
        let link = WindowLink::new();
        let id = link.attach(Box::new(writer), 120, 40);
        assert_eq!(link.size(), (120, 40));
        assert!(link.take_redraw(), "an attach asks for a whole draw");
        assert!(!link.take_redraw(), "once");
        link.resize(id, 80, 24);
        assert_eq!(link.size(), (80, 24));
        assert!(link.take_redraw());
        link.resize(id + 1, 10, 10);
        assert_eq!(link.size(), (80, 24), "only the window that has the screen sizes it");
        assert!(!link.take_redraw());
        // The terminal ratatui draws on follows the link.
        let mut terminal = terminal(&link);
        assert_eq!(terminal.size().unwrap(), ratatui::layout::Size::new(80, 24));
        link.resize(id, 100, 30);
        terminal.draw(|f| assert_eq!((f.area().width, f.area().height), (100, 30))).unwrap();
        // With no window at all, the size is the last one.
        assert!(link.detach(id));
        assert_eq!(link.size(), (100, 30));
        let backend = WindowBackend::new(link);
        assert_eq!(ratatui::backend::Backend::size(&backend).unwrap(), ratatui::layout::Size::new(100, 30));
    }

    /// A key the window sent comes back as the event crossterm reports for the same press: the
    /// modifiers by crossterm's own bits, the kind as it was, and a key the player has no use for
    /// (a media key, a modifier alone) as `Null`.
    #[test]
    fn a_key_from_the_window_is_the_event_a_terminal_would_have_reported() {
        let key = |code, modifiers, kind| Key { code, modifiers, kind, pasted: false };
        let ctrl_c = key_event(key(KeyCode::Char('c'), KeyModifiers::CONTROL.bits(), KeyKind::Press));
        assert_eq!(ctrl_c, KeyEvent::new(TermKeyCode::Char('c'), KeyModifiers::CONTROL));
        let held = key_event(key(KeyCode::Down, 0, KeyKind::Repeat));
        assert_eq!((held.code, held.modifiers, held.kind), (TermKeyCode::Down, KeyModifiers::NONE, KeyEventKind::Repeat));
        let released = key_event(key(KeyCode::F(5), (KeyModifiers::SHIFT | KeyModifiers::ALT).bits(), KeyKind::Release));
        assert_eq!((released.code, released.modifiers, released.kind), (TermKeyCode::F(5), KeyModifiers::SHIFT | KeyModifiers::ALT, KeyEventKind::Release));
        // Bits crossterm does not have are dropped, not turned into other modifiers.
        assert_eq!(key_event(key(KeyCode::Tab, 0b1000_0000, KeyKind::Press)).modifiers, KeyModifiers::NONE);
        // Every key the protocol names maps to the one of the same name.
        let named = [
            (KeyCode::Backspace, TermKeyCode::Backspace),
            (KeyCode::Enter, TermKeyCode::Enter),
            (KeyCode::Left, TermKeyCode::Left),
            (KeyCode::Right, TermKeyCode::Right),
            (KeyCode::Up, TermKeyCode::Up),
            (KeyCode::Down, TermKeyCode::Down),
            (KeyCode::Home, TermKeyCode::Home),
            (KeyCode::End, TermKeyCode::End),
            (KeyCode::PageUp, TermKeyCode::PageUp),
            (KeyCode::PageDown, TermKeyCode::PageDown),
            (KeyCode::Tab, TermKeyCode::Tab),
            (KeyCode::BackTab, TermKeyCode::BackTab),
            (KeyCode::Delete, TermKeyCode::Delete),
            (KeyCode::Insert, TermKeyCode::Insert),
            (KeyCode::Null, TermKeyCode::Null),
            (KeyCode::Esc, TermKeyCode::Esc),
            (KeyCode::CapsLock, TermKeyCode::CapsLock),
            (KeyCode::ScrollLock, TermKeyCode::ScrollLock),
            (KeyCode::NumLock, TermKeyCode::NumLock),
            (KeyCode::PrintScreen, TermKeyCode::PrintScreen),
            (KeyCode::Pause, TermKeyCode::Pause),
            (KeyCode::Menu, TermKeyCode::Menu),
            (KeyCode::KeypadBegin, TermKeyCode::KeypadBegin),
        ];
        for (code, term) in named {
            assert_eq!(key_event(key(code, 0, KeyKind::Press)).code, term);
        }
        assert_eq!(key_event(key(KeyCode::Char('漢'), 0, KeyKind::Press)).code, TermKeyCode::Char('漢'));
    }

    #[test]
    fn a_size_a_window_sends_never_grows_the_screen_without_end() {
        let link = WindowLink::attached_for_tests(u16::MAX, u16::MAX);
        assert_eq!(link.size(), (MAX_COLUMNS, MAX_ROWS));
        link.resize(1, 2000, 1);
        assert_eq!(link.size(), (MAX_COLUMNS, 1));
        link.resize(1, 0, 0);
        assert_eq!(link.size(), (0, 0), "a window of no size is drawn on as such");
        // A real draw on the largest screen allowed holds.
        let link = WindowLink::attached_for_tests(MAX_COLUMNS, MAX_ROWS);
        draw_full(&mut terminal(&link), 3);
    }

    #[test]
    fn an_attach_for_tests_is_attached_and_discards_frames() {
        let link = WindowLink::attached_for_tests(40, 5);
        assert!(link.attached());
        assert_eq!(link.size(), (40, 5));
        assert!(link.take_redraw());
        let mut terminal = terminal(&link);
        for i in 0..50 {
            draw_full(&mut terminal, i);
        }
        assert!(!link.take_redraw(), "frames that go nowhere are not dropped frames");
        assert!(link.wait_written(Duration::from_millis(10)), "nothing waits to be written");
        assert!(link.detach(1));
        assert!(!link.attached());
        // Drawing with nobody attached is harmless too.
        draw_full(&mut terminal, 51);
    }

    #[test]
    fn an_unchanged_screen_sends_nothing_and_a_changed_cell_sends_little() {
        let sink = Sink::default();
        let link = WindowLink::new();
        link.attach(Box::new(sink.clone()), 40, 5);
        let mut terminal = terminal(&link);
        terminal.draw(|f| f.render_widget(Paragraph::new("hello"), f.area())).unwrap();
        assert!(link.wait_written(Duration::from_secs(5)));
        let first = sink.len();
        assert!(first > 0);
        // The same screen again: ratatui finds no difference, the cursor is hidden already.
        terminal.draw(|f| f.render_widget(Paragraph::new("hello"), f.area())).unwrap();
        assert!(link.wait_written(Duration::from_secs(5)));
        assert_eq!(sink.len(), first, "nothing was sent");
        // One cell changes: a move and that character.
        terminal.draw(|f| f.render_widget(Paragraph::new("hellp"), f.area())).unwrap();
        assert!(link.wait_written(Duration::from_secs(5)));
        let sent = sink.len() - first;
        assert!(sent > 0 && sent < 48, "a frame of {sent} bytes for one cell");
    }

    #[test]
    fn colours_and_attributes_reach_the_window() {
        let sink = Sink::default();
        let link = WindowLink::new();
        link.attach(Box::new(sink.clone()), 10, 2);
        let mut terminal = terminal(&link);
        let style = Style::new().fg(Color::Red).bg(Color::Rgb(1, 2, 3)).add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        terminal.draw(|f| f.render_widget(Paragraph::new("x").style(style), f.area())).unwrap();
        assert!(link.wait_written(Duration::from_secs(5)));
        let first = sink.len();
        let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains("38;5;1"), "red: {text:?}");
        assert!(text.contains("48;2;1;2;3"), "the background: {text:?}");
        assert!(text.contains("\x1b[1m"), "bold: {text:?}");
        assert!(text.contains("\x1b[4m"), "underlined: {text:?}");
        assert!(text.rfind("\x1b[0m").unwrap() > text.find("\x1b[1m").unwrap(), "the attributes are reset after the frame: {text:?}");
        // The next frame draws cells with no style at all, and carries none of it.
        terminal.draw(|f| f.render_widget(Paragraph::new("y"), f.area())).unwrap();
        assert!(link.wait_written(Duration::from_secs(5)));
        let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        let second = &text[first..];
        for style in ["38;5;1", "48;2;1;2;3", "\x1b[1m", "\x1b[4m"] {
            assert!(!second.contains(style), "{style} is not in the second frame: {second:?}");
        }
        assert_eq!(play(&text, 10, 2)[0][0], 'y');
    }

    #[test]
    fn a_window_that_has_gone_is_dropped_quietly_and_never_asks_for_redraws() {
        let link = WindowLink::new();
        link.attach(Box::new(Broken), 40, 5);
        assert!(link.take_redraw());
        let mut terminal = terminal(&link);
        draw_full(&mut terminal, 0);
        assert!(link.wait_written(Duration::from_secs(5)), "the writer gave up on the write");
        for i in 1..20 {
            draw_full(&mut terminal, i);
        }
        assert!(!link.take_redraw(), "frames for a window that is gone are dropped without asking for more");
        assert!(link.attached(), "the connection's own thread says when the window is gone, with detach");
    }

    #[test]
    fn a_goodbye_reaches_the_window_before_the_player_goes() {
        let (mut reader, writer) = pipe();
        let link = WindowLink::new();
        let id = link.attach(Box::new(writer), 40, 5);
        link.bye(Bye::Quit);
        assert!(link.wait_written(Duration::from_secs(5)), "the goodbye was written");
        assert_eq!(read_one(&mut reader).unwrap(), WindowOutput::Bye(Bye::Quit));
        assert_eq!(read_one(&mut reader).unwrap_err().kind(), ErrorKind::UnexpectedEof);
        assert!(!link.attached(), "told, it is no longer the window");
        assert!(!link.detach(id));
        link.bye(Bye::Quit); // with none attached: nothing
    }

    #[test]
    fn a_goodbye_replaces_a_frame_that_waits_and_nothing_follows_it() {
        let gate = Gate::closed();
        let link = WindowLink::new();
        link.attach(Box::new(gate.clone()), 200, 60);
        assert!(link.take_redraw());
        let mut terminal = terminal(&link);
        draw_full(&mut terminal, 0);
        wait_until_taken(&link); // the writer is in the middle of the first frame, at the gate
        draw_full(&mut terminal, 1);
        link.bye(Bye::Quit);
        draw_full(&mut terminal, 2);
        assert!(!link.attached() && !link.take_redraw(), "a window that was told goodbye gets no more frames, and none are dropped");
        gate.open();
        assert!(link.wait_written(Duration::from_secs(5)));
        let sent = gate.through();
        let mut all = io::Cursor::new(&sent);
        let mut seen = Vec::new();
        while let Ok(out) = read_output(&mut all) {
            seen.push(matches!(out, WindowOutput::Bye(Bye::Quit)));
        }
        assert_eq!(seen, [false, true], "the frame it was writing, then the goodbye");
    }

    #[test]
    fn the_link_is_a_value_that_clones_and_prints() {
        let link = WindowLink::attached_for_tests(10, 4);
        let other = link.clone();
        assert!(other.attached());
        assert!(format!("{link:?}").contains("10"), "{link:?}");
        assert!(!WindowLink::default().attached());
        assert_eq!(OTHER_BUILD, "This Prestissimo is another build.");
    }

    /// Every message in `bytes`, as the window would read them.
    fn messages(bytes: &[u8]) -> Vec<WindowOutput> {
        let mut all = io::Cursor::new(bytes);
        let mut found = Vec::new();
        while let Ok(message) = read_output(&mut all) {
            found.push(message);
        }
        found
    }

    fn copies(messages: &[WindowOutput]) -> Vec<&str> {
        messages.iter().filter_map(|m| if let WindowOutput::Copy(text) = m { Some(text.as_str()) } else { None }).collect()
    }

    #[test]
    fn a_copy_reaches_the_window_as_its_own_message_between_frames() {
        let (mut reader, writer) = pipe();
        let link = WindowLink::new();
        link.attach(Box::new(writer), 40, 5);
        let mut ours = terminal(&link);
        ours.draw(|f| f.render_widget(Paragraph::new("hello"), f.area())).unwrap();
        assert!(frame_text(&mut reader).contains("hello"));
        assert!(link.send_copy("https://music.apple.com/us/song/x/1".into()), "taken");
        assert_eq!(read_one(&mut reader).unwrap(), WindowOutput::Copy("https://music.apple.com/us/song/x/1".into()));
        // Frames go on after it, whole.
        ours.draw(|f| f.render_widget(Paragraph::new("hellp"), f.area())).unwrap();
        assert!(frame_text(&mut reader).contains('p'));
        assert!(link.wait_written(Duration::from_secs(5)));
    }

    #[test]
    fn a_copy_is_never_dropped_with_a_frame() {
        let gate = Gate::closed();
        let link = WindowLink::new();
        link.attach(Box::new(gate.clone()), 200, 60);
        let mut terminal = terminal(&link);
        draw_full(&mut terminal, 0);
        wait_until_taken(&link); // the writer is in the middle of it, at the gate
        draw_full(&mut terminal, 1); // waits in the slot
        assert!(link.send_copy("one".into()));
        draw_full(&mut terminal, 2); // finds the slot full: both frames are dropped
        assert!(!link.queued(), "neither frame waits");
        assert!(link.send_copy("two".into()));
        gate.open();
        assert!(link.wait_written(Duration::from_secs(10)));
        let sent = messages(&gate.through());
        assert_eq!(copies(&sent), ["one", "two"], "both copies went, in order, though the frames were dropped");
        assert!(matches!(sent[0], WindowOutput::Frame(_)), "the frame it was in the middle of went first");
        assert_eq!(sent.iter().filter(|m| matches!(m, WindowOutput::Frame(_))).count(), 1, "the two dropped frames never went");
        assert!(link.take_redraw(), "the dropped frames still ask for a whole draw");
    }

    #[test]
    fn a_copy_that_waits_goes_before_the_goodbye() {
        let gate = Gate::closed();
        let link = WindowLink::new();
        link.attach(Box::new(gate.clone()), 40, 5);
        let mut terminal = terminal(&link);
        draw_full(&mut terminal, 0);
        wait_until_taken(&link);
        assert!(link.send_copy("last".into()));
        link.bye(Bye::Quit);
        gate.open();
        assert!(link.wait_written(Duration::from_secs(10)));
        let sent = messages(&gate.through());
        assert_eq!(sent.len(), 3, "{sent:?}");
        assert_eq!(sent[1], WindowOutput::Copy("last".into()));
        assert_eq!(sent[2], WindowOutput::Bye(Bye::Quit));
    }

    #[test]
    fn a_copy_that_cannot_go_is_refused() {
        let link = WindowLink::new();
        assert!(!link.send_copy("a".into()), "no window is attached");

        let gate = Gate::closed();
        let id = link.attach(Box::new(gate.clone()), 40, 5);
        assert!(!link.send_copy("x".repeat(MAX_COPY + 1)), "too long for the wire");
        assert!(link.send_copy("x".repeat(MAX_COPY)), "as long as the wire allows");

        // A window that has stopped reading takes a few, then says no: the copy is told as failed.
        let mut taken = 1;
        while link.send_copy("more".into()) {
            taken += 1;
            assert!(taken < 50, "a window that never reads is not given every copy");
        }
        assert!(taken > MAX_WAITING_COPIES / 2 && taken <= MAX_WAITING_COPIES + 2, "{taken} copies were taken");
        gate.open();
        assert!(link.wait_written(Duration::from_secs(10)));
        assert_eq!(copies(&messages(&gate.through())).len(), taken, "every copy that was taken went");

        // A window that is gone takes none, and one that was told goodbye takes none.
        assert!(link.detach(id));
        assert!(!link.send_copy("a".into()));
        let (_reader, writer) = pipe();
        link.attach(Box::new(writer), 40, 5);
        link.bye(Bye::Quit);
        assert!(!link.send_copy("a".into()));
    }

    #[test]
    fn a_window_made_for_tests_takes_a_copy_and_discards_it() {
        let link = WindowLink::attached_for_tests(40, 5);
        assert!(link.send_copy("a".into()));
        assert!(!link.send_copy("x".repeat(MAX_COPY + 1)));
        assert!(link.wait_written(Duration::from_millis(10)));
        link.detach(1);
        assert!(!link.send_copy("a".into()));
    }

    #[test]
    fn a_copy_is_dropped_with_a_window_that_is_gone() {
        let gate = Gate::closed();
        let link = WindowLink::new();
        let id = link.attach(Box::new(gate.clone()), 40, 5);
        draw_full(&mut terminal(&link), 0);
        wait_until_taken(&link);
        assert!(link.send_copy("never".into()));
        assert!(link.detach(id));
        gate.open();
        std::thread::sleep(Duration::from_millis(50));
        assert!(copies(&messages(&gate.through())).is_empty(), "the window was gone before the copy was written");
    }
}
