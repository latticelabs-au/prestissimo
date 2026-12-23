//! Downloads through Prestissimo's download service: `D` on a book's page starts one with the
//! sign-in in its header, stops it, or removes it (asked first); the library and the page show
//! what is on this PC; a download whose sign-in ran out renews it once; a downloaded book plays
//! from this PC while the server still keeps its place; and no token or address reaches a log, a
//! screen or a Debug form.
//!
//! The test host answers the download service's calls as it would (kit::answer_as_services), and
//! each test sends the service's events itself.

mod kit;
mod support;

use audiobooks::abs::{AudioTrack, PlaybackSession};
use audiobooks::downloads;
use audiobooks::Config;
use kit::*;
use prestissimo_plugin::serde_json::json;
use prestissimo_plugin::testkit::TestHost;
use prestissimo_plugin::{Body, DownloadEvent, DownloadState, Event, HostCall, PlayRequest, PlayerCommand, PlayerEvent, Plugin};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::*;

const A: &str = "li-00001";

fn config() -> Config {
    Config { report_every: Duration::ZERO, ..Config::standard() }
}

type Ready = (TestHost, audiobooks::Audiobooks, Arc<Mutex<Option<f64>>>, Arc<Mutex<Store>>);

/// A plugin signed in to a fake with books, the services answering, and `before` run on the
/// download service before the plugin starts (what an earlier run left on disk).
fn ready_with(abs: &FakeAbs, before: impl FnOnce(&mut Store)) -> Ready {
    with_books_to_play(abs);
    let test = signed_in(abs);
    let (place, store) = answer_as_services(&test);
    before(&mut store.lock().unwrap());
    let mut plugin = plugin_with(&test, config());
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    (test, plugin, place, store)
}

fn ready(abs: &FakeAbs) -> Ready {
    ready_with(abs, |_| {})
}

/// Opens a book's page and waits for it.
fn open_page(test: &TestHost, plugin: &mut audiobooks::Audiobooks, book: &str) -> prestissimo_plugin::Screen {
    plugin.event(Event::Row { list: "library".into(), row: book.into() });
    wait_shown(test, "the book's page", |s| page_of(s).is_some_and(|p| p.list.id == format!("book/{book}")))
}

/// What the page's facts say of the download: their last part, when it is about one.
fn download_line(screen: &prestissimo_plugin::Screen) -> String {
    let facts = page_of(screen).and_then(|p| p.info.first().cloned()).unwrap_or_default();
    let last = facts.rsplit(" · ").next().unwrap_or_default();
    if last.contains("download") || last.contains("waiting") { last.to_owned() } else { String::new() }
}

/// The page's action line ("▶ Play (P)   ↓ Download (D)").
fn action_line(screen: &prestissimo_plugin::Screen) -> String {
    page_of(screen).and_then(|p| p.actions.clone()).unwrap_or_default()
}

fn key(plugin: &mut audiobooks::Audiobooks, key: char) {
    plugin.event(Event::Action { key, row: None });
}

fn download(plugin: &mut audiobooks::Audiobooks, event: DownloadEvent) {
    plugin.event(Event::Download(event));
}

