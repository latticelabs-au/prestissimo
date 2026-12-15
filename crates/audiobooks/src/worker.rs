//! The plugin's worker thread: the listening session and the player. Every player call that is
//! not instant, and every report to the server, happens here, never on the player's UI thread;
//! answers go back through the plugin's mailbox as [`Update`]s.
//!
//! Signing in and reading the library and a book's page run on short threads of their own, so a
//! slow server never holds up pausing or letting go. The screen also holds the player itself
//! ([`Audio`]): pausing and letting go silence the book at once, and the report follows here.
//!
//! While a book plays, the worker reports the place to the server as a listening session every
//! [`REPORT_EVERY`], and right away on pause, skip, chapter change, letting go and quitting. That
//! is how Prologue (and any other Audiobookshelf app) follows: it reads the server's place when it
//! opens the book. A session that has not moved since its last report closes without a place, so
//! a place moved on elsewhere meanwhile is never written over. Resuming after a pause of
//! [`RECHECK_AFTER`] or more reads the server's place first, so that place wins. After
//! [`RELEASE_AFTER`] paused the player is closed (no device, no threads, no CPU) and reopened on
//! resume.
//!
//! Every play and every letting go carries the screen's epoch; each [`Update::Now`] carries the
//! epoch of the request behind it, so the screen drops what was sent before it let go.
//!
//! Timers exist only while a book is playing or paused with its player open; otherwise the worker
//! sleeps on its channel.

use crate::downloads::{ino_of, Downloads, LocalBook};
use crate::settings::{clamp_speed, Settings};
use crate::{chapter_at, DownloadsView, Now, Request, State, Update};
use prestissimo_audiobookshelf::{AbsError, Chapter, Client, CredentialStore, ListeningReport, PlaybackSession};
use prestissimo_bookplayer::{AudioOutput, Event as PlayerEvent, Player, Track, WasapiOutput};
use prestissimo_plugin::{Command, Mailbox};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Left: back this far.
pub(crate) const BACK: f64 = 15.0;
/// Right: forward this far.
pub(crate) const FORWARD: f64 = 30.0;
/// Previous chapter restarts the chapter after this much of it, and goes to the one before within it.
pub(crate) const RESTART_WITHIN: f64 = 3.0;
pub(crate) const REPORT_EVERY: Duration = Duration::from_secs(15);
pub(crate) const RECHECK_AFTER: Duration = Duration::from_secs(60);
pub(crate) const RELEASE_AFTER: Duration = Duration::from_secs(10 * 60);
/// Quitting never waits longer than this for the server.
pub(crate) const QUIT_LIMIT: Duration = Duration::from_secs(2);

/// Makes the audio output for each player: Windows' default output, or a silent one in tests.
pub(crate) type OutputFactory = Arc<dyn Fn() -> Box<dyn AudioOutput> + Send + Sync>;

/// The player of the book that plays, shared with the screen so pausing and letting go are
/// instant (the player's methods return at once).
pub(crate) type Audio = Arc<Mutex<Option<Arc<Player>>>>;

/// The screen's epoch as it stands (it raises it on every play and letting go): a play the
/// screen has already let go of is never started.
pub(crate) type Epoch = Arc<std::sync::atomic::AtomicU64>;

/// Whether the plugin's screen is open: a download's progress is only sent while it shows.
pub(crate) type ScreenOpen = Arc<AtomicBool>;

pub(crate) struct Config {
    pub store: Option<CredentialStore>,
    pub settings_path: Option<PathBuf>,
    pub output: OutputFactory,
    /// Where downloaded books live (none: downloading is off).
    pub downloads: Option<Downloads>,
    /// How long a download may go with no bytes before it counts as stalled.
    pub stall_after: Duration,
}

impl Config {
    pub fn standard() -> Config {
        Config {
            store: CredentialStore::default_location().ok(),
            settings_path: Settings::default_path(),
            output: Arc::new(|| Box::new(WasapiOutput::new()) as Box<dyn AudioOutput>),
            downloads: Downloads::standard(),
            stall_after: STALL_AFTER,
        }
    }
}

pub(crate) enum Work {
    Request(Request),
    /// A player event, tagged with the player it came from.
    Player(u64, PlayerEvent),
    /// A sign-in that worked, from its thread, for the sign-in state it started in.
    Adopt(u64, Client),
    /// What a library thread read, for the sign-in it read it with.
    Loaded(u64, Update),
    /// A failure from a library thread, to decide whether to sign in again.
    Failed(u64, anyhow::Error),
    /// The server's place and clock as a session opened, for the player it opened with.
    Baseline(u64, Option<prestissimo_audiobookshelf::Progress>),
    /// A download's bytes so far and its total, for the download with that serial.
    DownloadProgress(u64, u64, u64),
    /// A download ended: whole (true), stopped (false), or failed.
    DownloadDone(u64, Result<bool, String>),
    /// Quit, then say so.
    Quit(Sender<()>),
}

pub(crate) fn start(mailbox: Mailbox, config: Config, audio: Audio, screen_epoch: Epoch, screen_open: ScreenOpen) -> std::io::Result<Sender<Work>> {
    let (tx, rx) = mpsc::channel();
    let me = tx.clone();
    std::thread::Builder::new().name("audiobooks".into()).spawn(move || Worker::new(mailbox, config, audio, screen_epoch, screen_open, me).run(rx))?;
    Ok(tx)
}

