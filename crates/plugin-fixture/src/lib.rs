//! The stand-in plugin for Prestissimo's own tests. The host's tests build it as a DLL and load
//! it like any other plugin.
//!
//! What it does:
//!
//! - It logs every event with [`Host::log`], as `event <the event's JSON>`.
//! - When its mode opens, it shows a list of `rows` rows (a setting, 3 when unset).
//! - Action `!` panics. Action `s` shows 10,000 screens in a loop, headed `screen 1` to
//!   `screen 10000`. Action `w` turns watching on. Action `p` plays the file in the setting
//!   `track`, titled by the setting `title`.
//! - A watch event logs `watched <title>`.
//! - On quit, with the setting `hang` true, it sleeps forever.

use prestissimo_plugin::serde_json::Value;
use prestissimo_plugin::{export, Action, Body, Event, Host, List, PlayRequest, Plugin, Row, Screen, Search, Section, TrackSpec};
use std::time::Duration;

pub struct Fixture {
    host: Host,
}

/// The rows the list shows when the setting `rows` is unset.
pub const DEFAULT_ROWS: usize = 3;

/// How many screens action `s` shows.
pub const STORM: usize = 10_000;

impl Fixture {
    fn rows(&self) -> usize {
        self.host.setting("rows").and_then(|v| v.as_u64()).map_or(DEFAULT_ROWS, |n| n as usize)
    }

    fn screen(&self, header: String, rows: usize) -> Screen {
        let rows = (1..=rows).map(|i| Row { id: format!("r{i}"), text: format!("Row {i}"), ..Row::default() }).collect();
        Screen {
            header: Some(header),
            body: Body::List(List { id: "rows".into(), sections: vec![Section { title: None, rows }], search: Search::Local, cursor: None }),
            actions: vec![
                Action { key: 'p', label: "play".into(), on_row: false },
                Action { key: 'w', label: "watch".into(), on_row: false },
                Action { key: 's', label: "storm".into(), on_row: false },
                Action { key: '!', label: "panic".into(), on_row: false },
            ],
        }
    }

    fn play(&self) {
        let Some(track) = self.host.setting("track").and_then(|v| v.as_str().map(str::to_string)) else {
            self.host.log("play failed: no track setting");
            return;
        };
        let title = self.host.setting("title").and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| "Fixture track".into());
        let request = PlayRequest { tracks: vec![TrackSpec { source: track, start: 0.0, length: 0.0 }], title, author: "Fixture".into(), ..PlayRequest::default() };
        if let Err(e) = self.host.play(request) {
            self.host.log(&format!("play failed: {e}"));
        }
    }
}

impl Plugin for Fixture {
    fn new(host: Host) -> Self {
        Fixture { host }
    }

    fn event(&mut self, event: Event) {
        let json = prestissimo_plugin::serde_json::to_string(&event).unwrap_or_default();
        self.host.log(&format!("event {json}"));
        match event {
            Event::ModeOpened => self.host.show(self.screen("fixture".into(), self.rows())),
            Event::Action { key: '!', .. } => panic!("the fixture was asked to panic"),
            Event::Action { key: 's', .. } => {
                let rows = self.rows();
                for i in 1..=STORM {
                    self.host.show(self.screen(format!("screen {i}"), rows));
                }
            }
            Event::Action { key: 'w', .. } => self.host.watch(true),
            Event::Action { key: 'p', .. } => self.play(),
            Event::Watch(playing) => self.host.log(&format!("watched {}", playing.title)),
            Event::Quit if self.host.setting("hang") == Some(Value::Bool(true)) => loop {
                std::thread::sleep(Duration::from_secs(3600));
            },
            _ => {}
        }
    }
}

export!(Fixture);