#[test]
fn d_downloads_a_book_with_its_sign_in_header_and_d_again_stops_it() {
    let abs = FakeAbs::start();
    let (test, mut plugin, _place, store) = ready(&abs);
    let page = open_page(&test, &mut plugin, A);
    assert_eq!(page.actions.iter().map(|a| (a.key, a.label.as_str())).collect::<Vec<_>>(), [('P', "resume"), ('D', "download")]);
    key(&mut plugin, 'D');
    wait_call(&test, "the download", |c| matches!(c, HostCall::Download(_)));
    let job = downloads_asked(&test).pop().unwrap();
    assert_eq!(job.id, A);
    let base = abs.url();
    let files: Vec<(&str, String, Option<u64>, &str)> = job.files.iter().map(|f| (f.id.as_str(), f.url.clone(), f.size, f.name.as_str())).collect();
    assert_eq!(files, [("111", format!("{base}/api/items/{A}/file/111"), Some(1000), "111.mp3"), ("222", format!("{base}/api/items/{A}/file/222"), Some(2000), "222.mp3")]);
    for file in &job.files {
        let (name, value) = &file.headers[0];
        assert_eq!(name, "Authorization");
        let token = value.strip_prefix("Bearer ").unwrap();
        assert!(abs.with(|s| s.access.contains(token)), "a token the server knows");
        assert!(!file.url.contains(token), "the address carries none");
    }
    assert_eq!(value_of(&test, "lengths"), Some(json!({ A: { "111": 1500.25, "222": 1500.25 } })), "each file's length kept");
    let page = wait_shown(&test, "downloading", |s| download_line(s).starts_with("downloading"));
    assert_eq!(page.actions.iter().map(|a| (a.key, a.label.as_str())).collect::<Vec<_>>(), [('P', "resume"), ('D', "stop download"), ('x', "remove download")]);

    // D again stops it; the service says so, and what arrived stays.
    key(&mut plugin, 'D');
    wait_call(&test, "the stop", |c| matches!(c, HostCall::StopDownload { job } if job == A));
    store.lock().unwrap().set(A, DownloadState::Partial, 1000, 3000);
    download(&mut plugin, DownloadEvent::Stopped { job: A.into() });
    let page = wait_shown(&test, "stopped", |s| download_line(s).starts_with("download stopped"));
    assert_eq!(download_line(&page), "download stopped at 0 MB of 0 MB");
    assert_eq!(action_line(&page), "▶ Resume (P)   ↓ Carry on (D)   ✕ Remove download (x)");
    // And D carries on.
    key(&mut plugin, 'D');
    assert!(test.wait_until(WAIT, |calls| calls.iter().filter(|c| matches!(c, HostCall::Download(_))).count() == 2));
}

/// The mark of book `id` on a screen of books.
fn mark_of(screen: &prestissimo_plugin::Screen, id: &str) -> Option<String> {
    rows_of(screen).iter().find(|r| r.id == id).and_then(|r| r.mark.clone())
}

/// A hundred progress events of one download send the library at most ten times, and the page and
/// the Downloads tab say when the server has gone quiet.
#[test]
fn a_hundred_progress_events_send_at_most_ten_library_screens_and_a_quiet_server_is_said() {
    let abs = FakeAbs::start();
    let (test, mut plugin, _place, store) = ready(&abs);
    store.lock().unwrap().set(A, DownloadState::Active, 0, 100_000_000);
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 0, total: 100_000_000, waiting: false });
    wait_shown(&test, "the first mark", |s| is_library(s) && mark_of(s, A).as_deref() == Some("↓ 0%"));
    let before = kit::shown(&test.calls()).iter().filter(|s| is_library(s)).count();
    for step in 1..=100u64 {
        download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: step * 1_000_000, total: 100_000_000, waiting: false });
    }
    std::thread::sleep(Duration::from_millis(200));
    let sent = kit::shown(&test.calls()).iter().filter(|s| is_library(s)).count() - before;
    assert!(sent <= 10, "{sent} library screens for 100 progress events");
    assert!(sent >= 9, "each step of ten shows: {sent}");
    // The page says the server is quiet, and clears it when bytes come.
    let page = open_page(&test, &mut plugin, A);
    assert!(download_line(&page).starts_with("downloading 100%"), "{}", download_line(&page));
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 35_000_000, total: 100_000_000, waiting: true });
    wait_shown(&test, "waiting", |s| download_line(s) == "downloading 35% (35 MB of 100 MB), waiting for the server");
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 36_000_000, total: 100_000_000, waiting: false });
    wait_shown(&test, "no longer waiting", |s| download_line(s) == "downloading 36% (36 MB of 100 MB)");
}

