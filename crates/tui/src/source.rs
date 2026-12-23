//! Sources, the play bar's feed, and the one transport key map. The player is the harness, and
//! what every mode shares is its own, built once: this is the part that reaches what plays.
//!
//! A [`Source`] is what plays in a mode. It says what plays ([`Source::view`]: state, title and
//! detail, position, length, speed, whether it is live), what it can do ([`Source::caps`]: a
//! speed, chapters) and takes transport commands ([`Source::transport`]). Apple Music is one,
//! implemented over the app's state. Every plugin is one, through [`PluginSource`], the one
//! adapter over what the plugin reports ([`Plugin::now_playing`], [`Plugin::speed`],
//! [`Plugin::command`]); a DLL plugin plays through the player service or reports its own audio,
//! and either way it is a [`Plugin`] here.
//!
//! One source is heard at a time, and the one play bar shows it in every mode, like a phone's lock
//! screen ([`App::heard`]): the play bar (see `ui`) draws the [`PlayView`] of the heard source,
//! and [`App::playback_key`] sends Space, `n`, `p`, Left, Right, `[` and `]` to it, and `+`, `-` and `m` to the one volume ([`crate::volume`]). What differs comes
//! from the source: Apple Music's Left and Right seek 5 seconds, a book skips by its own lengths,
//! and `n` and `p` move by song or by chapter.
//!
//! A child module of crate::app, like plugins.rs, so it reaches the app's own state and transport.

use super::{App, PlayState, SEEK_STEP};
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use crate::inproc::{Command, Plugin};
use crate::look::width;
use crate::queue::Repeat;
use crate::volume;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use prestissimo_apple::browse::Rating;
use std::borrow::Cow;
use std::time::Instant;

/// The speeds `[` and `]` step through, in tenths of normal speed: the player service's range.
const SLOWEST_TENTHS: f64 = 5.0;
const FASTEST_TENTHS: f64 = 30.0;

/// A transport command for the heard source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    PlayPause,
    Next,
    Previous,
    /// Left: back by the source's own skip.
    Back,
    /// Right: forward by the source's own skip.
    Forward,
    /// `[`: a tenth slower.
    SlowDown,
    /// `]`: a tenth faster.
    SpeedUp,
}

/// What a source can do, for the keys and their hints.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    /// It can change speed (`[` and `]`).
    pub speed: bool,
    /// `n` and `p` move between chapters, not songs.
    pub chapters: bool,
}

/// What a source plays, for the play bar. Borrows from the source where it can.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayView<'a> {
    pub state: PlayState,
    pub title: Cow<'a, str>,
    pub artist: Cow<'a, str>,
    pub album: Cow<'a, str>,
    /// Seconds into `length`. Both 0 while stopped.
    pub position: f64,
    pub length: f64,
    /// A live broadcast: LIVE where the length goes.
    pub live: bool,
    /// 1.0 is normal speed; the bar names any other.
    pub speed: f64,
    /// A Favourite song (Apple Music's own mark).
    pub loved: bool,
}

/// The marks of Apple Music's own queue, which show only where they apply: none for a plugin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Marks<'a> {
    pub shuffle: bool,
    pub autoplay: bool,
    /// "all" or "one"; None when repeat is off.
    pub repeat: Option<&'static str>,
    /// The algorithmic station playing.
    pub station: Option<&'a str>,
}

/// What plays in a mode. See the module's documentation.
pub trait Source {
    /// What plays, or None when nothing does (the bar says "Nothing playing").
    fn view(&self, now: Instant) -> Option<PlayView<'_>>;

    /// What it can do.
    fn caps(&self) -> Caps;

    /// The marks its bar adds on the right.
    fn marks(&self) -> Marks<'_> {
        Marks::default()
    }

    /// A transport command. An error is one short sentence for the status line.
    fn transport(&mut self, op: Transport) -> Result<(), String>;
}

// ---- Apple Music ----

