//! The player's side of plugins (see crate::inproc): modes, messages and the speakers.
//!
//! Prestissimo has modes: Apple Music, the default, and one for each plugin. Each mode is a whole
//! screen of its own, and nothing of one shows in another; only the top row's brand and mode
//! label belong to the player and show in every mode. `0` moves to the next mode (`Alt+0` while
//! typing in a search box), round to Apple Music after the last plugin. While a plugin's mode is
//! on screen, Apple Music's screen work waits: no warm-up, no live search and no pages asked for
//! (they are asked for when Apple Music's mode is back).
//!
//! Switching modes never changes what is heard. One source plays at a time: a plugin that starts
//! playing pauses Apple Music ([`App::yield_audio`]) and every other plugin playing, and takes
//! the transport ([`App::settle_audio`]); Apple Music about to play pauses every plugin playing
//! ([`App::reclaim_audio`], called on every Play or Resume sent to the engine). The one play bar
//! and the transport keys follow what is heard in every mode ([`App::heard`]). The media keys, the media overlay and AI
//! clients' transport reach what is heard: the source that last started playing.
//!
//! A plugin without a mode ([`Plugin::has_mode`], a DLL plugin whose manifest declares none)
//! still runs, but is left out of the mode label and of `0`.
//!
//! DLL plugins that watch what plays hear Apple Music and any in-process plugin (the tests'
//! stand-ins) from the player itself: after each pass of its loop, next to the media overlay, the
//! player tells the plugin host what each of them plays when that changed
//! ([`App::publish_playing`]). What DLL plugins play, the host tells them itself.
//!
//! This module is a child of crate::app (declared there), so its `impl App` block reaches the
//! app's private state the way app.rs itself does.

use super::{App, PlayState};
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use crate::inbox::{MediaKey, Notifier, Update};
use crate::plugins_dll::Payload;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::inproc::{Command, Mailbox, NowPlaying, Plugin, Reply};
use prestissimo_plugin::{ControlAnswer, ControlOp, Event, PlaybackState, Playing, SongRating, SongRef};
use prestissimo_pluginhost::{changed, now_ms, Services, APPLE_MUSIC};
use prestissimo_protocol::control::{ControlRequest, ControlResponse, SongInfo, SongRating as WireRating, QUEUE_MAX};
use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

/// A plugin's song as the control pipe has it, with the rating the plugin gave it, so the queue
/// marks an explicit song a plugin plays.
fn song_info(song: SongRef) -> SongInfo {
    let rating = song.rating.map(|rating| match rating {
        SongRating::Explicit => WireRating::Explicit,
        SongRating::Clean => WireRating::Clean,
    });
    SongInfo { catalog_id: song.id, name: song.name, artist: song.artist, album: song.album, duration_ms: (song.length.max(0.0) * 1000.0).min(u32::MAX as f64) as u32, rating }
}

/// A song from the control pipe as a plugin has it, with its rating.
fn song_ref(song: SongInfo) -> SongRef {
    let rating = song.rating.map(|rating| match rating {
        WireRating::Explicit => SongRating::Explicit,
        WireRating::Clean => SongRating::Clean,
    });
    SongRef { id: song.catalog_id, name: song.name, artist: song.artist, album: song.album, length: song.duration_ms as f64 / 1000.0, rating }
}

/// The DLL plugins' host, as the player keeps it: the services, and what the plugins that watch
/// last heard of Apple Music and of each in-process plugin.
pub struct PluginHost {
    pub(super) services: Arc<Services>,
    told: Option<Playing>,
    /// What watchers last heard of each in-process plugin, by its index.
    told_built_in: HashMap<usize, Playing>,
    /// The plugin the player service played for at the last look (see [`App::plugin_audio`]).
    service_holder: Option<usize>,
}

