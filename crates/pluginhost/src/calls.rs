//! Answering plugins' calls: [`Services`] and the UI's side, [`Bridge`].

use crate::downloads::Downloads;
use crate::player::{OutputFactory, PlayerService};
use crate::storage::Storage;
use crate::watch::{self, WatchHub};
use prestissimo_apple::{ContentRating, Song};
use prestissimo_bookplayer::{AudioOutput, WasapiOutput};
use prestissimo_plugin::{ControlAnswer, ControlOp, Event, Form, HostAnswer, HostCall, PlaybackState, Playing, Screen, SongRating, SongRef, TransportCommand};
use prestissimo_sources::{pick_playlist, Catalogue, Library};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The UI's side of the host. Every method is called on a plugin's thread and returns at once:
/// the UI picks the work up on its own thread.
pub trait Bridge: Send + Sync {
    /// The plugin's latest screen. Only the latest one matters.
    fn screen(&self, plugin: usize, screen: Screen);
    fn notice(&self, plugin: usize, text: String);
    fn ask(&self, plugin: usize, id: String, question: String);
    fn settings_form(&self, plugin: usize, form: Form);
    /// An operation on Prestissimo's own player. The answer goes back through `reply`, once. A
    /// reply dropped without an answer leaves the call waiting until [`ACT_LIMIT`].
    fn act(&self, plugin: usize, op: ControlOp, reply: Sender<ControlAnswer>);
    /// The plugin stopped on its own (it panicked, or did not start), and why.
    fn stopped(&self, plugin: usize, why: String);
    /// What the plugin plays changed: through the player service (it started, paused, moved to
    /// another track or chapter, ended, failed or stopped), or as it reported its own audio (a
    /// report that is news). The UI reads the new state from [`Services::player`] and
    /// [`Services::reported`]. Not called for the player's position as it moves within a
    /// chapter, nor for a report that only says it plays on.
    fn audio_changed(&self, plugin: usize) {
        let _ = plugin;
    }
}

/// Why a plugin has no data folder: it has no settings, secrets or downloads then.
const NO_FOLDER: &str = "Prestissimo has no data folder for this plugin, as %APPDATA% is not set to a full path.";

/// How long a call acting on the player waits for the UI before giving up.
pub const ACT_LIMIT: Duration = Duration::from_secs(5);

/// The most songs a library search gives a plugin.
pub const SEARCH_MAX: usize = 1_000;

/// The longest query searched, in characters.
const QUERY_MAX: usize = 200;

/// Where plugins' searches and playlists come from (see [`Services::with_sources`]).
struct Sources {
    library: Box<dyn Library>,
    catalogue: Box<dyn Catalogue>,
}

/// A song as acting on the player sees it: with Apple's rating when it has one, so the queue
/// marks an explicit song a plugin plays.
fn song_ref(song: &Song) -> SongRef {
    let rating = match song.rating {
        ContentRating::Explicit => Some(SongRating::Explicit),
        ContentRating::Clean => Some(SongRating::Clean),
        ContentRating::None => None,
    };
    SongRef { id: song.catalog_id.clone(), name: song.name.clone(), artist: song.artist.clone(), album: song.album.clone(), length: song.duration_ms as f64 / 1000.0, rating }
}

/// Whether a song can be played: it has a catalogue id.
fn playable(song: &Song) -> bool {
    song.catalog_id.as_deref().is_some_and(|id| !id.trim().is_empty())
}

/// A query as searched: trimmed, at most [`QUERY_MAX`] characters. Err when there is nothing to
/// search for.
fn query(text: &str) -> Result<String, String> {
    let q: String = text.trim().chars().take(QUERY_MAX).collect();
    if q.is_empty() {
        return Err("Give words to search for.".into());
    }
    Ok(q)
}

/// The calls acting on the player that one plugin has waiting on the UI. Closing them answers
/// each at once and refuses later ones, so a plugin never waits on a UI that is busy quitting it.
pub(crate) struct Acts {
    /// The waiting calls' reply channels; `Err` with why, once closed.
    waiting: Mutex<Result<HashMap<u64, Sender<ControlAnswer>>, String>>,
    next: AtomicU64,
}