impl<C: Catalog, E: EngineLink> Source for App<C, E> {
    fn view(&self, _now: Instant) -> Option<PlayView<'_>> {
        let song = self.queue.current()?;
        let p = &self.player;
        let active = p.state != PlayState::Stopped;
        Some(PlayView {
            state: p.state,
            title: Cow::Borrowed(&song.name),
            artist: Cow::Borrowed(&song.artist),
            album: Cow::Borrowed(&song.album),
            position: if active { p.shown } else { 0.0 },
            length: if active { p.duration } else { 0.0 },
            live: self.playing_live(),
            speed: 1.0,
            loved: self.song_rating(song) == Rating::Love,
        })
    }

    fn caps(&self) -> Caps {
        Caps::default()
    }

    fn marks(&self) -> Marks<'_> {
        // Only the marks that apply: none with nothing queued, and no shuffle, repeat or Autoplay
        // for a live broadcast. Autoplay follows the queue's end, so not with repeat on or a
        // station playing.
        if self.queue.current().is_none() {
            return Marks::default();
        }
        let live = self.playing_live();
        let station = self.station_name();
        let repeat = self.queue.repeat();
        Marks {
            shuffle: !live && self.queue.shuffle(),
            autoplay: !live && station.is_none() && repeat == Repeat::Off && self.autoplay_on(),
            repeat: match repeat {
                Repeat::Off => None,
                _ if live => None,
                r => Some(r.label()),
            },
            station,
        }
    }

    fn transport(&mut self, op: Transport) -> Result<(), String> {
        match op {
            Transport::PlayPause => self.toggle_pause(),
            Transport::Next => self.next(),
            Transport::Previous => self.previous(),
            Transport::Back => self.seek_to(self.player.shown - SEEK_STEP),
            Transport::Forward => self.seek_to(self.player.shown + SEEK_STEP),
            Transport::SlowDown | Transport::SpeedUp => return Err("Apple Music plays at one speed.".into()),
        }
        Ok(())
    }
}

// ---- plugins ----

fn play_state(state: &str) -> PlayState {
    match state {
        "playing" => PlayState::Playing,
        "loading" => PlayState::Loading,
        "paused" => PlayState::Paused,
        _ => PlayState::Stopped,
    }
}

/// What `plugin` plays, for the bar: from what it says it plays while it holds the speakers.
pub fn plugin_view(plugin: &dyn Plugin, now: Instant) -> Option<PlayView<'static>> {
    let n = plugin.now_playing(now)?;
    let state = play_state(&n.state);
    let active = state != PlayState::Stopped;
    Some(PlayView {
        state,
        title: Cow::Owned(n.song.name),
        artist: Cow::Owned(n.song.artist),
        album: Cow::Owned(n.song.album),
        position: if active { n.position } else { 0.0 },
        length: if active { n.duration } else { 0.0 },
        live: false,
        speed: plugin.speed(),
        loved: false,
    })
}

/// What `plugin` can do with what it plays.
pub fn plugin_caps(plugin: &dyn Plugin) -> Caps {
    Caps { speed: plugin.has_speed(), chapters: plugin.has_chapters() }
}

/// The one adapter that makes any plugin a [`Source`].
pub struct PluginSource<'a>(pub &'a mut dyn Plugin);

impl Source for PluginSource<'_> {
    fn view(&self, now: Instant) -> Option<PlayView<'_>> {
        plugin_view(&*self.0, now)
    }

    fn caps(&self) -> Caps {
        plugin_caps(&*self.0)
    }

    fn transport(&mut self, op: Transport) -> Result<(), String> {
        let command = match op {
            Transport::PlayPause => Command::PlayPause,
            Transport::Next => Command::Next,
            Transport::Previous => Command::Previous,
            Transport::Back => Command::Back,
            Transport::Forward => Command::Forward,
            Transport::SlowDown | Transport::SpeedUp => {
                if !self.0.has_speed() {
                    return Err("Nothing here changes speed.".into());
                }
                let step = if op == Transport::SpeedUp { 1.0 } else { -1.0 };
                let tenths = ((self.0.speed() * 10.0).round() + step).clamp(SLOWEST_TENTHS, FASTEST_TENTHS);
                Command::Speed(tenths / 10.0)
            }
        };
        self.0.command(command)
    }
}

// ---- the source heard ----

