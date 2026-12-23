//! The stand-in plugin for Prestissimo's own tests. The host's tests build it as a DLL and load
//! it like any other plugin.
//!
//! What it does:
//!
//! - It logs every event with [`Host::log`], as `event <the event's JSON>`.
//! - When its mode opens, it shows a list of `rows` rows (a setting, 3 when unset).
//! - Action `!` panics. Action `s` shows 10,000 screens in a loop, headed `screen 1` to
//!   `screen 10000`, then logs `storm done`. Action `w` turns watching on, then logs `watching`.
//!   Action `p` plays the file in the setting `track`, titled by the setting `title`, with the
//!   length in seconds in the setting `length` (none when unset, so it cannot skip). Action `d`
//!   downloads the job in the setting `download`.
//! - Action `t`, with a file path as its row, starts a probe thread. Action `!` wakes it before
//!   panicking. The probe then calls the host until a call is refused and writes how long that
//!   call took to the file: `refused in <microseconds> us, ...`.
//! - Action `A` acts on the player on the plugin's own thread, with the operation in the setting
//!   `act` (now playing when unset), then logs `act answered <the answer's JSON> in
//!   <microseconds> us`.
//! - Any other action shows the list again, headed `key <the key>`.
//! - Enter on a row shows the list again, headed `row <the row's id>`.
//! - A watch event logs `watched <title>`.
//! - With the setting `settings_form` true, it shows its settings page as it starts (a field
//!   `server`, from the setting of that name, and a secret field `password`), then logs
//!   `settings form shown`. The page submitted, it keeps `password` as a secret and the rest as
//!   settings, logs `settings <the field ids>` (never their values: the event itself is not
//!   logged), and shows the page again with the message `Saved.`.
//! - On quit, in this order:
//!   - with the setting `act_on_quit` true, it pauses the player and logs
//!     `act on quit answered <the answer's JSON> in <microseconds> us`;
//!   - it sets its thread-local value (below);
//!   - with the setting `hang` true, it sleeps forever.
//! - With the setting `panic_in_new` true, it sets its thread-local value and panics as it
//!   starts, in [`Plugin::new`]. Action `!` sets the value too, before it panics.
//! - Its thread-local value acts when its thread ends, after the plugin itself has been dropped.
//!   It is set only with the setting `linger_ms` or `drop_report`. Its drop writes `dropped` to
//!   the file named by `drop_report`, then sleeps `linger_ms` milliseconds.

use prestissimo_plugin::serde_json::Value;
use prestissimo_plugin::{export, Action, Body, ControlOp, DownloadJob, Event, Field, Form, Host, HostAnswer, HostCall, List, PlayRequest, Plugin, Row, Screen, Search, Section, TrackSpec};
use std::collections::BTreeMap;
use std::cell::{Cell, RefCell};
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

/// A thread-local value. When its thread ends, it writes `dropped` to its report file, if it has
/// one, then sleeps for its milliseconds.
struct Linger {
    ms: Cell<u64>,
    report: RefCell<Option<String>>,
}

impl Drop for Linger {
    fn drop(&mut self) {
        if let Some(report) = self.report.get_mut().take() {
            let _ = std::fs::write(report, "dropped");
        }
        std::thread::sleep(Duration::from_millis(self.ms.get()));
    }
}

thread_local! {
    static LINGER: Linger = const { Linger { ms: Cell::new(0), report: RefCell::new(None) } };
}