/// What watchers should hear, when `next` is news to them after `told` (what they heard last):
/// `next` itself, or, with nothing playing any more, what they heard stopped. None when it is no
/// news. `told` becomes what they will have heard.
fn news(told: &mut Option<Playing>, next: Option<Playing>, at_ms: u64) -> Option<Playing> {
    let heard = match (next, told.as_ref()) {
        (Some(next), Some(last)) if !changed(last, &next) => return None,
        (Some(next), _) => next,
        // Nothing is current any more: what was heard stopped.
        (None, Some(last)) if last.state != PlaybackState::Stopped => Playing { state: PlaybackState::Stopped, at_ms, ..last.clone() },
        (None, _) => return None,
    };
    *told = Some(heard.clone());
    Some(heard)
}

/// What plays, as a plugin sees it, from what a source says of it for AI clients and its speed.
fn watched_from(source: String, now: NowPlaying, speed: f64, at_ms: u64) -> Playing {
    let state = match now.state.as_str() {
        "paused" => PlaybackState::Paused,
        "stopped" => PlaybackState::Stopped,
        // A song still loading counts as playing.
        _ => PlaybackState::Playing,
    };
    Playing { source, title: now.song.name, artist: now.song.artist, album: now.song.album, length: now.duration, position: now.position, state, at_ms, speed }
}

#[cfg(test)]
#[path = "plugins_tests.rs"]
mod tests;

impl<C: Catalog, E: EngineLink> App<C, E> {
    /// Adds a plugin, as the next mode after Apple Music and the plugins before it. Its threads
    /// reach the app through `notifier`. Nothing opens, and the plugin touches no device yet.
    pub fn add_plugin(&mut self, mut plugin: Box<dyn Plugin>, notifier: &Notifier) {
        let index = self.plugins.len();
        let notifier = notifier.clone();
        plugin.attach(Mailbox::new(move |message| notifier.send(Update::Plugin { plugin: index, message })));
        self.plugins.push(plugin);
    }

    /// The host of the DLL plugins running here (see crate::plugins_dll): what Apple Music plays
    /// reaches the plugins that watch through it, from now on.
    pub fn set_plugin_host(&mut self, services: Arc<Services>) {
        // Books play at the player's one volume, from the first.
        services.player().set_volume(self.volume.effective());
        // And on the output chosen.
        if let Some(device) = self.output.device() {
            if let Err(why) = services.player().set_output(Some(device.to_owned())) {
                self.background_status(why);
            }
        }
        self.plugin_host = Some(PluginHost { services, told: None, told_built_in: HashMap::new(), service_holder: None });
    }

    /// Hands DLL plugin `plugin` an event on its own thread (its submitted settings page), and
    /// returns at once. False when no DLL plugins run here.
    pub(crate) fn send_to_plugin(&self, plugin: usize, event: Event) -> bool {
        let Some(host) = &self.plugin_host else { return false };
        host.services.send(plugin, event);
        true
    }

    /// What Apple Music plays, as watchers hear it: Some(None) when nothing is current, and None
    /// while a song loads, which is said once it plays, or fails.
    fn apple_music_watched(&self, at_ms: u64) -> Option<Option<Playing>> {
        let Some(song) = self.queue.current() else { return Some(None) };
        let state = match self.player.state {
            PlayState::Playing => PlaybackState::Playing,
            PlayState::Paused => PlaybackState::Paused,
            PlayState::Stopped => PlaybackState::Stopped,
            PlayState::Loading => return None,
        };
        // Playing, the place is the engine's last report moved on by the time since, as the
        // clock moves it; the progress bar's moves only with the tick.
        let p = &self.player;
        let position = match (state, p.at) {
            (PlaybackState::Playing, Some(at)) => {
                let moved = p.position + at.elapsed().as_secs_f64();
                if p.duration > 0.0 { moved.min(p.duration) } else { moved }
            }
            _ => p.shown,
        };
        Some(Some(Playing {
            source: APPLE_MUSIC.into(),
            title: song.name.clone(),
            artist: song.artist.clone(),
            album: song.album.clone(),
            length: p.duration,
            position,
            state,
            at_ms,
            speed: 1.0,
        }))
    }