impl<C: Catalog, E: EngineLink> App<C, E> {
    /// The source the one play bar shows and the transport keys reach, in every mode, like a
    /// phone's lock screen: the plugin that last started playing while it still holds audio
    /// (`Some(index)`); failing that Apple Music (`None`) when its queue has a current song;
    /// failing both the mode on screen's own source, so Space in a plugin's mode still reaches
    /// that plugin. O(1).
    pub fn heard(&self) -> Option<usize> {
        match self.transport_plugin() {
            Some(i) => Some(i),
            None if self.queue.current().is_some() => None,
            None => self.plugin,
        }
    }

    /// What the heard source plays.
    pub fn heard_view(&self) -> Option<PlayView<'_>> {
        let now = Instant::now();
        match self.heard() {
            Some(i) => plugin_view(&*self.plugins[i], now),
            None => Source::view(self, now),
        }
    }

    /// What the heard source can do.
    pub fn heard_caps(&self) -> Caps {
        match self.heard() {
            Some(i) => plugin_caps(&*self.plugins[i]),
            None => Source::caps(self),
        }
    }

    /// The marks the bar adds for the heard source: Apple Music's own, none for a plugin.
    pub fn heard_marks(&self) -> Marks<'_> {
        match self.heard() {
            Some(_) => Marks::default(),
            None => Source::marks(self),
        }
    }

    /// A transport command for the heard source.
    pub(crate) fn heard_transport(&mut self, op: Transport) -> Result<(), String> {
        match self.heard() {
            Some(i) => {
                let done = PluginSource(&mut *self.plugins[i]).transport(op);
                // A plugin that started playing pauses Apple Music, and takes the transport.
                self.after_plugin(Some(i));
                done
            }
            None => Source::transport(self, op),
        }
    }

    /// The transport keys and the volume keys, for every mode: Space, `n`, `p`, Left, Right, and
    /// `[` and `]` where the source has a speed, go to the mode's source; `+` (or `=`), `-` (or
    /// `_`) and `m` are the one volume's. True when the key was one of them. The caller has seen
    /// that no Ctrl or Alt makes it something else.
    pub(crate) fn playback_key(&mut self, key: KeyEvent) -> bool {
        let caps = self.heard_caps();
        // Shift+Up and Shift+Down scroll unsynced lyrics a line, Shift+PageUp and Shift+PageDown a
        // page, while the pane shows them (otherwise the key is someone else's).
        if key.modifiers.contains(crossterm::event::KeyModifiers::SHIFT) {
            match key.code {
                KeyCode::Up => return self.scroll_lyrics(-1),
                KeyCode::Down => return self.scroll_lyrics(1),
                KeyCode::PageUp => return self.scroll_lyrics_page(false),
                KeyCode::PageDown => return self.scroll_lyrics_page(true),
                _ => {}
            }
        }
        let op = match key.code {
            // A held Space is one press, not a flicker of pause and play.
            KeyCode::Char(' ') if key.kind == KeyEventKind::Repeat => return true,
            KeyCode::Char(' ') => Transport::PlayPause,
            KeyCode::Char('n') => Transport::Next,
            KeyCode::Char('p') => Transport::Previous,
            KeyCode::Left => Transport::Back,
            KeyCode::Right => Transport::Forward,
            KeyCode::Char('[') if caps.speed => Transport::SlowDown,
            KeyCode::Char(']') if caps.speed => Transport::SpeedUp,
            KeyCode::Char('+' | '=') => {
                self.change_volume(volume::STEP);
                return true;
            }
            KeyCode::Char('-' | '_') => {
                self.change_volume(-volume::STEP);
                return true;
            }
            KeyCode::Char('m') => {
                self.toggle_mute();
                return true;
            }
            _ => return false,
        };
        if let Err(message) = self.heard_transport(op) {
            self.status = Some(message);
        }
        self.dirty = true;
        true
    }
}

// ---- the hints the transport keys have, in every mode ----

pub const SPACE_HINT: &str = "space pause";
pub const SPACE_PLAY_HINT: &str = "space play";
pub const SPACE_STOP_HINT: &str = "space stop";