#[test]
fn the_library_and_the_page_show_whole_partial_waiting_and_downloading() {
    let abs = FakeAbs::start();
    let (test, mut plugin, _place, store) = ready_with(&abs, |store| {
        store.set("li-00000", DownloadState::Whole, 3000, 3000);
        store.set(A, DownloadState::Active, 150_000_000, 300_000_000);
        store.set("li-00002", DownloadState::Waiting, 0, 3000);
    });
    let library = wait_shown(&test, "the marks", is_library);
    let marks: Vec<(String, String, String)> = rows_of(&library).iter().map(|r| (r.id.clone(), r.mark.clone().unwrap_or_default(), r.cells[4].clone())).collect();
    assert_eq!(marks, [
        ("li-00000".to_owned(), "↓".to_owned(), "".to_owned()),
        (A.to_owned(), "↓ 50%".to_owned(), "9 h 30 min left".to_owned()),
        ("li-00002".to_owned(), "↓ wait".to_owned(), "finished".to_owned())
    ]);
    // Progress within the same step of ten never sends the library again.
    let shows = kit::shown(&test.calls()).len();
    for done in 1..=8 {
        download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 150_000_000 + done * 1_000_000, total: 300_000_000, waiting: false });
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(kit::shown(&test.calls()).len(), shows, "the library's mark did not change");
    // ... and the next step of ten does.
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 180_000_000, total: 300_000_000, waiting: false });
    wait_shown(&test, "the next step", |s| is_library(s) && mark_of(s, A).as_deref() == Some("↓ 60%"));
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 158_000_000, total: 300_000_000, waiting: false });
    wait_shown(&test, "back to the page's step", |s| is_library(s) && mark_of(s, A).as_deref() == Some("↓ 50%"));
    // The page shows the bytes.
    let page = open_page(&test, &mut plugin, A);
    assert_eq!(download_line(&page), "downloading 52% (158 MB of 300 MB)");
    assert_eq!(action_line(&page), "▶ Resume (P)   ↓ Stop download (D)   ✕ Remove download (x)");
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 225_000_000, total: 300_000_000, waiting: false });
    wait_shown(&test, "the progress", |s| download_line(s) == "downloading 75% (225 MB of 300 MB)");
    // Done: whole.
    store.lock().unwrap().set(A, DownloadState::Whole, 3000, 3000);
    store.lock().unwrap().set("li-00002", DownloadState::Active, 0, 3000);
    download(&mut plugin, DownloadEvent::Done { job: A.into() });
    let page = wait_shown(&test, "whole", |s| download_line(s).starts_with("downloaded"));
    assert_eq!(download_line(&page), "downloaded");
    assert_eq!(action_line(&page), "▶ Resume (P)   ✕ Remove download (x)");
    assert_eq!(page.actions.iter().map(|a| (a.key, a.label.as_str())).collect::<Vec<_>>(), [('P', "resume"), ('x', "remove download")]);
    // A part left stopped.
    plugin.event(Event::Back);
    store.lock().unwrap().set("li-00002", DownloadState::Partial, 1000, 3000);
    download(&mut plugin, DownloadEvent::Stopped { job: "li-00002".into() });
    let library = wait_shown(&test, "stopped", |s| is_library(s) && rows_of(s)[2].mark.as_deref() == Some("↓ stop"));
    assert_eq!(rows_of(&library)[1].mark.as_deref(), Some("↓"));
    assert_eq!(rows_of(&library)[1].cells[4], "9 h 30 min left");

    // The Downloads tab lists them, with sizes and progress, and moves with the service.
    plugin.event(Event::Action { key: '5', row: None });
    let downloads = wait_shown(&test, "the downloads", |s| matches!(&s.body, Body::List(l) if l.id == "downloads"));
    assert_eq!(list_of(&downloads).unwrap().columns.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["Book", "Author", "Size", "State"]);
    assert_eq!(rows_of(&downloads).iter().map(|r| (r.id.as_str(), r.cells[0].as_str(), r.cells[2].as_str(), r.cells[3].as_str())).collect::<Vec<_>>(), [
        ("li-00000", "Book 0", "0 MB", "downloaded"),
        (A, "Book 1", "0 MB", "downloaded"),
        ("li-00002", "Book 2", "0 MB", "stopped 33%")
    ]);
    let before = kit::shown(&test.calls()).len();
    store.lock().unwrap().set("li-00002", DownloadState::Active, 2000, 3000);
    download(&mut plugin, DownloadEvent::Progress { job: "li-00002".into(), done: 2000, total: 3000, waiting: false });
    let downloads = wait_shown(&test, "the progress", |s| matches!(&s.body, Body::List(l) if l.id == "downloads") && rows_of(s)[2].cells[3] == "66%");
    assert!(kit::shown(&test.calls()).len() > before);
    assert_eq!(downloads.actions.iter().map(|a| (a.key, a.on_row)).collect::<Vec<_>>(), [('D', true), ('x', true), ('X', false)]);
    // D on a row stops it, with no book page open.
    plugin.event(Event::Action { key: 'D', row: Some("li-00002".into()) });
    wait_call(&test, "the stop", |c| matches!(c, HostCall::StopDownload { job } if job == "li-00002"));
}