    /// Tells the plugins that watch what Apple Music plays, and what each in-process plugin
    /// plays, when it changed since they last heard: another song or book, another state, or a
    /// seek of more than 2 seconds. Never the Apple token or lyrics. The loop calls it
    /// after each pass, next to the media overlay; it is cheap when nothing changed, and sets no
    /// timer. What DLL plugins play, their host tells the watchers itself.
    pub fn publish_playing(&mut self) {
        let Some(host) = &self.plugin_host else { return };
        let at_ms = now_ms();
        let now = Instant::now();
        // The in-process plugins: what each says it plays for AI clients, while it holds audio.
        let built_in: Vec<(usize, Option<Playing>)> = (0..self.plugins.len())
            .filter(|&i| !host.services.hosts(i))
            .map(|i| {
                let p = &self.plugins[i];
                (i, p.holds_audio().then(|| p.now_playing(now)).flatten().map(|n| watched_from(p.id().to_owned(), n, p.speed(), at_ms)))
            })
            .collect();
        let apple_music = self.apple_music_watched(at_ms);
        let Some(host) = self.plugin_host.as_mut() else { return };
        let mut heard = Vec::new();
        if let Some(next) = apple_music {
            heard.extend(news(&mut host.told, next, at_ms));
        }
        for (i, next) in built_in {
            let mut told = host.told_built_in.remove(&i);
            heard.extend(news(&mut told, next, at_ms));
            if let Some(told) = told {
                host.told_built_in.insert(i, told);
            }
        }
        for playing in heard {
            host.services.watch().publish(playing);
        }
    }

    /// The plugins' titles, in the order they were added, those without a mode included.
    pub fn plugin_titles(&self) -> impl Iterator<Item = &str> {
        self.plugins.iter().map(|p| p.title())
    }

    /// The plugins' ids, in the order they were added.
    pub fn plugin_ids(&self) -> impl Iterator<Item = &str> {
        self.plugins.iter().map(|p| p.id())
    }

    /// The plugins with a mode, by index, in mode order, with their titles.
    pub fn plugin_modes(&self) -> impl Iterator<Item = (usize, &str)> {
        self.plugins.iter().enumerate().filter(|(_, p)| p.has_mode()).map(|(i, p)| (i, p.title()))
    }

    /// Whether any plugin has a mode: `0` and the mode label are there only then.
    pub(crate) fn has_modes(&self) -> bool {
        self.plugins.iter().any(|p| p.has_mode())
    }

    /// The plugin whose mode is on screen, to draw it.
    pub fn open_plugin_screen(&self) -> Option<&dyn Plugin> {
        self.plugin.map(|i| &*self.plugins[i])
    }

    /// Switches to the mode of the plugin launched as `prestissimo <id>`; false when there is none.
    pub fn open_plugin_by_id(&mut self, id: &str) -> bool {
        let Some(i) = self.plugins.iter().position(|p| p.id() == id && p.has_mode()) else { return false };
        self.open_plugin(i);
        true
    }

    /// The plugins have loaded: opens the mode of the plugin a window asked to start in as it
    /// attached ([`App::window_attached`]). False when none was asked for, or the plugin did not
    /// load (the mode on screen stays). A plugin a window names from now on is not waited for.
    pub fn open_wanted_plugin(&mut self) -> bool {
        self.plugins_loaded = true;
        let Some(id) = self.open_wanted.take() else { return false };
        self.open_plugin_by_id(&id)
    }

    /// Switches to plugin `index`'s mode. What plays plays on.
    pub fn open_plugin(&mut self, index: usize) {
        if index >= self.plugins.len() || self.plugin == Some(index) || !self.plugins[index].has_mode() {
            return;
        }
        if let Some(i) = self.plugin.take() {
            self.plugins[i].close();
        }
        self.sidebar.focused = false;
        self.plugin = Some(index);
        // For its hints: the mode `0` moves to from there.
        let next = self.mode_title(self.mode_after()).to_owned();
        self.plugins[index].next_mode(&next);
        self.plugins[index].open();
        self.after_plugin(Some(index));
    }

