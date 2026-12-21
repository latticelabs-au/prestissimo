//! What the plugin's tests share: the plugin on a test host, the screens it published, and a fake
//! Audiobookshelf with a library on it (tests/support).

#![allow(dead_code)]

use crate::support::*;
use audiobooks::{Audiobooks, Config};
use prestissimo_plugin::serde_json::{json, Value};
use prestissimo_plugin::testkit::TestHost;
use prestissimo_plugin::{Body, DownloadJob, DownloadState, DownloadStatus, HostAnswer, HostCall, List, Page, PlayRequest, PlayerCommand, Plugin, Screen};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long a test waits for the plugin's worker to get somewhere.
pub const WAIT: Duration = Duration::from_secs(5);

/// The standard timings.
pub fn config() -> Config {
    Config::standard()
}

/// The plugin on `test`, started as Prestissimo starts it.
pub fn plugin(test: &TestHost) -> Audiobooks {
    plugin_with(test, config())
}

pub fn plugin_with(test: &TestHost, config: Config) -> Audiobooks {
    let mut plugin = Audiobooks::with_config(test.host(), config);
    plugin.event(prestissimo_plugin::Event::Started);
    plugin
}

/// Held by the tests that measure time, so none of them shares the CPU with another.
pub fn budget_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Every screen shown, in order.
pub fn shown(calls: &[HostCall]) -> Vec<Screen> {
    calls.iter().filter_map(|c| if let HostCall::Show(s) = c { Some(s.clone()) } else { None }).collect()
}

/// The latest screen shown.
pub fn last_shown(test: &TestHost) -> Option<Screen> {
    shown(&test.calls()).pop()
}

/// Waits until the latest screen shown meets `done`, and returns it.
pub fn wait_shown(test: &TestHost, what: &str, done: impl Fn(&Screen) -> bool) -> Screen {
    let met = test.wait_until(WAIT, |calls| calls.iter().rev().find_map(|c| if let HostCall::Show(s) = c { Some(s) } else { None }).is_some_and(&done));
    let latest = last_shown(test);
    assert!(met, "never shown: {what}; the latest screen: {latest:#?}");
    latest.unwrap()
}

/// Waits until a call meets `done`.
pub fn wait_call(test: &TestHost, what: &str, done: impl Fn(&HostCall) -> bool) {
    assert!(test.wait_until(WAIT, |calls| calls.iter().any(&done)), "never called: {what}; calls: {:#?}", test.calls());
}

