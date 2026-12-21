//! The player service: what plugins play through Prestissimo's own book player
//! (`prestissimo-bookplayer`), for whichever plugin played last.
//!
//! - A request is one timeline of tracks (full paths or http and https addresses), with chapters,
//!   a place, a speed and a volume. It is checked as it comes: a request with no tracks, tracks
//!   out of order or a file that is not there is refused at once, in words that never name a
//!   source (an address may carry a token).
//! - One plugin holds the service at a time. A plugin that plays stops another plugin's playback
//!   first, and that plugin hears [`PlayerEvent::Stopped`].
//! - Every method returns at once. The book player's threads open the tracks and the device, and
//!   what happens comes back as events, on a thread the service keeps for each player; they go
//!   to the plugin holding the service, through the `events` function given to
//!   [`PlayerService::new`].
//! - The transport (media keys, the media overlay, AI clients) follows the usual rules for books
//!   ([`PlayerService::transport`]): Back and Forward skip the request's seconds, Next goes to the
//!   next chapter's start, and Previous to the current chapter's start, or to the one before
//!   within [`RESTART_WITHIN`] seconds of it.
//! - After [`RELEASE_AFTER`] paused, the device stream closes (no device, no threads, no CPU), and
//!   it opens again on resume, at the same place. The plugin hears nothing of it. Paused, the
//!   service waits on nothing but that deadline: no polling.
//! - A change of speed, by the plugin's command or the transport, is told to the plugin once
//!   ([`PlayerEvent::Speed`]), clamped. Asking for what it is already is no change.
//! - The volume is the player's, one for every source ([`PlayerService::set_volume`]): what it
//!   plays at, mute included, whichever plugin plays. A plugin's own volume (the request's, a
//!   command's, the transport's) sets nothing. The plugin is told each change once
//!   ([`PlayerEvent::Volume`]).
//! - Watchers ([`PlayerService::watched_by`]) are told what plays after each event but the place
//!   as it moves, and after each call that may change it (a play, a command, the transport, a
//!   stop), so a pause or a seek reaches them at once. Whoever is told decides what is news. The
//!   place moving into another chapter is news too (the chapter is what is heard), so they are
//!   told then as well, and so is [`PlayerService::changed_by`].

use prestissimo_bookplayer::{AudioOutput, Event as BookEvent, Player, Track, MAX_SPEED, MIN_SPEED};
use prestissimo_plugin::{ChapterSpec, PlaybackState, PlayRequest, PlayerCommand, PlayerEvent, TransportCommand};
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Makes the audio output for each player, on the endpoint with the given id, or Windows'
/// default output for None; a silent one in tests.
pub type OutputFactory = Arc<dyn Fn(Option<&str>) -> Box<dyn AudioOutput> + Send + Sync>;

/// Told what plays for a plugin, and in which state (see [`PlayerService::watched_by`]).
type WatchFn = Box<dyn Fn(usize, NowState, PlaybackState) + Send + Sync>;

/// Told which plugin's playback changed in a way the player shows (see
/// [`PlayerService::changed_by`]).
type ChangedFn = Box<dyn Fn(usize) + Send + Sync>;

/// After this long paused, the service lets go of the device; resuming opens it again.
pub const RELEASE_AFTER: Duration = Duration::from_secs(10 * 60);

/// Previous goes to the chapter before when the place is within this many seconds of the
/// current chapter's start, and to the current chapter's start otherwise.
pub const RESTART_WITHIN: f64 = 3.0;

/// Next skips a chapter that starts within this many seconds after the place.
const NEXT_MARGIN: f64 = 0.5;

/// What Back and Forward skip when a request says nothing usable.
const BACK_SECS: f64 = 10.0;
const FORWARD_SECS: f64 = 30.0;

/// What the service plays now, for the now-playing line, the media overlay and AI clients.
/// Positions are seconds on the request's timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct NowState {
    /// The request's title (the book).
    pub title: String,
    /// The request's author.
    pub author: String,
    /// The chapter the place is in, when the request has chapters.
    pub chapter: Option<String>,
    /// Playing, or about to: false while paused, after the end and after a fatal error.
    pub playing: bool,
    pub position: f64,
    /// The whole timeline.
    pub length: f64,
    /// The chapter's start and length; without chapters, the whole timeline.
    pub chapter_start: f64,
    pub chapter_length: f64,
    /// 0 to 100: the player's volume, 0 while muted.
    pub volume: u8,
    pub speed: f64,
}

