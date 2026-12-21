//! DLL plugins in the player: each found in the plugins folder, loaded at start, run on its own
//! thread by the plugin host ([`Runner`]), and seen by the player as a plugin of the in-process
//! kind ([`crate::inproc::Plugin`]), through which the modes, the speakers and the transport
//! work.
//!
//! The plugin's screen is a [`BlockView`] the player keeps and draws: keys move its cursor and
//! type into it on the UI thread, and only what matters goes to the plugin ([`Runner::send`],
//! which never waits). What the plugin publishes comes back through the inbox (see
//! [`crate::plugin_bridge`]) as a [`Payload`].
//!
//! What it plays is the host's to say, never the plugin's code's: the player service's state
//! for it ([`prestissimo_pluginhost::PlayerService`]), or what it reported of its own audio. The
//! player reads both on its own thread (each a lock held for moments). The media keys and AI
//! clients' transport go to the player service, or as [`Event::Transport`] to a plugin that plays
//! its own audio; its mode draws the now-playing line from the service.

use crate::app::blocks::{BlockView, KeyOutcome};
use crate::app::blocks_ui::{self, NowLine};
use crate::app::App;
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use crate::inbox::{Notifier, Update};
use crate::plugin_bridge::TuiBridge;
use crate::signin::Trigger;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::inproc::{Command, Mailbox, NowPlaying, Plugin, Reply, SongInfo};
use prestissimo_plugin::{Body, Event, Line, PlaybackState, PlayerCommand, Screen, Span, Tone, TransportCommand};
use prestissimo_pluginhost::{discover, load, Found, Manifest, Runner, Services};
use prestissimo_sources::{AppleCatalogue, LocalLibrary};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::any::Any;
use std::collections::HashMap;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long quitting waits for the plugins to finish before Prestissimo exits anyway. They all
/// hear Quit at once and share this limit.
pub const QUIT_LIMIT: Duration = Duration::from_secs(2);

/// The speeds `[` and `]` step through, in tenths: the player service's range.
const SLOWEST_TENTHS: f64 = 5.0;
const FASTEST_TENTHS: f64 = 30.0;
/// What `+` and `-` change the volume by.
const VOLUME_STEP: u8 = 5;

/// What a DLL plugin sent the player, from the inbox: the player hands it to the plugin as its
/// message.
#[derive(Debug)]
pub enum Payload {
    Screen(Screen),
    Notice(String),
    Ask { id: String, question: String },
    /// It stopped on its own, and why.
    Stopped(String),
}

/// A DLL plugin, as the player sees it.
pub struct DllPlugin {
    manifest: Manifest,
    /// Its number, which the services know it by.
    index: usize,
    /// What the host offers it: the player service, and what it reported of its own audio.
    services: Arc<Services>,
    /// Taken when the plugin quits.
    runner: Option<Runner>,
    view: BlockView,
    stopped: bool,
    /// Once it heard Quit: when its drop stops waiting for it.
    quit_by: Option<Instant>,
    /// It runs in a headless player, where no mode ever opens.
    headless: bool,
}

fn line(text: &str, tone: Tone) -> Line {
    Line { spans: vec![Span { text: text.into(), tone }] }
}

impl DllPlugin {
    /// A plugin running on `runner`. Until it publishes a screen, its mode says it is opening.
    pub fn new(manifest: Manifest, runner: Runner) -> DllPlugin {
        let mut view = BlockView::new();
        view.set(Screen { header: None, body: Body::Text(vec![line(&format!("Opening {}...", manifest.name), Tone::Muted)]), actions: Vec::new(), back: None, ..Screen::default() });
        let (index, services) = (runner.index(), Arc::clone(runner.services()));
        DllPlugin { manifest, index, services, runner: Some(runner), view, stopped: false, quit_by: None, headless: false }
    }

    /// What the player service plays for it, when it holds the service.
    fn service_now(&self) -> Option<prestissimo_pluginhost::NowState> {
        self.services.player().now().filter(|(p, _)| *p == self.index).map(|(_, now)| now)
    }