impl Acts {
    pub(crate) fn new() -> Acts {
        Acts { waiting: Mutex::new(Ok(HashMap::new())), next: AtomicU64::new(0) }
    }

    /// Registers a waiting call. `Err` with why when closed.
    fn enter(&self, reply: &Sender<ControlAnswer>) -> Result<u64, String> {
        let ticket = self.next.fetch_add(1, Ordering::Relaxed);
        match &mut *lock(&self.waiting) {
            Ok(waiting) => {
                waiting.insert(ticket, reply.clone());
                Ok(ticket)
            }
            Err(why) => Err(why.clone()),
        }
    }

    fn leave(&self, ticket: u64) {
        if let Ok(waiting) = &mut *lock(&self.waiting) {
            waiting.remove(&ticket);
        }
    }

    /// Answers every waiting call with an error saying `why`, and refuses later ones with it.
    /// Only the first close counts.
    pub(crate) fn close(&self, why: &str) {
        let mut slot = lock(&self.waiting);
        let Ok(waiting) = &mut *slot else {
            return;
        };
        for (_, reply) in waiting.drain() {
            let _ = reply.send(ControlAnswer::Error(why.to_string()));
        }
        *slot = Err(why.to_string());
    }
}

/// Each running plugin's events, by the plugin's number: how the services reach its thread.
#[derive(Default)]
pub(crate) struct Inboxes(Mutex<HashMap<usize, Sender<Event>>>);

impl Inboxes {
    /// Queues `event` for the plugin's thread. Dropped once the plugin is gone.
    pub(crate) fn send(&self, plugin: usize, event: Event) {
        if let Some(inbox) = lock(&self.0).get(&plugin) {
            let _ = inbox.send(event);
        }
    }
}

/// The audio plugins play on their own, as Prestissimo knows it.
#[derive(Default)]
struct OwnAudio {
    /// What each plugin last reported, with the state a transport command sent since is taken to
    /// have given it.
    reported: HashMap<usize, Playing>,
    /// The transport commands sent to each plugin, and how many of them it has handled.
    transports: HashMap<usize, Transports>,
    /// The state each plugin's audio was taken to be in after a transport command, while that
    /// stands.
    assumed: HashMap<usize, Assumed>,
}

#[derive(Default)]
struct Transports {
    sent: u64,
    handled: u64,
}

/// A state a transport command was taken to give a plugin's audio (a Pause, paused).
struct Assumed {
    state: PlaybackState,
    /// When it was taken, in milliseconds since the Unix epoch.
    since_ms: u64,
    /// The commands sent by then: it stands at least until the plugin has handled them all.
    upto: u64,
}

impl OwnAudio {
    /// Whether a report from plugin `plugin` is out of date: it says otherwise than the state
    /// taken after a transport command, and the plugin had not handled that command yet, or the
    /// report was made (`made`, when the plugin stamped it) before the command was sent. A report
    /// taken ends the assumption once the plugin has handled the command.
    fn out_of_date(&mut self, plugin: usize, playing: &Playing, made: Option<u64>) -> bool {
        let Some(assumed) = self.assumed.get(&plugin) else { return false };
        let unheard = self.transports.get(&plugin).map_or(0, |t| t.handled) < assumed.upto;
        if playing.state != assumed.state && (unheard || made.is_some_and(|at| at < assumed.since_ms)) {
            return true;
        }
        if !unheard {
            self.assumed.remove(&plugin);
        }
        false
    }

    /// Forgets plugin `plugin`'s own audio: it reported none, stopped or quit. What it last
    /// reported, if anything.
    fn forget(&mut self, plugin: usize) -> Option<Playing> {
        self.assumed.remove(&plugin);
        self.reported.remove(&plugin)
    }
}