/// `D` never removes: on a book that is all here it does nothing, and `x` asks first.
#[test]
fn d_on_a_whole_book_does_nothing_and_x_asks_before_removing() {
    let abs = FakeAbs::start();
    let (test, mut plugin, _place, store) = ready_with(&abs, |store| store.set(A, DownloadState::Whole, 3000, 3000));
    open_page(&test, &mut plugin, A);
    key(&mut plugin, 'D');
    std::thread::sleep(Duration::from_millis(150));
    let removals = |test: &TestHost| test.calls().iter().filter(|c| matches!(c, HostCall::RemoveDownload { .. })).count();
    assert!(test.calls().iter().all(|c| !matches!(c, HostCall::Ask { .. })), "D asks nothing");
    assert_eq!(removals(&test), 0);
    assert!(downloads_asked(&test).is_empty(), "and starts nothing");
    key(&mut plugin, 'x');
    wait_call(&test, "the question", |c| matches!(c, HostCall::Ask { id, .. } if id == "remove"));
    assert_eq!(removals(&test), 0, "asked first");
    plugin.event(Event::Answer { id: "remove".into(), yes: true });
    wait_call(&test, "the removal", |c| matches!(c, HostCall::RemoveDownload { job } if job == A));
    assert_eq!(store.lock().unwrap().state(A), None);
}

#[test]
fn a_download_refused_as_not_signed_in_renews_once_then_asks_to_sign_in() {
    let abs = FakeAbs::start();
    let (test, mut plugin, _place, _store) = ready(&abs);
    open_page(&test, &mut plugin, A);
    key(&mut plugin, 'D');
    wait_call(&test, "the download", |c| matches!(c, HostCall::Download(_)));
    let token = |job: &prestissimo_plugin::DownloadJob| job.files[0].headers[0].1.clone();
    let first = token(&downloads_asked(&test)[0]);
    let refreshes = abs.refresh_calls();
    // The sign-in ran out partway: renewed, and the job started again with the new one.
    download(&mut plugin, DownloadEvent::Failed { job: A.into(), message: "The server answered 401: not signed in.".into() });
    assert!(test.wait_until(WAIT, |calls| calls.iter().filter(|c| matches!(c, HostCall::Download(_))).count() == 2), "{:#?}", test.calls());
    let second = token(&downloads_asked(&test)[1]);
    assert_ne!(first, second, "a renewed token");
    assert_eq!(abs.refresh_calls(), refreshes + 1);
    // Refused again: no endless retries, the sign-in form instead.
    download(&mut plugin, DownloadEvent::Failed { job: A.into(), message: "The server answered 401: not signed in.".into() });
    wait_shown(&test, "the sign-in form", |s| matches!(&s.body, Body::Form(f) if f.message.as_deref() == Some("Sign in again.")));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(downloads_asked(&test).len(), 2, "started again once");

    // Refused again after the service said where it started again, with no bytes since: the
    // sign-in form too.
    let abs = FakeAbs::start();
    let (test, mut plugin, _place, _store) = ready(&abs);
    open_page(&test, &mut plugin, A);
    key(&mut plugin, 'D');
    wait_call(&test, "the download", |c| matches!(c, HostCall::Download(_)));
    download(&mut plugin, DownloadEvent::Failed { job: A.into(), message: "The server answered 401: not signed in.".into() });
    assert!(test.wait_until(WAIT, |calls| calls.iter().filter(|c| matches!(c, HostCall::Download(_))).count() == 2), "{:#?}", test.calls());
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 1000, total: 3000, waiting: false });
    download(&mut plugin, DownloadEvent::Failed { job: A.into(), message: "The server answered 401: not signed in.".into() });
    wait_shown(&test, "the sign-in form", |s| matches!(&s.body, Body::Form(f) if f.message.as_deref() == Some("Sign in again.")));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(downloads_asked(&test).len(), 2, "started again once");

    // Another failure says why.
    let abs = FakeAbs::start();
    let (test, mut plugin, _place, _store) = ready(&abs);
    open_page(&test, &mut plugin, A);
    key(&mut plugin, 'D');
    wait_call(&test, "the download", |c| matches!(c, HostCall::Download(_)));
    download(&mut plugin, DownloadEvent::Failed { job: A.into(), message: "The server did not have the file.".into() });
    wait_call(&test, "the notice", |c| matches!(c, HostCall::Notice { text } if text == "Could not start downloading Book 1: the server did not have the file."));
    assert_eq!(downloads_asked(&test).len(), 1);
}