/// The Space hint for what is heard: pause while it plays or loads, stop for a live broadcast
/// playing, play when it is paused, stopped or nothing is heard.
pub fn space_hint(view: Option<&PlayView<'_>>) -> &'static str {
    match view {
        Some(v) if v.state == PlayState::Playing && v.live => SPACE_STOP_HINT,
        Some(v) if matches!(v.state, PlayState::Playing | PlayState::Loading) => SPACE_HINT,
        _ => SPACE_PLAY_HINT,
    }
}
pub const NEXT_PREVIOUS_HINT: &str = "n/p next/prev";
pub const NEXT_PREVIOUS_CHAPTER_HINT: &str = "n/p chapter";
pub const SEEK_HINT: &str = "←/→ seek";
/// The arrows on a shelf (or any body that takes them) move along it instead.
pub const MOVE_HINT: &str = "←/→ move";
pub const SPEED_HINT: &str = "[/] speed";
pub const VOLUME_HINT: &str = "+/- volume";
pub const MUTE_HINT: &str = "m mute";
pub const QUIT_HINT: &str = "q quit";
pub const SETTINGS_HINT: &str = ", settings";
pub const KEYS_HINT: &str = "? keys";

/// One key hint in the status line: its words, its rank (the highest rank is dropped first when
/// the line does not fit, the later of equal ranks first) and its place (`at`: hints are shown in
/// the order of their places).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hint {
    pub text: Cow<'static, str>,
    pub rank: u8,
    pub at: u16,
}

impl Hint {
    /// A screen's own hint (Apple Music's keys, a plugin's keys) at place `at`.
    pub fn new(text: impl Into<Cow<'static, str>>, rank: u8, at: u16) -> Hint {
        Hint { text: text.into(), rank, at }
    }
}

/// The places of the shared hints. A screen puts its own hints between them by number: Apple
/// Music's actions sit between the volume and the mute hints, a plugin's keys come first.
pub mod at {
    pub const SPACE: u16 = 100;
    pub const NEXT_PREVIOUS: u16 = 200;
    pub const SEEK: u16 = 300;
    pub const SPEED: u16 = 350;
    pub const VOLUME: u16 = 400;
    pub const MUTE: u16 = 600;
    pub const QUIT: u16 = 900;
    pub const SETTINGS: u16 = QUIT + 10;
    pub const KEYS: u16 = QUIT + 20;
}

/// The hints of the transport and harness keys, the same in every mode (playing or not), each with
/// its rank, in the one list every mode draws from: the words and ranks are typed here and
/// nowhere else. `taken` says a key is the screen's own (an action on it), so its hint is the
/// screen's, not the player's. `space` is the Space hint ([`space_hint`]). `on_shelf`: the screen's body takes the arrows to move along a
/// shelf, which the hint says.
pub fn shared_hints(caps: Caps, on_shelf: bool, space: &'static str, taken: impl Fn(char) -> bool) -> Vec<Hint> {
    let mut hints = Vec::with_capacity(8);
    if !taken(' ') {
        hints.push(Hint::new(space, 1, at::SPACE));
    }
    if !taken('n') && !taken('p') {
        hints.push(Hint::new(if caps.chapters { NEXT_PREVIOUS_CHAPTER_HINT } else { NEXT_PREVIOUS_HINT }, 3, at::NEXT_PREVIOUS));
    }
    hints.push(Hint::new(if on_shelf { MOVE_HINT } else { SEEK_HINT }, 6, at::SEEK));
    if caps.speed && !taken('[') && !taken(']') {
        hints.push(Hint::new(SPEED_HINT, 6, at::SPEED));
    }
    if !taken('+') && !taken('-') {
        hints.push(Hint::new(VOLUME_HINT, 5, at::VOLUME));
    }
    if !taken('m') {
        hints.push(Hint::new(MUTE_HINT, 8, at::MUTE));
    }
    if !taken('q') {
        hints.push(Hint::new(QUIT_HINT, 3, at::QUIT));
    }
    // Settings and the keys list are the harness's in every mode.
    if !taken(',') {
        hints.push(Hint::new(SETTINGS_HINT, 1, at::SETTINGS));
    }
    if !taken('?') {
        hints.push(Hint::new(KEYS_HINT, 0, at::KEYS));
    }
    hints
}