    /// A mode's title: Apple Music's (None) or a plugin's.
    fn mode_title(&self, mode: Option<usize>) -> &str {
        mode.and_then(|i| self.plugins.get(i)).map_or("Apple Music", |p| p.title())
    }

    /// Whether a plugin's mode is on screen (not Apple Music's).
    pub(crate) fn plugin_open(&self) -> bool {
        self.plugin.is_some()
    }

    /// Back to Apple Music's mode. What plays plays on. Apple Music's pages that waited meanwhile
    /// are asked for now.
    pub(crate) fn close_plugin(&mut self) {
        let Some(i) = self.plugin.take() else { return };
        self.plugins[i].close();
        self.after_plugin(Some(i));
        if self.browse.is_some() {
            self.request_open_pages();
        }
        // A start straight into the plugin held Apple Music's library sync back until now.
        self.release_deferred_sync();
    }

    /// The mode `0` moves to: the plugin with a mode after the one on screen (the first one from
    /// Apple Music), or Apple Music (None) after the last.
    pub(crate) fn mode_after(&self) -> Option<usize> {
        let from = self.plugin.map_or(0, |i| i + 1);
        (from..self.plugins.len()).find(|&i| self.plugins[i].has_mode())
    }

    /// `0`: the next mode.
    pub(super) fn next_mode(&mut self) {
        match self.mode_after() {
            Some(i) => self.open_plugin(i),
            None => self.close_plugin(),
        }
    }

    /// Whether mode `mode` (None: Apple Music) is what is heard now, playing or about to.
    pub(crate) fn mode_heard(&self, mode: Option<usize>) -> bool {
        match mode {
            None => matches!(self.player.state, PlayState::Playing | PlayState::Loading),
            Some(i) => self.plugin_sounding.contains(&i),
        }
    }

    /// The plugins playing or about to, by what they report, in order.
    fn sounding(&self) -> Vec<usize> {
        let now = Instant::now();
        (0..self.plugins.len()).filter(|&i| self.plugins[i].now_playing(now).is_some_and(|n| n.state == "playing" || n.state == "loading")).collect()
    }

    /// One source at a time, after a plugin did or said something (`by`, when one did): a plugin
    /// that has started playing since the last look pauses Apple Music and every other plugin
    /// playing, and takes the transport. Should two have started (one out of sight), `by` wins,
    /// else the last. True when the plugins heard changed.
    fn settle_audio(&mut self, by: Option<usize>) -> bool {
        let before = std::mem::take(&mut self.plugin_sounding);
        let mut sounding = self.sounding();
        let started: Vec<usize> = sounding.iter().copied().filter(|i| !before.contains(i)).collect();
        if let Some(newcomer) = by.filter(|i| started.contains(i)).or(started.last().copied()) {
            self.yield_audio();
            for &i in sounding.iter().filter(|&&i| i != newcomer) {
                // A plugin reports itself paused as soon as Pause returns (see Plugin::command).
                let _ = self.plugins[i].command(Command::Pause);
            }
            self.transport_plugin = Some(newcomer);
            if sounding.len() > 1 {
                sounding = self.sounding();
            }
        }
        let changed = sounding != before;
        self.plugin_sounding = sounding;
        changed
    }

    /// The plugin with the transport: the one that last started playing, while it still holds
    /// the speakers. None: Apple Music has it.
    pub(super) fn transport_plugin(&self) -> Option<usize> {
        self.transport_plugin.filter(|&i| self.plugins[i].holds_audio())
    }

    /// Whether the media keys, the media overlay and AI clients' transport reach a plugin.
    pub(crate) fn plugin_has_transport(&self) -> bool {
        self.transport_plugin().is_some()
    }

    /// Whether a plugin that shows on screen moves by itself: the one whose mode is open, or the
    /// one heard, whose time and progress the one play bar shows in every mode. Ticks only while
    /// it plays, so idle CPU stays at 0.
    pub(super) fn plugin_wants_tick(&self) -> bool {
        self.plugin.is_some_and(|i| self.plugins[i].wants_tick())
            || self.heard().is_some_and(|i| self.plugins[i].wants_tick())
    }

