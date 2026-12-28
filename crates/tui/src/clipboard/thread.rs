//! The clipboard's thread, as the worker that copies sees it: how a copy is handed to the thread,
//! waited for, given up on, and started again when the thread stopped.
//!
//! What is Windows' (the owner window and its message loop) is [`Os`], so the rest runs in tests on
//! a thread that makes no window. Every hand-off between a worker and the thread goes through a
//! [`Claim`], which is waiting, started by the thread or cancelled by the worker, and leaves waiting
//! once. Whichever gets there first decides, and the other finds out:
//!
//! - A copy: the thread makes it only if it started its claim, and the worker gives up on it only
//!   if it cancelled the claim. So a copy the worker told the user had failed is never made
//!   afterwards, and one the thread has begun is never told as failed (and so never also asked of
//!   the window, which would be two writes close together). A worker that finds the copy begun
//!   waits for its answer a little longer ([`Waits::grace`]), and says it could not be checked when
//!   there is none.
//! - The thread itself: it announces its window only if it started its claim, and the worker that
//!   gave up on a slow start cancels it. A thread that comes too late finds the claim cancelled,
//!   destroys the window it made and ends, so none is left running with a window and nobody to
//!   serve.
//! - A thread nobody can send to: the queue of copies is the worker's end of the thread, and when
//!   every end of it is gone ([`serve`] says [`Queue::Disconnected`]) no copy will ever be asked
//!   of the thread again, and nothing knows its window to wake it with. The thread looks at its
//!   queue as it starts (a start the worker let go of just as the thread announced) and at every
//!   wake-up, and ends when there is nobody, destroying its window.

use super::{copy_with, Clipboard, Failure, Outcome, OwnerWindow, Reason};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long a copy waits for the thread's answer: it can wait [`super::OPEN_BUDGET`] and then
/// [`super::READ_BACK_BUDGET`] for another program, and a copy before it may be ahead in the queue.
const ANSWER_WAIT: Duration = Duration::from_secs(5);
/// How long a copy waits for the thread to make its window, when the copy starts the thread.
const START_WAIT: Duration = Duration::from_secs(3);
/// How much longer a thread that has begun its job (made its window, or started a copy) is waited
/// for when the wait is up: both take less than this once begun.
const GRACE: Duration = Duration::from_secs(2);

/// How long the worker waits at each step.
#[derive(Clone, Copy, Debug)]
pub struct Waits {
    /// For the thread to make its window.
    pub start: Duration,
    /// For a copy's answer.
    pub answer: Duration,
    /// For a thread that has begun, past the wait that was up.
    pub grace: Duration,
}

/// The waits a copy makes.
pub const WAITS: Waits = Waits { start: START_WAIT, answer: ANSWER_WAIT, grace: GRACE };

const WAITING: u8 = 0;
const STARTED: u8 = 1;
const CANCELLED: u8 = 2;

/// Which of a worker and the thread has a hand-off: [`Claim::begin`] is the thread's, and
/// [`Claim::cancel`] the worker's. One of them works, once, and the other is told false.
#[derive(Debug)]
pub struct Claim(AtomicU8);

impl Claim {
    pub fn new() -> Arc<Claim> {
        Arc::new(Claim(AtomicU8::new(WAITING)))
    }