/// The harness hints that work while the user types (in a search box or a form), where the
/// transport keys type text: the way to the next mode (when `next_mode` names one), Settings
/// and the keys list, ranked as in [`shared_hints`] so they are among the last to be dropped.
pub fn typing_hints(next_mode: Option<&str>) -> Vec<Hint> {
    let mut hints = Vec::with_capacity(3);
    if let Some(next) = next_mode {
        hints.push(Hint::new(format!("alt+0 {next}"), 4, at::SETTINGS - 10));
    }
    hints.push(Hint::new("alt+, settings", 1, at::SETTINGS));
    hints.push(Hint::new("alt+? keys", 0, at::KEYS));
    hints
}

/// The status line's hints for a line `max` cells wide, in every mode: `hints` (the screen's own
/// and [`shared_hints`]) in the order of their places, two spaces apart, the highest rank
/// dropped first (the later of equal ranks first) until they fit. The last one left stays.
pub fn fit_hints(mut hints: Vec<Hint>, max: usize) -> String {
    const GAP: usize = 2;
    hints.retain(|h| !h.text.is_empty());
    hints.sort_by_key(|h| h.at);
    let mut total = hints.iter().map(|h| width(&h.text)).sum::<usize>() + GAP * hints.len().saturating_sub(1);
    while hints.len() > 1 && total > max {
        let Some(k) = (0..hints.len()).max_by_key(|&k| (hints[k].rank, k)) else { break };
        let gone = hints.remove(k);
        total -= width(&gone.text) + GAP;
    }
    let mut line = String::with_capacity(total);
    for (n, h) in hints.iter().enumerate() {
        if n > 0 {
            line.push_str("  ");
        }
        line.push_str(&h.text);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words of the shared hints, in order.
    fn words(caps: Caps, on_shelf: bool, taken: impl Fn(char) -> bool) -> Vec<&'static str> {
        shared_hints(caps, on_shelf, SPACE_HINT, taken).into_iter().map(|h| match h.text {
            Cow::Borrowed(text) => text,
            Cow::Owned(_) => unreachable!("the shared hints are fixed words"),
        }).collect()
    }

    #[test]
    fn a_plugin_without_chapters_or_a_speed_gets_the_music_hints() {
        let texts = words(Caps::default(), false, |_| false);
        assert_eq!(texts, [SPACE_HINT, NEXT_PREVIOUS_HINT, SEEK_HINT, VOLUME_HINT, MUTE_HINT, QUIT_HINT, SETTINGS_HINT, KEYS_HINT]);
        let shelf = words(Caps::default(), true, |_| false);
        assert!(shelf.contains(&MOVE_HINT) && !shelf.contains(&SEEK_HINT), "{shelf:?}");
    }

    #[test]
    fn the_space_hint_follows_the_state_heard() {
        let view = |state, live| PlayView { state, title: "t".into(), artist: "".into(), album: "".into(), position: 0.0, length: 0.0, live, speed: 1.0, loved: false };
        assert_eq!(space_hint(None), SPACE_PLAY_HINT);
        assert_eq!(space_hint(Some(&view(PlayState::Playing, false))), SPACE_HINT);
        assert_eq!(space_hint(Some(&view(PlayState::Loading, false))), SPACE_HINT);
        assert_eq!(space_hint(Some(&view(PlayState::Paused, false))), SPACE_PLAY_HINT);
        assert_eq!(space_hint(Some(&view(PlayState::Stopped, false))), SPACE_PLAY_HINT);
        assert_eq!(space_hint(Some(&view(PlayState::Playing, true))), SPACE_STOP_HINT);
    }

    #[test]
    fn a_book_names_chapters_and_the_speed_and_a_screen_action_keeps_its_key() {
        let book = Caps { speed: true, chapters: true };
        let texts = words(book, true, |_| false);
        assert!(texts.contains(&NEXT_PREVIOUS_CHAPTER_HINT) && texts.contains(&SPEED_HINT), "{texts:?}");
        let texts = words(book, true, |c| c == ' ' || c == 'n');
        assert!(!texts.contains(&SPACE_HINT) && !texts.iter().any(|t| t.starts_with("n/p")), "{texts:?}");
        let all = words(book, false, |_| false);
        assert!(all.contains(&VOLUME_HINT) && all.contains(&MUTE_HINT) && all.contains(&SPACE_HINT), "playing or not, the keys work: {all:?}");
    }
}