/// A download that failed says so in plain words, one sentence of at most 80 columns: one that
/// never began says it could not start, one that was under way says it stopped. The Downloads row
/// keeps "failed: ..." until it starts again, and Enter on it tries again.
#[test]
fn a_failed_download_says_why_in_one_plain_sentence_and_its_row_says_failed_until_enter_tries_again() {
    let abs = FakeAbs::start();
    let (test, mut plugin, _place, store) = ready(&abs);
    open_page(&test, &mut plugin, A);
    key(&mut plugin, 'D');
    wait_call(&test, "the download", |c| matches!(c, HostCall::Download(_)));
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 0, total: 3000, waiting: false });
    store.lock().unwrap().set(A, DownloadState::Partial, 0, 3000);
    download(&mut plugin, DownloadEvent::Failed { job: A.into(), message: "The server did not have the file.".into() });
    wait_call(&test, "the notice", |c| matches!(c, HostCall::Notice { text } if text == "Could not start downloading Book 1: the server did not have the file."));

    // The Downloads tab keeps the state, and Enter on the row starts the download again.
    plugin.event(Event::Action { key: '5', row: None });
    let tab = wait_shown(&test, "the downloads", |s| matches!(&s.body, Body::List(l) if l.id == "downloads"));
    let state = |s: &prestissimo_plugin::Screen| rows_of(s).iter().find(|r| r.id == A).map(|r| r.cells[3].clone());
    assert_eq!(state(&tab).as_deref(), Some("failed: no file on the server"));
    plugin.event(Event::Row { list: "downloads".into(), row: A.into() });
    assert!(test.wait_until(WAIT, |calls| calls.iter().filter(|c| matches!(c, HostCall::Download(_))).count() == 2), "Enter tried it again");
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 1000, total: 3000, waiting: false });
    wait_shown(&test, "no longer failed", |s| matches!(&s.body, Body::List(l) if l.id == "downloads") && state(s).is_some_and(|t| !t.starts_with("failed")));

    // Under way, then stopped by the server: "stopped", and long titles are cut to fit.
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 2000, total: 3000, waiting: false });
    store.lock().unwrap().set(A, DownloadState::Partial, 2000, 3000);
    download(&mut plugin, DownloadEvent::Failed { job: A.into(), message: "The download stalled: nothing arrived for 90 seconds. Start it again to carry on.".into() });
    wait_call(&test, "the notice", |c| matches!(c, HostCall::Notice { text } if text == "The download of Book 1 stopped: nothing came from the server for a while."));
    for text in notices(&test) {
        assert!(text.chars().count() <= 80 && text.ends_with('.') && text.starts_with(char::is_uppercase), "{text}");
    }
}

/// A long download: the first token runs out partway and is renewed, bytes come with the renewed
/// one, and an hour on that one runs out in turn. It is renewed again, and the sign-in kept.
#[test]
fn a_renewed_token_that_worked_is_renewed_again_when_it_runs_out_in_turn() {
    let abs = FakeAbs::start();
    let (test, mut plugin, _place, _store) = ready(&abs);
    open_page(&test, &mut plugin, A);
    key(&mut plugin, 'D');
    wait_call(&test, "the download", |c| matches!(c, HostCall::Download(_)));
    let refused = || DownloadEvent::Failed { job: A.into(), message: "The server answered 401: not signed in.".into() };
    let started = |n: usize| test.wait_until(WAIT, |calls| calls.iter().filter(|c| matches!(c, HostCall::Download(_))).count() == n);
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 0, total: 3000, waiting: false });
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 1000, total: 3000, waiting: false });
    download(&mut plugin, refused());
    assert!(started(2), "{:#?}", test.calls());
    // Where it starts again (said before the server is asked), then bytes with the renewed token.
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 1000, total: 3000, waiting: false });
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 2000, total: 3000, waiting: false });
    download(&mut plugin, refused());
    assert!(started(3), "renewed again: {:#?}", test.calls());
    let tokens: Vec<String> = downloads_asked(&test).iter().map(|j| j.files[0].headers[0].1.clone()).collect();
    assert!(tokens[0] != tokens[1] && tokens[1] != tokens[2], "a new token each time");
    assert!(!kit::shown(&test.calls()).iter().any(is_sign_in), "the sign-in is kept");
    assert!(abs.with(|s| s.access.contains(tokens[2].strip_prefix("Bearer ").unwrap())), "a token the server knows");

    // The third refused before any bytes came with it: no endless retries, the sign-in instead.
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 2000, total: 3000, waiting: false });
    download(&mut plugin, refused());
    wait_shown(&test, "the sign-in form", |s| matches!(&s.body, Body::Form(f) if f.message.as_deref() == Some("Sign in again.")));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(downloads_asked(&test).len(), 3);
}