struct Playback {
    session: PlaybackSession,
    /// None once closed after a long pause.
    player: Option<Arc<Player>>,
    title: String,
    author: String,
    chapters: Arc<Vec<Chapter>>,
    position: f64,
    state: State,
    /// Since when it has been playing, for the listened time.
    playing_since: Option<Instant>,
    /// Seconds actually listened since the last report that reached the server.
    listened: f64,
    paused_at: Option<Instant>,
    last_report: Instant,
    /// Played or moved since the last report that reached the server.
    dirty: bool,
    /// What the server can hold of ours, and its clock for it (see [`Ours`]).
    ours: Ours,
    /// The server no longer knows this session (it restarted, say): the next resume opens a new one.
    lost: bool,
    /// Its player plays files of the book's download (its files are open while the player is).
    local: bool,
}

impl Playback {
    fn position(&self) -> f64 {
        self.player.as_ref().map_or(self.position, |p| p.position())
    }

    /// Moves the listened time on to now.
    fn count_listening(&mut self) {
        if let Some(since) = self.playing_since.take() {
            self.listened += since.elapsed().as_secs_f64();
            if self.state == State::Playing {
                self.playing_since = Some(Instant::now());
            }
        }
    }

    fn report_now(&mut self) -> ListeningReport {
        self.count_listening();
        self.position = self.position();
        ListeningReport { current_time: self.position, time_listened: self.listened, duration: self.session.duration }
    }
}

struct Worker {
    mailbox: Mailbox,
    config: Config,
    audio: Audio,
    screen_epoch: Epoch,
    screen_open: ScreenOpen,
    me: Sender<Work>,
    settings: Settings,
    client: Option<Arc<Client>>,
    /// Raised on every sign-in adopted, sign out and sign-in lost: what a thread brings back for
    /// an older one is dropped.
    client_gen: u64,
    playback: Option<Playback>,
    generation: u64,
    /// The screen's epoch of the last play or letting go handled here.
    epoch: u64,
    /// Downloaded books, those partly downloaded (bytes held), the one downloading and those
    /// waiting their turn.
    downloaded: HashSet<String>,
    partial: HashMap<String, u64>,
    downloading: Option<Downloading>,
    waiting: VecDeque<String>,
    download_serial: u64,
}

/// The download under way.
struct Downloading {
    id: String,
    /// Tells its thread's messages from those of a download stopped earlier.
    serial: u64,
    stop: Arc<AtomicBool>,
    done: u64,
    total: u64,
    /// When bytes last arrived (or it started).
    heard: Instant,
}

/// A download that reports nothing for this long has stalled (a connection that died without
/// closing, after sleep or a network change): it is let go and can be started again. A working
/// download reports before each wait on the server, and no wait is longer than a minute (renewing
/// the sign-in, finding and reaching the server then its answer, or one read), so a slow server is
/// not taken for a stall.
pub(crate) const STALL_AFTER: Duration = Duration::from_secs(90);

impl Worker {
    fn new(mailbox: Mailbox, config: Config, audio: Audio, screen_epoch: Epoch, screen_open: ScreenOpen, me: Sender<Work>) -> Worker {
        let settings = Settings::load(config.settings_path.as_deref());
        let found = config.downloads.as_ref().map(Downloads::scan).unwrap_or_default();
        Worker {
            mailbox,
            config,
            audio,
            screen_epoch,
            screen_open,
            me,
            settings,
            client: None,
            client_gen: 0,
            playback: None,
            generation: 0,
            epoch: 0,
            downloaded: found.complete,
            partial: found.partial,
            downloading: None,
            waiting: VecDeque::new(),
            download_serial: 0,
        }
    }