    pub(super) fn plugin_now_playing(&self) -> Option<NowPlaying> {
        self.transport_plugin().and_then(|i| self.plugins[i].now_playing(Instant::now()))
    }

    /// The id of the plugin heard now: the one with the transport, while it plays or is about
    /// to. None while Apple Music has the transport, or the plugin with it is paused. A headless
    /// player handing over names it, so that it plays on in the player that takes over.
    pub(super) fn plugin_playing(&self) -> Option<String> {
        let i = self.transport_plugin()?;
        let playing = self.plugins[i].now_playing(Instant::now()).is_some_and(|n| n.state == "playing" || n.state == "loading");
        playing.then(|| self.plugins[i].id().to_owned())
    }

    /// After this player took over from a headless player of another build in which DLL plugin
    /// `id` was playing: that plugin hears [`Event::PlayOn`], after the Started it heard as it
    /// loaded here, and plays on from the place it noted at Quit there. False when no DLL plugin
    /// with that id runs here (it did not load, or this player runs no plugins).
    pub(super) fn play_on(&self, id: &str) -> bool {
        let Some(i) = self.plugins.iter().position(|p| p.id() == id) else { return false };
        self.plugin_host.as_ref().is_some_and(|host| host.services.hosts(i)) && self.send_to_plugin(i, Event::PlayOn)
    }

    /// After every call into a plugin (`by`, when it was one plugin's): the screen redraws, and a
    /// plugin that has just started playing pauses Apple Music and the other plugins, and takes
    /// the transport ([`App::settle_audio`]).
    pub(super) fn after_plugin(&mut self, by: Option<usize>) {
        self.settle_audio(by);
        self.dirty = true;
    }

    /// A plugin started playing: Apple Music pauses as Space pauses it (a live broadcast stops,
    /// so playing it again joins it live; a song still loading stops and plays from there later),
    /// and a station or Autoplay about to start stays quiet.
    fn yield_audio(&mut self) {
        if matches!(self.player.state, PlayState::Playing | PlayState::Loading) {
            self.toggle_pause();
        }
        self.autoplay_resume = false;
        self.suspend_station();
    }

    /// Apple Music is about to play: every plugin playing pauses first (each keeps its place, and
    /// its own mode plays it on), and the transport is Apple Music's again.
    pub(super) fn reclaim_audio(&mut self) {
        // As they are now, not at the last look: one may have started since, out of sight.
        for i in self.sounding() {
            // A plugin reports itself paused as soon as Pause returns (see Plugin::command).
            let _ = self.plugins[i].command(Command::Pause);
        }
        self.transport_plugin = None;
        self.plugin_sounding = self.sounding();
        self.dirty = true;
    }

    /// Whether a plugin is heard now: Apple Music must not start by itself meanwhile (Autoplay,
    /// a station's next songs, a resume after signing in, late reports about its song).
    pub(crate) fn plugin_heard(&self) -> bool {
        !self.plugin_sounding.is_empty()
    }

    /// A message from plugin `index`'s threads, whether its mode is on screen or not.
    pub(super) fn plugin_message(&mut self, index: usize, message: Box<dyn Any + Send>) {
        let Some(plugin) = self.plugins.get_mut(index) else { return };
        plugin.message(message);
        self.after_plugin(Some(index));
    }

