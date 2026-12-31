//! Results from background work (library sync, lyrics) delivered to the UI loop.
//!
//! A [`Notifier`] lives on the background threads: each [`Notifier::send`] queues an [`Update`]
//! and wakes the loop through the same waker the engine link uses, so the loop stays
//! event-driven (no polling timer for background work). The app drains its [`Inbox`] once per
//! loop pass ([`crate::App::poll_inbox`]).
//!
//! Of a DLL plugin's screens, notices, questions, settings pages and word that what it plays
//! changed only the latest counts, so each waits one per plugin: a newer one replaces the one
//! still waiting, in place. A plugin publishing in a
//! tight loop costs the player at most one of each per pass, and no memory beyond it. A pass
//! takes only what was queued as it started ([`Inbox::queued`]), so a plugin that publishes
//! again as soon as the player has taken its last one never keeps the player from its keys and
//! frames.
//!
//! The inbox also notes whether anything but a plugin's own traffic came ([`Inbox::take_activity`]):
//! a player with no icon idles out on that, so a plugin that publishes without end never keeps it
//! running.

use crate::engine::Waker;
use prestissimo_apple::LyricLine;
use prestissimo_plugin::{ControlAnswer, ControlOp, Form, Screen};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Debug)]
pub enum Update {
    /// The library changed (a sync committed): lists reload; the message goes to the status line.
    LibraryChanged(String),
    /// Lyrics for a song; empty when it has none.
    Lyrics { catalog_id: String, lines: Vec<LyricLine> },
    /// A status line message (sync progress, a background failure).
    Status(String),
    /// A library sync could not be done (not signed in, offline, the library unreadable): the
    /// message goes to the status line, and Settings' Sync now is ready again.
    SyncFailed(String),
    /// Apple Music's answer to a search query (answer to the app's catalogue search): Top
    /// Results and every kind it found, in one message (SEARCH track).
    CatalogResults { query: String, found: crate::online::Found },
    /// The catalogue search for `query` failed (offline, throttled); the message is short.
    CatalogFailed { query: String, message: String },
    /// The tracks of an Apple Music catalogue album the user opened from search (SEARCH ALBUMS
    /// track); `album_id` is its catalogue id. Empty when it could not be loaded.
    CatalogAlbumTracks { album_id: String, songs: Vec<prestissimo_apple::Song> },
    /// Songs Autoplay found to follow the queue when it runs out, seeded by the catalogue song
    /// `seed` (AUTOPLAY track). Empty when nothing could be found.
    AutoplaySongs { seed: String, songs: Vec<prestissimo_apple::Song> },
    /// A page of shelves arrived (PARITY UI track): Home, New, Radio, Charts, an artist, an
    /// album's extras, or a library list shown as a page. `key` names which ("home",
    /// "artist:<id>", "library:artists"...); an error is a short message.
    Page { key: String, page: Result<prestissimo_apple::browse::Page, String> },
    /// More songs for the algorithmic station being played (PARITY UI track).
    StationTracks { station_id: String, songs: Vec<prestissimo_apple::Song> },
    /// An action from the actions menu finished (PARITY ACTIONS track): a status line message,
    /// and whether the library changed (it is synced again).
    ActionDone { message: String, library_changed: bool },
    /// A song's rating, read for the actions menu or after rating it (PARITY ACTIONS track).
    SongRating { song_id: String, rating: prestissimo_apple::browse::Rating },
    /// A copy to the clipboard finished on a worker (Copy Link, or one of Settings' commands): the
    /// app says how it went, and asks the window attached to copy by its terminal when the
    /// clipboard could not be set here (see [`crate::clipboard`]).
    Copied(crate::clipboard::Finished),
    /// Apple's sign-in window closed (see [`crate::signin`]).
    SignInFinished(crate::signin::Finished),
    /// A media key or the Windows media overlay (System Media Transport Controls).
    MediaKey(MediaKey),
    /// The icon by the clock was used (see [`crate::tray`]): its menu, or a click on it.
    Tray(crate::tray::TrayAction),
    /// The icon by the clock shows, or it was lost and could not be shown again (see
    /// [`crate::tray`]): a player whose icon is gone has nobody to quit it from, and idles out.
    TrayShown(bool),
    /// The person is back at the PC, as Windows tells the message window: the session was unlocked
    /// or connected to, the PC woke for them, or the display came on (see
    /// [`crate::media_keys::Presence`]). A paused song is warmed for ([`crate::App::person_back`]).
    PersonBack,
    /// Windows says the audio outputs changed: one was plugged in or pulled out, turned on or
    /// off, or another became the default. One for a burst (see [`crate::output::Changes`]): the
    /// player asks for the outputs ([`crate::App::outputs_changed`]).
    OutputsChanged,
    /// A remote-control request (from prestissimo-mcp over the control pipe); the answer goes to `reply`.
    Control { request: prestissimo_protocol::control::ControlRequest, reply: std::sync::mpsc::Sender<prestissimo_protocol::control::ControlResponse> },
    /// A starting player's hand-over ([`prestissimo_protocol::control::ControlRequest::HandOver`])
    /// from the control pipe, with the asker's `build` when it sent one: carried out only if the
    /// loop can take `claim`, that is while the pipe server still waits for the answer (see
    /// [`crate::control::HandOverClaim`]).
    HandOver { claim: crate::control::HandOverClaim, build: Option<String>, reply: std::sync::mpsc::Sender<prestissimo_protocol::control::ControlResponse> },
    /// The answer to a player's hand-over has been read whole by the asking player (see
    /// [`crate::control`]): the headless player that handed over may go.
    HandOverSent,
    /// Apple Music's queue as the last run kept it, read and checked off the UI thread (see
    /// [`crate::queue_file`]); None when there is none to restore.
    QueueRestored(Option<Box<crate::queue_file::Restored>>),
    /// A window attached and has the screen (see [`crate::screen::WindowLink`]): the player draws it
    /// whole, at the window's size. `open` is the id of the plugin whose mode the window asked to
    /// start in. `session` is the Windows session the window runs in, when it said.
    WindowAttached { open: Option<String>, session: Option<u32> },
    /// What the attached window sent: a key, or its new size (the link has the size already). One
    /// from a window that another one has since replaced never comes.
    WindowInput(prestissimo_protocol::window::WindowInput),
    /// The window that had the screen is gone: its connection ended. Not sent for a window another
    /// one replaced, or one the player said goodbye to.
    WindowGone,
    /// An answer from the settings worker (SETTINGS track): the account, the AI assistants, the
    /// update check, a copy or an open (see [`crate::settings`]).
    Settings(crate::app::settings::Outcome),
    /// A message from a plugin's own threads, for the plugin at this index (see
    /// [`crate::app::plugins`]).
    Plugin { plugin: usize, message: Box<dyn std::any::Any + Send> },
    /// The latest screen a DLL plugin published. One waits per plugin: a newer one replaces it.
    PluginScreen { plugin: usize, screen: Screen },
    /// A DLL plugin's one-line notice: in its mode, or in the mode on screen after its name. One
    /// waits per plugin, as screens do.
    PluginNotice { plugin: usize, text: String },
    /// A DLL plugin's yes or no question, for its mode. One waits per plugin, as screens do: a
    /// newer question replaces an older one in its mode anyway.
    PluginAsk { plugin: usize, id: String, question: String },
    /// A DLL plugin stopped on its own (it panicked, or did not start), and why.
    PluginStopped { plugin: usize, why: String },
    /// A DLL plugin acts on the player; the answer goes to `reply`, once.
    PluginAct { plugin: usize, op: ControlOp, reply: Sender<ControlAnswer> },
    /// What a DLL plugin plays changed (through the player service, or as it reported its own
    /// audio): the player reads it anew. One waits per plugin, as screens do.
    PluginAudio { plugin: usize },
    /// A DLL plugin's page under Settings › Plugins: its form. One waits per plugin, as screens
    /// do.
    PluginSettingsForm { plugin: usize, form: Form },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKey {
    PlayPause,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
}

type WakeSlot = Arc<Mutex<Option<Waker>>>;

/// The kinds of a DLL plugin's updates of which only the latest counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Latest {
    Screen,
    Notice,
    Ask,
    Audio,
    Settings,
}