    fn run(mut self, rx: Receiver<Work>) {
        loop {
            let work = match self.deadline() {
                Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                    Ok(work) => Some(work),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(work) => Some(work),
                    Err(_) => break,
                },
            };
            match work {
                None => self.on_timer(),
                Some(Work::Quit(done)) => {
                    self.quit();
                    let _ = done.send(());
                    break;
                }
                Some(Work::Request(request)) => self.request(request),
                Some(Work::Player(generation, event)) if generation == self.generation => self.player_event(event),
                Some(Work::Player(..)) => {}
                Some(Work::Adopt(gen, client)) if gen == self.client_gen => self.adopt(client),
                Some(Work::Loaded(gen, update)) if gen == self.client_gen => self.mailbox.send(update),
                Some(Work::Failed(gen, e)) if gen == self.client_gen => self.failed(&e),
                Some(Work::Adopt(..) | Work::Loaded(..) | Work::Failed(..)) => {}
                Some(Work::Baseline(generation, place)) if generation == self.generation => self.baseline(place),
                Some(Work::Baseline(..)) => {}
                Some(Work::DownloadProgress(serial, done, total)) => {
                    if let Some(d) = self.downloading.as_mut().filter(|d| d.serial == serial) {
                        (d.done, d.total, d.heard) = (done, total, Instant::now());
                        // Each message redraws the player: only while the screen shows the bytes.
                        if self.screen_open.load(Ordering::Acquire) {
                            self.send_downloads();
                        }
                    }
                }
                Some(Work::DownloadDone(serial, result)) => self.download_done(serial, result),
            }
        }
    }

    /// When the worker must wake by itself: the next report while playing, closing the player
    /// after a long pause, or a download that stalled.
    fn deadline(&self) -> Option<Instant> {
        let stall = self.downloading.as_ref().map(|d| d.heard + self.config.stall_after);
        match (self.playback_deadline(), stall) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn playback_deadline(&self) -> Option<Instant> {
        let p = self.playback.as_ref()?;
        match p.state {
            State::Playing => Some(p.last_report + REPORT_EVERY),
            State::Paused if p.player.is_some() => p.paused_at.map(|t| t + RELEASE_AFTER),
            _ => None,
        }
    }

    fn on_timer(&mut self) {
        let now = Instant::now();
        if self.downloading.as_ref().is_some_and(|d| d.heard + self.config.stall_after <= now) {
            self.stop_current_download();
            self.notice("The download stalled with nothing arriving for a while. D on the book tries again.");
            self.next_download();
            self.send_downloads();
        }
        if !self.playback_deadline().is_some_and(|t| t <= now) {
            return;
        }
        let Some(p) = self.playback.as_mut() else { return };
        match p.state {
            State::Playing => {
                self.report();
            }
            State::Paused => {
                if let Some(player) = p.player.take() {
                    p.position = player.position();
                    self.set_audio(None);
                    player.close();
                    self.generation += 1;
                }
            }
            State::Opening => {}
        }
    }

    fn request(&mut self, request: Request) {
        match request {
            Request::Restore => self.restore(),
            Request::SignIn { server, username, password } => self.sign_in(server, username, password),
            Request::SignOut => self.sign_out(),
            Request::Reload => self.load_library(),
            Request::Open(id) => self.open(id),
            Request::Play { book, at, epoch } => {
                self.epoch = self.epoch.max(epoch);
                self.play(&book, at);
            }
            Request::Transport(command) => self.transport(command),
            Request::Speed(speed) => self.set_speed(speed),
            Request::Release { epoch } => {
                self.epoch = self.epoch.max(epoch);
                self.finish_playback(false);
                self.send_now();
            }
            Request::Download(id) => self.download(id),
            Request::StopDownload(id) => self.stop_download(&id),
            Request::RemoveDownload(id) => self.remove_download(&id),
        }
    }

    // ---- signing in (on threads of their own) ----

    fn restore(&mut self) {
        if self.client.is_some() {
            return self.load_library();
        }
        let store = self.config.store.clone();
        let (mailbox, me, gen) = (self.mailbox.clone(), self.me.clone(), self.client_gen);
        spawn("audiobooks-sign-in", move || {
            let saved = store.as_ref().and_then(|s| s.load().ok().flatten());
            let Some(credentials) = saved else {
                return mailbox.send(Update::NeedSignIn { server: String::new(), username: String::new(), message: None });
            };
            let (server, username) = (credentials.server.clone(), credentials.username.clone());
            match Client::from_credentials(credentials) {
                Ok(client) => {
                    let _ = me.send(Work::Adopt(gen, client));
                }
                Err(e) => mailbox.send(Update::NeedSignIn { server, username, message: Some(plain(&e)) }),
            }
        });
    }

    fn sign_in(&mut self, server: String, username: String, password: String) {
        let store = self.config.store.clone();
        let (mailbox, me, gen) = (self.mailbox.clone(), self.me.clone(), self.client_gen);
        spawn("audiobooks-sign-in", move || match Client::sign_in(&server, &username, &password) {
            Ok(client) => {
                if let Some(store) = &store {
                    if store.save(&client.credentials()).is_err() {
                        mailbox.send(Update::Notice("Signed in, but the sign-in could not be saved: you will be asked again next time.".into()));
                    }
                }
                let _ = me.send(Work::Adopt(gen, client));
            }
            Err(e) => mailbox.send(Update::NeedSignIn { server, username, message: Some(plain(&e)) }),
        });
    }

    fn adopt(&mut self, client: Client) {
        if let Some(store) = self.config.store.clone() {
            // A rotated refresh token is saved the moment it arrives.
            client.on_renewed(move |credentials| {
                let _ = store.save(credentials);
            });
        }
        self.mailbox.send(Update::SignedIn { server: client.server().to_owned(), username: client.username() });
        self.client = Some(Arc::new(client));
        self.client_gen += 1;
        self.load_library();
        self.send_downloads();
        self.next_download();
    }

    fn sign_out(&mut self) {
        self.finish_playback(false);
        self.send_now();
        // Downloads stop (what arrived stays on this PC); the books already downloaded stay too.
        self.waiting.clear();
        self.stop_current_download();
        self.send_downloads();
        self.client_gen += 1;
        if let Some(client) = self.client.take() {
            spawn("audiobooks-sign-out", move || {
                let _ = client.sign_out();
            });
        }
        if let Some(store) = &self.config.store {
            let _ = store.delete();
        }
        self.mailbox.send(Update::NeedSignIn { server: String::new(), username: String::new(), message: None });
    }

    /// A failure from the server: back to sign in when the sign-in stopped working, otherwise a
    /// notice.
    fn failed(&mut self, e: &anyhow::Error) {
        if AbsError::of(e).is_some_and(AbsError::needs_sign_in) {
            let (server, username) = self.client.as_ref().map(|c| (c.server().to_owned(), c.username())).unwrap_or_default();
            self.client = None;
            self.client_gen += 1;
            self.mailbox.send(Update::NeedSignIn { server, username, message: Some("Sign in again.".into()) });
        } else {
            self.notice(&plain(e));
        }
    }

    // ---- the library (on threads of their own) ----

    fn load_library(&mut self) {
        let Some(client) = self.client.clone() else { return };
        let (me, gen) = (self.me.clone(), self.client_gen);
        spawn("audiobooks-library", move || {
            let loaded = (|| -> anyhow::Result<_> {
                let libraries = client.libraries()?;
                let library = libraries.first().ok_or_else(|| anyhow::anyhow!("The server has no book library."))?;
                let books = client.books(&library.id)?;
                let continuing = client.continue_listening(&library.id, 30)?;
                let places = client.places()?;
                Ok((books, continuing, places))
            })();
            match loaded {
                Ok((books, continuing, places)) => {
                    let places = places.into_iter().map(|p| (p.item_id.clone(), p)).collect();
                    let _ = me.send(Work::Loaded(gen, Update::Library { continuing, books, places }));
                }
                Err(e) => {
                    let _ = me.send(Work::Failed(gen, e));
                }
            }
        });
    }

    fn open(&mut self, id: String) {
        let Some(client) = self.client.clone() else { return };
        let (me, gen) = (self.me.clone(), self.client_gen);
        spawn("audiobooks-book", move || {
            let _ = me.send(match client.book(&id) {
                Ok(book) => Work::Loaded(gen, Update::Book(Box::new(book))),
                Err(e) => Work::Failed(gen, e),
            });
        });
    }

    // ---- playing ----

    fn play(&mut self, book_id: &str, at: Option<f64>) {
        self.finish_playback(false);
        let Some(client) = self.client.clone() else {
            self.notice("Sign in first.");
            return self.send_now();
        };
        let session = match client.play(book_id, &self.settings.device_id) {
            Ok(session) => session,
            Err(e) => {
                self.failed(&e);
                return self.send_now();
            }
        };
        if self.screen_let_go() {
            // The screen let go (or chose another book) while the session opened: never start it.
            let _ = client.close_without_report(&session.id);
            return;
        }
        let finished = session.duration > 0.0 && session.current_time >= session.duration - 1.0;
        let start = at.unwrap_or(if finished { 0.0 } else { session.current_time }).clamp(0.0, session.duration.max(0.0));
        let session_start = session.current_time;
        let title = session.display_title.clone();
        let author = session.display_author.clone();
        let chapters = Arc::new(session.chapters.clone());
        self.generation += 1;
        let mut playback = Playback {
            session,
            player: None,
            title,
            author,
            chapters,
            position: start,
            state: State::Opening,
            playing_since: None,
            listened: 0.0,
            paused_at: None,
            last_report: Instant::now(),
            // Starting somewhere other than the server's place is a move to report.
            dirty: at.is_some(),
            ours: Ours::opened(session_start),
            lost: false,
            local: false,
        };
        match self.start_player(&client, &playback.session, start) {
            Ok((player, local)) => {
                let player = Arc::new(player);
                self.set_audio(Some(player.clone()));
                playback.player = Some(player);
                playback.local = local;
                self.playback = Some(playback);
                // The server's own place and clock as the session opened (a finished book's
                // session opens at 0 while its place stays at the end): the baseline for "moved
                // on elsewhere", read off the way to the first sound.
                let (me, generation, item) = (self.me.clone(), self.generation, book_id.to_owned());
                spawn("audiobooks-baseline", move || {
                    let _ = me.send(Work::Baseline(generation, client.place(&item).ok().flatten()));
                });
            }
            Err(message) => {
                let _ = client.close_without_report(&playback.session.id);
                self.notice(&message);
            }
        }
        self.send_now();
    }

    /// The book's player, and whether it plays files of the book's download.
    fn start_player(&self, client: &Client, session: &PlaybackSession, at: f64) -> Result<(Player, bool), String> {
        let local = self.config.downloads.as_ref().and_then(|d| d.local_book(&session.item_id));
        let (tracks, from_disk) = tracks(session, local.as_ref(), |index| client.session_track_url(&session.id, index));
        let (events, from_player) = mpsc::channel();
        let me = self.me.clone();
        let generation = self.generation;
        std::thread::Builder::new()
            .name("audiobooks-player".into())
            .spawn(move || {
                for event in from_player {
                    if me.send(Work::Player(generation, event)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Player::start_with_output(tracks, at, self.settings.speed, self.settings.volume, events, (self.config.output)())
            .map(|player| (player, from_disk))
            .map_err(|e| e.message().to_owned())
    }

    /// The server's place and clock as the session opened, until a report of ours lands.
    fn baseline(&mut self, place: Option<prestissimo_audiobookshelf::Progress>) {
        let (Some(p), Some(place)) = (self.playback.as_mut(), place) else { return };
        p.ours.baseline(place.current_time, place.last_update_ms);
    }

    /// Whether the screen has let go of (or moved on from) the play being handled.
    fn screen_let_go(&self) -> bool {
        self.screen_epoch.load(std::sync::atomic::Ordering::Acquire) > self.epoch
    }

    fn set_audio(&self, player: Option<Arc<Player>>) {
        *self.audio.lock().unwrap_or_else(|e| e.into_inner()) = player;
    }

    fn transport(&mut self, command: Command) {
        let Some(p) = self.playback.as_ref() else { return };
        let position = p.position();
        let chapters = p.chapters.clone();
        // Space while the book still opens stops it from starting.
        let going = matches!(p.state, State::Playing | State::Opening);
        match command {
            Command::PlayPause if going => self.pause(),
            Command::PlayPause | Command::Play => self.resume(),
            Command::Pause => self.pause(),
            Command::Back => self.seek(position - BACK),
            Command::Forward => self.seek(position + FORWARD),
            Command::Next => {
                if let Some(start) = next_chapter(&chapters, position) {
                    self.seek(start);
                }
            }
            Command::Previous => self.seek(previous_chapter(&chapters, position)),
            Command::Seek(seconds) => {
                let base = chapter_at(&chapters, position).map_or(0.0, |c| c.start);
                self.seek(base + seconds);
            }
            Command::SetVolume(volume) => {
                self.settings.volume = volume.min(100);
                self.settings.save(self.config.settings_path.as_deref());
                if let Some(player) = self.playback.as_ref().and_then(|p| p.player.as_ref()) {
                    player.set_volume(self.settings.volume);
                }
                self.send_now();
            }
        }
    }

    fn set_speed(&mut self, speed: f64) {
        self.settings.speed = clamp_speed(speed);
        self.settings.save(self.config.settings_path.as_deref());
        if let Some(player) = self.playback.as_ref().and_then(|p| p.player.as_ref()) {
            player.set_speed(self.settings.speed);
        }
        self.send_now();
    }

    fn pause(&mut self) {
        let Some(p) = self.playback.as_mut() else { return };
        if p.state == State::Paused {
            return;
        }
        if let Some(player) = &p.player {
            player.pause();
        }
        p.position = p.position();
        p.count_listening();
        p.state = State::Paused;
        p.playing_since = None;
        p.paused_at = Some(Instant::now());
        if self.report() {
            self.note_server_time();
        }
        self.send_now();
    }

    fn resume(&mut self) {
        let Some(p) = self.playback.as_mut() else { return };
        if p.state == State::Playing {
            return;
        }
        let mut target = p.position();
        // A long pause: the place may have moved on elsewhere (Prologue on the phone).
        if p.paused_at.is_some_and(|t| t.elapsed() >= RECHECK_AFTER) {
            if let Some(client) = &self.client {
                if let Some(elsewhere) = moved_elsewhere(client, &p.session.item_id, &p.ours, target) {
                    target = elsewhere;
                    p.dirty = false;
                    // Adopted: from here on the server holding this place means nothing new.
                    p.ours.adopted(elsewhere);
                }
            }
        }
        if p.player.is_none() || p.lost {
            // Closed after a long pause, or the server lost the session: a fresh session from here.
            let book = p.session.item_id.clone();
            let moved = p.dirty;
            self.play(&book, Some(target));
            if let Some(p) = self.playback.as_mut() {
                p.dirty = moved;
            }
            return;
        }
        let p = self.playback.as_mut().expect("checked above");
        let player = p.player.as_ref().expect("checked above");
        if (target - player.position()).abs() > 0.5 {
            player.seek(target);
            p.position = target;
        }
        player.resume();
        p.count_listening();
        p.state = State::Playing;
        p.playing_since = Some(Instant::now());
        p.paused_at = None;
        p.dirty = true;
        self.send_now();
    }

    fn seek(&mut self, to: f64) {
        let Some(p) = self.playback.as_mut() else { return };
        let to = to.clamp(0.0, p.session.duration.max(0.0));
        p.count_listening();
        p.position = to;
        p.dirty = true;
        if let Some(player) = &p.player {
            player.seek(to);
        }
        self.report();
        self.send_now();
    }

    fn player_event(&mut self, event: PlayerEvent) {
        let Some(p) = self.playback.as_mut() else { return };
        match event {
            PlayerEvent::Playing { book_time } => {
                p.position = book_time;
                if p.state != State::Playing {
                    p.state = State::Playing;
                    p.playing_since = Some(Instant::now());
                    p.paused_at = None;
                    p.dirty = true;
                }
            }
            PlayerEvent::Paused { book_time } => {
                p.position = book_time;
                if p.state != State::Paused {
                    p.count_listening();
                    p.state = State::Paused;
                    p.playing_since = None;
                    p.paused_at = Some(Instant::now());
                    self.report();
                }
            }
            PlayerEvent::Position { book_time } => p.position = book_time,
            PlayerEvent::TrackChanged { .. } => return,
            PlayerEvent::Ended => {
                p.position = p.session.duration;
                p.dirty = true;
                let title = p.title.clone();
                self.finish_playback(true);
                self.notice(&format!("Finished {title}."));
            }
            PlayerEvent::Error { message, fatal } => {
                if fatal {
                    // The stream broke: the next resume opens a fresh session from the place.
                    p.lost = true;
                    if p.state == State::Opening {
                        p.state = State::Paused;
                        p.paused_at = Some(Instant::now());
                    }
                }
                self.notice(&message);
            }
        }
        self.send_now();
    }

    /// Reports the place to the server (the listening session's sync); true when it got there.
    fn report(&mut self) -> bool {
        let Some(p) = self.playback.as_mut() else { return false };
        let report = p.report_now();
        p.last_report = Instant::now();
        let Some(client) = &self.client else { return false };
        // Sent: even if the answer is lost, this place on the server is ours.
        p.ours.sent(report.current_time);
        match client.sync(&p.session.id, &report) {
            Ok(()) => {
                // Listened time is only forgotten once the server has it.
                p.listened = 0.0;
                p.dirty = false;
                // The server holds exactly this now: older places of ours are history.
                p.ours.acknowledged(report.current_time);
                true
            }
            Err(e) if AbsError::of(&e).and_then(AbsError::status) == Some(404) => {
                p.lost = true;
                p.dirty = true;
                false
            }
            Err(e) => {
                p.dirty = true;
                self.failed(&e);
                false
            }
        }
    }

    /// The server's own time for the place just reported, for the newer-place check on resume.
    fn note_server_time(&mut self) {
        let (Some(p), Some(client)) = (self.playback.as_mut(), self.client.as_ref()) else { return };
        if let Ok(Some(place)) = client.place(&p.session.item_id) {
            p.ours.server_time(place.last_update_ms);
        }
    }

    /// Ends the listening session: the last report (only when the place moved since the last
    /// one, so a newer place set elsewhere is never written over), the session closed, the
    /// player closed.
    fn finish_playback(&mut self, finished: bool) {
        let Some(mut p) = self.playback.take() else { return };
        self.generation += 1;
        self.set_audio(None);
        if let Some(player) = &p.player {
            player.pause();
        }
        let mut report = p.report_now();
        if finished {
            report.current_time = p.session.duration;
        }
        if let Some(client) = &self.client {
            let mut moved = p.dirty || finished || p.state == State::Playing;
            if moved && !finished && p.state != State::Playing && moved_elsewhere(client, &p.session.item_id, &p.ours, report.current_time).is_some() {
                // Paused here with a report that never got through, and moved on elsewhere since:
                // the newer place wins.
                moved = false;
            }
            let closed = if moved { client.close(&p.session.id, &report) } else { client.close_without_report(&p.session.id) };
            if let Err(e) = closed {
                if AbsError::of(&e).and_then(AbsError::status) != Some(404) {
                    self.failed(&e);
                }
            }
        }
        if let Some(player) = p.player.take() {
            player.close();
        }
    }

    /// Quitting: the place goes to the server while the player closes, and the server never
    /// holds the exit up for longer than [`QUIT_LIMIT`]. A download stops (it resumes next time).
    fn quit(&mut self) {
        self.stop_current_download();
        let Some(mut p) = self.playback.take() else { return };
        self.set_audio(None);
        if let Some(player) = &p.player {
            player.pause();
        }
        let report = p.report_now();
        let (done, wait) = mpsc::channel();
        if let Some(client) = self.client.clone() {
            // A book still playing has moved on since its last report; a paused one only writes
            // its place when nobody moved the book on elsewhere meanwhile.
            let (id, item) = (p.session.id.clone(), p.session.item_id.clone());
            let playing = p.state == State::Playing;
            let (dirty, ours) = (p.dirty || playing, p.ours.clone());
            spawn("audiobooks-quit", move || {
                let write = dirty && (playing || moved_elsewhere(&client, &item, &ours, report.current_time).is_none());
                let _ = if write { client.close(&id, &report) } else { client.close_without_report(&id) };
                let _ = done.send(());
            });
        } else {
            let _ = done.send(());
        }
        let started = Instant::now();
        if let Some(player) = p.player.take() {
            player.close();
        }
        let _ = wait.recv_timeout(QUIT_LIMIT.saturating_sub(started.elapsed()));
    }

    fn send_now(&self) {
        let now = self.playback.as_ref().map(|p| Now {
            book_id: p.session.item_id.clone(),
            title: p.title.clone(),
            author: p.author.clone(),
            chapters: p.chapters.clone(),
            duration: p.session.duration,
            position: p.position(),
            state: p.state,
            speed: self.settings.speed,
            volume: self.settings.volume,
        });
        self.mailbox.send(Update::Now { epoch: self.epoch, now });
    }

    fn notice(&self, message: &str) {
        self.mailbox.send(Update::Notice(message.to_owned()));
    }

    // ---- downloads ----

    fn download(&mut self, id: String) {
        if self.config.downloads.is_none() {
            return self.notice("Downloads are not available here.");
        }
        let busy = self.downloading.as_ref().is_some_and(|d| d.id == id);
        if self.downloaded.contains(&id) || busy || self.waiting.contains(&id) {
            return;
        }
        self.waiting.push_back(id);
        self.next_download();
        self.send_downloads();
    }

    /// Starts the next waiting download, one at a time, on a thread of its own.
    fn next_download(&mut self) {
        if self.downloading.is_some() {
            return;
        }
        let (Some(client), Some(downloads)) = (self.client.clone(), self.config.downloads.clone()) else { return };
        let Some(id) = self.waiting.pop_front() else { return };
        self.partial.remove(&id);
        self.download_serial += 1;
        let serial = self.download_serial;
        let stop = Arc::new(AtomicBool::new(false));
        self.downloading = Some(Downloading { id: id.clone(), serial, stop: stop.clone(), done: 0, total: 0, heard: Instant::now() });
        let me = self.me.clone();
        spawn("audiobooks-download", move || {
            let result = (|| -> anyhow::Result<bool> {
                let book = client.book(&id)?;
                let mut last: Option<Instant> = None;
                downloads.download(&client, &id, &book.summary.title, &book.audio_files, |done, total| {
                    // At most four reports a second.
                    if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) || done == total {
                        last = Some(Instant::now());
                        let _ = me.send(Work::DownloadProgress(serial, done, total));
                    }
                    !stop.load(Ordering::Acquire)
                })
            })();
            let _ = me.send(Work::DownloadDone(serial, result.map_err(|e| plain(&e))));
        });
    }

    fn download_done(&mut self, serial: u64, result: Result<bool, String>) {
        let Some(d) = self.downloading.take_if(|d| d.serial == serial) else { return };
        match result {
            Ok(true) => {
                self.downloaded.insert(d.id);
            }
            Ok(false) => self.note_partial(&d.id),
            Err(message) => {
                self.note_partial(&d.id);
                self.notice(&format!("The download stopped: {message}"));
            }
        }
        self.next_download();
        self.send_downloads();
    }

    /// Lets go of the download under way at once. Its thread stops before writing anything more,
    /// and whatever it says later is ignored. What arrived stays, to carry on or remove.
    fn stop_current_download(&mut self) {
        if let Some(d) = self.downloading.take() {
            d.stop.store(true, Ordering::Release);
            self.note_partial(&d.id);
        }
    }

    /// Notes what a book not downloaded whole holds on this PC (one listing of its folder).
    fn note_partial(&mut self, id: &str) {
        let bytes = self.config.downloads.as_ref().map_or(0, |d| d.bytes_here(id));
        if bytes > 0 {
            self.partial.insert(id.to_owned(), bytes);
        } else {
            self.partial.remove(id);
        }
    }

    fn stop_download(&mut self, id: &str) {
        self.waiting.retain(|w| w != id);
        if self.downloading.as_ref().is_some_and(|d| d.id == id) {
            self.stop_current_download();
            self.next_download();
        }
        self.send_downloads();
    }

    fn remove_download(&mut self, id: &str) {
        let Some(downloads) = self.config.downloads.clone() else { return };
        // Its files are open while its player plays them: the book stops first, its place saved
        // as on any stop. A book that streams, or whose player closed after a long pause, plays on.
        if self.playback.as_ref().is_some_and(|p| p.session.item_id == id && p.player.is_some() && p.local) {
            self.finish_playback(false);
            self.send_now();
        }
        self.stop_download(id);
        if let Err(e) = downloads.remove(id) {
            self.notice(&format!("The download could not be removed: {e}"));
        }
        if downloads.is_complete(id) {
            self.downloaded.insert(id.to_owned());
        } else {
            self.downloaded.remove(id);
        }
        self.note_partial(id);
        self.send_downloads();
    }

    fn send_downloads(&self) {
        self.mailbox.send(Update::Downloads(DownloadsView {
            done: self.downloaded.clone(),
            partial: self.partial.iter().filter(|(id, _)| !self.downloaded.contains(*id)).map(|(id, b)| (id.clone(), *b)).collect(),
            active: self.downloading.as_ref().map(|d| (d.id.clone(), d.done, d.total)),
            waiting: self.waiting.iter().cloned().collect(),
        }));
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).spawn(work);
}

/// The player's tracks for a session: each from this PC when the book is downloaded (`local`),
/// otherwise the session's own track address (`remote`), which needs no token while the session
/// is open, so a long book is never cut off by a token running out. True when any plays from
/// this PC.
pub(crate) fn tracks(session: &PlaybackSession, local: Option<&LocalBook>, remote: impl Fn(u32) -> String) -> (Vec<Track>, bool) {
    let mut from_disk = false;
    let tracks = session
        .audio_tracks
        .iter()
        .map(|t| {
            let path = local.and_then(|book| book.track(ino_of(&t.content_url)?, t.duration));
            from_disk |= path.is_some();
            Track {
                source: path.map_or_else(|| remote(t.index), |p| p.to_string_lossy().into_owned()),
                start_offset: t.start_offset,
                duration: t.duration,
            }
        })
        .collect();
    (tracks, from_disk)
}

/// The start of the chapter after the one `position` is in.
pub(crate) fn next_chapter(chapters: &[Chapter], position: f64) -> Option<f64> {
    chapters.iter().find(|c| c.start > position + 0.5).map(|c| c.start)
}

/// Previous chapter: the start of this chapter, or of the one before when within its first
/// [`RESTART_WITHIN`] seconds.
pub(crate) fn previous_chapter(chapters: &[Chapter], position: f64) -> f64 {
    let Some(i) = chapters.iter().rposition(|c| c.start <= position) else { return 0.0 };
    if position - chapters[i].start > RESTART_WITHIN || i == 0 {
        chapters[i].start
    } else {
        chapters[i - 1].start
    }
}

/// The server's place for `item` when it was moved on elsewhere since our last report: it is not
/// the place we last reported (or opened the session at), and it is newer and different.
fn moved_elsewhere(client: &Client, item: &str, ours: &Ours, here: f64) -> Option<f64> {
    let place = client.place(item).ok()??;
    ours.elsewhere(place.current_time, place.last_update_ms, here).then_some(place.current_time)
}

/// What the server can hold of ours, and the server's clock for it. The server holds either the
/// last place it acknowledged from us (or the place the session opened at, or one adopted from
/// elsewhere), or a place we sent after it whose answer never came back. Nothing older: the server
/// holding anything else means another app moved the book on.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Ours {
    places: Vec<f64>,
    /// A report of ours reached the server (the baseline read at open no longer applies).
    acked: bool,
    /// The server's time (`lastUpdate`) for the place it holds of ours.
    server_ms: i64,
}

impl Ours {
    pub(crate) fn opened(at: f64) -> Ours {
        Ours { places: vec![at], acked: false, server_ms: 0 }
    }

    /// The server's own place and clock as the session opened (a finished book's session opens
    /// at 0 while its place stays at the end), until a report of ours lands.
    pub(crate) fn baseline(&mut self, place: f64, server_ms: i64) {
        if !self.acked {
            self.server_ms = server_ms;
            note_ours(&mut self.places, place);
        }
    }

    /// A report about to be sent: even if its answer is lost, the server may hold it.
    pub(crate) fn sent(&mut self, place: f64) {
        note_ours(&mut self.places, place);
    }

    /// The server acknowledged this report: it holds exactly this now.
    pub(crate) fn acknowledged(&mut self, place: f64) {
        self.places = vec![place];
        self.acked = true;
    }

    /// We took a place another app set: the server holding it means nothing new.
    pub(crate) fn adopted(&mut self, place: f64) {
        self.places = vec![place];
    }

    /// The server's time for the place just acknowledged.
    pub(crate) fn server_time(&mut self, server_ms: i64) {
        self.server_ms = server_ms;
    }

    /// Whether the server's place was set by another app since: none of ours, newer than our
    /// last on the server's clock, and different from where we are.
    pub(crate) fn elsewhere(&self, server_place: f64, server_update_ms: i64, here: f64) -> bool {
        elsewhere(server_place, server_update_ms, &self.places, self.server_ms, here)
    }
}

/// The decision behind [`moved_elsewhere`]: the server's place is none of ours, it was set after
/// our last report (server clock), and it differs from where we are.
pub(crate) fn elsewhere(server_place: f64, server_update_ms: i64, ours: &[f64], our_report_server_ms: i64, here: f64) -> bool {
    let our_own = ours.iter().any(|r| (r - server_place).abs() <= 2.0);
    !our_own && newer_place_elsewhere(server_update_ms, our_report_server_ms, server_place, here)
}

/// Remembers a place as ours (bounded: the newest few hundred are plenty for one session).
fn note_ours(ours: &mut Vec<f64>, place: f64) {
    if ours.last().is_some_and(|last| (last - place).abs() <= 0.5) {
        return;
    }
    if ours.len() >= 512 {
        ours.remove(0);
    }
    ours.push(place);
}

/// Whether the server holds a place set elsewhere after our last report (both times on the
/// server's clock), worth jumping to.
pub(crate) fn newer_place_elsewhere(server_update_ms: i64, our_report_server_ms: i64, server_time: f64, ours: f64) -> bool {
    server_update_ms > our_report_server_ms && (server_time - ours).abs() > 2.0
}

/// A failure as one plain sentence for the screen.
pub(crate) fn plain(e: &anyhow::Error) -> String {
    match AbsError::of(e) {
        Some(AbsError::LoginRefused) => "That username and password were not accepted.".into(),
        Some(AbsError::SignInNeeded) => "Sign in again.".into(),
        Some(AbsError::Offline(why)) => format!("The server could not be reached: {why}"),
        _ => {
            let text = e.to_string();
            if text.is_empty() {
                "Something went wrong talking to the server.".into()
            } else {
                text
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chapters() -> Vec<Chapter> {
        (0..4).map(|i| Chapter { id: i, start: i as f64 * 100.0, end: (i + 1) as f64 * 100.0, title: format!("Chapter {}", i + 1) }).collect()
    }

    #[test]
    fn next_and_previous_chapter_follow_the_usual_rules() {
        let c = chapters();
        assert_eq!(next_chapter(&c, 150.0), Some(200.0));
        assert_eq!(next_chapter(&c, 399.0), None, "no chapter after the last");
        assert_eq!(previous_chapter(&c, 150.0), 100.0, "back to the start of this chapter");
        assert_eq!(previous_chapter(&c, 101.0), 0.0, "within its first seconds: the one before");
        assert_eq!(previous_chapter(&c, 1.0), 0.0);
        assert_eq!(previous_chapter(&[], 50.0), 0.0);
    }

    #[test]
    fn a_place_we_wrote_found_or_adopted_is_never_elsewhere() {
        // We opened at the server's 1000 and sent 1015 (its answer lost), 1030 and 1040.
        let ours = [1000.0, 1015.0, 1030.0, 1040.0];
        assert!(!elsewhere(1015.0, 9_000, &ours, 5_000, 1040.0), "the server holds a place we sent");
        assert!(!elsewhere(1000.0, 9_000, &ours, 5_000, 1040.0), "still the place we opened at");
        assert!(elsewhere(2400.0, 9_000, &ours, 5_000, 1040.0), "the phone moved on");
        assert!(!elsewhere(2400.0, 4_000, &ours, 5_000, 1040.0), "older than our last report");
        // A finished book restarted here: the server keeps the finished place, which is ours.
        assert!(!elsewhere(36_000.0, 9_000, &[36_000.0, 0.0], 9_000, 40.0));
        let mut noted = Vec::new();
        for place in [1.0, 1.2, 5.0] {
            note_ours(&mut noted, place);
        }
        assert_eq!(noted, [1.0, 5.0], "near repeats are kept once");
    }

    #[test]
    fn what_counts_as_ours_follows_what_the_server_can_hold() {
        // A finished book restarted here: the session opens at 0, the server keeps the end.
        let mut ours = Ours::opened(0.0);
        ours.baseline(36_000.0, 7_000);
        assert!(!ours.elsewhere(36_000.0, 7_000, 40.0), "the finished place we opened on is ours");
        // Sent at 15 s and 30 s; the second answer was lost.
        ours.sent(15.0);
        ours.acknowledged(15.0);
        ours.server_time(8_000);
        ours.baseline(36_000.0, 7_000);
        assert!(ours.elsewhere(36_000.0, 9_000, 40.0), "once a report landed, the old baseline is history");
        ours.sent(30.0);
        assert!(!ours.elsewhere(30.0, 9_000, 40.0), "a place we sent whose answer was lost");
        // Acknowledged at 1300: an old place of ours set again later is someone else's.
        ours.acknowledged(1300.0);
        ours.server_time(10_000);
        assert!(ours.elsewhere(15.0, 11_000, 1300.0), "a phone rewind onto ground we played");
        assert!(ours.elsewhere(30.0, 11_000, 1300.0));
        assert!(!ours.elsewhere(1300.0, 11_000, 1305.0), "the place we last reported");
        // Adopting the phone's place makes it ours.
        ours.adopted(2400.0);
        assert!(!ours.elsewhere(2400.0, 11_000, 2400.0));
        assert!(ours.elsewhere(5000.0, 12_000, 2400.0), "and only it");
    }

    #[test]
    fn only_a_newer_and_different_place_elsewhere_wins() {
        assert!(newer_place_elsewhere(10_000, 5_000, 900.0, 300.0));
        assert!(!newer_place_elsewhere(5_000, 5_000, 900.0, 300.0), "our own report");
        assert!(!newer_place_elsewhere(10_000, 5_000, 301.0, 300.0), "the same place");
        assert!(!newer_place_elsewhere(1_000, 5_000, 900.0, 300.0), "older than ours");
    }
}