    /// What a DLL plugin sent through the inbox (see crate::plugin_bridge), for the plugin at its
    /// index. Only the mode on screen redraws for it: a screen or a question from a plugin whose
    /// mode is not on screen waits, unseen, in its view. A notice from one, and word that it asks
    /// a question or stopped, go to the mode on screen (see [`App::note_from_plugin`]).
    pub(super) fn dll_plugin_update(&mut self, update: Update) {
        match update {
            Update::PluginScreen { plugin, screen } => self.dll_payload(plugin, Payload::Screen(screen)),
            // The status line is the player's, in every mode: a notice from a plugin whose mode is
            // not on screen names it.
            Update::PluginNotice { plugin, text } if self.plugin != Some(plugin) => {
                if let Some(title) = self.plugins.get(plugin).map(|p| p.title().to_owned()) {
                    self.note_from_plugin(format!("{title}: {}", text.trim()));
                }
            }
            Update::PluginNotice { text, .. } => self.note_from_plugin(text.trim().to_owned()),
            Update::PluginAsk { plugin, id, question } => {
                // With no window, nobody could ever see the question: no, at once, with nothing
                // to say.
                if !self.window {
                    self.send_to_plugin(plugin, Event::Answer { id, yes: false });
                    return;
                }
                // A plugin without a mode hears no at once (see DllPlugin), with nothing to say.
                if self.plugin != Some(plugin) {
                    if let Some(p) = self.plugins.get(plugin).filter(|p| p.has_mode()) {
                        let note = format!("{} asks a question in its mode: {}", p.title(), question.trim());
                        self.note_from_plugin(note);
                    }
                }
                self.dll_payload(plugin, Payload::Ask { id, question });
            }
            Update::PluginStopped { plugin, why } => {
                self.settings_plugin_stopped(plugin, &why);
                // Most reasons start with the plugin's name; one that does not gets it.
                let named = match self.plugins.get(plugin).map(|p| p.title()) {
                    Some(title) if !why.starts_with(title) => format!("{title}: {why}"),
                    _ => why.clone(),
                };
                if self.plugin != Some(plugin) {
                    self.note_from_plugin(named.clone());
                }
                // A plugin that stops is a failure nobody may see: it is said out loud when no
                // window is there to show it, and kept for the window that attaches next (see
                // `tell_failure_kept`), as other notes may overwrite the status line before then.
                self.tell_failure_kept(&named, &named);
                self.plugin_message(plugin, Box::new(Payload::Stopped(why)));
            }
            Update::PluginAudio { plugin } => self.plugin_audio(plugin),
            Update::PluginSettingsForm { plugin, form } => self.settings_plugin_form(plugin, form),
            Update::PluginAct { op, reply, .. } => {
                let answer = self.plugin_act(op);
                let _ = reply.send(answer);
            }
            _ => {}
        }
    }

    /// A DLL plugin acting on the player, as an AI client does over the control pipe: each
    /// operation is the request of the same name ([`App::handle_control`]), so it follows the
    /// same rules (the transport goes to the plugin that has it, say). Searches and playlists are
    /// answered by the plugin host, on the plugin's own thread, and never come here.
    pub(super) fn plugin_act(&mut self, op: ControlOp) -> ControlAnswer {
        use ControlRequest as Req;
        let request = match op {
            ControlOp::NowPlaying => return ControlAnswer::NowPlaying(self.now_playing().map(|now| self.watched_now(now))),
            ControlOp::Play { songs, start } => Req::Play { songs: songs.into_iter().map(song_info).collect(), start },
            ControlOp::Enqueue { songs, next } => Req::Enqueue { songs: songs.into_iter().map(song_info).collect(), next },
            ControlOp::Pause => Req::Pause,
            ControlOp::Resume => Req::Resume,
            ControlOp::TogglePause => Req::TogglePause,
            ControlOp::Next => Req::Next,
            ControlOp::Previous => Req::Previous,
            ControlOp::Seek(seconds) => Req::Seek { seconds },
            ControlOp::Volume(percent) => Req::SetVolume { percent },
            // At most what AI clients get: a queue of a whole library never holds this loop.
            ControlOp::Queue { limit } => Req::Queue { limit: limit.min(QUEUE_MAX) },
            ControlOp::SearchLibrary { .. } | ControlOp::SearchCatalog { .. } | ControlOp::Playlists | ControlOp::PlayPlaylist { .. } => {
                return ControlAnswer::Error("The plugin host answers searches and playlists, not the player.".into());
            }
        };
        match self.handle_control(request) {
            ControlResponse::Ok => ControlAnswer::Ok,
            ControlResponse::NowPlaying { now, .. } => ControlAnswer::NowPlaying(now.map(|now| self.watched_now(now))),
            ControlResponse::Queue { current, songs } => ControlAnswer::Songs { current, songs: songs.into_iter().map(song_ref).collect() },
            ControlResponse::Error { message } => ControlAnswer::Error(message),
            // Only a hand-over gets this, and no plugin asks for one.
            ControlResponse::HandedOver { .. } => ControlAnswer::Error("The player answered something a plugin never asks for.".into()),
        }
    }