impl Update {
    /// Whether a plugin sent it, from its own threads: no request and no result of the player's
    /// own work.
    fn from_plugin(&self) -> bool {
        matches!(
            self,
            Update::Plugin { .. }
                | Update::PluginScreen { .. }
                | Update::PluginNotice { .. }
                | Update::PluginAsk { .. }
                | Update::PluginStopped { .. }
                | Update::PluginAct { .. }
                | Update::PluginAudio { .. }
                | Update::PluginSettingsForm { .. }
        )
    }

    /// The plugin and kind of an update of which only the latest counts.
    fn latest(&self) -> Option<(usize, Latest)> {
        match self {
            Update::PluginScreen { plugin, .. } => Some((*plugin, Latest::Screen)),
            Update::PluginNotice { plugin, .. } => Some((*plugin, Latest::Notice)),
            Update::PluginAsk { plugin, .. } => Some((*plugin, Latest::Ask)),
            Update::PluginAudio { plugin } => Some((*plugin, Latest::Audio)),
            Update::PluginSettingsForm { plugin, .. } => Some((*plugin, Latest::Settings)),
            _ => None,
        }
    }
}

/// What the channel carries: an update, or word that one of a plugin's latest waits in its slot.
enum Message {
    Update(Update),
    Latest(usize, Latest),
}