/// The player service. See the module's documentation.
pub struct PlayerService {
    shared: Arc<Shared>,
}

struct Shared {
    output: OutputFactory,
    /// Called with the state locked, so a plugin never hears of a player after it was stopped.
    /// It must return at once and never call the service.
    events: Box<dyn Fn(usize, PlayerEvent) + Send + Sync>,
    /// Told what plays after each change, with the state locked, like `events`.
    watch: Option<WatchFn>,
    /// Told after each event the player shows, with the state locked, like `events`.
    changed: Option<ChangedFn>,
    release_after: Duration,
    /// A player moved to another output on its own, and nobody has looked yet.
    fell_back: AtomicBool,
    state: Mutex<State>,
}

struct State {
    session: Option<Session>,
    /// The player's volume, 0 to 100 (0 while muted): what every player plays at.
    volume: u8,
    /// The audio output chosen in Settings: an endpoint id, or None for the system default.
    device: Option<String>,
    /// The number given to the latest player: each new one (a play, or a resume after the device
    /// was let go) gets the next, and only the session's own player's events count.
    generation: u64,
}

impl Default for State {
    fn default() -> Self {
        State { session: None, volume: 100, device: None, generation: 0 }
    }
}

/// What one plugin plays.
struct Session {
    plugin: usize,
    tracks: Vec<Track>,
    chapters: Vec<ChapterSpec>,
    title: String,
    author: String,
    back: f64,
    forward: f64,
    length: f64,
    speed: f64,
    volume: u8,
    /// None once the device was let go after a long pause.
    player: Option<Player>,
    /// The number of the player whose events count.
    generation: u64,
    /// The place as last heard, and where a player let go opens again.
    position: f64,
    /// Since when it has been paused with its player open.
    paused_at: Option<Instant>,
    /// The player moved to the system default output by itself (the one chosen failed), so it
    /// is on the default already.
    fell_back: bool,
    /// The track the plugin last heard of.
    track: Option<usize>,
    /// The chapter the watchers were last told of, by its number: the place moving into another
    /// one is news.
    told_chapter: Option<usize>,
}

