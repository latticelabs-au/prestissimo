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
//! - Action `t`, with a file path as its row, starts a probe thread. Action `!` wakes it before
//!   panicking. The probe then calls the host until a call is refused and writes how long that
//!   call took to the file: `refused in <microseconds> us, ...`.
//! - Any other action shows the list again, headed `key <the key>`.
//! - A watch event logs `watched <title>`.
//! - On quit, with the setting `hang` true, it sleeps forever.

use prestissimo_plugin::serde_json::Value;
use prestissimo_plugin::{export, Action, Body, Event, Host, HostAnswer, HostCall, List, PlayRequest, Plugin, Row, Screen, Search, Section, TrackSpec};
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

pub struct Fixture {
    host: Host,
    probe: Option<Sender<()>>,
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

    /// A thread that waits for the plugin to panic, then calls the host until a call is refused.
    fn start_probe(&mut self, report: String) {
        let host = self.host.clone();
        let (wake, woken) = channel::<()>();
        self.probe = Some(wake);
        std::thread::spawn(move || {
            if woken.recv().is_err() {
                return;
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut slowest = Duration::ZERO;
            let result = loop {
                let started = Instant::now();
                let answer = host.call(&HostCall::Log { line: "probe".into() });
                let took = started.elapsed();
                slowest = slowest.max(took);
                if let HostAnswer::Refused(why) = answer {
                    break format!("refused in {} us, slowest call {} us: {why}", took.as_micros(), slowest.as_micros());
                }
                if Instant::now() > deadline {
                    break "never refused".to_string();
                }
                std::thread::sleep(Duration::from_millis(1));
            };
            let _ = std::fs::write(report, result);
        });
    }
}

impl Plugin for Fixture {
    fn new(host: Host) -> Self {
        Fixture { host, probe: None }
    }

    fn event(&mut self, event: Event) {
        let json = prestissimo_plugin::serde_json::to_string(&event).unwrap_or_default();
        self.host.log(&format!("event {json}"));
        match event {
            Event::ModeOpened => self.host.show(self.screen("fixture".into(), self.rows())),
            Event::Action { key: '!', .. } => {
                if let Some(probe) = &self.probe {
                    let _ = probe.send(());
                }
                panic!("the fixture was asked to panic")
            }
            Event::Action { key: 's', .. } => {
                let rows = self.rows();
                for i in 1..=STORM {
                    self.host.show(self.screen(format!("screen {i}"), rows));
                }
            }
            Event::Action { key: 'w', .. } => self.host.watch(true),
            Event::Action { key: 'p', .. } => self.play(),
            Event::Action { key: 't', row: Some(report) } => self.start_probe(report),
            Event::Action { key, .. } => self.host.show(self.screen(format!("key {key}"), self.rows())),
            Event::Watch(playing) => self.host.log(&format!("watched {}", playing.title)),
            Event::Quit if self.host.setting("hang") == Some(Value::Bool(true)) => loop {
                std::thread::sleep(Duration::from_secs(3600));
            },
            _ => {}
        }
    }
}

export!(Fixture);