    /// What it reported of its own audio, unless it stopped.
    fn reported(&self) -> Option<prestissimo_plugin::Playing> {
        self.services.reported(self.index).filter(|p| p.state != PlaybackState::Stopped)
    }

    /// The now-playing line under its screen: the chapter (or the title), the book (or the
    /// author), and the place in the chapter (or the whole).
    fn now_line(&self) -> Option<NowLine> {
        let now = self.service_now()?;
        let chapters = now.chapter.is_some();
        let (title, detail) = match now.chapter {
            Some(chapter) => (chapter, now.title),
            None => (now.title, now.author),
        };
        let position = (now.position - now.chapter_start).clamp(0.0, now.chapter_length.max(0.0));
        Some(NowLine { title, detail, playing: now.playing, position, length: now.chapter_length, chapters })
    }

    /// A key its screen did not use, while the player service holds what it plays: the player's
    /// keys for books. Space plays or pauses (not on a repeat), Left and Right skip back and
    /// forward, `n` and `p` go to the next and previous chapter, `[` and `]` change the speed by
    /// a tenth, and `+` (or `=`) and `-` (or `_`) the volume by 5. Speed and volume go as the
    /// plugin's own commands would, so it hears them. None for any other key, or when the service
    /// plays nothing for it.
    fn player_key(&self, key: KeyEvent) -> Option<Reply> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        // Ctrl or Alt alone are the player's; both together are AltGr typing a plain character.
        if ctrl != alt || key.kind == KeyEventKind::Release {
            return None;
        }
        let (KeyCode::Char(_) | KeyCode::Left | KeyCode::Right) = key.code else { return None };
        let now = self.service_now()?;
        let player = self.services.player();
        let transport = |command| {
            let _ = player.transport(command);
        };
        match key.code {
            KeyCode::Char(' ') if key.kind == KeyEventKind::Repeat => {}
            KeyCode::Char(' ') => transport(TransportCommand::PlayPause),
            KeyCode::Left => transport(TransportCommand::Back),
            KeyCode::Right => transport(TransportCommand::Forward),
            KeyCode::Char('n') => transport(TransportCommand::Next),
            KeyCode::Char('p') => transport(TransportCommand::Previous),
            KeyCode::Char(c @ ('[' | ']')) => {
                let step = if c == ']' { 1.0 } else { -1.0 };
                let tenths = ((now.speed * 10.0).round() + step).clamp(SLOWEST_TENTHS, FASTEST_TENTHS);
                let _ = player.command(self.index, PlayerCommand::Speed(tenths / 10.0));
            }
            KeyCode::Char(c @ ('+' | '=' | '-' | '_')) => {
                let volume = if matches!(c, '+' | '=') { now.volume.saturating_add(VOLUME_STEP).min(100) } else { now.volume.saturating_sub(VOLUME_STEP) };
                let _ = player.command(self.index, PlayerCommand::Volume(volume));
            }
            _ => return None,
        }
        Some(Reply::Handled)
    }

    /// It runs in a headless player: no mode ever opens there, so each question it asks is
    /// answered no at once.
    pub fn set_headless(&mut self) {
        self.headless = true;
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Hands the plugin an event on its own thread, and returns at once.
    fn send(&self, event: Event) {
        if let Some(runner) = &self.runner {
            runner.send(event);
        }
    }

    fn apply(&mut self, payload: Payload) {
        match payload {
            // A stopped plugin calls nothing more; these could only be late.
            Payload::Screen(_) | Payload::Ask { .. } if self.stopped => {}
            Payload::Screen(screen) => self.view.set(screen),
            Payload::Notice(text) => self.view.notice(text),
            // Without a mode, or in a headless player, nobody would ever see it: no, at once.
            Payload::Ask { id, .. } if !self.manifest.mode || self.headless => self.send(Event::Answer { id, yes: false }),
            Payload::Ask { id, question } => self.view.ask(id, question),
            Payload::Stopped(why) => {
                self.stopped = true;
                let header = self.view.screen().header.clone();
                self.view.clear();
                let body = Body::Text(vec![line(&why, Tone::Warn), line("It starts again the next time Prestissimo starts.", Tone::Muted)]);
                self.view.set(Screen { header, body, actions: Vec::new(), back: None, ..Screen::default() });
            }
        }
    }
}