/// A request, checked and made ready for the book player.
struct Resolved {
    tracks: Vec<Track>,
    chapters: Vec<ChapterSpec>,
    length: f64,
    at: f64,
    speed: f64,
    back: f64,
    forward: f64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_url(source: &str) -> bool {
    let lower = source.get(..8).unwrap_or(source).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Checks a request and turns it into the book player's tracks. Never names a source.
fn resolve(request: &PlayRequest) -> Result<Resolved, String> {
    if request.tracks.is_empty() {
        return Err("There is nothing to play: the request has no tracks.".into());
    }
    let mut tracks = Vec::with_capacity(request.tracks.len());
    let mut last = 0.0;
    for (i, t) in request.tracks.iter().enumerate() {
        let n = i + 1;
        if !(t.start.is_finite() && t.start >= 0.0 && t.length.is_finite() && t.length >= 0.0) {
            return Err(format!("Track {n} has a start or a length that is not a number of seconds."));
        }
        if t.start < last {
            return Err(format!("Track {n} starts before the track ahead of it."));
        }
        last = t.start;
        let source = t.source.trim();
        if !is_url(source) {
            let path = Path::new(source);
            if source.is_empty() || !path.is_absolute() {
                return Err(format!("Track {n} is neither a full path nor an http or https address."));
            }
            if !path.is_file() {
                return Err(format!("Track {n} is not on this PC."));
            }
        }
        tracks.push(Track { source: source.to_owned(), start_offset: t.start, duration: t.length });
    }
    // The book player finds its place by the lengths: without them it can only play from the
    // start, and would hear any other place as the start.
    if tracks.len() > 1 {
        if let Some(i) = tracks.iter().position(|t| t.duration <= 0.0) {
            return Err(format!("Track {} has no length: each track of a request of more than one needs its length in seconds.", i + 1));
        }
    }
    let length = tracks.iter().map(|t| t.start_offset + t.duration).fold(0.0, f64::max);
    if length <= 0.0 && request.at.is_finite() && request.at > 0.0 {
        return Err("The request starts partway but gives no length: starting partway needs the track's length in seconds.".into());
    }
    let mut chapters: Vec<ChapterSpec> = request.chapters.iter().filter(|c| c.start.is_finite() && c.end.is_finite() && c.start >= 0.0 && c.end >= c.start).cloned().collect();
    chapters.sort_by(|a, b| a.start.total_cmp(&b.start));
    let skip = |secs: f64, default: f64| if secs.is_finite() && secs > 0.0 { secs } else { default };
    Ok(Resolved {
        tracks,
        chapters,
        length,
        at: if request.at.is_finite() { request.at.clamp(0.0, length) } else { 0.0 },
        speed: if request.speed.is_finite() { request.speed.clamp(MIN_SPEED, MAX_SPEED) } else { 1.0 },
        back: skip(request.back_secs, BACK_SECS),
        forward: skip(request.forward_secs, FORWARD_SECS),
    })
}

/// The number of the chapter `position` is in: the one it falls within, or the last one after
/// its end.
fn chapter_index(chapters: &[ChapterSpec], position: f64) -> Option<usize> {
    chapters.iter().position(|c| c.start <= position && position < c.end).or_else(|| chapters.len().checked_sub(1).filter(|&last| position >= chapters[last].end))
}

/// The chapter `position` is in (see [`chapter_index`]).
fn chapter_at(chapters: &[ChapterSpec], position: f64) -> Option<&ChapterSpec> {
    chapter_index(chapters, position).map(|i| &chapters[i])
}

/// The start of the chapter after the one `position` is in.
fn next_chapter(chapters: &[ChapterSpec], position: f64) -> Option<f64> {
    chapters.iter().find(|c| c.start > position + NEXT_MARGIN).map(|c| c.start)
}

/// The start of the chapter `position` is in, or of the one before within [`RESTART_WITHIN`]
/// seconds of its start.
fn previous_chapter(chapters: &[ChapterSpec], position: f64) -> f64 {
    let Some(i) = chapters.iter().rposition(|c| c.start <= position) else { return 0.0 };
    if position - chapters[i].start > RESTART_WITHIN || i == 0 {
        chapters[i].start
    } else {
        chapters[i - 1].start
    }
}

/// Closes a player on a thread of its own: closing waits for its threads (moments, or up to
/// about two seconds for one stuck in a slow network read), and nobody should wait for that.
fn close_later(player: Player) {
    // Should the thread not start, the player is dropped with the error, and closes here.
    let _ = std::thread::Builder::new().name("plugin-player-close".into()).spawn(move || drop(player));
}

impl Session {
    fn position(&self) -> f64 {
        self.player.as_ref().map_or(self.position, Player::position)
    }

    fn playing(&self) -> bool {
        self.player.as_ref().is_some_and(|p| !p.is_paused())
    }

    fn now(&self) -> NowState {
        let position = self.position();
        let (chapter, chapter_start, chapter_length) = match chapter_at(&self.chapters, position) {
            Some(c) => (Some(c.title.clone()), c.start, (c.end - c.start).max(0.0)),
            None => (None, 0.0, self.length),
        };
        NowState {
            title: self.title.clone(),
            author: self.author.clone(),
            chapter,
            playing: self.playing(),
            position,
            length: self.length,
            chapter_start,
            chapter_length,
            volume: self.volume,
            speed: self.speed,
        }
    }

    /// Its state for watchers: playing, or paused (after its end too, ready to play again).
    fn watch_state(&self) -> PlaybackState {
        if self.playing() {
            PlaybackState::Playing
        } else {
            PlaybackState::Paused
        }
    }

    fn pause(&mut self) {
        if let Some(player) = &self.player {
            player.pause();
            self.paused_at.get_or_insert_with(Instant::now);
        }
    }

    /// Moves to `to`. Without a length, only to the start: the book player would hear any other
    /// place as the start, and a skip forward would start the track again.
    fn seek(&mut self, to: f64) {
        if !to.is_finite() || (self.length <= 0.0 && to > 0.0) {
            return;
        }
        let to = if self.length > 0.0 { to.clamp(0.0, self.length) } else { to.max(0.0) };
        self.position = to;
        if let Some(player) = &self.player {
            player.seek(to);
        }
    }

    /// Sets the speed, clamped. The event to tell the plugin when it changed.
    fn set_speed(&mut self, speed: f64) -> Option<PlayerEvent> {
        if !speed.is_finite() {
            return None;
        }
        let speed = speed.clamp(MIN_SPEED, MAX_SPEED);
        if speed == self.speed {
            return None;
        }
        self.speed = speed;
        if let Some(player) = &self.player {
            player.set_speed(self.speed);
        }
        Some(PlayerEvent::Speed { speed })
    }

    /// Plays at the player's volume, clamped. The event to tell the plugin when it changed.
    fn set_volume(&mut self, volume: u8) -> Option<PlayerEvent> {
        let volume = volume.min(100);
        if volume == self.volume {
            return None;
        }
        self.volume = volume;
        if let Some(player) = &self.player {
            player.set_volume(self.volume);
        }
        Some(PlayerEvent::Volume { volume })
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Tells the watchers what `s` plays, in `state`, and notes the chapter they heard of. Called
    /// with the state locked.
    fn tell(&self, s: &mut Session, state: PlaybackState) {
        let now = s.now();
        s.told_chapter = chapter_index(&s.chapters, now.position);
        if let Some(watch) = &self.watch {
            watch(s.plugin, now, state);
        }
    }

    /// Passes `event` on to plugin `plugin`, then tells `changed` when it is news the player
    /// shows: every event but the place as it moves, and the place moving into another chapter
    /// (`new_chapter`). Called with the state locked.
    fn say(&self, plugin: usize, event: PlayerEvent, new_chapter: bool) {
        let shown = new_chapter || !matches!(event, PlayerEvent::Position { .. });
        (self.events)(plugin, event);
        if let Some(changed) = self.changed.as_ref().filter(|_| shown) {
            changed(plugin);
        }
    }

    /// When the player numbered `generation` is to be let go: paused for the limit.
    fn release_due(&self, generation: u64) -> Option<Instant> {
        let st = self.lock();
        let s = st.session.as_ref().filter(|s| s.generation == generation)?;
        let paused = s.player.as_ref().is_some_and(Player::is_paused);
        s.paused_at.filter(|_| paused).map(|t| t + self.release_after)
    }

    /// Lets go of the player numbered `generation` when it is still paused at its deadline. True
    /// when its events count no more: it was let go, or another player has taken its place.
    fn release(&self, generation: u64) -> bool {
        let player = {
            let mut st = self.lock();
            let next = st.generation + 1;
            let Some(s) = st.session.as_mut().filter(|s| s.generation == generation) else { return true };
            let paused = s.player.as_ref().is_some_and(Player::is_paused);
            if !(paused && s.paused_at.is_some_and(|t| t + self.release_after <= Instant::now())) {
                return false;
            }
            let Some(player) = s.player.take() else { return true };
            s.position = player.position();
            s.paused_at = None;
            // Whatever the closing player still says counts no more.
            s.generation = next;
            st.generation = next;
            player
        };
        // Closed here, on the thread that served it.
        drop(player);
        true
    }

    /// An event from the player numbered `generation`: kept, and passed on to its plugin.
    fn heard(&self, generation: u64, event: BookEvent) {
        let mut st = self.lock();
        let Some(s) = st.session.as_mut().filter(|s| s.generation == generation) else { return };
        let out = match event {
            BookEvent::Playing { book_time } => {
                s.position = book_time;
                if s.playing() {
                    s.paused_at = None;
                }
                Some(PlayerEvent::Playing { at: book_time })
            }
            BookEvent::Paused { book_time } => {
                s.position = book_time;
                s.paused_at.get_or_insert_with(Instant::now);
                Some(PlayerEvent::Paused { at: book_time })
            }
            BookEvent::Position { book_time } => {
                s.position = book_time;
                Some(PlayerEvent::Position { at: book_time })
            }
            BookEvent::TrackChanged { index } => (s.track != Some(index)).then(|| {
                s.track = Some(index);
                PlayerEvent::Track { index }
            }),
            BookEvent::Ended => {
                s.position = s.position();
                s.paused_at.get_or_insert_with(Instant::now);
                Some(PlayerEvent::Ended)
            }
            BookEvent::Error { message, fatal } => Some(PlayerEvent::Error { message, fatal }),
            BookEvent::OutputFellBack { on_default } => {
                // Not a plugin's business. Only a player that really moved to the system default
                // is on it: one that opened the chosen device again is where it was.
                s.fell_back = on_default;
                if on_default {
                    // The harness is told, and looks at the outputs.
                    self.fell_back.store(true, Ordering::Release);
                    if let Some(changed) = &self.changed {
                        changed(s.plugin);
                    }
                }
                None
            }
        };
        if let Some(event) = out {
            let moving = matches!(event, PlayerEvent::Position { .. });
            // The chapter is what is heard: moving into another one, it is news.
            let new_chapter = moving && chapter_index(&s.chapters, s.position()) != s.told_chapter;
            self.say(s.plugin, event, new_chapter);
            if !moving || new_chapter {
                let state = s.watch_state();
                self.tell(s, state);
            }
        }
    }

    /// Serves the events of the player numbered `generation` until it closes. While it is paused
    /// with its player open, it also waits for the deadline to let it go.
    fn forward(&self, generation: u64, events: Receiver<BookEvent>) {
        loop {
            let event = match self.release_due(generation) {
                Some(due) => match events.recv_timeout(due.saturating_duration_since(Instant::now())) {
                    Ok(event) => Some(event),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match events.recv() {
                    Ok(event) => Some(event),
                    Err(_) => return,
                },
            };
            match event {
                Some(event) => self.heard(generation, event),
                None => {
                    if self.release(generation) {
                        return;
                    }
                }
            }
        }
    }
}

impl PlayerService {
    /// A service whose players play to outputs made by `output`, and whose events go to
    /// `events`, with the number of the plugin they are for. `events` is called with the
    /// service's state locked, so a plugin never hears of a player after it was stopped: it must
    /// return at once and never call the service.
    pub fn new(output: OutputFactory, events: impl Fn(usize, PlayerEvent) + Send + Sync + 'static) -> PlayerService {
        PlayerService { shared: Arc::new(Shared { output, events: Box::new(events), watch: None, changed: None, release_after: RELEASE_AFTER, fell_back: AtomicBool::new(false), state: Mutex::new(State::default()) }) }
    }

    /// Tells `changed` which plugin's playback changed in a way the player shows (its state, its
    /// track, the chapter heard, or that it stopped), after each event the plugin hears but the
    /// place as it moves within a chapter. Like `events`, it is called with the service's state
    /// locked: it must return at once and never call the service.
    pub fn changed_by(mut self, changed: impl Fn(usize) + Send + Sync + 'static) -> PlayerService {
        match Arc::get_mut(&mut self.shared) {
            Some(shared) => shared.changed = Some(Box::new(changed)),
            None => unreachable!("no player runs before the service is built"),
        }
        self
    }

    /// Tells `watch` what plays for which plugin, and whether it plays, after each event but the
    /// place as it moves, and after each call that may change it. Like `events`, it is called
    /// with the service's state locked: it must return at once and never call the service.
    pub fn watched_by(mut self, watch: impl Fn(usize, NowState, PlaybackState) + Send + Sync + 'static) -> PlayerService {
        match Arc::get_mut(&mut self.shared) {
            Some(shared) => shared.watch = Some(Box::new(watch)),
            None => unreachable!("no player runs before the service is built"),
        }
        self
    }

    /// Lets go of the device after `limit` paused rather than [`RELEASE_AFTER`], for tests.
    pub fn release_after(mut self, limit: Duration) -> PlayerService {
        match Arc::get_mut(&mut self.shared) {
            Some(shared) => shared.release_after = limit,
            None => unreachable!("no player runs before the service is built"),
        }
        self
    }

    /// Starts a player for `s`'s tracks at `at`, numbered `generation`, with a thread that serves
    /// its events. Called with the state locked.
    fn start(&self, st: &State, tracks: Vec<Track>, at: f64, speed: f64, generation: u64) -> Result<Player, String> {
        let (events, heard) = channel();
        let output = (self.shared.output)(st.device.as_deref());
        let player = Player::start_with_output(tracks, at, speed, st.volume, events, output).map_err(|e| e.message().to_owned())?;
        let shared = Arc::clone(&self.shared);
        let spawned = std::thread::Builder::new().name("plugin-player".into()).spawn(move || shared.forward(generation, heard));
        match spawned {
            Ok(_) => Ok(player),
            Err(e) => {
                close_later(player);
                Err(format!("Prestissimo could not start the player: {e}."))
            }
        }
    }

    /// Plays `request` for plugin `plugin`. What another plugin played stops first, and it hears
    /// [`PlayerEvent::Stopped`]; what this plugin played is replaced without a word. Refused at
    /// once, with why, when the request cannot play.
    pub fn play(&self, plugin: usize, request: PlayRequest) -> Result<(), String> {
        let resolved = resolve(&request)?;
        let mut st = self.shared.lock();
        let generation = st.generation + 1;
        let player = self.start(&st, resolved.tracks.clone(), resolved.at, resolved.speed, generation)?;
        st.generation = generation;
        let volume = st.volume;
        let old = st.session.replace(Session {
            plugin,
            tracks: resolved.tracks,
            chapters: resolved.chapters,
            title: request.title,
            author: request.author,
            back: resolved.back,
            forward: resolved.forward,
            length: resolved.length,
            speed: resolved.speed,
            volume,
            player: Some(player),
            generation,
            position: resolved.at,
            paused_at: None,
            fell_back: false,
            track: None,
            told_chapter: None,
        });
        if let Some(mut old) = old {
            let at = old.position();
            if let Some(player) = old.player.take() {
                // Quiet at once; closed off this thread.
                player.pause();
                close_later(player);
            }
            if old.plugin != plugin {
                self.shared.say(old.plugin, PlayerEvent::Stopped { at }, false);
                old.position = at;
                self.shared.tell(&mut old, PlaybackState::Stopped);
            }
        }
        if let Some(s) = st.session.as_mut() {
            self.shared.tell(s, PlaybackState::Playing);
        }
        Ok(())
    }

    /// Resumes the session: its player, or a new one at its place after the device was let go.
    /// Called with the state locked.
    fn resume(&self, st: &mut State) -> Result<(), String> {
        let next = st.generation + 1;
        let Some(s) = st.session.as_mut() else { return Err("Nothing plays through the player service.".into()) };
        if let Some(player) = &s.player {
            player.resume();
            s.paused_at = None;
            return Ok(());
        }
        let (tracks, position, speed) = (s.tracks.clone(), s.position, s.speed);
        let player = self.start(st, tracks, position, speed, next)?;
        let Some(s) = st.session.as_mut() else { return Ok(()) };
        s.player = Some(player);
        s.generation = next;
        s.paused_at = None;
        s.fell_back = false;
        st.generation = next;
        Ok(())
    }

    /// Stops the session, if it is plugin `plugin`'s; it hears [`PlayerEvent::Stopped`] when
    /// `tell`.
    fn stop(&self, plugin: usize, tell: bool) -> bool {
        let mut st = self.shared.lock();
        if !st.session.as_ref().is_some_and(|s| s.plugin == plugin) {
            return false;
        }
        let Some(mut s) = st.session.take() else { return false };
        let at = s.position();
        if let Some(player) = s.player.take() {
            player.pause();
            close_later(player);
        }
        if tell {
            self.shared.say(plugin, PlayerEvent::Stopped { at }, false);
        }
        // Watchers hear it stopped either way, a plugin that stopped or quit included.
        s.position = at;
        self.shared.tell(&mut s, PlaybackState::Stopped);
        true
    }

    /// A command from plugin `plugin`, for what it plays. Refused when it plays nothing here.
    pub fn command(&self, plugin: usize, command: PlayerCommand) -> Result<(), String> {
        let refused = || Err("The player service plays nothing for this plugin.".to_string());
        if command == PlayerCommand::Stop {
            return if self.stop(plugin, true) { Ok(()) } else { refused() };
        }
        let mut st = self.shared.lock();
        let Some(s) = st.session.as_mut().filter(|s| s.plugin == plugin) else { return refused() };
        let done = match command {
            PlayerCommand::Pause => {
                s.pause();
                Ok(())
            }
            PlayerCommand::Resume => self.resume(&mut st),
            PlayerCommand::Seek(to) => {
                s.seek(to);
                Ok(())
            }
            PlayerCommand::Speed(speed) => {
                let changed = s.set_speed(speed);
                self.say_change(plugin, changed);
                Ok(())
            }
            // The volume is the player's, not a plugin's (see [`PlayerService::set_volume`]).
            PlayerCommand::Volume(_) => Ok(()),
            PlayerCommand::Stop => Ok(()),
        };
        self.tell_now(&mut st);
        done
    }

    /// Tells plugin `plugin` of a change of speed or volume, when there was one. Called with the
    /// state locked.
    fn say_change(&self, plugin: usize, changed: Option<PlayerEvent>) {
        if let Some(event) = changed {
            self.shared.say(plugin, event, false);
        }
    }

    /// Tells the watchers what the session plays now. Called with the state locked.
    fn tell_now(&self, st: &mut State) {
        if let Some(s) = st.session.as_mut() {
            let state = s.watch_state();
            self.shared.tell(s, state);
        }
    }

    /// A media key, the media overlay or an AI client's transport, for whichever plugin holds the
    /// service. Refused when nothing plays here.
    pub fn transport(&self, command: TransportCommand) -> Result<(), String> {
        let mut st = self.shared.lock();
        let done = self.transport_locked(&mut st, command);
        self.tell_now(&mut st);
        done
    }

    /// [`PlayerService::transport`], with the state locked.
    fn transport_locked(&self, st: &mut State, command: TransportCommand) -> Result<(), String> {
        let Some(s) = st.session.as_mut() else { return Err("Nothing plays through the player service.".into()) };
        let position = s.position();
        match command {
            TransportCommand::Play => return self.resume(st),
            TransportCommand::PlayPause if !s.playing() => return self.resume(st),
            TransportCommand::Pause | TransportCommand::PlayPause => s.pause(),
            TransportCommand::Next => {
                if let Some(start) = next_chapter(&s.chapters, position) {
                    s.seek(start);
                }
            }
            TransportCommand::Previous => {
                let to = previous_chapter(&s.chapters, position);
                s.seek(to);
            }
            TransportCommand::Back => {
                let to = position - s.back;
                s.seek(to);
            }
            TransportCommand::Forward => {
                let to = position + s.forward;
                s.seek(to);
            }
            // Into the chapter heard, as the now-playing line counts it.
            TransportCommand::Seek(secs) => {
                let base = chapter_at(&s.chapters, position).map_or(0.0, |c| c.start);
                s.seek(base + secs);
            }
            // The volume is the player's, not a plugin's (see [`PlayerService::set_volume`]).
            TransportCommand::Volume(_) => {}
        }
        Ok(())
    }

    /// Sets the player's volume, 0 to 100 (0 while muted): what the session plays at now and what
    /// every later one starts at. The plugin that holds the service is told when it changed.
    pub fn set_volume(&self, volume: u8) {
        let mut st = self.shared.lock();
        let volume = volume.min(100);
        st.volume = volume;
        if let Some(s) = st.session.as_mut() {
            let changed = s.set_volume(volume);
            let plugin = s.plugin;
            self.say_change(plugin, changed);
            self.tell_now(&mut st);
        }
    }

    /// Whether a player moved to the system default output on its own (the one in use failed and
    /// its device was gone) since this was last asked: the caller should look at which outputs
    /// there are. Asking clears it.
    pub fn take_output_fallback(&self) -> bool {
        self.shared.fell_back.swap(false, Ordering::AcqRel)
    }

    /// Plays on the endpoint with this id from now on, or on Windows' default output for None.
    /// What plays moves at once, at the same place: a playing session starts again on the new
    /// endpoint, and a paused one opens it when it resumes. The same endpoint is no change.
    pub fn set_output(&self, device: Option<String>) -> Result<(), String> {
        let mut st = self.shared.lock();
        if st.device == device {
            return Ok(());
        }
        let to_default = device.is_none();
        st.device = device;
        // A player that fell back to the default by itself is there already: the choice is
        // noted and nothing starts again.
        if to_default && st.session.as_ref().is_some_and(|s| s.fell_back) {
            return Ok(());
        }
        self.restart_session(&mut st)
    }

    /// The chosen device is listed again while a book plays on the default output because it
    /// fell back there by itself: the book moves back to the chosen device, at the same place.
    /// Nothing happens when no device is chosen or the book is not on the default.
    pub fn return_to_chosen_output(&self) -> Result<(), String> {
        let mut st = self.shared.lock();
        if st.device.is_none() || !st.session.as_ref().is_some_and(|s| s.fell_back) {
            return Ok(());
        }
        self.restart_session(&mut st)
    }

    /// Starts the session's player again on the output now chosen, at the same place. Called with
    /// the state locked.
    fn restart_session(&self, st: &mut State) -> Result<(), String> {
        let next = st.generation + 1;
        let Some(s) = st.session.as_mut() else { return Ok(()) };
        let Some(player) = s.player.take() else { return Ok(()) };
        let was_playing = !player.is_paused();
        s.position = player.position();
        // Whatever the closing player still says counts no more.
        s.generation = next;
        let (tracks, position, speed) = (s.tracks.clone(), s.position, s.speed);
        st.generation = next;
        // Quiet at once; closed off this thread.
        player.pause();
        close_later(player);
        if was_playing {
            let started = self.start(st, tracks, position, speed, next);
            let Some(s) = st.session.as_mut() else { return Ok(()) };
            match started {
                Ok(player) => {
                    s.player = Some(player);
                    s.paused_at = None;
                    s.fell_back = false;
                }
                // Left paused at its place: playing it again tries once more.
                Err(why) => {
                    s.paused_at.get_or_insert_with(Instant::now);
                    return Err(why);
                }
            }
        }
        Ok(())
    }

    /// Stops what plugin `plugin` plays, without a word to it: it has stopped, or quit.
    pub fn forget(&self, plugin: usize) -> bool {
        self.stop(plugin, false)
    }

    /// The plugin holding the service: playing, or paused and ready to play on.
    pub fn holder(&self) -> Option<usize> {
        self.shared.lock().session.as_ref().map(|s| s.plugin)
    }

    /// What plays, and for which plugin.
    pub fn now(&self) -> Option<(usize, NowState)> {
        self.shared.lock().session.as_ref().map(|s| (s.plugin, s.now()))
    }

    /// Where the service is in what plugin `plugin` plays, in seconds on its timeline.
    pub fn position(&self, plugin: usize) -> Option<f64> {
        self.shared.lock().session.as_ref().filter(|s| s.plugin == plugin).map(Session::position)
    }
}

impl Drop for PlayerService {
    /// What plays stops.
    fn drop(&mut self) {
        let player = self.shared.lock().session.take().and_then(|mut s| s.player.take());
        drop(player);
    }
}

impl std::fmt::Debug for PlayerService {
    /// Never a track's source: an address may carry a token.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlayerService").field("now", &self.now()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chapters() -> Vec<ChapterSpec> {
        (0..4).map(|i| ChapterSpec { title: format!("Chapter {}", i + 1), start: i as f64 * 100.0, end: (i + 1) as f64 * 100.0 }).collect()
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
        assert_eq!(chapter_at(&c, 250.0).map(|c| c.title.as_str()), Some("Chapter 3"));
        assert_eq!(chapter_at(&c, 450.0).map(|c| c.title.as_str()), Some("Chapter 4"), "after the end: the last");
    }

    #[test]
    fn only_http_and_https_addresses_are_urls() {
        assert!(is_url("https://abs.example.com/a.m4b?token=x"));
        assert!(is_url("HTTP://host/a"));
        assert!(!is_url(r"C:\Books\a.m4b"));
        assert!(!is_url("ftp://host/a"));
        assert!(!is_url("é"));
    }
}
