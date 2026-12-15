//! What the plugin's tests share: the plugin on a test host, the screens it published, and a fake
//! Audiobookshelf with a library on it (tests/support).

#![allow(dead_code)]

use crate::support::*;
use audiobooks::{Audiobooks, Config};
use prestissimo_plugin::serde_json::{json, Value};
use prestissimo_plugin::testkit::TestHost;
use prestissimo_plugin::{Body, HostCall, List, Page, Plugin, Screen};
use std::sync::Mutex;
use std::time::Duration;

/// How long a test waits for the plugin's worker to get somewhere.
pub const WAIT: Duration = Duration::from_secs(5);

/// The standard timings, with a quit limit that keeps a hanging test short.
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

/// Whether the screen is the library's list.
pub fn is_library(screen: &Screen) -> bool {
    matches!(&screen.body, Body::List(list) if list.id == "library")
}

/// Whether the screen is the sign-in form.
pub fn is_sign_in(screen: &Screen) -> bool {
    matches!(&screen.body, Body::Form(form) if form.id == "sign-in")
}

/// The text of a text screen, its lines joined.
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
        s.shelves = json!([{ "id": "continue-listening", "label": "Continue Listening", "type": "book", "entities": [list_item(1)], "total": 1 }]);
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