impl Plugin for DllPlugin {
    fn title(&self) -> &str {
        &self.manifest.name
    }

    fn id(&self) -> &str {
        &self.manifest.id
    }

    /// Its threads reach the player through the inbox's own updates (see
    /// [`crate::plugin_bridge`]), not the mailbox.
    fn attach(&mut self, _mailbox: Mailbox) {}

    fn has_mode(&self) -> bool {
        self.manifest.mode
    }

    fn open(&mut self) {
        self.send(Event::ModeOpened);
    }

    fn close(&mut self) {
        self.send(Event::ModeClosed);
    }

    /// The player service plays for it, or it reported audio of its own, playing or paused.
    fn holds_audio(&self) -> bool {
        self.services.player().holder() == Some(self.index) || self.reported().is_some()
    }

    /// The view's first; a key it did not use may be one of the player's keys for books (see
    /// [`DllPlugin::player_key`]).
    fn key(&mut self, key: KeyEvent) -> Reply {
        match self.view.key(key) {
            KeyOutcome::Handled => Reply::Handled,
            KeyOutcome::Ignored => self.player_key(key).unwrap_or(Reply::Ignored),
            KeyOutcome::Send(event) => {
                self.send(event);
                Reply::Handled
            }
        }
    }

    fn message(&mut self, message: Box<dyn Any + Send>) {
        if let Ok(payload) = message.downcast::<Payload>() {
            self.apply(*payload);
        }
    }

    fn draw(&self, buf: &mut Buffer, area: Rect, _now: Instant) {
        blocks_ui::draw(buf, area, &self.view, self.now_line().as_ref());
    }

