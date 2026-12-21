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
//! Each mode shows and controls its own source: the play bar (see `ui`) draws the [`PlayView`] of
//! the mode on screen, and [`App::playback_key`] sends Space, `n`, `p`, Left, Right, `[` and `]`
//! to that source, and `+`, `-` and `m` to the one volume ([`crate::volume`]). What differs comes
//! from the source: Apple Music's Left and Right seek 5 seconds, a book skips by its own lengths,
//! and `n` and `p` move by song or by chapter.
//!
//! A child module of crate::app, like plugins.rs, so it reaches the app's own state and transport.

use super::{App, PlayState, SEEK_STEP};
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use crate::inproc::{Command, Plugin};
use crate::queue::Repeat;
use crate::volume;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use prestissimo_apple::browse::Rating;
use std::borrow::Cow;
use std::time::Instant;

/// The speeds `[` and `]` step through, in tenths of normal speed: the player service's range.
const SLOWEST_TENTHS: f64 = 5.0;
const FASTEST_TENTHS: f64 = 30.0;

/// A transport command for the source of the mode on screen.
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
        Marks {
            shuffle: self.queue.shuffle(),
            autoplay: self.autoplay_on(),
            repeat: match self.queue.repeat() {
                Repeat::Off => None,
                r => Some(r.label()),
            },
            station: self.station_name(),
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

// ---- the mode on screen ----

impl<C: Catalog, E: EngineLink> App<C, E> {
    /// What plays in the mode on screen: Apple Music's, or the open plugin's.
    pub fn mode_view(&self) -> Option<PlayView<'_>> {
        let now = Instant::now();
        match self.plugin {
            Some(i) => plugin_view(&*self.plugins[i], now),
            None => Source::view(self, now),
        }
    }

    /// What the source of the mode on screen can do.
    pub fn mode_caps(&self) -> Caps {
        match self.plugin {
            Some(i) => plugin_caps(&*self.plugins[i]),
            None => Source::caps(self),
        }
    }

    /// The marks the bar adds for the mode on screen: Apple Music's own, none for a plugin.
    pub fn mode_marks(&self) -> Marks<'_> {
        match self.plugin {
            Some(_) => Marks::default(),
            None => Source::marks(self),
        }
    }

    /// A transport command for the source of the mode on screen.
    pub(crate) fn mode_transport(&mut self, op: Transport) -> Result<(), String> {
        match self.plugin {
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
        let caps = self.mode_caps();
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
        if let Err(message) = self.mode_transport(op) {
            self.status = Some(message);
        }
        self.dirty = true;
        true
    }
}

// ---- the hints the transport keys have, in every mode ----

pub const SPACE_HINT: &str = "space pause";
pub const NEXT_PREVIOUS_HINT: &str = "n/p next/prev";
pub const NEXT_PREVIOUS_CHAPTER_HINT: &str = "n/p chapter";
pub const SEEK_HINT: &str = "←/→ seek";
/// The arrows on a shelf (or any body that takes them) move along it instead.
pub const MOVE_HINT: &str = "←/→ move";
pub const SPEED_HINT: &str = "[/] speed";
pub const VOLUME_HINT: &str = "+/- volume";
pub const MUTE_HINT: &str = "m mute";
pub const QUIT_HINT: &str = "q quit";

/// The player's key hints in a plugin's mode, each with its rank (the highest rank is dropped
/// first when the line does not fit; the ranks and the words are the ones Apple Music's help bar
/// has, so a key reads the same in every mode, playing or not). `taken` says a key is the
/// screen's own (an action on it), so its hint is the screen's, not the player's. `on_shelf`:
/// the screen's body takes the arrows to move along a shelf, which the hint says.
pub fn mode_hints(caps: Caps, on_shelf: bool, taken: impl Fn(char) -> bool) -> Vec<(&'static str, u8)> {
    let mut hints = Vec::with_capacity(8);
    if !taken(' ') {
        hints.push((SPACE_HINT, 1));
    }
    if !taken('n') && !taken('p') {
        hints.push((if caps.chapters { NEXT_PREVIOUS_CHAPTER_HINT } else { NEXT_PREVIOUS_HINT }, 3));
    }
    hints.push((if on_shelf { MOVE_HINT } else { SEEK_HINT }, 6));
    if caps.speed && !taken('[') && !taken(']') {
        hints.push((SPEED_HINT, 6));
    }
    if !taken('+') && !taken('-') {
        hints.push((VOLUME_HINT, 5));
    }
    if !taken('m') {
        hints.push((MUTE_HINT, 8));
    }
    if !taken('q') {
        hints.push((QUIT_HINT, 3));
    }
    hints
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_without_chapters_or_a_speed_gets_the_music_hints() {
        let hints = mode_hints(Caps::default(), false, |_| false);
        let texts: Vec<&str> = hints.iter().map(|h| h.0).collect();
        assert_eq!(texts, [SPACE_HINT, NEXT_PREVIOUS_HINT, SEEK_HINT, VOLUME_HINT, MUTE_HINT, QUIT_HINT]);
        let shelf: Vec<&str> = mode_hints(Caps::default(), true, |_| false).iter().map(|h| h.0).collect();
        assert!(shelf.contains(&MOVE_HINT) && !shelf.contains(&SEEK_HINT), "{shelf:?}");
    }

    #[test]
    fn a_book_names_chapters_and_the_speed_and_a_screen_action_keeps_its_key() {
        let book = Caps { speed: true, chapters: true };
        let texts: Vec<&str> = mode_hints(book, true, |_| false).iter().map(|h| h.0).collect();
        assert!(texts.contains(&NEXT_PREVIOUS_CHAPTER_HINT) && texts.contains(&SPEED_HINT), "{texts:?}");
        let texts: Vec<&str> = mode_hints(book, true, |c| c == ' ' || c == 'n').iter().map(|h| h.0).collect();
        assert!(!texts.contains(&SPACE_HINT) && !texts.iter().any(|t| t.starts_with("n/p")), "{texts:?}");
        let all: Vec<&str> = mode_hints(book, false, |_| false).iter().map(|h| h.0).collect();
        assert!(all.contains(&VOLUME_HINT) && all.contains(&MUTE_HINT) && all.contains(&SPACE_HINT), "playing or not, the keys work: {all:?}");
    }
}