/// A job started again with a renewed token can wait in the service's queue behind another book
/// until that token runs out. Refused then, before any bytes came, it is not a refused sign-in:
/// it is renewed again. Refused again at once with the fresh token, it is.
#[test]
fn a_renewed_download_that_waited_in_the_queue_until_its_token_ran_out_is_renewed_again() {
    let abs = FakeAbs::start();
    with_books_to_play(&abs);
    let test = signed_in(&abs);
    let (_place, _store) = answer_as_services(&test);
    let waited = Duration::from_millis(1_000);
    let mut plugin = plugin_with(&test, Config { renew_again_after: waited, ..config() });
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    open_page(&test, &mut plugin, A);
    key(&mut plugin, 'D');
    wait_call(&test, "the download", |c| matches!(c, HostCall::Download(_)));
    let refused = || DownloadEvent::Failed { job: A.into(), message: "The server answered 401: not signed in.".into() };
    let started = |n: usize| test.wait_until(WAIT, |calls| calls.iter().filter(|c| matches!(c, HostCall::Download(_))).count() == n);
    download(&mut plugin, refused());
    assert!(started(2), "{:#?}", test.calls());

    // The renewed job waits behind another book's download for longer than its token lasts, then
    // starts (said before the server is asked) and is refused with no bytes.
    std::thread::sleep(waited + Duration::from_millis(200));
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 0, total: 3000, waiting: false });
    download(&mut plugin, refused());
    assert!(started(3), "renewed again: {:#?}", test.calls());
    let tokens: Vec<String> = downloads_asked(&test).iter().map(|j| j.files[0].headers[0].1.clone()).collect();
    assert!(tokens[1] != tokens[2], "a new token");
    assert!(abs.with(|s| s.access.contains(tokens[2].strip_prefix("Bearer ").unwrap())), "a token the server knows");
    assert!(!kit::shown(&test.calls()).iter().any(is_sign_in), "the sign-in is kept");

    // Refused at once with that fresh token: the sign-in form, and no more tries.
    download(&mut plugin, DownloadEvent::Progress { job: A.into(), done: 0, total: 3000, waiting: false });
    download(&mut plugin, refused());
    wait_shown(&test, "the sign-in form", |s| matches!(&s.body, Body::Form(f) if f.message.as_deref() == Some("Sign in again.")));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(downloads_asked(&test).len(), 3);
}

/// A book downloaded whole: its files on this PC, and their lengths kept. (The store is let go
/// before the setting is kept: the test host answers through it.)
fn downloaded(store: &Mutex<Store>, test: &TestHost, lengths: (f64, f64)) -> (PathBuf, PathBuf) {
    let (one, two) = (PathBuf::from(r"C:\Books\li-00001\111.mp3"), PathBuf::from(r"C:\Books\li-00001\222.mp3"));
    {
        let mut store = store.lock().unwrap();
        store.set(A, DownloadState::Whole, 3000, 3000);
        store.files.insert((A.into(), "111".into()), one.clone());
        store.files.insert((A.into(), "222".into()), two.clone());
    }
    test.host().set_setting("lengths", json!({ A: { "111": lengths.0, "222": lengths.1 } }));
    (one, two)
}

fn ready_downloaded(abs: &FakeAbs, lengths: (f64, f64)) -> (Ready, (PathBuf, PathBuf)) {
    with_books_to_play(abs);
    let test = signed_in(abs);
    let (place, store) = answer_as_services(&test);
    let paths = downloaded(&store, &test, lengths);
    let mut plugin = plugin_with(&test, config());
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    ((test, plugin, place, store), paths)
}

fn press_play(test: &TestHost, plugin: &mut audiobooks::Audiobooks) -> PlayRequest {
    plugin.event(Event::Action { key: 'P', row: Some(A.into()) });
    wait_call(test, "the play", |c| matches!(c, HostCall::Play(_)));
    plays(test).pop().unwrap()
}