    /// What plays, as a plugin sees it: from Apple Music, or from the plugin that has the
    /// transport, by its id.
    fn watched_now(&self, now: NowPlaying) -> Playing {
        let (source, speed) = self.transport_plugin().map_or((APPLE_MUSIC, 1.0), |i| (self.plugins[i].id(), self.plugins[i].speed()));
        watched_from(source.to_owned(), now, speed, now_ms())
    }

    /// What DLL plugin `plugin` plays changed, out of the UI's sight (its player service events,
    /// or its own report): one source at a time, as after any call into a plugin, with this
    /// plugin first should two have started. The screen redraws only when what shows changed:
    /// what is heard (the mode label marks it), or, in the plugin's own mode, the now-playing line
    /// the player service gives it. Its own audio's reports draw nothing in its mode.
    fn plugin_audio(&mut self, plugin: usize) {
        let heard = self.settle_audio(Some(plugin));
        // A book that moved to another output by itself: look at what Windows lists now, so the
        // one shared "gone" path adds the note and updates Settings.
        if self.plugin_host.as_ref().is_some_and(|h| h.services.player().take_output_fallback()) {
            self.output_fallback = true;
            self.ask_outputs();
        } else if self.output.is_absent() {
            // A chosen output that is missing may be back by the time a book plays or resumes.
            self.ask_outputs_soon();
        }
        let line = match self.plugin_host.as_mut() {
            Some(host) => {
                let holder = host.services.player().holder();
                let was = std::mem::replace(&mut host.service_holder, holder);
                self.plugin == Some(plugin) && (holder == Some(plugin) || was == Some(plugin))
            }
            None => self.plugin == Some(plugin),
        };
        // The bar shows the plugin heard in every mode: a chapter that changed redraws it.
        if heard || line || self.heard() == Some(plugin) {
            self.dirty = true;
        }
    }

    /// A line for the status line, which is the player's in every mode (until the next key). The
    /// player's word about plugins as it starts goes here, so a start in a plugin's mode shows it.
    pub fn note(&mut self, note: impl Into<String>) {
        self.note_from_plugin(note.into());
    }

    /// A line from a plugin, or about one, for the status line (a passing message).
    fn note_from_plugin(&mut self, note: String) {
        self.background_status(note);
    }

    /// Hands a DLL plugin what it sent: through [`App::plugin_message`] for the mode on screen,
    /// and with no redraw for any other.
    fn dll_payload(&mut self, plugin: usize, payload: Payload) {
        if self.plugin == Some(plugin) {
            self.plugin_message(plugin, Box::new(payload));
        } else if let Some(p) = self.plugins.get_mut(plugin) {
            p.message(Box::new(payload));
        }
    }

    /// A key in a plugin's mode. While Settings or the keys list is open (they open from every
    /// mode, over the plugin's screen) they take it first. Otherwise the plugin's first; a key it
    /// leaves is the player's, the same as in Apple Music's mode ([`App::harness_key`]).
    pub(super) fn plugin_key(&mut self, key: KeyEvent) {
        let Some(i) = self.plugin else { return };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if self.settings_shown() {
            // A plugin's own settings page takes its keys; Settings the rest. A key that is
            // neither's (n, p, +, -, m, q) is the player's, as in Apple Music's mode.
            if self.plugin_page_key(key) {
                return;
            }
            let was_open = self.settings_open();
            if self.settings_key(key.code, ctrl, alt) {
                return;
            }
            // A place key (a digit, `/`) closed Settings: only `0` goes on, to the next mode. The
            // plugin never sees a key meant for Settings.
            if was_open && !self.settings_open() {
                if key.code == KeyCode::Char('0') && !ctrl && key.kind != KeyEventKind::Repeat {
                    self.next_mode();
                }
                return;
            }
            self.harness_key(key, ctrl, alt);
            return;
        }
        let reply = self.plugins[i].key(key);
        self.after_plugin(Some(i));
        if reply == Reply::Handled {
            return;
        }
        self.harness_key(key, ctrl, alt);
    }