    /// From the player service, as the now-playing line counts it (the chapter, or the whole);
    /// or from what it reported of its own audio, moved on by the time since at its speed.
    fn now_playing(&self, _now: Instant) -> Option<NowPlaying> {
        if let Some(now) = self.service_now() {
            let name = now.chapter.clone().unwrap_or_else(|| now.title.clone());
            let length = now.chapter_length.max(0.0);
            return Some(NowPlaying {
                song: SongInfo { name, album: now.title, artist: now.author, duration_ms: (length * 1000.0) as u32, catalog_id: None },
                state: if now.playing { "playing" } else { "paused" }.into(),
                position: (now.position - now.chapter_start).clamp(0.0, length),
                duration: length,
                volume_percent: now.volume,
            });
        }
        let p = self.reported()?;
        let playing = p.state == PlaybackState::Playing;
        let since = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64).saturating_sub(p.at_ms);
        let moved = if playing { since as f64 / 1000.0 * p.pace() } else { 0.0 };
        let length = p.length.max(0.0);
        let position = if length > 0.0 { (p.position + moved).clamp(0.0, length) } else { p.position + moved };
        Some(NowPlaying {
            song: SongInfo { name: p.title, album: p.album, artist: p.artist, duration_ms: (length * 1000.0) as u32, catalog_id: None },
            state: if playing { "playing" } else { "paused" }.into(),
            position,
            duration: length,
            volume_percent: 100,
        })
    }

    /// The player service's speed when it plays for this plugin, or the one it reported of its
    /// own audio.
    fn speed(&self) -> f64 {
        match self.service_now() {
            Some(now) => now.speed,
            None => self.reported().map_or(1.0, |p| p.pace()),
        }
    }

    /// To the player service when it plays for this plugin; otherwise, to a plugin playing its
    /// own audio, as [`Event::Transport`]. A Pause is taken as done at once there too, as the
    /// player expects, until the plugin reports again after handling it: a report it sent before
    /// then is out of date (see [`Services::send_transport`]).
    fn command(&mut self, command: Command) -> Result<(), String> {
        let transport = match command {
            Command::Play => TransportCommand::Play,
            Command::Pause => TransportCommand::Pause,
            Command::PlayPause => TransportCommand::PlayPause,
            Command::Next => TransportCommand::Next,
            Command::Previous => TransportCommand::Previous,
            Command::Back => TransportCommand::Back,
            Command::Forward => TransportCommand::Forward,
            Command::Seek(seconds) => TransportCommand::Seek(seconds),
            Command::SetVolume(volume) => TransportCommand::Volume(volume),
        };
        if self.services.player().holder() == Some(self.index) {
            return self.services.player().transport(transport);
        }
        let Some(p) = self.reported().filter(|_| !self.stopped) else {
            return Err(format!("Nothing of {} is playing.", self.manifest.name));
        };
        let playing = p.state == PlaybackState::Playing;
        let state = match command {
            Command::Pause => Some(PlaybackState::Paused),
            Command::Play => Some(PlaybackState::Playing),
            Command::PlayPause => Some(if playing { PlaybackState::Paused } else { PlaybackState::Playing }),
            _ => None,
        };
        self.services.send_transport(self.index, transport, state);
        Ok(())
    }

    /// Its progress moves while the player service plays for it.
    fn wants_tick(&self) -> bool {
        self.service_now().is_some_and(|now| now.playing)
    }

    fn notice(&mut self, message: String) {
        self.view.notice(message);
    }

    fn next_mode(&mut self, title: &str) {
        self.view.set_next_mode(title);
    }

    /// The plugin hears Quit now, and its drop waits for it until [`QUIT_LIMIT`] from now.
    fn quitting(&mut self) {
        if let (Some(runner), None) = (&self.runner, self.quit_by) {
            runner.begin_quit();
            self.quit_by = Some(Instant::now() + QUIT_LIMIT);
        }
    }
}

impl Drop for DllPlugin {
    /// Quitting Prestissimo: the plugin gets [`QUIT_LIMIT`] from when it heard Quit to finish,
    /// and no more. One dropped without [`Plugin::quitting`] hears Quit now.
    fn drop(&mut self) {
        if let Some(runner) = self.runner.take() {
            match self.quit_by {
                Some(deadline) => runner.finish_quit(deadline),
                None => runner.quit(QUIT_LIMIT),
            }
        }
    }
}

/// What became of a plugin's folder as the player started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadState {
    /// Its plugin runs in this player.
    Loaded,
    /// It is turned off in Settings.
    Off,
    /// It could not load, and why.
    Failed(String),
    /// Plugins do not run in this player: another Prestissimo has remote control.
    NotHere,
    /// Installed, updated or removed in Settings since the player started: that takes effect
    /// at the next start.
    NextStart,
}