/// Each plugin's latest updates of each kind that the player has not taken yet.
type Slots = Arc<Mutex<HashMap<(usize, Latest), Update>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
pub struct Notifier {
    tx: Sender<Message>,
    wake: WakeSlot,
    slots: Slots,
    /// Messages sent and not yet taken.
    queued: Arc<AtomicUsize>,
    /// Set by each update that is not a plugin's own (see [`Inbox::take_activity`]).
    activity: Arc<AtomicBool>,
}

impl Notifier {
    /// Queues an update and wakes the UI loop. Silently does nothing once the UI has exited.
    ///
    /// A DLL plugin's screen, notice or question replaces the plugin's one of that kind still
    /// waiting, if there is one: only the first of a run queues word of it and wakes the loop,
    /// and the inbox hands over the latest.
    pub fn send(&self, update: Update) {
        if !update.from_plugin() {
            self.activity.store(true, Ordering::Release);
        }
        let Some((plugin, kind)) = update.latest() else {
            return self.queue(Message::Update(update));
        };
        // The update replaced is dropped after the lock is let go, so freeing a large screen
        // never holds up the player, which takes the slots under the same lock.
        let replaced = lock(&self.slots).insert((plugin, kind), update);
        if replaced.is_none() {
            self.queue(Message::Latest(plugin, kind));
        }
    }

    fn queue(&self, message: Message) {
        // Counted before it is sent, so the count never falls below what the channel holds.
        self.queued.fetch_add(1, Ordering::SeqCst);
        if self.tx.send(message).is_err() {
            self.queued.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        crate::engine::wake(&self.wake);
    }
}

pub struct Inbox {
    rx: Receiver<Message>,
    wake: WakeSlot,
    slots: Slots,
    queued: Arc<AtomicUsize>,
    activity: Arc<AtomicBool>,
}

impl Inbox {
    /// Points the notifiers at the loop's waker (done by [`crate::player::run`], or by a test that runs the
    /// loop's steps itself).
    pub fn set_waker(&self, waker: Waker) {
        if let Ok(mut slot) = self.wake.lock() {
            *slot = Some(waker);
        }
    }

    /// The next update, if one waits.
    pub fn try_recv(&self) -> Option<Update> {
        loop {
            let message = self.rx.try_recv().ok()?;
            self.queued.fetch_sub(1, Ordering::SeqCst);
            match message {
                Message::Update(update) => return Some(update),
                Message::Latest(plugin, kind) => {
                    if let Some(update) = lock(&self.slots).remove(&(plugin, kind)) {
                        return Some(update);
                    }
                }
            }
        }
    }

    /// How many updates are queued now, counting any still being sent. A pass of the player's
    /// loop takes no more than this many: what comes meanwhile wakes the loop for the next pass.
    pub(crate) fn queued(&self) -> usize {
        self.queued.load(Ordering::SeqCst)
    }