/// Sets the calling thread's [`Linger`] from the settings `linger_ms` and `drop_report`, when
/// either is set.
fn arm_linger(host: &Host) {
    let ms = host.setting("linger_ms").and_then(|v| v.as_u64());
    let report = host.setting("drop_report").and_then(|v| v.as_str().map(str::to_string));
    if ms.is_none() && report.is_none() {
        return;
    }
    LINGER.with(|linger| {
        if let Some(ms) = ms {
            linger.ms.set(ms);
        }
        if report.is_some() {
            *linger.report.borrow_mut() = report;
        }
    });
}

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
            body: Body::List(List { id: "rows".into(), sections: vec![Section { title: None, rows }], search: Search::Local, cursor: None, ..List::default() }),
            actions: vec![
                Action { key: 'p', label: "play".into(), on_row: false },
                Action { key: 'w', label: "watch".into(), on_row: false },
                Action { key: 's', label: "storm".into(), on_row: false },
                Action { key: '!', label: "panic".into(), on_row: false },
                Action { key: 'A', label: "act".into(), on_row: false },
            ],
            back: None,
            ..Screen::default()
        }
    }

    fn play(&self) {
        let Some(track) = self.host.setting("track").and_then(|v| v.as_str().map(str::to_string)) else {
            self.host.log("play failed: no track setting");
            return;
        };
        let title = self.host.setting("title").and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| "Fixture track".into());
        let length = self.host.setting("length").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let request = PlayRequest { tracks: vec![TrackSpec { source: track, start: 0.0, length }], title, author: "Fixture".into(), ..PlayRequest::default() };
        if let Err(e) = self.host.play(request) {
            self.host.log(&format!("play failed: {e}"));
        }
    }

    fn download(&self) {
        let job = self.host.setting("download").and_then(|v| prestissimo_plugin::serde_json::from_value::<DownloadJob>(v).ok());
        let Some(job) = job else {
            self.host.log("download failed: no download setting");
            return;
        };
        if let Err(e) = self.host.download(job) {
            self.host.log(&format!("download failed: {e}"));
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

    /// Acts on the player and logs the answer and how long it took, after `label`.
    fn act(&self, label: &str, op: ControlOp) {
        let started = Instant::now();
        let answer = self.host.act(op);
        let took = started.elapsed().as_micros();
        let json = prestissimo_plugin::serde_json::to_string(&answer).unwrap_or_default();
        self.host.log(&format!("{label} answered {json} in {took} us"));
    }

    /// Its page under Settings › Plugins, with `message` under the fields.
    fn settings_form(&self, message: Option<String>) {
        let server = self.host.setting("server").and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        let fields = vec![
            Field { id: "server".into(), label: "Server".into(), value: server, secret: false, hint: None },
            Field { id: "password".into(), label: "Password".into(), value: String::new(), secret: true, hint: None },
        ];
        self.host.settings_form(Form { id: "settings".into(), title: "Stand-in settings".into(), fields, submit: "Save".into(), message, busy: false });
    }

    /// Its settings page was submitted: the password is a secret, the rest are settings.
    fn settings(&self, values: BTreeMap<String, String>) {
        for (key, value) in &values {
            if key == "password" {
                self.host.set_secret(key, Some(value));
            } else {
                self.host.set_setting(key, Value::String(value.clone()));
            }
        }
        let ids: Vec<&str> = values.keys().map(String::as_str).collect();
        self.host.log(&format!("settings {}", ids.join(",")));
        self.settings_form(Some("Saved.".into()));
    }

    fn quit(&self) {
        if self.host.setting("act_on_quit") == Some(Value::Bool(true)) {
            self.act("act on quit", ControlOp::Pause);
        }
        arm_linger(&self.host);
        if self.host.setting("hang") == Some(Value::Bool(true)) {
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
    }
}

impl Plugin for Fixture {
    fn new(host: Host) -> Self {
        if host.setting("panic_in_new") == Some(Value::Bool(true)) {
            arm_linger(&host);
            panic!("the fixture was asked to panic as it started");
        }
        Fixture { host, probe: None }
    }

    fn event(&mut self, event: Event) {
        // A submitted settings page may hold a secret: its values are never logged.
        if !matches!(event, Event::Settings { .. }) {
            let json = prestissimo_plugin::serde_json::to_string(&event).unwrap_or_default();
            self.host.log(&format!("event {json}"));
        }
        match event {
            Event::Started if self.host.setting("settings_form") == Some(Value::Bool(true)) => {
                self.settings_form(None);
                self.host.log("settings form shown");
            }
            Event::Settings { values } => self.settings(values),
            Event::ModeOpened => self.host.show(self.screen("fixture".into(), self.rows())),
            Event::Action { key: '!', .. } => {
                arm_linger(&self.host);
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
                self.host.log("storm done");
            }
            Event::Action { key: 'w', .. } => {
                self.host.watch(true);
                self.host.log("watching");
            }
            Event::Action { key: 'p', .. } => self.play(),
            Event::Action { key: 'd', .. } => self.download(),
            Event::Action { key: 't', row: Some(report) } => self.start_probe(report),
            Event::Action { key: 'A', .. } => {
                let op = self.host.setting("act").and_then(|v| prestissimo_plugin::serde_json::from_value::<ControlOp>(v).ok());
                self.act("act", op.unwrap_or(ControlOp::NowPlaying));
            }
            Event::Action { key, .. } => self.host.show(self.screen(format!("key {key}"), self.rows())),
            Event::Row { row, .. } => self.host.show(self.screen(format!("row {row}"), self.rows())),
            Event::Watch(playing) => self.host.log(&format!("watched {}", playing.title)),
            Event::Quit => self.quit(),
            _ => {}
        }
    }
}

export!(Fixture);