#[test]
fn a_downloaded_book_plays_from_this_pc_and_the_server_still_holds_the_session() {
    let abs = FakeAbs::start();
    let ((test, mut plugin, place, _store), (one, two)) = ready_downloaded(&abs, (1500.25, 1500.25));
    let request = press_play(&test, &mut plugin);
    let sources: Vec<(&str, f64, f64)> = request.tracks.iter().map(|t| (t.source.as_str(), t.start, t.length)).collect();
    assert_eq!(sources, [(one.to_str().unwrap(), 0.0, 1500.25), (two.to_str().unwrap(), 1500.25, 1500.25)]);
    assert_eq!(request.at, 1800.0, "from the server's place");
    // The listening session is the server's as for any book.
    assert!(abs.with(|s| s.sessions.contains("ses-1")));
    plugin.event(Event::Player(PlayerEvent::Playing { at: 1800.0 }));
    *place.lock().unwrap() = Some(1810.0);
    plugin.event(Event::Player(PlayerEvent::Paused { at: 1810.0 }));
    eventually("the place on the server", || reported(&abs, "ses-1") == [1810.0]);
}

#[test]
fn a_file_replaced_on_the_server_since_streams() {
    let abs = FakeAbs::start();
    let ((test, mut plugin, _place, _store), (one, _two)) = ready_downloaded(&abs, (1500.25, 1400.0));
    let request = press_play(&test, &mut plugin);
    assert_eq!(request.tracks[0].source, one.to_str().unwrap(), "the same length: from this PC");
    assert_eq!(request.tracks[1].source, format!("{}/public/session/ses-1/track/2", abs.url()), "another length: it streams");
}

#[test]
fn removing_the_download_of_the_book_playing_from_it_stops_it_first_and_one_that_streams_plays_on() {
    // Playing from this PC: it stops first (its place reported), then the files go.
    let abs = FakeAbs::start();
    let ((test, mut plugin, place, store), _) = ready_downloaded(&abs, (1500.25, 1500.25));
    press_play(&test, &mut plugin);
    plugin.event(Event::Player(PlayerEvent::Playing { at: 1800.0 }));
    *place.lock().unwrap() = Some(1850.0);
    open_page(&test, &mut plugin, A);
    key(&mut plugin, 'x');
    wait_call(&test, "the question", |c| matches!(c, HostCall::Ask { id, question } if id == "remove" && question == "Remove this book's download from this PC?"));
    plugin.event(Event::Answer { id: "remove".into(), yes: true });
    wait_call(&test, "the removal", |c| matches!(c, HostCall::RemoveDownload { job } if job == A));
    let calls = test.calls();
    let stop = calls.iter().position(|c| matches!(c, HostCall::Player(PlayerCommand::Stop))).expect("stopped");
    let remove = calls.iter().position(|c| matches!(c, HostCall::RemoveDownload { .. })).unwrap();
    assert!(stop < remove, "stopped before its files went");
    eventually("its place written", || reported(&abs, "ses-1") == [1850.0]);
    assert!(store.lock().unwrap().jobs.is_empty());
    wait_shown(&test, "nothing here", |s| action_line(s).contains("↓ Download (D)"));

    // Streaming, with a part downloaded: it plays on.
    let abs = FakeAbs::start();
    let (test, mut plugin, place, store) = ready_with(&abs, |store| store.set(A, DownloadState::Partial, 1000, 3000));
    press_play(&test, &mut plugin);
    plugin.event(Event::Player(PlayerEvent::Playing { at: 1800.0 }));
    *place.lock().unwrap() = Some(1850.0);
    open_page(&test, &mut plugin, A);
    key(&mut plugin, 'x');
    wait_call(&test, "the question", |c| matches!(c, HostCall::Ask { id, .. } if id == "remove"));
    plugin.event(Event::Answer { id: "remove".into(), yes: true });
    wait_call(&test, "the removal", |c| matches!(c, HostCall::RemoveDownload { job } if job == A));
    assert!(!commands(&test).contains(&PlayerCommand::Stop), "{:?}", commands(&test));
    assert!(abs.with(|s| s.sessions.contains("ses-1")) && abs.requests_to("/api/session/ses-1/close").is_empty(), "it plays on");
    // The call is logged before the service's list changes.
    eventually("the download removed", || store.lock().unwrap().jobs.is_empty());
    // A no removes nothing.
    store.lock().unwrap().set(A, DownloadState::Partial, 1000, 3000);
    download(&mut plugin, DownloadEvent::Stopped { job: A.into() });
    key(&mut plugin, 'x');
    plugin.event(Event::Answer { id: "remove".into(), yes: false });
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(test.calls().iter().filter(|c| matches!(c, HostCall::RemoveDownload { .. })).count(), 1);
}

