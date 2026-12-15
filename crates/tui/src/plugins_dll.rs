//! DLL plugins in the player: each found in the plugins folder, loaded at start, run on its own
//! thread by the plugin host ([`Runner`]), and seen by the player as one more plugin of the
//! in-process kind ([`prestissimo_inproc::Plugin`]), so the modes, the speakers and the transport
//! work for it as for a compiled-in one.
//!
//! The plugin's screen is a [`BlockView`] the player keeps and draws: keys move its cursor and
//! type into it on the UI thread, and only what matters goes to the plugin ([`Runner::send`],
//! which never waits). What the plugin publishes comes back through the inbox (see
//! [`crate::plugin_bridge`]) as a [`Payload`].

use crate::app::blocks::{BlockView, KeyOutcome};
use crate::app::blocks_ui;
use crossterm::event::KeyEvent;
use prestissimo_inproc::{Command, Mailbox, NowPlaying, Plugin, Reply};
use prestissimo_plugin::{Body, Event, Line, Screen, Span, Tone};
use prestissimo_pluginhost::{discover, load, Found, Manifest, Runner, Services};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::any::Any;
use std::collections::HashMap;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long quitting waits for each plugin to finish before Prestissimo exits anyway.
pub const QUIT_LIMIT: Duration = Duration::from_secs(2);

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
    /// Taken when the plugin quits.
    runner: Option<Runner>,
    view: BlockView,
    stopped: bool,
}

fn line(text: &str, tone: Tone) -> Line {
    Line { spans: vec![Span { text: text.into(), tone }] }
}

impl DllPlugin {
    /// A plugin running on `runner`. Until it publishes a screen, its mode says it is opening.
    pub fn new(manifest: Manifest, runner: Runner) -> DllPlugin {
        let mut view = BlockView::new();
        view.set(Screen { header: None, body: Body::Text(vec![line(&format!("Opening {}...", manifest.name), Tone::Muted)]), actions: Vec::new() });
        DllPlugin { manifest, runner: Some(runner), view, stopped: false }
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
            Payload::Ask { id, question } => self.view.ask(id, question),
            Payload::Stopped(why) => {
                self.stopped = true;
                let header = self.view.screen().header.clone();
                self.view.clear();
                let body = Body::Text(vec![line(&why, Tone::Warn), line("It starts again the next time Prestissimo starts.", Tone::Muted)]);
                self.view.set(Screen { header, body, actions: Vec::new() });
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

    /// The player service comes later: until then a DLL plugin plays nothing through the player.
    fn holds_audio(&self) -> bool {
        false
    }

    fn key(&mut self, key: KeyEvent) -> Reply {
        match self.view.key(key) {
            KeyOutcome::Handled => Reply::Handled,
            KeyOutcome::Ignored => Reply::Ignored,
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
        blocks_ui::draw(buf, area, &self.view, None);
    }

    fn now_playing(&self, _now: Instant) -> Option<NowPlaying> {
        None
    }

    fn command(&mut self, _command: Command) -> Result<(), String> {
        Err(format!("Nothing of {} is playing.", self.manifest.name))
    }

    fn notice(&mut self, message: String) {
        self.view.notice(message);
    }
}

impl Drop for DllPlugin {
    /// Quitting Prestissimo: the plugin hears Quit and gets [`QUIT_LIMIT`] to finish, and no more.
    fn drop(&mut self) {
        if let Some(runner) = self.runner.take() {
            runner.quit(QUIT_LIMIT);
        }
    }
}

/// The name a plugin's folder goes by in the list of plugins turned off: its folder's name, which
/// is its id for every plugin that loads.
pub fn plugin_key(found: &Found) -> String {
    found.dir.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Finds the plugins in `root`, and loads and starts each one that is on (its folder is not named
/// in `off`), in the folders' order. `taken` holds the ids of the plugins the player has already
/// (compiled in): a plugin with one of them is skipped, and the ones that load are the player's
/// plugins number `taken.len()`, the one after, and on. `starting` hears each one's number and
/// manifest just before it starts. Returns them, and every folder found with why its plugin did
/// not load: None when it loaded or is off.
pub fn load_plugins(root: &Path, off: &[String], taken: &[String], services: &Arc<Services>, mut starting: impl FnMut(usize, &Manifest)) -> (Vec<DllPlugin>, Vec<(Found, Option<String>)>) {
    let mut plugins = Vec::new();
    let mut status = Vec::new();
    for found in discover(root) {
        let key = plugin_key(&found);
        if off.iter().any(|o| o.eq_ignore_ascii_case(&key)) {
            status.push((found, None));
            continue;
        }
        if let Some(id) = found.manifest.as_ref().ok().map(|m| &m.id).filter(|id| taken.iter().any(|t| t.eq_ignore_ascii_case(id))) {
            let why = format!("Prestissimo already has a plugin with the id {id}, so this one was skipped.");
            status.push((found, Some(why)));
            continue;
        }
        let first = taken.len();
        match load(&found) {
            Ok(dll) => {
                let index = first + plugins.len();
                let manifest = dll.manifest.clone();
                starting(index, &manifest);
                plugins.push(DllPlugin::new(manifest, Runner::start(index, dll, Arc::clone(services))));
                status.push((found, None));
            }
            Err(e) => status.push((found, Some(e.to_string()))),
        }
    }
    (plugins, status)
}

/// The longest line the plugins' log keeps, in characters.
const LOG_LINE_MAX: usize = 2_000;
/// A log over this many bytes is moved aside when it opens.
const LOG_MAX: u64 = 4 << 20;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The plugins' log (`%LOCALAPPDATA%\prestissimo\plugins.log`): each line a plugin logs, its
/// panics included, stamped with the time and the plugin's id, and the host's own lines about a
/// plugin. Written on the plugin's own thread, never the UI's. The file opens at the first line,
/// and one over 4 MB is moved aside to `plugins.log.old` first.
pub struct PluginLog {
    path: PathBuf,
    file: Mutex<Option<File>>,
    names: Mutex<HashMap<usize, String>>,
}

impl PluginLog {
    pub fn new(path: PathBuf) -> PluginLog {
        PluginLog { path, file: Mutex::new(None), names: Mutex::new(HashMap::new()) }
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
        let mut file = lock(&self.file);
        if file.is_none() {
            if let Some(dir) = self.path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::fs::metadata(&self.path).is_ok_and(|m| m.len() > LOG_MAX) {
                let _ = std::fs::rename(&self.path, self.path.with_extension("log.old"));
            }
            *file = std::fs::OpenOptions::new().create(true).append(true).open(&self.path).ok();
        }
        if let Some(file) = file.as_mut() {
            let _ = writeln!(file, "{secs} {name}: {text}");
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
}