    /// Whether anything but a plugin's own traffic (its screens, notices, questions, acts and
    /// messages, and word that it stopped) was sent since the last call: a request, say, or a
    /// result of the player's own background work.
    pub(crate) fn take_activity(&self) -> bool {
        self.activity.swap(false, Ordering::AcqRel)
    }
}

/// A connected notifier (for background threads) and inbox (for the app).
pub fn inbox() -> (Notifier, Inbox) {
    let (tx, rx) = mpsc::channel();
    let wake: WakeSlot = Arc::new(Mutex::new(None));
    let slots: Slots = Arc::new(Mutex::new(HashMap::new()));
    let queued = Arc::new(AtomicUsize::new(0));
    let activity = Arc::new(AtomicBool::new(false));
    (Notifier { tx, wake: wake.clone(), slots: slots.clone(), queued: queued.clone(), activity: activity.clone() }, Inbox { rx, wake, slots, queued, activity })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn send_queues_and_wakes_once_the_waker_is_set() {
        let (n, inbox) = inbox();
        n.send(Update::Status("before the loop".into())); // no waker yet: queued, no wake
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = wakes.clone();
        inbox.set_waker(Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }));
        n.send(Update::LibraryChanged("synced".into()));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert!(matches!(inbox.try_recv(), Some(Update::Status(_))));
        assert!(matches!(inbox.try_recv(), Some(Update::LibraryChanged(_))));
        assert!(inbox.try_recv().is_none());
        drop(inbox);
        n.send(Update::Status("after the UI exited".into())); // must not panic
    }

    fn headed(text: String) -> Screen {
        Screen { header: Some(text), ..Screen::default() }
    }

    #[test]
    fn a_plugins_screens_replace_each_other_while_they_wait() {
        let (n, inbox) = inbox();
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = wakes.clone();
        inbox.set_waker(Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }));
        // Two plugins publish in a tight loop, with other updates between.
        let sender = {
            let n = n.clone();
            std::thread::spawn(move || {
                for i in 1..=10_000 {
                    n.send(Update::PluginScreen { plugin: 1, screen: headed(format!("one {i}")) });
                    n.send(Update::PluginScreen { plugin: 2, screen: headed(format!("two {i}")) });
                    n.send(Update::PluginNotice { plugin: 1, text: format!("notice {i}") });
                    n.send(Update::PluginAsk { plugin: 2, id: format!("q{i}"), question: format!("question {i}?") });
                }
            })
        };
        sender.join().unwrap();
        n.send(Update::Status("after".into()));
        assert_eq!(wakes.load(Ordering::SeqCst), 5, "one wake for each plugin's first of each kind, one for the status");
        assert_eq!(inbox.queued(), 5);
        let mut got = Vec::new();
        while let Some(u) = inbox.try_recv() {
            got.push(match u {
                Update::PluginScreen { plugin, screen } => format!("{plugin}: {}", screen.header.unwrap_or_default()),
                other => format!("{other:?}"),
            });
        }
        assert_eq!(
            got,
            [
                "1: one 10000",
                "2: two 10000",
                "PluginNotice { plugin: 1, text: \"notice 10000\" }",
                "PluginAsk { plugin: 2, id: \"q10000\", question: \"question 10000?\" }",
                "Status(\"after\")"
            ]
        );
        assert_eq!(inbox.queued(), 0);
        // Taken: the next screen queues again.
        n.send(Update::PluginScreen { plugin: 1, screen: headed("one more".into()) });
        assert_eq!(inbox.queued(), 1);
        assert!(matches!(inbox.try_recv(), Some(Update::PluginScreen { plugin: 1, screen }) if screen.header.as_deref() == Some("one more")));
        assert!(inbox.try_recv().is_none());
        assert_eq!(inbox.queued(), 0);
    }

    #[test]
    fn a_plugins_own_traffic_is_no_activity_and_anything_else_is() {
        let (n, inbox) = inbox();
        assert!(!inbox.take_activity());
        let (reply, _answer) = mpsc::channel();
        n.send(Update::PluginScreen { plugin: 0, screen: headed("a".into()) });
        n.send(Update::PluginNotice { plugin: 0, text: "notice".into() });
        n.send(Update::PluginAsk { plugin: 0, id: "q".into(), question: "Sure?".into() });
        n.send(Update::PluginStopped { plugin: 0, why: "stopped".into() });
        n.send(Update::PluginAct { plugin: 0, op: ControlOp::NowPlaying, reply });
        n.send(Update::Plugin { plugin: 0, message: Box::new(()) });
        n.send(Update::PluginAudio { plugin: 0 });
        n.send(Update::PluginAudio { plugin: 0 });
        n.send(Update::PluginSettingsForm { plugin: 0, form: Form::default() });
        n.send(Update::PluginSettingsForm { plugin: 0, form: Form::default() });
        assert!(!inbox.take_activity(), "a plugin's own traffic");
        assert_eq!(inbox.queued(), 8, "it still wakes the loop, once for what it plays and once for its settings page");
        let (reply, _answer) = mpsc::channel();
        n.send(Update::Control { request: prestissimo_protocol::control::ControlRequest::NowPlaying, reply });
        assert!(inbox.take_activity(), "a request");
        assert!(!inbox.take_activity(), "taken once");
        n.send(Update::Status("synced".into()));
        assert!(inbox.take_activity(), "the player's own work");
    }

    /// A window's attach, its keys and its going are the user at the player: they hold off a
    /// player's idle exit as a request does.
    #[test]
    fn a_windows_traffic_is_activity() {
        use prestissimo_protocol::window::{Key, KeyCode, KeyKind, WindowInput};
        let (n, inbox) = inbox();
        assert!(!inbox.take_activity());
        let key = WindowInput::Key(Key { code: KeyCode::Down, modifiers: 0, kind: KeyKind::Press, pasted: false });
        for update in [Update::WindowAttached { open: None, session: None }, Update::WindowInput(key), Update::WindowInput(WindowInput::Resize { width: 80, height: 24 }), Update::WindowGone] {
            n.send(update);
            assert!(inbox.take_activity());
        }
        assert_eq!(inbox.queued(), 4, "each one is its own update, none replaces another");
    }
}