/// Waits until `done` holds, looking every few milliseconds (for what the fake server sees).
pub fn eventually(what: &str, done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + WAIT;
    while !done() {
        assert!(std::time::Instant::now() < deadline, "it never happened: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Every line logged.
pub fn logs(test: &TestHost) -> Vec<String> {
    test.calls().into_iter().filter_map(|c| if let HostCall::Log { line } = c { Some(line) } else { None }).collect()
}

/// Every notice.
pub fn notices(test: &TestHost) -> Vec<String> {
    test.calls().into_iter().filter_map(|c| if let HostCall::Notice { text } = c { Some(text) } else { None }).collect()
}

pub fn list_of(screen: &Screen) -> Option<&List> {
    match &screen.body {
        Body::List(list) => Some(list),
        Body::Page(page) => Some(&page.list),
        _ => None,
    }
}

pub fn page_of(screen: &Screen) -> Option<&Page> {
    if let Body::Page(page) = &screen.body {
        Some(page)
    } else {
        None
    }
}

/// Whether the screen is Home's shelves.
pub fn is_home(screen: &Screen) -> bool {
    matches!(&screen.body, Body::Shelves(s) if s.id == "home")
}

/// The mode opens on Home; waits for its shelves, then for the Library tab (key 2) and its table.
pub fn open_library(test: &TestHost, plugin: &mut Audiobooks) -> Screen {
    wait_shown(test, "Home", is_home);
    plugin.event(prestissimo_plugin::Event::Action { key: '2', row: None });
    wait_shown(test, "the library", is_library)
}

/// The rows of the library table (or any single-section list), in order.
pub fn rows_of(screen: &Screen) -> Vec<prestissimo_plugin::Row> {
    list_of(screen).map(|l| l.sections.iter().flat_map(|s| s.rows.clone()).collect()).unwrap_or_default()
}

/// Whether the screen is the library's list.
pub fn is_library(screen: &Screen) -> bool {
    matches!(&screen.body, Body::List(list) if list.id == "library")
}

/// Whether the screen is the sign-in form.
pub fn is_sign_in(screen: &Screen) -> bool {
    matches!(&screen.body, Body::Form(form) if form.id == "sign-in")
}

/// The text of a text screen, its lines joined.
/// Whether the screen is a tab's loading screen: its title row says "Loading...".
pub fn is_loading(screen: &Screen) -> bool {
    screen.header.as_deref().is_some_and(|h| h.contains("Loading..."))
}

pub fn text_of(screen: &Screen) -> String {
    match &screen.body {
        Body::Text(lines) => lines.iter().map(|l| l.spans.iter().map(|s| s.text.as_str()).collect::<String>()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// A test host signed in to `abs`: its `credentials` secret holds a sign-in made there, as the
/// plugin keeps it.
pub fn signed_in(abs: &FakeAbs) -> TestHost {
    let client = audiobooks::abs::Client::sign_in(abs.url(), USER, PASSWORD).unwrap();
    let test = TestHost::new();
    test.host().set_secret("credentials", Some(&client.credentials().to_json()));
    test
}

/// A library on the fake: three books (Book 0, 1, 2), Book 1 in Continue Listening at 30 min
/// and Book 2 finished, and the expanded book `li-00001`.
pub fn with_library(abs: &FakeAbs) {
    abs.with(|s| {
        s.libraries = json!({ "libraries": [{ "id": "lib-books", "name": "Audiobooks", "mediaType": "book", "displayOrder": 1 }] });
        s.items = (0..3).map(list_item).collect();
        s.shelves = json!([
            { "id": "recently-added", "label": "Recently Added", "type": "book", "entities": [list_item(2), list_item(1), list_item(0)], "total": 3 },
            { "id": "continue-listening", "label": "Continue Listening", "type": "book", "entities": [list_item(1)], "total": 1 },
            { "id": "newest-authors", "label": "Newest Authors", "type": "authors", "entities": [{ "id": "au-1", "name": "Anne" }], "total": 1 }
        ]);
        s.progress = vec![progress_entry("li-00001", 1800.0, false, None), progress_entry("li-00002", 3600.0, true, None)];
        s.books.insert("li-00001".into(), expanded_book("li-00001"));
    });
}

/// Every call, as JSON and as Debug, for looking for a secret in either.
pub fn every_form_of_every_call(test: &TestHost) -> String {
    test.calls().iter().map(|c| format!("{c:?} {}", prestissimo_plugin::serde_json::to_string(c).unwrap_or_default())).collect::<Vec<_>>().join("\n")
}

pub fn value_of(test: &TestHost, key: &str) -> Option<Value> {
    test.host().setting(key)
}

/// The player service as these tests play it: a play is taken and starts at its place, a command
/// is taken while it holds something (a seek moves the place), and the place is what the test
/// sets. Returns the place, for the test to move as playing would.
pub fn answer_as_player(test: &TestHost) -> Arc<Mutex<Option<f64>>> {
    answer_as_services(test).0
}

/// The download service as these tests run it: what each job is, by its id, and each whole job's
/// files on this PC by their ids. The test moves jobs on as the service would, and sends the
/// events itself.
#[derive(Default)]
pub struct Store {
    pub jobs: BTreeMap<String, DownloadStatus>,
    pub files: HashMap<(String, String), PathBuf>,
}

impl Store {
    pub fn set(&mut self, job: &str, state: DownloadState, done: u64, total: u64) {
        self.jobs.insert(job.into(), DownloadStatus { job: job.into(), state, done, total });
    }

    pub fn state(&self, job: &str) -> Option<DownloadState> {
        self.jobs.get(job).map(|s| s.state)
    }
}

/// The player service (see [`answer_as_player`]) and the download service (see [`Store`]).
pub fn answer_as_services(test: &TestHost) -> (Arc<Mutex<Option<f64>>>, Arc<Mutex<Store>>) {
    let place = Arc::new(Mutex::new(None));
    let store = Arc::new(Mutex::new(Store::default()));
    let (held, kept) = (place.clone(), store.clone());
    test.answer_some(move |call| {
        if let Some(answer) = download_answer(&mut kept.lock().unwrap(), call) {
            return Some(answer);
        }
        let mut at = held.lock().unwrap();
        match call {
            HostCall::Play(request) => {
                *at = Some(request.at);
                Some(HostAnswer::Ok)
            }
            HostCall::Player(_) if at.is_none() => Some(HostAnswer::Refused("The player service plays nothing for this plugin.".into())),
            HostCall::Player(PlayerCommand::Seek(to)) => {
                *at = Some(*to);
                Some(HostAnswer::Ok)
            }
            HostCall::Player(PlayerCommand::Stop) => {
                *at = None;
                Some(HostAnswer::Ok)
            }
            HostCall::Player(_) => Some(HostAnswer::Ok),
            HostCall::Position => Some(HostAnswer::Position(*at)),
            _ => None,
        }
    });
    (place, store)
}

/// The download service's answers: a job starts (or waits behind the one under way), stops
/// (what arrived stays), or goes.
fn download_answer(store: &mut Store, call: &HostCall) -> Option<HostAnswer> {
    match call {
        HostCall::Download(job) => {
            let total = job.files.iter().filter_map(|f| f.size).sum();
            let busy = store.jobs.values().any(|s| s.state == DownloadState::Active && s.job != job.id);
            let done = store.jobs.get(&job.id).map_or(0, |s| s.done);
            store.set(&job.id, if busy { DownloadState::Waiting } else { DownloadState::Active }, done, total);
            Some(HostAnswer::Ok)
        }
        HostCall::StopDownload { job } => {
            if let Some(s) = store.jobs.get_mut(job).filter(|s| matches!(s.state, DownloadState::Active | DownloadState::Waiting)) {
                s.state = DownloadState::Partial;
            }
            Some(HostAnswer::Ok)
        }
        HostCall::RemoveDownload { job } => {
            store.jobs.remove(job);
            store.files.retain(|(j, _), _| j != job);
            Some(HostAnswer::Ok)
        }
        HostCall::Downloads => Some(HostAnswer::Downloads(store.jobs.values().cloned().collect())),
        HostCall::LocalFile { job, file } => {
            let whole = store.state(job) == Some(DownloadState::Whole);
            Some(HostAnswer::LocalFile(store.files.get(&(job.clone(), file.clone())).filter(|_| whole).cloned()))
        }
        _ => None,
    }
}

/// Every download asked for.
pub fn downloads_asked(test: &TestHost) -> Vec<DownloadJob> {
    test.calls().into_iter().filter_map(|c| if let HostCall::Download(j) = c { Some(j) } else { None }).collect()
}

/// Every play asked of the player service.
pub fn plays(test: &TestHost) -> Vec<PlayRequest> {
    test.calls().into_iter().filter_map(|c| if let HostCall::Play(r) = c { Some(r) } else { None }).collect()
}

/// Every command given to the player service.
pub fn commands(test: &TestHost) -> Vec<PlayerCommand> {
    test.calls().into_iter().filter_map(|c| if let HostCall::Player(c) = c { Some(c) } else { None }).collect()
}

/// A fake for playing: the library, the expanded books `li-00001` and `li-00002`, and sessions of
/// their own that start at the user's place and move it with each report.
pub fn with_books_to_play(abs: &FakeAbs) {
    with_library(abs);
    abs.with(|s| {
        s.fresh_sessions = true;
        s.session_answer = session_answer("ses");
        s.books.insert("li-00002".into(), expanded_book("li-00002"));
    });
}

/// The places reported to a session (its syncs, then its close when it carried one).
pub fn reported(abs: &FakeAbs, session: &str) -> Vec<f64> {
    let mut places: Vec<f64> = abs.requests_to(&format!("/api/session/{session}/sync")).iter().filter_map(|r| r.json()["currentTime"].as_f64()).collect();
    places.extend(abs.requests_to(&format!("/api/session/{session}/close")).iter().filter_map(|r| r.json()["currentTime"].as_f64()));
    places
}
