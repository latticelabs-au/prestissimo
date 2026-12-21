//! Audiobooks from an Audiobookshelf server, in step with Prologue: a plugin for Prestissimo.
//!
//! Its mode has five tabs (Home, Library, Series, Authors and Downloads) and a book's page with its
//! chapters. Books play through Prestissimo's player service, with the place kept on the server as
//! Audiobookshelf's own listening sessions, so the Prologue app on a phone (or any other
//! Audiobookshelf app) carries on where Prestissimo stopped, and the other way round. At home it
//! finds the server on the local network by itself and goes there for everything ([`local`]).
//!
//! `Plugin::event` hands each event to the plugin's worker thread (`worker.rs`) and returns: the
//! worker owns all state, and network calls run on short threads of their own, or on the net lane
//! (`lane.rs`) for a book playing. No key waits on the server. What is read is sorted and grouped
//! once ([`library`]), never for a key or a frame. Opening the mode again shows what is known and
//! reads only the places and the shelves; the books are read again in the background on `r`, on a
//! sign-in, or ten minutes after the last complete read ([`Config::books_stale_after`]), so an
//! edit made elsewhere shows within ten minutes of a mode opening, or at once with `r`. Only `Quit` waits, for at most
//! [`Config::quit_limit`].

pub mod abs;
pub mod carry_over;
pub mod downloads;
mod lane;
pub mod library;
pub mod local;
mod places;
mod playback;
pub mod screens;
mod settings;
mod worker;

use prestissimo_plugin::{export, Event, Host, PlaybackState, PlayerCommand, Playing, Plugin};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use worker::{Work, Worker};

/// The plugin's id, as its manifest gives it.
pub const ID: &str = "audiobooks";

/// The plugin's timings.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// While a book plays, its place goes to the server this often.
    pub report_every: Duration,
    /// A book that plays on after a pause this long first reads the server's place: another app
    /// may have moved it on meanwhile.
    pub recheck_after: Duration,
    /// The longest `Quit` waits for the worker, within Prestissimo's 2 seconds for all plugins.
    pub quit_limit: Duration,
    /// A download refused as not signed in this long or more after its renewed token was handed
    /// to the download service may have waited in the service's queue until that token ran out:
    /// it is renewed again rather than counted as a refused sign-in.
    pub renew_again_after: Duration,
    /// How the server is looked for on the local network (see [`local`]).
    pub local: local::LocalSearch,
    /// A mode opening reads the book list again in the background when the last complete read
    /// finished more than this long ago (and none is under way).
    pub books_stale_after: Duration,
    /// What tells the time for [`Config::books_stale_after`]: a test moves it by hand.
    pub clock: Clock,
}

/// A clock for the plugin's own waits that a test can move. The standard one is the system's.
#[derive(Clone)]
pub struct Clock(Arc<dyn Fn() -> Instant + Send + Sync>);

impl Clock {
    /// The system's clock.
    pub fn system() -> Clock {
        Clock(Arc::new(Instant::now))
    }

    /// A clock that answers with `now`.
    pub fn from_fn(now: impl Fn() -> Instant + Send + Sync + 'static) -> Clock {
        Clock(Arc::new(now))
    }

    pub(crate) fn now(&self) -> Instant {
        (self.0)()
    }
}

impl std::fmt::Debug for Clock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Clock")
    }
}

impl PartialEq for Clock {
    fn eq(&self, other: &Clock) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Config {
    /// 15 s, 60 s, 1.8 s and 60 s, the local route's standard look, ten minutes before the books
    /// are read again, and the system's clock.
    pub fn standard() -> Config {
        Config {
            report_every: Duration::from_secs(15),
            recheck_after: Duration::from_secs(60),
            quit_limit: Duration::from_millis(1_800),
            renew_again_after: Duration::from_secs(60),
            local: local::LocalSearch::standard(),
            books_stale_after: Duration::from_secs(600),
            clock: Clock::system(),
        }
    }
}

/// What the event thread and the worker share.
#[derive(Default)]
pub(crate) struct Shared {
    /// Raised by each play intent as it is handed over: a play the worker is still opening when
    /// a later one came is never started.
    pub(crate) epoch: AtomicU64,
    /// When another source last started to play (milliseconds since 1970): a play asked for
    /// before that is never started either.
    pub(crate) other_started_ms: AtomicU64,
}

/// Milliseconds since 1970.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The plugin, as Prestissimo runs it. See the crate's documentation.
pub struct Audiobooks {
    host: Host,
    work: Sender<Work>,
    shared: Arc<Shared>,
    quit_limit: Duration,
    /// What each other source last did, by its id: one starting to play is noted in
    /// [`Shared::other_started_ms`].
    others: HashMap<String, PlaybackState>,
    quit: bool,
}

impl Audiobooks {
    /// The plugin with these timings; its worker thread (`audiobooks`) starts now.
    pub fn with_config(host: Host, config: Config) -> Audiobooks {
        let shared = Arc::new(Shared::default());
        let (work, rx) = channel();
        let worker = Worker::new(host.clone(), config.clone(), Arc::clone(&shared), work.clone());
        if let Err(e) = std::thread::Builder::new().name("audiobooks".into()).spawn(move || worker.run(rx)) {
            host.log(&format!("Audiobooks could not start its worker: {e}"));
        }
        Audiobooks { host, work, shared, quit_limit: config.quit_limit, others: HashMap::new(), quit: false }
    }

    /// Whether `event` asks for a book to play: Enter on a chapter, `P`, or playing on after a
    /// hand-over.
    fn plays(event: &Event) -> bool {
        match event {
            Event::Action { key: 'P', .. } | Event::PlayOn => true,
            Event::Row { list, .. } => list.starts_with(screens::BOOK_LIST),
            _ => false,
        }
    }

    /// What plays changed somewhere: another source starting to play is noted, and nothing more
    /// goes to the worker.
    fn watched(&mut self, playing: Playing) {
        if playing.source == ID {
            return;
        }
        let before = self.others.insert(playing.source, playing.state);
        if playing.state == PlaybackState::Playing && before != Some(PlaybackState::Playing) {
            self.shared.other_started_ms.store(now_ms(), Ordering::SeqCst);
        }
    }

    /// Quitting: what plays pauses at once, so a busy worker never holds the sound, then the
    /// worker reports the place within the quit limit, or is left to it.
    fn quit(&mut self) {
        if std::mem::replace(&mut self.quit, true) {
            return;
        }
        let _ = self.host.player(PlayerCommand::Pause);
        let (done, wait) = channel();
        if self.work.send(Work::Quit(done)).is_ok() {
            let _ = wait.recv_timeout(self.quit_limit);
        }
    }
}

impl Plugin for Audiobooks {
    fn new(host: Host) -> Self {
        Audiobooks::with_config(host, Config::standard())
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Watch(playing) => self.watched(playing),
            Event::Quit => self.quit(),
            event => {
                let epoch = if Self::plays(&event) { self.shared.epoch.fetch_add(1, Ordering::SeqCst) + 1 } else { self.shared.epoch.load(Ordering::SeqCst) };
                if self.work.send(Work::Event { event, epoch, at_ms: now_ms() }).is_err() {
                    self.host.log("Audiobooks' worker has stopped.");
                }
            }
        }
    }
}

impl Drop for Audiobooks {
    /// Dropped without a Quit (a test's plugin): the worker quits too, without being waited for.
    fn drop(&mut self) {
        if !self.quit {
            let (done, _) = channel();
            let _ = self.work.send(Work::Quit(done));
        }
    }
}

export!(Audiobooks);