/// Everything the host offers plugins. Shared by every plugin's thread.
pub struct Services {
    pub(crate) bridge: Arc<dyn Bridge>,
    log: Box<dyn Fn(usize, &str) + Send + Sync>,
    /// Each plugin's settings and secrets, in its data folder, made at its first call to them.
    storage: Mutex<HashMap<usize, Arc<Mutex<Storage>>>>,
    inboxes: Arc<Inboxes>,
    player: PlayerService,
    /// What each plugin that plays its own audio last reported, and the transport commands it
    /// was sent.
    own: Mutex<OwnAudio>,
    /// Each plugin's id, by its number.
    ids: Arc<Mutex<HashMap<usize, String>>>,
    /// The plugins that watch what plays.
    watch: Arc<WatchHub>,
    /// What the watchers last heard of what each plugin plays, so they hear only changes.
    watched: Arc<Mutex<HashMap<usize, Playing>>>,
    /// Where the plugins' data folders are, when not in `%APPDATA%` (tests).
    data_root: Option<PathBuf>,
    /// Each plugin's downloads, made at its first call to them.
    downloads: Mutex<HashMap<usize, Arc<Downloads>>>,
    /// The library and the catalogue, for searches and playlists; none in tests that need none.
    sources: Option<Sources>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tells the watchers what plugin `plugin` plays, when it is news to them (see
/// [`watch::changed`]). Published with `watched` held, so what two threads tell reaches every
/// watcher in the order `watched` took it, and watchers end on what it keeps. The locks are
/// always taken in one order: a plugin's own reports (`Services::own`), then `watched`, then the
/// hub's, then the inboxes'.
fn tell_watchers(hub: &WatchHub, watched: &Mutex<HashMap<usize, Playing>>, plugin: usize, playing: Playing) {
    let mut last = lock(watched);
    if last.get(&plugin).is_some_and(|l| !watch::changed(l, &playing)) {
        return;
    }
    last.insert(plugin, playing.clone());
    hub.publish(playing);
}

impl Services {
    /// `log` takes the plugin's lines, and the host's own lines about a plugin (each starting
    /// "Prestissimo"). The player service plays to Windows' default output.
    pub fn new(bridge: Arc<dyn Bridge>, log: impl Fn(usize, &str) + Send + Sync + 'static) -> Services {
        Services::with_output(bridge, log, Arc::new(|device| Box::new(WasapiOutput::with_device(device.map(str::to_owned))) as Box<dyn AudioOutput>))
    }

    /// [`Services::new`], with the player service playing to outputs made by `output` (a silent
    /// one in tests).
    pub fn with_output(bridge: Arc<dyn Bridge>, log: impl Fn(usize, &str) + Send + Sync + 'static, output: OutputFactory) -> Services {
        let inboxes = Arc::new(Inboxes::default());
        let watch = Arc::new(WatchHub::new(Arc::clone(&inboxes)));
        let ids: Arc<Mutex<HashMap<usize, String>>> = Arc::default();
        let watched: Arc<Mutex<HashMap<usize, Playing>>> = Arc::default();
        let player = {
            let (inboxes, bridge) = (Arc::clone(&inboxes), Arc::clone(&bridge));
            let (watch, ids, watched) = (Arc::clone(&watch), Arc::clone(&ids), Arc::clone(&watched));
            PlayerService::new(output, move |plugin, event| inboxes.send(plugin, Event::Player(event)))
                // Each event but the place as it moves within a chapter: the UI looks again.
                .changed_by(move |plugin| bridge.audio_changed(plugin))
                .watched_by(move |plugin, now, state| {
                    let source = lock(&ids).get(&plugin).cloned().unwrap_or_default();
                    tell_watchers(&watch, &watched, plugin, watch::from_service(source, &now, state));
                })
        };
        Services {
            bridge,
            log: Box::new(log),
            storage: Mutex::new(HashMap::new()),
            inboxes,
            player,
            own: Mutex::new(OwnAudio::default()),
            ids,
            watch,
            watched,
            data_root: None,
            downloads: Mutex::new(HashMap::new()),
            sources: None,
        }
    }

    /// Where plugins' searches and playlists come from: the library and the Apple Music
    /// catalogue, read on the plugin's own thread as prestissimo-mcp reads them (the player's
    /// `library.db` read only, a connection per call). Without them, searches are refused.
    pub fn with_sources(mut self, library: impl Library + 'static, catalogue: impl Catalogue + 'static) -> Services {
        self.sources = Some(Sources { library: Box::new(library), catalogue: Box::new(catalogue) });
        self
    }

    /// Each plugin's data folder at `<root>\<id>` rather than `%APPDATA%\prestissimo\plugin-data\<id>`,
    /// for tests.
    pub fn with_data_root(mut self, root: PathBuf) -> Services {
        self.data_root = Some(root);
        self
    }

    /// Plugin `plugin`'s data folder. None when it is not known (no id, or `%APPDATA%` is not a
    /// full path).
    fn data_dir(&self, plugin: usize) -> Option<PathBuf> {
        let id = lock(&self.ids).get(&plugin).cloned()?;
        match &self.data_root {
            Some(root) => Some(root.join(id)),
            None => crate::data_dir(&id),
        }
    }

    /// Plugin `plugin`'s settings and secrets, in its data folder, made at the first call.
    fn storage(&self, plugin: usize) -> Result<Arc<Mutex<Storage>>, String> {
        let mut all = lock(&self.storage);
        if let Some(storage) = all.get(&plugin) {
            return Ok(Arc::clone(storage));
        }
        let folder = self.data_dir(plugin).ok_or(NO_FOLDER)?;
        let storage = Arc::new(Mutex::new(Storage::new(folder)));
        all.insert(plugin, Arc::clone(&storage));
        Ok(storage)
    }

    /// Runs `f` on plugin `plugin`'s storage, and logs what the storage has to say, once.
    fn with_storage<T>(&self, plugin: usize, f: impl FnOnce(&mut Storage) -> Result<T, String>) -> Result<T, String> {
        let storage = self.storage(plugin)?;
        let mut storage = lock(&storage);
        let done = f(&mut storage);
        if let Some(note) = storage.take_note() {
            self.log(plugin, &note);
        }
        done
    }

    /// Plugin `plugin`'s data folder, made now.
    fn made_data_dir(&self, plugin: usize) -> Result<PathBuf, String> {
        let folder = self.data_dir(plugin).ok_or(NO_FOLDER)?;
        std::fs::create_dir_all(&folder).map_err(|e| format!("Prestissimo could not make the plugin's data folder: {e}."))?;
        Ok(folder)
    }

    /// Plugin `plugin`'s downloads, in `<its data folder>\downloads`, made at the first call.
    fn downloads(&self, plugin: usize) -> Result<Arc<Downloads>, String> {
        let mut all = lock(&self.downloads);
        if let Some(downloads) = all.get(&plugin) {
            return Ok(Arc::clone(downloads));
        }
        let folder = self.data_dir(plugin).ok_or(NO_FOLDER)?;
        let inboxes = Arc::clone(&self.inboxes);
        let downloads = Arc::new(Downloads::new(folder.join("downloads"), move |plugin, event| inboxes.send(plugin, Event::Download(event))));
        all.insert(plugin, Arc::clone(&downloads));
        Ok(downloads)
    }

    /// The player service, which plays for whichever plugin played last.
    pub fn player(&self) -> &PlayerService {
        &self.player
    }

    /// The plugins that watch what plays. The player publishes Apple Music's changes here.
    pub fn watch(&self) -> &WatchHub {
        &self.watch
    }

    /// What plugin `plugin` last reported playing on its own, when it plays its own audio: with
    /// the state a transport command sent since is taken to have given it (see
    /// [`Services::send_transport`]).
    pub fn reported(&self, plugin: usize) -> Option<Playing> {
        lock(&self.own).reported.get(&plugin).cloned()
    }

    /// Sends plugin `plugin`, which plays its own audio, a transport command, as
    /// [`Event::Transport`], and returns at once. With `state` (a Pause gives `Paused`, say), its
    /// audio is taken to be in that state from now on, as the player expects. That stands until
    /// the plugin has handled the command: a report that says otherwise and that it sent before
    /// then, or stamped before the command was sent, is out of date and is dropped. Without a
    /// report of its audio, there is nothing to take.
    pub fn send_transport(&self, plugin: usize, command: TransportCommand, state: Option<PlaybackState>) {
        {
            let mut guard = lock(&self.own);
            let own = &mut *guard;
            let count = own.transports.entry(plugin).or_default();
            count.sent += 1;
            let sent = count.sent;
            if let (Some(state), Some(playing)) = (state, own.reported.get_mut(&plugin)) {
                playing.state = state;
                own.assumed.insert(plugin, Assumed { state, since_ms: watch::now_ms(), upto: sent });
            }
        }
        self.inboxes.send(plugin, Event::Transport(command));
    }

    /// Plugin `plugin`'s thread has handled a transport command: its reports from now on are
    /// taken as they come (see [`Services::send_transport`]).
    pub(crate) fn transport_handled(&self, plugin: usize) {
        lock(&self.own).transports.entry(plugin).or_default().handled += 1;
    }

    /// How the services reach plugin `plugin`'s thread, and its id, which names its data folder.
    pub(crate) fn attach(&self, plugin: usize, id: &str, inbox: Sender<Event>) {
        lock(&self.ids).insert(plugin, id.to_owned());
        lock(&self.inboxes.0).insert(plugin, inbox);
    }

    /// Plugin `plugin` stopped, or quit: what it plays and downloads stops, without a word to it,
    /// and it watches no more. Watchers hear that what it played stopped.
    pub(crate) fn plugin_gone(&self, plugin: usize) {
        self.watch.set(plugin, false);
        if let Some(downloads) = lock(&self.downloads).get(&plugin) {
            downloads.stop_all(plugin);
        }
        let played = self.player.forget(plugin);
        // Held until the watchers are told, as for a report (see Services::report).
        let mut own = lock(&self.own);
        let reported = own.forget(plugin);
        if let Some(mut last) = reported.clone() {
            last.state = PlaybackState::Stopped;
            last.at_ms = watch::now_ms();
            tell_watchers(&self.watch, &self.watched, plugin, last);
        }
        drop(own);
        if played || reported.is_some() {
            self.bridge.audio_changed(plugin);
        }
    }

    /// What plugin `plugin` reported of its own audio: kept, and told to the watchers when it is
    /// news. Named by the plugin's id whatever it says, and stamped now when it has no time.
    /// True when it is news to the player too: a first report, a last one, or a change by the
    /// watchers' rule ([`watch::changed`]) from the one before. A plugin that reports its place
    /// each second as it plays on is no news. A report out of date against a transport command
    /// (see [`Services::send_transport`]) is dropped: no news, and nothing for the watchers.
    ///
    /// The plugin's audio and its own thread may report at once. What is kept is told to the
    /// watchers before the lock on what is kept is let go, so the watchers hear the reports in
    /// the order they were kept and end on the one kept last.
    fn report(&self, plugin: usize, playing: Option<Playing>) -> bool {
        let source = lock(&self.ids).get(&plugin).cloned().unwrap_or_default();
        let mut own = lock(&self.own);
        let (told, news) = match playing {
            Some(mut playing) => {
                playing.source = source;
                // Made before it came here, when the plugin stamped it.
                let made = (playing.at_ms != 0).then_some(playing.at_ms);
                if playing.at_ms == 0 {
                    playing.at_ms = watch::now_ms();
                }
                if own.out_of_date(plugin, &playing, made) {
                    return false;
                }
                let before = own.reported.insert(plugin, playing.clone());
                let news = before.is_none_or(|before| watch::changed(&before, &playing));
                (Some(playing), news)
            }
            None => match own.forget(plugin) {
                Some(mut last) => {
                    last.state = PlaybackState::Stopped;
                    last.at_ms = watch::now_ms();
                    (Some(last), true)
                }
                None => (None, false),
            },
        };
        if let Some(playing) = told {
            tell_watchers(&self.watch, &self.watched, plugin, playing);
        }
        drop(own);
        news
    }

    /// Whether plugin `plugin` runs here, as a DLL plugin: the host itself tells the watchers
    /// what it plays. False for a plugin the player runs in its own process.
    pub fn hosts(&self, plugin: usize) -> bool {
        lock(&self.ids).contains_key(&plugin)
    }

    /// The answer to a call that changed what the plugin plays.
    fn audio(&self, plugin: usize, done: Result<(), String>) -> HostAnswer {
        match done {
            Ok(()) => {
                self.bridge.audio_changed(plugin);
                HostAnswer::Ok
            }
            Err(why) => HostAnswer::Refused(why),
        }
    }

    /// Queues `event` for plugin `plugin`'s thread, and returns at once: a submitted settings
    /// page, say. Dropped once the plugin is gone.
    pub fn send(&self, plugin: usize, event: Event) {
        self.inboxes.send(plugin, event);
    }

    /// A line in the log for a plugin.
    pub fn log(&self, plugin: usize, line: &str) {
        (self.log)(plugin, line);
    }

    /// Answers one call from plugin `plugin`, on the caller's thread. It never waits on the UI
    /// thread, except that acting on the player waits for the UI's answer for at most
    /// [`ACT_LIMIT`].
    pub fn answer(&self, plugin: usize, call: HostCall) -> HostAnswer {
        self.answer_with(plugin, call, None)
    }

    /// As [`Services::answer`], with the plugin's waiting acts, which its runner can close.
    pub(crate) fn answer_with(&self, plugin: usize, call: HostCall, acts: Option<&Acts>) -> HostAnswer {
        match call {
            HostCall::Show(screen) => {
                self.bridge.screen(plugin, screen);
                HostAnswer::Ok
            }
            HostCall::Notice { text } => {
                self.bridge.notice(plugin, text);
                HostAnswer::Ok
            }
            HostCall::Ask { id, question } => {
                self.bridge.ask(plugin, id, question);
                HostAnswer::Ok
            }
            HostCall::SettingsForm(form) => {
                self.bridge.settings_form(plugin, form);
                HostAnswer::Ok
            }
            HostCall::Act(op) => self.act(plugin, op, acts),
            HostCall::Log { line } => {
                self.log(plugin, &line);
                HostAnswer::Ok
            }
            HostCall::DataDir => match self.made_data_dir(plugin) {
                Ok(folder) => HostAnswer::DataDir(folder),
                Err(why) => HostAnswer::Refused(why),
            },
            HostCall::Setting { key } => HostAnswer::Setting(self.with_storage(plugin, |s| s.setting(&key)).ok().flatten()),
            HostCall::SetSetting { key, value } => match self.with_storage(plugin, |s| s.set_setting(&key, value)) {
                Ok(()) => HostAnswer::Ok,
                Err(why) => HostAnswer::Refused(why),
            },
            HostCall::Secret { key } => HostAnswer::Secret(self.with_storage(plugin, |s| s.secret(&key)).ok().flatten()),
            HostCall::SetSecret { key, value } => match self.with_storage(plugin, |s| s.set_secret(&key, value)) {
                Ok(()) => HostAnswer::Ok,
                Err(why) => HostAnswer::Refused(why),
            },
            HostCall::Play(request) => self.audio(plugin, self.player.play(plugin, request)),
            HostCall::Player(command) => self.audio(plugin, self.player.command(plugin, command)),
            HostCall::Position => HostAnswer::Position(self.player.position(plugin)),
            HostCall::ReportPlaying(playing) => {
                // Only news wakes the UI: a report each second as it plays on does not.
                if self.report(plugin, playing) {
                    self.bridge.audio_changed(plugin);
                }
                HostAnswer::Ok
            }
            HostCall::Watch { on } => {
                self.watch.set(plugin, on);
                HostAnswer::Ok
            }
            HostCall::Download(job) => match self.downloads(plugin) {
                Ok(downloads) => {
                    downloads.start(plugin, job);
                    HostAnswer::Ok
                }
                Err(why) => HostAnswer::Refused(why),
            },
            HostCall::StopDownload { job } => {
                if let Ok(downloads) = self.downloads(plugin) {
                    downloads.stop(plugin, &job);
                }
                HostAnswer::Ok
            }
            HostCall::RemoveDownload { job } => match self.downloads(plugin).and_then(|d| d.remove(plugin, &job)) {
                Ok(()) => HostAnswer::Ok,
                Err(why) => HostAnswer::Refused(why),
            },
            HostCall::Downloads => HostAnswer::Downloads(self.downloads(plugin).map(|d| d.status(plugin)).unwrap_or_default()),
            HostCall::LocalFile { job, file } => HostAnswer::LocalFile(self.downloads(plugin).ok().and_then(|d| d.local_file(plugin, &job, &file))),
        }
    }

    /// The library and the catalogue, or why there are none.
    fn sources(&self) -> Result<&Sources, String> {
        self.sources.as_ref().ok_or_else(|| "Prestissimo has no library or catalogue to search here.".to_string())
    }

    /// A search or the playlists, answered here, on the plugin's thread: the UI never waits on
    /// the library or the network.
    fn look_up(&self, op: &ControlOp) -> Option<ControlAnswer> {
        let songs = |found: Vec<Song>| ControlAnswer::Songs { current: None, songs: found.iter().map(song_ref).collect() };
        let answer = match op {
            ControlOp::SearchLibrary { query: text, limit } => (|| {
                let q = query(text)?;
                let found = self.sources()?.library.search(&q, (*limit).clamp(1, SEARCH_MAX)).map_err(|e| format!("The library search failed: {e:#}"))?;
                Ok(songs(found))
            })(),
            ControlOp::SearchCatalog { query: text, limit } => (|| {
                let q = query(text)?;
                let found = self.sources()?.catalogue.search_songs(&q, *limit).map_err(|e| format!("The Apple Music catalogue search failed: {e:#}"))?;
                Ok(songs(found))
            })(),
            ControlOp::Playlists => (|| {
                let all = self.sources()?.library.playlists().map_err(|e| format!("The library could not be read: {e:#}"))?;
                Ok(ControlAnswer::Playlists(all.into_iter().map(|p| p.name).collect()))
            })(),
            _ => return None,
        };
        Some(answer.unwrap_or_else(ControlAnswer::Error))
    }

    /// A playlist's songs by its name, read here, as prestissimo-mcp's play_playlist reads them.
    fn playlist(&self, name: &str) -> Result<Vec<SongRef>, String> {
        let wanted = name.trim();
        if wanted.is_empty() {
            return Err("Give the playlist's name.".into());
        }
        let library = &self.sources()?.library;
        let all = library.playlists().map_err(|e| format!("The library could not be read: {e:#}"))?;
        let playlist = pick_playlist(&all, wanted)?;
        let songs = library.playlist_songs(playlist).map_err(|e| format!("The playlist could not be read: {e:#}"))?;
        if !songs.iter().any(playable) {
            return Err(format!("The playlist \"{}\" has no playable songs.", playlist.name));
        }
        Ok(songs.iter().map(song_ref).collect())
    }

    /// Acting on the player. Searches and the playlists are answered here ([`Services::look_up`]),
    /// and a playlist to play is read here and goes to the UI as its songs; everything else goes
    /// to the UI ([`Bridge::act`]), which answers within [`ACT_LIMIT`].
    fn act(&self, plugin: usize, op: ControlOp, acts: Option<&Acts>) -> HostAnswer {
        if let Some(answer) = self.look_up(&op) {
            return HostAnswer::Control(answer);
        }
        let op = match op {
            ControlOp::PlayPlaylist { name } => match self.playlist(&name) {
                Ok(songs) => ControlOp::Play { songs, start: 0 },
                Err(why) => return HostAnswer::Control(ControlAnswer::Error(why)),
            },
            op => op,
        };
        let (reply, answer) = channel();
        let ticket = match acts.map(|acts| acts.enter(&reply)).transpose() {
            Ok(ticket) => ticket,
            Err(why) => return HostAnswer::Refused(why),
        };
        self.bridge.act(plugin, op, reply);
        let answered = answer.recv_timeout(ACT_LIMIT).unwrap_or_else(|_| ControlAnswer::Error("the player is busy".into()));
        if let (Some(acts), Some(ticket)) = (acts, ticket) {
            acts.leave(ticket);
        }
        HostAnswer::Control(answered)
    }
}

impl std::fmt::Debug for Services {
    /// The plugins it knows, and which watch: never a setting, a secret or a track's source.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ids: std::collections::BTreeMap<usize, String> = lock(&self.ids).iter().map(|(i, id)| (*i, id.clone())).collect();
        f.debug_struct("Services").field("plugins", &ids).field("watch", &*self.watch).field("player", &self.player).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    /// A UI side that takes nothing.
    struct NoUi;

    impl Bridge for NoUi {
        fn screen(&self, _plugin: usize, _screen: Screen) {}
        fn notice(&self, _plugin: usize, _text: String) {}
        fn ask(&self, _plugin: usize, _id: String, _question: String) {}
        fn settings_form(&self, _plugin: usize, _form: Form) {}
        fn act(&self, _plugin: usize, _op: ControlOp, _reply: Sender<ControlAnswer>) {}
        fn stopped(&self, _plugin: usize, _why: String) {}
    }

    fn song(title: String) -> Playing {
        Playing { source: String::new(), title, artist: "A".into(), album: "B".into(), length: 200.0, position: 0.0, state: PlaybackState::Playing, at_ms: 0, speed: 1.0 }
    }

    /// A plugin playing its own audio reports from two threads at once (its audio thread and
    /// its own, say), round after round, each report news. After each round every watcher has
    /// heard last the report the player kept, never the one before it.
    #[test]
    fn reports_from_two_threads_reach_the_watchers_in_the_order_they_were_kept() {
        let services = Arc::new(Services::new(Arc::new(NoUi), |_, _: &str| {}));
        // Plugin 0 reports; plugins 1 to 20 watch.
        let (to_reporter, _reporter) = channel();
        services.attach(0, "own", to_reporter);
        let watchers: Vec<std::sync::mpsc::Receiver<Event>> = (1..=20)
            .map(|i| {
                let (tx, rx) = channel();
                services.attach(i, &format!("w{i}"), tx);
                services.watch().set(i, true);
                rx
            })
            .collect();
        const ROUNDS: usize = 2_000;
        let start = Arc::new(Barrier::new(3));
        let end = Arc::new(Barrier::new(3));
        let threads: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|name| {
                let (services, start, end) = (Arc::clone(&services), Arc::clone(&start), Arc::clone(&end));
                std::thread::spawn(move || {
                    for round in 0..ROUNDS {
                        start.wait();
                        services.answer(0, HostCall::ReportPlaying(Some(song(format!("{name}{round}")))));
                        end.wait();
                    }
                })
            })
            .collect();
        let mut stale = Vec::new();
        for round in 0..ROUNDS {
            start.wait();
            end.wait();
            let kept = services.reported(0).expect("a report is kept").title;
            for (i, watcher) in watchers.iter().enumerate() {
                let heard = watcher.try_iter().filter_map(|e| if let Event::Watch(p) = e { Some(p.title) } else { None }).last();
                if heard.as_deref() != Some(kept.as_str()) {
                    stale.push((round, i + 1, heard, kept.clone()));
                }
            }
        }
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(stale.is_empty(), "{} times a watcher ended on another report than the one kept, first {:?}", stale.len(), stale.first());
    }
}