    /// The thread takes the job. False when the worker cancelled it first: the thread leaves it.
    pub fn begin(&self) -> bool {
        self.0.compare_exchange(WAITING, STARTED, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    /// The worker gives up on the job. True when it was cancelled before the thread began it: it
    /// will never be made. False when the thread has begun it: the thread owns it, and answers.
    pub fn cancel(&self) -> bool {
        self.0.compare_exchange(WAITING, CANCELLED, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

/// How a thread that was just started tells the worker that started it. It is the thread's.
pub struct Starter {
    ready: mpsc::Sender<Result<isize, Failure>>,
    claim: Arc<Claim>,
}

impl Starter {
    /// The thread has made its window (as a number: a window handle is not `Send`). False when
    /// nobody is waiting for it any more (the worker gave up on a start that took too long, or has
    /// gone): the thread then has no use, and destroys its window and ends.
    pub fn announce(self, window: isize) -> bool {
        self.claim.begin() && self.ready.send(Ok(window)).is_ok()
    }

    /// The thread could not make its window.
    pub fn failed(self, failure: Failure) {
        let _ = self.ready.send(Err(failure));
    }
}

/// One copy, asked of the thread.
pub struct Request {
    /// What to copy. Never logged, never in a `Debug` (this type has none).
    text: String,
    /// Whose it is: the thread's once it has begun it, the worker's once it has cancelled it.
    claim: Arc<Claim>,
    reply: mpsc::Sender<Outcome>,
}

/// What the clipboard thread runs on: Windows' threads and windows, or a stand-in in tests.
pub trait Os {
    /// Starts the clipboard thread. It makes the owner window, and tells `starter` ([`Starter::announce`]);
    /// when that says false it destroys the window and ends. When it cannot make the window it says
    /// so ([`Starter::failed`]) and ends. Otherwise it looks at `copies` once ([`serve`]), then runs
    /// until the player does, and each time [`Os::wake`] is called for its window it makes the
    /// copies in `copies` ([`serve`]). When `serve` says [`Queue::Disconnected`] (nobody can ask it
    /// for a copy any more) it destroys its window and ends.
    fn spawn(&self, copies: mpsc::Receiver<Request>, starter: Starter) -> std::io::Result<()>;
    /// Wakes the thread whose window is `window`, to read its queue of copies. False when it cannot
    /// be (the window is gone).
    fn wake(&self, window: isize) -> bool;
}

/// What [`serve`] found of the queue once the copies in it were made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Queue {
    /// Nothing waits, and a worker may still send to it.
    Open,
    /// Nothing waits, and nothing can send to it any more: every worker that had the thread has
    /// let go of it. The thread has no use, and ends.
    Disconnected,
}

/// Makes the copies waiting in `copies`, one by one, on the clipboard thread. A copy whose worker
/// has cancelled it is left unmade. What was sent before the last sender went is made first.
pub fn serve(copies: &mpsc::Receiver<Request>, clipboard: &mut impl Clipboard) -> Queue {
    loop {
        match copies.try_recv() {
            Ok(request) => {
                if request.claim.begin() {
                    let _ = request.reply.send(copy_with(clipboard, &request.text));
                }
            }
            Err(TryRecvError::Empty) => return Queue::Open,
            Err(TryRecvError::Disconnected) => return Queue::Disconnected,
        }
    }
}

/// The clipboard thread's way in: its queue of copies and its window (as a number).
#[derive(Clone)]
struct Thread {
    copies: mpsc::Sender<Request>,
    window: isize,
}

/// The clipboard thread, started by the first copy and again when it stopped, and the copies asked
/// of it.
pub struct Clips<O: Os> {
    os: O,
    waits: Waits,
    thread: Mutex<Option<Thread>>,
}

impl<O: Os> Clips<O> {
    pub const fn new(os: O) -> Clips<O> {
        Clips::with_waits(os, WAITS)
    }

    pub const fn with_waits(os: O, waits: Waits) -> Clips<O> {
        Clips { os, waits, thread: Mutex::new(None) }
    }

    /// The clipboard thread, started if no copy has yet (or the last one stopped). A failure comes
    /// with what is known of its window.
    fn thread(&self) -> Result<Thread, (Failure, OwnerWindow)> {
        let mut slot = self.thread.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(thread) = slot.as_ref() {
            return Ok(thread.clone());
        }
        let (copies, queue) = mpsc::channel();
        let (ready, hear) = mpsc::channel();
        let claim = Claim::new();
        if let Err(e) = self.os.spawn(queue, Starter { ready, claim: claim.clone() }) {
            let code = e.raw_os_error().map_or(0, |code| code as u32);
            return Err((Failure::new(Reason::Windows { call: "CreateThread", words: e.to_string() }, code), OwnerWindow::NotMade));
        }
        let heard = match hear.recv_timeout(self.waits.start) {
            Ok(heard) => heard,
            // Too slow. A thread that has not begun is cancelled: it finds that when it gets there,
            // destroys its window and ends. Which window it made, if any, is not known.
            Err(_) if claim.cancel() => return Err((Failure::new(Reason::NoAnswer, 0), OwnerWindow::NotKnown)),
            // One that has begun is announcing its window now.
            Err(_) => match hear.recv_timeout(self.waits.grace) {
                Ok(heard) => heard,
                Err(_) => {
                    // Given up on. A thread that announces after this finds its queue gone
                    // when it first looks at it, because the queue's end goes now, before the
                    // answer's (`hear`, dropped as this returns).
                    drop(copies);
                    return Err((Failure::new(Reason::NoAnswer, 0), OwnerWindow::NotKnown));
                }
            },
        };
        match heard {
            Ok(window) => {
                let thread = Thread { copies, window };
                *slot = Some(thread.clone());
                Ok(thread)
            }
            Err(failure) => Err((failure, OwnerWindow::NotMade)),
        }
    }

    /// Forgets the clipboard thread (it stopped), if it is still `window`'s.
    fn forget(&self, window: isize) {
        let mut slot = self.thread.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot.as_ref().is_some_and(|thread| thread.window == window) {
            *slot = None;
        }
    }

    /// Makes the copy on the clipboard thread and waits for how it went (on a worker's thread,
    /// never the UI's). The second is what is known of the owner window.
    ///
    /// A copy is made once or not at all, and what is said of it is true of what was done:
    ///
    /// - A thread that stopped (it cannot be sent to, woken, or ended with the copy unread) is
    ///   started again, once.
    /// - When the answer does not come in time, the copy is cancelled: the thread leaves it unmade,
    ///   and the outcome is [`Reason::NoAnswer`], which the window is asked to make.
    /// - When the thread had begun the copy by then, it is not cancelled and not asked of the
    ///   window: the thread is given [`Waits::grace`] more, and its answer is the outcome, or
    ///   [`Outcome::Unverified`] when there is none, which the window is never asked for.
    pub fn copy(&self, text: &str) -> (Outcome, OwnerWindow) {
        for _ in 0..2 {
            let thread = match self.thread() {
                Ok(thread) => thread,
                Err((failure, owner)) => return (Outcome::Failed(failure), owner),
            };
            let (reply, answer) = mpsc::channel();
            let claim = Claim::new();
            if thread.copies.send(Request { text: text.to_owned(), claim: claim.clone(), reply }).is_err() {
                self.forget(thread.window);
                continue;
            }
            // A copy that cannot be woken for is cancelled, so a thread that is read later leaves
            // it. (If the thread has begun it meanwhile, another copy's wake-up read the queue: it
            // is waited for like any.)
            if !self.os.wake(thread.window) && claim.cancel() {
                self.forget(thread.window);
                continue;
            }
            let error = match answer.recv_timeout(self.waits.answer) {
                Ok(outcome) => return (outcome, OwnerWindow::Made),
                Err(error) => error,
            };
            if claim.cancel() {
                if error == RecvTimeoutError::Disconnected {
                    // The thread ended with the copy unread: nothing was written, and another thread can.
                    self.forget(thread.window);
                    continue;
                }
                return (Outcome::Failed(Failure::new(Reason::NoAnswer, 0)), OwnerWindow::Made);
            }
            let outcome = answer.recv_timeout(self.waits.grace).unwrap_or_else(|_| Outcome::Unverified(Failure::new(Reason::NoAnswer, 0)));
            return (outcome, OwnerWindow::Made);
        }
        (Outcome::Failed(Failure::new(Reason::NoAnswer, 0)), OwnerWindow::NotKnown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Instant;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// What a thread the stand-in starts does.
    #[derive(Clone)]
    enum Plan {
        /// Makes its window after `delay` ms, and makes the copies it is woken for.
        Serves { delay: u64 },
        /// Cannot make its window.
        NoWindow(Failure),
        /// Makes its window, makes the copies of its first wake-up and ends.
        ServesOnce,
        /// Makes its window, and ends when first woken without reading its queue.
        EndsWhenWoken,
        /// Makes its window, and when woken waits for the test before reading its queue (a thread
        /// busy with something else).
        Busy,
        /// Begins its start at once, and says its window `delay` ms later.
        BeginsThenSlow { delay: u64 },
    }

    #[derive(Default)]
    struct Shared {
        plans: Mutex<VecDeque<Plan>>,
        spawned: AtomicUsize,
        /// The windows of threads that found nobody waiting for them, or nobody to send them a copy,
        /// and destroyed theirs.
        destroyed: Mutex<Vec<isize>>,
        /// The windows of threads that found their start's claim cancelled as they came to announce.
        found_cancelled: Mutex<Vec<isize>>,
        wakers: Mutex<Vec<(isize, mpsc::Sender<()>)>>,
        /// What the stand-in clipboard was asked to set, in order.
        sets: Mutex<Vec<String>>,
        /// How many of the next wake-ups fail.
        failing_wakes: AtomicUsize,
        spawn_fails: AtomicBool,
        /// The next set waits for this before it ends.
        set_gate: Mutex<Option<mpsc::Receiver<()>>>,
        /// A busy thread waits for this before it reads its queue.
        busy_gate: Mutex<Option<mpsc::Receiver<()>>>,
        handles: Mutex<Vec<std::thread::JoinHandle<()>>>,
    }

    impl Shared {
        fn sets(&self) -> Vec<String> {
            self.sets.lock().unwrap().clone()
        }
        fn plan(&self, plans: impl IntoIterator<Item = Plan>) {
            self.plans.lock().unwrap().extend(plans);
        }
        /// Waits for the thread started `n`th (from 0) to end: only for a plan that ends.
        fn end_of(&self, n: usize) {
            let handle = self.handles.lock().unwrap().remove(n);
            handle.join().unwrap();
        }
        fn wake_thread(&self, window: isize) {
            let wakers = self.wakers.lock().unwrap();
            let (_, waker) = wakers.iter().find(|(id, _)| *id == window).unwrap();
            waker.send(()).unwrap();
        }
    }

    struct FakeClip {
        shared: Arc<Shared>,
        sequence: u32,
        held: Option<String>,
    }

    impl Clipboard for FakeClip {
        fn sequence(&mut self) -> u32 {
            self.sequence
        }
        fn set(&mut self, text: &str) -> Result<(), Failure> {
            self.shared.sets.lock().unwrap().push(text.to_owned());
            let gate = self.shared.set_gate.lock().unwrap().take();
            if let Some(gate) = gate {
                let _ = gate.recv();
            }
            self.sequence += 2;
            self.held = Some(text.to_owned());
            Ok(())
        }
        fn get(&mut self) -> Result<Option<String>, Failure> {
            Ok(self.held.clone())
        }
    }

    struct FakeOs(Arc<Shared>);

    fn run_fake(shared: Arc<Shared>, id: isize, plan: Plan, copies: mpsc::Receiver<Request>, starter: Starter, woken: mpsc::Receiver<()>) {
        match &plan {
            Plan::NoWindow(failure) => return starter.failed(failure.clone()),
            Plan::Serves { delay } => std::thread::sleep(ms(*delay)),
            Plan::BeginsThenSlow { delay } => {
                assert!(starter.claim.begin());
                std::thread::sleep(ms(*delay));
                starter.ready.send(Ok(id)).unwrap();
            }
            _ => {}
        }
        if starter.claim.0.load(Ordering::SeqCst) == CANCELLED {
            shared.found_cancelled.lock().unwrap().push(id);
        }
        if !matches!(plan, Plan::BeginsThenSlow { .. }) && !starter.announce(id) {
            shared.destroyed.lock().unwrap().push(id);
            return;
        }
        let mut clipboard = FakeClip { shared: shared.clone(), sequence: 10, held: None };
        while woken.recv().is_ok() {
            match plan {
                Plan::EndsWhenWoken => return,
                Plan::Busy => {
                    let gate = shared.busy_gate.lock().unwrap().take();
                    if let Some(gate) = gate {
                        let _ = gate.recv();
                    }
                }
                _ => {}
            }
            // The stand-in looks at its queue when it is woken, so a test decides when. (The
            // Windows thread looks once more as it starts: see `serve_says_when_nobody_can_send_to_the_queue_any_more`.)
            if serve(&copies, &mut clipboard) == Queue::Disconnected {
                shared.destroyed.lock().unwrap().push(id);
                return;
            }
            if matches!(plan, Plan::ServesOnce) {
                return;
            }
        }
    }

    impl Os for FakeOs {
        fn spawn(&self, copies: mpsc::Receiver<Request>, starter: Starter) -> std::io::Result<()> {
            if self.0.spawn_fails.load(Ordering::SeqCst) {
                return Err(std::io::Error::from_raw_os_error(8));
            }
            let plan = self.0.plans.lock().unwrap().pop_front().unwrap_or(Plan::Serves { delay: 0 });
            // Windows 100, 101, ...
            let id = 100 + self.0.spawned.fetch_add(1, Ordering::SeqCst) as isize;
            let (wake, woken) = mpsc::channel();
            self.0.wakers.lock().unwrap().push((id, wake));
            let shared = self.0.clone();
            let handle = std::thread::spawn(move || run_fake(shared, id, plan, copies, starter, woken));
            self.0.handles.lock().unwrap().push(handle);
            Ok(())
        }
        fn wake(&self, window: isize) -> bool {
            if self.0.failing_wakes.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
                return false;
            }
            self.0.wakers.lock().unwrap().iter().find(|(id, _)| *id == window).is_some_and(|(_, waker)| waker.send(()).is_ok())
        }
    }

    /// Waits short enough for a test to run out of them, with a start that is not.
    const QUICK: Waits = Waits { start: Duration::from_millis(1000), answer: Duration::from_millis(200), grace: Duration::from_millis(100) };

    fn clips(waits: Waits) -> (Clips<FakeOs>, Arc<Shared>) {
        let shared = Arc::new(Shared::default());
        (Clips::with_waits(FakeOs(shared.clone()), waits), shared)
    }

    /// Waits up to 3 s for `done`.
    fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(3);
        while !done() {
            assert!(Instant::now() < until, "{what}");
            std::thread::sleep(ms(5));
        }
    }

    fn no_answer() -> Failure {
        Failure::new(Reason::NoAnswer, 0)
    }

    #[test]
    fn a_claim_goes_to_whoever_takes_it_first_and_only_once() {
        let claim = Claim::new();
        assert!(claim.begin(), "the thread took it");
        assert!(!claim.cancel(), "so the worker cannot cancel it");
        assert!(!claim.begin(), "and it is not begun twice");
        let claim = Claim::new();
        assert!(claim.cancel(), "the worker cancelled it first");
        assert!(!claim.begin(), "so the thread leaves it");
        assert!(!claim.cancel());
    }

    #[test]
    fn a_thread_that_finds_nobody_waiting_for_it_does_not_announce() {
        let (ready, hear) = mpsc::channel();
        drop(hear);
        assert!(!Starter { ready, claim: Claim::new() }.announce(7), "the one who started it has gone");
        let (ready, hear) = mpsc::channel();
        let claim = Claim::new();
        assert!(claim.cancel());
        assert!(!Starter { ready, claim }.announce(7), "the one who started it gave up");
        assert!(hear.try_recv().is_err(), "and nothing was said");
    }

    #[test]
    fn the_first_copy_starts_the_thread_and_the_next_use_it() {
        let (clips, shared) = clips(WAITS);
        for text in ["one", "two"] {
            assert_eq!(clips.copy(text), (Outcome::Copied, OwnerWindow::Made));
        }
        assert_eq!(shared.spawned.load(Ordering::SeqCst), 1, "one thread for both");
        assert_eq!(shared.sets(), ["one", "two"], "each written once");
    }

    #[test]
    fn a_thread_that_stopped_is_started_again_and_the_copy_is_made_once() {
        let (clips, shared) = clips(WAITS);
        shared.plan([Plan::ServesOnce]);
        assert_eq!(clips.copy("one").0, Outcome::Copied);
        // The first thread has ended: nothing reads its queue, so the next copy cannot be sent to it.
        shared.end_of(0);
        assert_eq!(clips.copy("two"), (Outcome::Copied, OwnerWindow::Made));
        assert_eq!(shared.spawned.load(Ordering::SeqCst), 2);
        assert_eq!(shared.sets(), ["one", "two"]);
    }

    #[test]
    fn a_thread_that_ends_with_the_copy_unread_is_replaced_once_and_nothing_is_written_twice() {
        let (clips, shared) = clips(WAITS);
        shared.plan([Plan::EndsWhenWoken]);
        assert_eq!(clips.copy("one"), (Outcome::Copied, OwnerWindow::Made), "the second thread made it");
        assert_eq!(shared.spawned.load(Ordering::SeqCst), 2);
        assert_eq!(shared.sets(), ["one"]);
        // Both stop: once is all it tries.
        let (clips, shared) = self::clips(WAITS);
        shared.plan([Plan::EndsWhenWoken, Plan::EndsWhenWoken]);
        assert_eq!(clips.copy("one"), (Outcome::Failed(no_answer()), OwnerWindow::NotKnown));
        assert_eq!(shared.spawned.load(Ordering::SeqCst), 2);
        assert!(shared.sets().is_empty());
    }

    #[test]
    fn a_wake_that_fails_starts_another_thread_and_the_first_never_makes_that_copy() {
        let (clips, shared) = clips(WAITS);
        shared.failing_wakes.store(1, Ordering::SeqCst);
        assert_eq!(clips.copy("one"), (Outcome::Copied, OwnerWindow::Made));
        assert_eq!(shared.spawned.load(Ordering::SeqCst), 2);
        assert_eq!(shared.sets(), ["one"]);
        // The first thread is woken after all, with the copy still in its queue: it is cancelled,
        // so it makes nothing.
        shared.wake_thread(100);
        std::thread::sleep(ms(100));
        assert_eq!(shared.sets(), ["one"], "not written a second time");
        // Two failed wake-ups are all it tries.
        let (clips, shared) = self::clips(WAITS);
        shared.failing_wakes.store(2, Ordering::SeqCst);
        assert_eq!(clips.copy("one"), (Outcome::Failed(no_answer()), OwnerWindow::NotKnown));
        assert_eq!(shared.spawned.load(Ordering::SeqCst), 2);
        for window in [100, 101] {
            shared.wake_thread(window);
        }
        std::thread::sleep(ms(100));
        assert!(shared.sets().is_empty(), "a copy told as failed is never made");
    }

    #[test]
    fn a_copy_the_thread_did_not_get_to_is_cancelled_and_made_by_nobody_later() {
        let (clips, shared) = clips(QUICK);
        shared.plan([Plan::Busy]);
        let (hold, gate) = mpsc::channel();
        *shared.busy_gate.lock().unwrap() = Some(gate);
        assert_eq!(clips.copy("late"), (Outcome::Failed(no_answer()), OwnerWindow::Made), "the window may be asked: nothing was written");
        assert!(shared.sets().is_empty());
        // The thread comes back to its queue: the copy waiting there is left, and the next is made.
        hold.send(()).unwrap();
        assert_eq!(clips.copy("next"), (Outcome::Copied, OwnerWindow::Made));
        assert_eq!(shared.sets(), ["next"], "the one told as failed was never written");
        assert_eq!(shared.spawned.load(Ordering::SeqCst), 1, "the thread was not replaced");
    }

    #[test]
    fn a_cancelled_copy_in_the_queue_is_skipped_and_the_one_behind_it_is_made() {
        let (copies, queue) = mpsc::channel();
        let (late, answer_late) = mpsc::channel();
        let (next, answer_next) = mpsc::channel();
        let (cancelled, taken) = (Claim::new(), Claim::new());
        assert!(cancelled.cancel());
        copies.send(Request { text: "late".into(), claim: cancelled, reply: late }).unwrap();
        copies.send(Request { text: "next".into(), claim: taken.clone(), reply: next }).unwrap();
        let shared = Arc::new(Shared::default());
        serve(&queue, &mut FakeClip { shared: shared.clone(), sequence: 10, held: None });
        assert_eq!(shared.sets(), ["next"], "the cancelled one was not written");
        assert_eq!(answer_next.try_recv(), Ok(Outcome::Copied));
        assert_eq!(answer_late.try_recv(), Err(mpsc::TryRecvError::Disconnected), "nobody answers a copy nobody waits for");
        assert!(!taken.cancel(), "the one made was begun");
    }

    #[test]
    fn serve_says_when_nobody_can_send_to_the_queue_any_more() {
        let shared = Arc::new(Shared::default());
        let mut clipboard = FakeClip { shared: shared.clone(), sequence: 10, held: None };
        let (copies, queue) = mpsc::channel();
        assert_eq!(serve(&queue, &mut clipboard), Queue::Open, "empty, and a worker may still send to it");
        // What was sent before the last sender went is made first: the worker waits for it.
        let (reply, answer) = mpsc::channel();
        copies.send(Request { text: "last".into(), claim: Claim::new(), reply }).unwrap();
        drop(copies);
        assert_eq!(serve(&queue, &mut clipboard), Queue::Disconnected);
        assert_eq!(answer.try_recv(), Ok(Outcome::Copied));
        assert_eq!(shared.sets(), ["last"]);
        assert_eq!(serve(&queue, &mut clipboard), Queue::Disconnected, "and it stays so");
    }

    #[test]
    fn a_thread_nobody_can_send_to_any_more_destroys_its_window_and_ends_when_it_is_woken() {
        let (clips, shared) = clips(WAITS);
        // The first thread cannot be woken for the copy, so it is replaced: the copy is cancelled
        // in its queue, and the worker has let go of it.
        shared.failing_wakes.store(1, Ordering::SeqCst);
        assert_eq!(clips.copy("one"), (Outcome::Copied, OwnerWindow::Made), "the second thread made it");
        assert_eq!(shared.spawned.load(Ordering::SeqCst), 2);
        assert!(shared.destroyed.lock().unwrap().is_empty(), "the first has not looked at its queue yet");
        // Woken at last, it finds its queue empty and nobody to send to it.
        shared.wake_thread(100);
        eventually("the thread nobody can send to destroys its window", || shared.destroyed.lock().unwrap().contains(&100));
        shared.end_of(0);
        assert_eq!(*shared.destroyed.lock().unwrap(), [100], "the one in use is left alone");
        assert_eq!(shared.sets(), ["one"], "the copy cancelled in its queue was not made by it");
        // The thread in use goes on, and the ended one is not started again for it.
        assert_eq!(clips.copy("two"), (Outcome::Copied, OwnerWindow::Made));
        assert_eq!(shared.spawned.load(Ordering::SeqCst), 2);
        assert_eq!(shared.sets(), ["one", "two"]);
    }

    #[test]
    fn a_copy_the_thread_had_begun_is_never_told_as_failed() {
        let (clips, shared) = clips(QUICK);
        let (release, gate) = mpsc::channel();
        *shared.set_gate.lock().unwrap() = Some(gate);
        // The write is begun and then waits: the answer's wait runs out with the claim begun.
        let (outcome, owner) = clips.copy("held");
        assert_eq!((outcome.clone(), owner), (Outcome::Unverified(no_answer()), OwnerWindow::Made));
        assert!(outcome.landed(), "so the window is not asked for it as well");
        assert_eq!(shared.sets(), ["held"]);
        release.send(()).unwrap();
        // The thread goes on to the next copy as ever.
        assert_eq!(clips.copy("after").0, Outcome::Copied);
        assert_eq!(shared.sets(), ["held", "after"]);
    }

    #[test]
    fn a_copy_that_finishes_in_the_grace_after_the_wait_gives_its_own_outcome() {
        let (clips, shared) = clips(Waits { start: ms(1000), answer: ms(150), grace: ms(3000) });
        let (release, gate) = mpsc::channel();
        *shared.set_gate.lock().unwrap() = Some(gate);
        let releasing = std::thread::spawn(move || {
            std::thread::sleep(ms(500));
            release.send(()).unwrap();
        });
        assert_eq!(clips.copy("held"), (Outcome::Copied, OwnerWindow::Made), "not told as failed or as unchecked");
        releasing.join().unwrap();
        assert_eq!(shared.sets(), ["held"]);
    }

    #[test]
    fn a_thread_too_slow_to_start_destroys_its_window_and_the_next_copy_starts_another() {
        let (clips, shared) = clips(Waits { start: ms(60), ..QUICK });
        shared.plan([Plan::Serves { delay: 400 }]);
        assert_eq!(clips.copy("one"), (Outcome::Failed(no_answer()), OwnerWindow::NotKnown), "which window is not known");
        assert!(clips.thread.lock().unwrap().is_none(), "no thread was kept");
        eventually("the late thread destroys the window it made", || shared.destroyed.lock().unwrap().contains(&100));
        assert_eq!(*shared.found_cancelled.lock().unwrap(), [100], "it was told by the claim, not left to find nobody listening");
        assert!(shared.sets().is_empty());
        // The next copy starts a thread of its own, which works.
        assert_eq!(clips.copy("two"), (Outcome::Copied, OwnerWindow::Made));
        assert_eq!(shared.spawned.load(Ordering::SeqCst), 2);
        assert_eq!(shared.sets(), ["two"]);
    }

    #[test]
    fn a_thread_that_had_begun_when_the_start_wait_ran_out_is_still_used() {
        let (clips, shared) = clips(Waits { start: ms(100), answer: ms(1000), grace: ms(3000) });
        shared.plan([Plan::BeginsThenSlow { delay: 400 }]);
        assert_eq!(clips.copy("one"), (Outcome::Copied, OwnerWindow::Made));
        assert_eq!(shared.spawned.load(Ordering::SeqCst), 1, "it was waited for, not replaced");
        assert!(shared.destroyed.lock().unwrap().is_empty());
    }

    #[test]
    fn a_thread_that_could_not_make_its_window_says_so_and_the_next_copy_tries_again() {
        let (clips, shared) = clips(WAITS);
        let refused = Failure::new(Reason::Windows { call: "CreateWindowExW", words: "no".into() }, 1400);
        shared.plan([Plan::NoWindow(refused.clone())]);
        assert_eq!(clips.copy("one"), (Outcome::Failed(refused), OwnerWindow::NotMade));
        assert_eq!(clips.copy("two"), (Outcome::Copied, OwnerWindow::Made));
        assert_eq!(shared.sets(), ["two"]);
    }

    #[test]
    fn a_thread_that_cannot_be_started_says_so() {
        let (clips, shared) = clips(WAITS);
        shared.spawn_fails.store(true, Ordering::SeqCst);
        let (outcome, owner) = clips.copy("one");
        assert_eq!(owner, OwnerWindow::NotMade);
        assert!(matches!(outcome, Outcome::Failed(Failure { reason: Reason::Windows { call: "CreateThread", .. }, code: 8 })), "{outcome:?}");
    }
}