/// The name a plugin's folder goes by in the list of plugins turned off: its folder's name, which
/// is its id for every plugin that loads.
pub fn plugin_key(found: &Found) -> String {
    found.dir.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Finds the plugins in `root`, and loads and starts each one that is on (its folder is not named
/// in `off`), in the folders' order. `taken` holds the ids of the plugins the player has already:
/// a plugin with one of them is skipped. The ones that load are the player's plugins
/// number `first` (how many it has already), the one after, and on. `starting` hears each one's
/// number and manifest just before it starts. Returns them, and every folder found with what
/// became of it.
pub fn load_plugins(root: &Path, off: &[String], taken: &[String], first: usize, services: &Arc<Services>, mut starting: impl FnMut(usize, &Manifest)) -> (Vec<DllPlugin>, Vec<(Found, LoadState)>) {
    let mut plugins = Vec::new();
    let mut status = Vec::new();
    for found in discover(root) {
        let key = plugin_key(&found);
        if off.iter().any(|o| o.eq_ignore_ascii_case(&key)) {
            status.push((found, LoadState::Off));
            continue;
        }
        if let Some(id) = found.manifest.as_ref().ok().map(|m| &m.id).filter(|id| taken.iter().any(|t| t.eq_ignore_ascii_case(id))) {
            let why = format!("Prestissimo already has a plugin with the id {id}, so this one was skipped.");
            status.push((found, LoadState::Failed(why)));
            continue;
        }
        match load(&found) {
            Ok(dll) => {
                let index = first + plugins.len();
                let manifest = dll.manifest.clone();
                starting(index, &manifest);
                plugins.push(DllPlugin::new(manifest, Runner::start(index, dll, Arc::clone(services))));
                status.push((found, LoadState::Loaded));
            }
            Err(e) => status.push((found, LoadState::Failed(e.to_string()))),
        }
    }
    (plugins, status)
}

/// The plugins in `root`, for Settings, in a player that does not run them (another Prestissimo
/// has remote control): found, and nothing loaded.
pub fn plugins_not_here(root: &Path) -> Vec<(Found, LoadState)> {
    discover(root).into_iter().map(|found| (found, LoadState::NotHere)).collect()
}

/// Which player is starting, for its plugins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runs {
    /// The window, serving the control pipe: it runs the plugins, with their modes.
    Window,
    /// A headless player, which always serves the pipe: it runs the plugins, and no mode ever
    /// opens there.
    Headless,
    /// A window without the pipe: another Prestissimo runs the plugins, and this one only lists
    /// them in Settings.
    Elsewhere,
}

/// Where the plugins folder's plugins come from, and where what is kept about them goes.
pub struct PluginPlaces {
    /// The plugins folder. None when `%LOCALAPPDATA%` is not a full path: then none loads.
    pub folder: Option<PathBuf>,
    /// The player's state file, which holds the plugins turned off.
    pub state: PathBuf,
    /// The plugins' log ([`PluginLog`]).
    pub log: PathBuf,
}

/// Starts the plugins in the plugins folder that are on, after the plugins the player has
/// already, and tells Settings what was found. Only the player serving the control pipe runs
/// them, so nothing loads a plugin twice for one user: the window that has it, or a headless
/// player, which always has it. That player first tidies the folder
/// ([`prestissimo_pluginhost::market::tidy`]). Another window ([`Runs::Elsewhere`]) lists them in
/// Settings, where they can still be turned on or off. A folder's plugin with the id of one the
/// player has already is skipped.
///
/// Err when there is no plugins folder, with why. Otherwise each plugin that could not load, as
/// its name and why.
pub fn add_dll_plugins<C: Catalog, E: EngineLink>(app: &mut App<C, E>, notifier: &Notifier, places: &PluginPlaces, runs: Runs) -> Result<Vec<String>, String> {
    let Some(root) = places.folder.clone() else {
        app.set_plugin_status(Vec::new());
        return Err("Plugins are off: %LOCALAPPDATA% is not set to a full path.".into());
    };
    app.set_plugins_folder(root.clone());
    let off = crate::state::load_plugins_off(&places.state);
    if runs == Runs::Elsewhere {
        app.set_plugin_status(plugins_not_here(&root));
        app.set_plugins_state(places.state.clone());
        return Ok(Vec::new());
    }
    // What an install, an update or a removal left for this start, finished before anything
    // loads: only here, in the one player that runs the plugins.
    prestissimo_pluginhost::market::tidy(&root);
    let log = Arc::new(PluginLog::new(places.log.clone()));
    let lines = Arc::clone(&log);
    // Plugins search the library and the catalogue as prestissimo-mcp does, on their own threads.
    // When Apple refuses the sign-in, its window opens as for the player's own work.
    let sign_in = {
        let n = notifier.clone();
        move || {
            let n = n.clone();
            crate::signin::request(Trigger::Background, move |f| n.send(Update::SignInFinished(f)));
        }
    };
    let services = Services::new(Arc::new(TuiBridge::new(notifier.clone())), move |plugin, line: &str| lines.write(plugin, line))
        .with_sources(LocalLibrary::new(prestissimo_library::default_path()), AppleCatalogue::new(sign_in));
    let services = Arc::new(services);
    let taken: Vec<String> = app.plugin_ids().map(str::to_owned).collect();
    let first = app.plugin_ids().count();
    let (loaded, status) = load_plugins(&root, &off, &taken, first, &services, |index, manifest| log.name(index, &manifest.id));
    for mut plugin in loaded {
        if runs == Runs::Headless {
            plugin.set_headless();
        }
        app.add_plugin(Box::new(plugin), notifier);
    }
    // What Apple Music plays reaches the plugins that watch.
    app.set_plugin_host(services);
    let failed = status
        .iter()
        .filter_map(|(found, state)| match state {
            LoadState::Failed(why) => Some(format!("{}: {why}", found.manifest.as_ref().map_or_else(|_| plugin_key(found), |m| m.name.clone()))),
            _ => None,
        })
        .collect();
    app.set_plugin_status(status);
    app.set_plugins_state(places.state.clone());
    Ok(failed)
}

/// What the window says about plugins as it starts, from what [`add_dll_plugins`] returned:
/// why they are off, or that some could not load. None when all is well.
pub fn plugins_note(added: Result<Vec<String>, String>) -> Option<String> {
    match added {
        Err(why) => Some(why),
        Ok(failed) => match failed.len() {
            0 => None,
            1 => Some("A plugin could not load: see Settings › Plugins.".into()),
            n => Some(format!("{n} plugins could not load: see Settings › Plugins.")),
        },
    }
}

/// The window's start: the plugins folder's plugins (see [`add_dll_plugins`]), then what a
/// headless player handed over (see [`App::take_handed_over`]), then the mode of the plugin it
/// was started in (`prestissimo <id>`). A plugin told to play on so hears it right after Started,
/// before its mode opens. What the window has to say about plugins goes to the mode on screen, after that
/// mode opened: a plugin's mode never draws Apple Music's status line.
pub fn start_window_plugins<C: Catalog, E: EngineLink>(
    app: &mut App<C, E>,
    notifier: &Notifier,
    places: &PluginPlaces,
    runs: Runs,
    start_on: Option<&str>,
    handed: Option<crate::control::HandedOver>,
) {
    let note = plugins_note(add_dll_plugins(app, notifier, places, runs));
    if let Some(handed) = handed {
        app.take_handed_over(handed);
    }
    if let Some(id) = start_on {
        app.open_plugin_by_id(id);
    }
    if let Some(note) = note {
        app.note(note);
    }
}

/// The longest line the plugins' log keeps, in characters.
const LOG_LINE_MAX: usize = 2_000;
/// The log is moved aside when a line would take it over this many bytes.
const LOG_MAX: u64 = 4 << 20;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The plugins' log (`%LOCALAPPDATA%\prestissimo\plugins.log`): each line a plugin logs, its
/// panics included, stamped with the time and the plugin's id, and the host's own lines about a
/// plugin. Written on the plugin's own thread, never the UI's. The file opens at the first line.
/// Whenever a line would take it over 4 MB, it is moved aside to `plugins.log.old` (replacing the
/// one before) and a new one starts, so however long Prestissimo runs, the two hold 8 MB at most.
/// Should the move fail, later lines are dropped until the next start.
pub struct PluginLog {
    path: PathBuf,
    max: u64,
    file: Mutex<LogFile>,
    names: Mutex<HashMap<usize, String>>,
}

/// The log's file, once open, and how many bytes it holds.
#[derive(Default)]
struct LogFile {
    file: Option<File>,
    len: u64,
    /// The file could not be moved aside or opened: lines are dropped.
    shut: bool,
}

impl PluginLog {
    pub fn new(path: PathBuf) -> PluginLog {
        PluginLog::with_limit(path, LOG_MAX)
    }

    /// A log moved aside at `max` bytes rather than 4 MB, for tests.
    pub fn with_limit(path: PathBuf, max: u64) -> PluginLog {
        PluginLog { path, max, file: Mutex::new(LogFile::default()), names: Mutex::new(HashMap::new()) }
    }

    /// Moves the full log aside to `.log.old`. False when it could not be.
    fn move_aside(&self) -> bool {
        std::fs::rename(&self.path, self.path.with_extension("log.old")).is_ok()
    }

    /// Names plugin number `plugin` in its lines.
    pub fn name(&self, plugin: usize, id: &str) {
        lock(&self.names).insert(plugin, id.to_string());
    }

    /// One line for plugin number `plugin`. A failure to write is dropped: the log is no reason
    /// to stop a plugin.
    pub fn write(&self, plugin: usize, line: &str) {
        let name = lock(&self.names).get(&plugin).cloned().unwrap_or_else(|| format!("plugin {plugin}"));
        let text: String = line.chars().take(LOG_LINE_MAX).map(|c| if c.is_control() { ' ' } else { c }).collect();
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        // Written whole, in one call.
        let entry = format!("{secs} {name}: {text}\n");
        let size = entry.len() as u64;
        let mut log = lock(&self.file);
        if log.shut {
            return;
        }
        if log.file.is_none() {
            if let Some(dir) = self.path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            log.len = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        }
        if log.len > 0 && log.len + size > self.max {
            log.file = None;
            if !self.move_aside() {
                log.shut = true;
                return;
            }
            log.len = 0;
        }
        if log.file.is_none() {
            log.file = std::fs::OpenOptions::new().create(true).append(true).open(&self.path).ok();
            if log.file.is_none() {
                log.shut = true;
                return;
            }
        }
        if let Some(file) = log.file.as_mut() {
            if file.write_all(entry.as_bytes()).is_ok() {
                log.len += size;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plugins_log_stamps_each_line_with_its_plugin_and_keeps_it_on_one_line() {
        let dir = std::env::temp_dir().join(format!("prestissimo-plugins-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = PluginLog::new(dir.join("plugins.log"));
        assert!(!dir.exists(), "nothing is made before the first line");
        log.name(1, "fixture");
        log.write(1, "two\nlines");
        log.write(2, &"x".repeat(LOG_LINE_MAX + 10));
        let text = std::fs::read_to_string(dir.join("plugins.log")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[0].ends_with(" fixture: two lines"), "{}", lines[0]);
        assert!(lines[1].ends_with(&format!(" plugin 2: {}", "x".repeat(LOG_LINE_MAX))), "a long line is cut");
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_plugins_log_is_moved_aside_whenever_it_fills_so_it_never_grows_past_its_limit() {
        let dir = std::env::temp_dir().join(format!("prestissimo-plugins-log-limit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("plugins.log");
        let old = dir.join("plugins.log.old");
        // A log left over a limit by an earlier run.
        std::fs::write(&path, "x".repeat(5_000)).unwrap();
        let log = PluginLog::with_limit(path.clone(), 1_000);
        log.name(1, "chatty");
        log.write(1, "first");
        assert_eq!(std::fs::metadata(&old).unwrap().len(), 5_000, "the earlier run's log moved aside");
        assert!(std::fs::read_to_string(&path).unwrap().ends_with(" chatty: first\n"));
        // A plugin that logs without end, in one long session.
        for i in 0..2_000 {
            log.write(1, &format!("line {i} {}", "y".repeat(40)));
        }
        let len = std::fs::metadata(&path).unwrap().len();
        let old_len = std::fs::metadata(&old).unwrap().len();
        assert!(len <= 1_000 && old_len <= 1_000, "{len} and {old_len} bytes");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with(&format!("line 1999 {}\n", "y".repeat(40))), "the newest line is kept: {text}");
        assert!(text.lines().all(|l| l.contains(" chatty: ")), "whole lines only: {text}");
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
