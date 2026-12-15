//! Watching what plays, from every source: Apple Music (the player tells the hub after each pass
//! of its loop), what the player service plays for a plugin, and what a plugin playing its own
//! audio reports. Each plugin that turned watching on hears each change as [`Event::Watch`], on
//! its own thread, the one playing included.
//!
//! A change is another song or book, another state, or a place more than [`SEEK_SLACK`] seconds
//! from where the last one said it would be by now ([`changed`]). A watcher measures listening
//! time from the states and their times, so the place is never sent as it moves.
//!
//! Never the Apple user token or lyrics: [`Playing`] has no field for either.

use crate::calls::Inboxes;
use crate::player::NowState;
use prestissimo_plugin::{Event, PlaybackState, Playing};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// The source Apple Music's songs are named by.
pub const APPLE_MUSIC: &str = "apple-music";

/// A place this many seconds or less from where it was expected is no change.
pub const SEEK_SLACK: f64 = 2.0;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Milliseconds since the Unix epoch, as [`Playing::at_ms`] counts them.
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Whether `next` is news to a watcher who last heard `last`: another source, song or book
/// (title, artist, album or length), another state, or a place more than [`SEEK_SLACK`] seconds
/// from where `last` would be by `next`'s time.
pub fn changed(last: &Playing, next: &Playing) -> bool {
    if last.source != next.source || last.title != next.title || last.artist != next.artist || last.album != next.album || last.state != next.state {
        return true;
    }
    if (last.length - next.length).abs() > 1.0 {
        return true;
    }
    let moved = match last.state {
        PlaybackState::Playing => next.at_ms.saturating_sub(last.at_ms) as f64 / 1000.0,
        PlaybackState::Paused | PlaybackState::Stopped => 0.0,
    };
    (next.position - (last.position + moved)).abs() > SEEK_SLACK
}

/// What the player service plays for a plugin, as watchers hear it: the chapter (or the title)
/// as the title, the book as the album, the author as the artist, and the place in the chapter
/// (or the whole), as the now-playing line and the media overlay show it.
pub(crate) fn from_service(source: String, now: &NowState, state: PlaybackState) -> Playing {
    let (title, album) = match &now.chapter {
        Some(chapter) => (chapter.clone(), now.title.clone()),
        None => (now.title.clone(), now.title.clone()),
    };
    let length = now.chapter_length.max(0.0);
    Playing {
        source,
        title,
        artist: now.author.clone(),
        album,
        length,
        position: (now.position - now.chapter_start).clamp(0.0, length),
        state,
        at_ms: now_ms(),
    }
}

/// The plugins that watch, and the way to each one's thread. Shared by every plugin's thread and
/// the player's.
pub struct WatchHub {
    inboxes: Arc<Inboxes>,
    on: Mutex<BTreeSet<usize>>,
}

impl WatchHub {
    pub(crate) fn new(inboxes: Arc<Inboxes>) -> WatchHub {
        WatchHub { inboxes, on: Mutex::new(BTreeSet::new()) }
    }

    /// Turns watching on or off for plugin `plugin`.
    pub fn set(&self, plugin: usize, on: bool) {
        let mut set = lock(&self.on);
        if on {
            set.insert(plugin);
        } else {
            set.remove(&plugin);
        }
    }

    /// Whether plugin `plugin` watches.
    pub fn watching(&self, plugin: usize) -> bool {
        lock(&self.on).contains(&plugin)
    }

    /// Sends `playing` as [`Event::Watch`] to every plugin that watches, the one playing
    /// included. Returns at once: each hears it on its own thread.
    pub fn publish(&self, playing: Playing) {
        let watchers: Vec<usize> = lock(&self.on).iter().copied().collect();
        for plugin in watchers {
            self.inboxes.send(plugin, Event::Watch(playing.clone()));
        }
    }
}

impl std::fmt::Debug for WatchHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchHub").field("on", &*lock(&self.on)).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(title: &str, position: f64, state: PlaybackState, at_ms: u64) -> Playing {
        Playing { source: APPLE_MUSIC.into(), title: title.into(), artist: "A".into(), album: "B".into(), length: 200.0, position, state, at_ms }
    }

    #[test]
    fn a_change_is_another_song_another_state_or_a_seek_of_more_than_two_seconds() {
        let playing = at("One", 10.0, PlaybackState::Playing, 1_000);
        // Playing on as expected, within the slack.
        assert!(!changed(&playing, &at("One", 15.0, PlaybackState::Playing, 6_000)));
        assert!(!changed(&playing, &at("One", 16.9, PlaybackState::Playing, 6_000)));
        // A seek.
        assert!(changed(&playing, &at("One", 17.5, PlaybackState::Playing, 6_000)));
        assert!(changed(&playing, &at("One", 2.0, PlaybackState::Playing, 6_000)));
        // Another state, another song.
        assert!(changed(&playing, &at("One", 15.0, PlaybackState::Paused, 6_000)));
        assert!(changed(&playing, &at("Two", 15.0, PlaybackState::Playing, 6_000)));
        // Paused, the place stays.
        let paused = at("One", 10.0, PlaybackState::Paused, 1_000);
        assert!(!changed(&paused, &at("One", 10.5, PlaybackState::Paused, 60_000)));
        assert!(changed(&paused, &at("One", 40.0, PlaybackState::Paused, 60_000)));
    }
}