    /// The player's own keys, in a plugin's mode as in Apple Music's: the transport and the
    /// volume ([`App::playback_key`]), Settings (`,`) and the keys list (`?`), `q` and `0`.
    fn harness_key(&mut self, key: KeyEvent, ctrl: bool, alt: bool) {
        // Plain keys and AltGr ones (reported as Ctrl and Alt together) are bindings.
        if ctrl == alt && self.playback_key(key) {
            return;
        }
        // `,` and `?`: plain, or with Alt (the plugin may be typing).
        if matches!(key.code, KeyCode::Char(',' | '?')) && self.settings_key(key.code, ctrl, alt) {
            return;
        }
        // Ctrl or Alt combinations are not bindings in a plugin's mode, but Alt+0 is (`0` may be
        // text there). Both together is AltGr on Windows: a plain key.
        if ctrl != alt && (ctrl || key.code != KeyCode::Char('0')) {
            return;
        }
        match key.code {
            KeyCode::Char('q') => self.quit(),
            KeyCode::Char('0') if key.kind != KeyEventKind::Repeat => self.next_mode(),
            _ => {}
        }
    }

    /// Whether Settings or the keys list is on screen, over the mode's own screen.
    pub(crate) fn settings_shown(&self) -> bool {
        self.settings_open() || self.keys_open()
    }

    /// A media key (or the media overlay) while a plugin has the transport.
    pub(super) fn plugin_media_key(&mut self, key: MediaKey) {
        let Some(i) = self.transport_plugin() else { return };
        let command = match key {
            MediaKey::Play => Command::Play,
            MediaKey::Pause | MediaKey::Stop => Command::Pause,
            MediaKey::PlayPause => Command::PlayPause,
            MediaKey::Next => Command::Next,
            MediaKey::Previous => Command::Previous,
        };
        if let Err(message) = self.plugins[i].command(command) {
            self.status = Some(message);
        }
        self.after_plugin(Some(i));
    }

    /// Whether remote control's `request` goes to the plugin with the transport: the transport
    /// does; what would play Apple Music (or change its queue) goes to Apple Music, which pauses
    /// the plugin as it plays.
    pub(super) fn plugin_takes(&self, request: &ControlRequest) -> bool {
        use ControlRequest as Req;
        self.plugin_has_transport()
            && matches!(request, Req::Resume | Req::Pause | Req::TogglePause | Req::Next | Req::Previous | Req::Seek { .. })
    }

    /// Remote control (AI clients) for the plugin with the transport (see [`App::plugin_takes`]).
    pub(super) fn plugin_control(&mut self, request: ControlRequest) -> ControlResponse {
        use ControlRequest as Req;
        let Some(i) = self.transport_plugin() else {
            return ControlResponse::Error { message: "Nothing of a plugin is playing.".into() };
        };
        let command = match request {
            Req::Resume => Command::Play,
            Req::Pause => Command::Pause,
            Req::TogglePause => Command::PlayPause,
            Req::Next => Command::Next,
            Req::Previous => Command::Previous,
            Req::Seek { seconds } => Command::Seek(seconds),
            _ => return ControlResponse::Error { message: "That goes to Apple Music.".into() },
        };
        let answer = match self.plugins[i].command(command) {
            Ok(()) => ControlResponse::Ok,
            Err(message) => ControlResponse::Error { message },
        };
        self.after_plugin(Some(i));
        answer
    }
}