#[test]
fn no_token_reaches_a_log_a_screen_or_a_debug_form() {
    let abs = FakeAbs::start();
    with_books_to_play(&abs);
    let test = TestHost::new();
    let (place, _store) = answer_as_services(&test);
    let mut plugin = plugin_with(&test, config());
    plugin.event(Event::ModeOpened);
    wait_shown(&test, "the sign-in form", is_sign_in);
    let values = [("server", abs.url()), ("username", USER), ("password", PASSWORD)].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    plugin.event(Event::Form { form: "sign-in".into(), values });
    open_library(&test, &mut plugin);
    plugin.event(Event::Action { key: 'P', row: Some(A.into()) });
    wait_call(&test, "the play", |c| matches!(c, HostCall::Play(_)));
    plugin.event(Event::Player(PlayerEvent::Playing { at: 1800.0 }));
    *place.lock().unwrap() = Some(1810.0);
    plugin.event(Event::Player(PlayerEvent::Position { at: 1810.0 }));
    open_page(&test, &mut plugin, A);
    key(&mut plugin, 'D');
    wait_call(&test, "the download", |c| matches!(c, HostCall::Download(_)));
    download(&mut plugin, DownloadEvent::Failed { job: A.into(), message: "The server answered 401: not signed in.".into() });
    assert!(test.wait_until(WAIT, |calls| calls.iter().filter(|c| matches!(c, HostCall::Download(_))).count() == 2));

    let mut secrets: Vec<String> = abs.with(|s| s.access.iter().chain(&s.refresh).cloned().collect());
    secrets.push(PASSWORD.into());
    secrets.push("/public/session/".into());
    secrets.push("/file/111".into());
    for call in test.calls() {
        let shown = match &call {
            HostCall::Show(_) | HostCall::Log { .. } | HostCall::Notice { .. } | HostCall::Ask { .. } => prestissimo_plugin::serde_json::to_string(&call).unwrap(),
            _ => String::new(),
        };
        let debug = format!("{call:?}");
        for secret in &secrets {
            assert!(!shown.contains(secret.as_str()), "{secret} in {shown}");
            assert!(!debug.contains(secret.as_str()), "{secret} in {debug}");
        }
    }
}

/// The largest plausible book: a CD rip of 500 files, downloaded. Resolving its tracks (500
/// `local_file` calls through the boundary) and asking the player service to play it, within
/// 50 ms.
#[test]
fn a_downloaded_book_of_500_files_resolves_its_tracks_within_budget() {
    let tracks: Vec<AudioTrack> = (1..=500)
        .map(|i| AudioTrack { index: i, start_offset: (i - 1) as f64 * 60.0, duration: 60.0, title: format!("{i}.mp3"), content_url: format!("/api/items/li-1/file/{}", 1000 + i), mime_type: None, codec: None })
        .collect();
    let session = PlaybackSession { id: "ses".into(), item_id: "li-1".into(), current_time: 0.0, duration: 30_000.0, display_title: "A Long Rip".into(), display_author: "Someone".into(), play_method: 0, audio_tracks: tracks, chapters: Vec::new() };
    let test = TestHost::new();
    let (_place, store) = answer_as_services(&test);
    {
        let mut store = store.lock().unwrap();
        store.set("li-1", DownloadState::Whole, 1, 1);
        for i in 1..=500u32 {
            store.files.insert(("li-1".into(), format!("{}", 1000 + i)), PathBuf::from(format!(r"C:\Books\li-1\{}.mp3", 1000 + i)));
        }
    }
    let host = test.host();
    let _budget = budget_lock();
    let mut worst = Duration::ZERO;
    for _ in 0..5 {
        let started = Instant::now();
        let (tracks, local) = downloads::tracks(&session, |ino| host.local_file("li-1", ino).map(|path| (path, 60.0)), |index| format!("https://abs.example/public/session/ses/track/{index}"));
        assert!(local && tracks.len() == 500 && tracks.iter().all(|t| t.source.starts_with(r"C:\Books")));
        host.play(PlayRequest { tracks, title: session.display_title.clone(), ..PlayRequest::default() }).unwrap();
        worst = worst.max(started.elapsed());
    }
    println!("a downloaded book of 500 files: its tracks resolved and asked to play in {worst:?} at worst (budget 50 ms)");
    assert!(worst < Duration::from_millis(50), "{worst:?}");
}
