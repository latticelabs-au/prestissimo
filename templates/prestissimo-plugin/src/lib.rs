//! Recently played: an example plugin for Prestissimo.
//!
//! It watches what plays, from every source (Apple Music and every plugin), and its mode lists
//! the last 50 things heard, newest first. `/` searches the list, and `c` clears it. It keeps the
//! list in memory only, so it starts empty at each start.
//!
//! Everything here returns at once: a plugin never waits in `Plugin::event`. See GUIDE.md for the
//! whole plugin API.

use prestissimo_plugin::{export, Action, Body, Event, Host, List, PlaybackState, Playing, Plugin, Row, Screen, Search, Section};
use std::collections::VecDeque;

/// The most things the list keeps.
pub const KEEP: usize = 50;

/// The id of the list, as events name it.
pub const LIST: &str = "recent";

/// One thing heard.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    /// Its row's id: a number, so two plays of one song are two rows.
    pub id: u64,
    pub source: String,
    pub title: String,
    pub artist: String,
    pub album: String,
}

impl Heard {
    /// Whether `playing` is this thing, still or again.
    fn is(&self, playing: &Playing) -> bool {
        self.source == playing.source && self.title == playing.title && self.artist == playing.artist && self.album == playing.album
    }
}

/// The plugin.
pub struct RecentlyPlayed {
    host: Host,
    /// Newest first, at most [`KEEP`].
    heard: VecDeque<Heard>,
    /// Whether its mode is on screen, so a change is shown at once.
    open: bool,
    next_id: u64,
}

impl RecentlyPlayed {
    /// What is listed now, newest first.
    pub fn heard(&self) -> &VecDeque<Heard> {
        &self.heard
    }

    /// Notes what started to play. A pause, a seek or the same thing playing on is not news.
    fn watched(&mut self, playing: Playing) {
        if playing.state != PlaybackState::Playing || self.heard.front().is_some_and(|last| last.is(&playing)) {
            return;
        }
        self.next_id += 1;
        self.heard.push_front(Heard { id: self.next_id, source: playing.source, title: playing.title, artist: playing.artist, album: playing.album });
        self.heard.truncate(KEEP);
        if self.open {
            self.show();
        }
    }

    /// Publishes the mode's screen. Prestissimo draws it, moves the cursor and searches it.
    fn show(&self) {
        let rows = self
            .heard
            .iter()
            .map(|h| Row {
                id: h.id.to_string(),
                text: h.title.clone(),
                detail: Some(if h.artist.is_empty() { h.source.clone() } else { h.artist.clone() }),
                search: Some(format!("{} {} {} {}", h.title, h.artist, h.album, h.source)),
                ..Row::default()
            })
            .collect();
        let header = match self.heard.len() {
            0 => "Nothing played yet. Play something, and it shows here.".to_string(),
            1 => "1 thing played, since Prestissimo started".to_string(),
            n => format!("{n} things played, newest first"),
        };
        self.host.show(Screen {
            header: Some(header),
            body: Body::List(List { id: LIST.into(), sections: vec![Section { title: None, rows }], search: Search::Local, cursor: None, ..List::default() }),
            actions: vec![Action { key: 'c', label: "clear".into(), on_row: false }],
            back: None,
            ..Screen::default()
        });
    }
}

impl Plugin for RecentlyPlayed {
    fn new(host: Host) -> Self {
        RecentlyPlayed { host, heard: VecDeque::new(), open: false, next_id: 0 }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Started => self.host.watch(true),
            Event::Watch(playing) => self.watched(playing),
            Event::ModeOpened => {
                self.open = true;
                self.show();
            }
            Event::ModeClosed => self.open = false,
            Event::Action { key: 'c', .. } => {
                self.heard.clear();
                self.show();
            }
            // It plays nothing itself, so a Pause has nothing to pause, and Quit nothing to
            // note.
            _ => {}
        }
    }
}

export!(RecentlyPlayed);
