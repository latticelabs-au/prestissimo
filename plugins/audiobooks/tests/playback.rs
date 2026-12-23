//! Books played through Prestissimo's player service, by the place rules of the Audiobooks that
//! was compiled into Prestissimo: a playing session always reports; a paused one writes only when
//! the server's place is ours; a newer place set elsewhere wins.
//!
//! The test host answers the player service's calls as a player would (kit::answer_as_player),
//! and each test sends the player's events itself. The fake Audiobookshelf opens a session of its
//! own for each play, starting at the user's place, and moves that place with each report.

mod kit;
mod support;

use audiobooks::Config;
use kit::*;
use prestissimo_plugin::serde_json::json;
use prestissimo_plugin::testkit::TestHost;
use prestissimo_plugin::{Event, HostCall, PlaybackState, PlayerCommand, PlayerEvent, Playing, Plugin};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::*;

const A: &str = "li-00001";
const B: &str = "li-00002";

fn config(report_every: Duration, recheck_after: Duration) -> Config {
    Config { report_every, recheck_after, ..Config::standard() }
}

/// A plugin signed in to a fake with books to play, its mode open on the library, and the place
/// of what the player service plays.
fn ready(abs: &FakeAbs, config: Config) -> (TestHost, audiobooks::Audiobooks, Arc<Mutex<Option<f64>>>) {
    with_books_to_play(abs);
    let test = signed_in(abs);
    let place = answer_as_player(&test);
    let mut plugin = plugin_with(&test, config);
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    (test, plugin, place)
}

/// `P` on a book in the library, and the play it asked for.
fn press_play(test: &TestHost, plugin: &mut audiobooks::Audiobooks, book: &str) -> prestissimo_plugin::PlayRequest {
    let before = plays(test).len();
    plugin.event(Event::Action { key: 'P', row: Some(book.into()) });
    assert!(test.wait_until(WAIT, |calls| calls.iter().filter(|c| matches!(c, HostCall::Play(_))).count() > before), "never played: {:#?}", test.calls());
    plays(test).pop().unwrap()
}

fn player(plugin: &mut audiobooks::Audiobooks, event: PlayerEvent) {
    plugin.event(Event::Player(event));
}

fn set(place: &Mutex<Option<f64>>, at: f64) {
    *place.lock().unwrap() = Some(at);
}

/// Waits until the fake has seen `n` requests to `path`.
fn requests(abs: &FakeAbs, path: &str, n: usize) {
    eventually(&format!("{n} requests to {path}"), || abs.requests_to(path).len() >= n);
}

/// Waits until a pause's report reached the fake and the plugin read back the server's time for
/// it, so a place moved "from the phone" after this is newer. (The fake records each request
/// before it answers it.)
fn pause_reported(abs: &FakeAbs, at: f64) {
    eventually("the pause's place on the server", || abs.with(|s| s.place_of(A)).map(|p| p.0) == Some(at));
    eventually("the server's time read back", || abs.requests_to(&format!("/api/me/progress/{A}")).len() >= 2);
}

/// What the event thread may wait for: Quit, measured.
fn quit(plugin: &mut audiobooks::Audiobooks) -> Duration {
    let started = Instant::now();
    plugin.event(Event::Quit);
    started.elapsed()
}

#[test]
fn playing_sends_the_books_tracks_chapters_skips_speed_and_place() {
    let abs = FakeAbs::start();
    with_books_to_play(&abs);
    let test = signed_in(&abs);
    test.host().set_setting("speed", prestissimo_plugin::serde_json::json!(1.5));
    answer_as_player(&test);
    let mut plugin = plugin_with(&test, config(Duration::from_secs(15), Duration::from_secs(60)));
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    let request = press_play(&test, &mut plugin, A);
    let base = abs.url();
    let sources: Vec<(String, f64, f64)> = request.tracks.iter().map(|t| (t.source.clone(), t.start, t.length)).collect();
    assert_eq!(sources, [(format!("{base}/public/session/ses-1/track/1"), 0.0, 1500.25), (format!("{base}/public/session/ses-1/track/2"), 1500.25, 1500.25)]);
    assert_eq!(request.at, 1800.0, "from the server's place");
    assert_eq!(request.speed, 1.5);
    assert_eq!((request.back_secs, request.forward_secs), (15.0, 30.0));
    assert_eq!(request.chapters.iter().map(|c| (c.title.as_str(), c.start, c.end)).collect::<Vec<_>>(), [("One", 0.0, 1500.25), ("Two", 1500.25, 3000.5)]);
    assert_eq!((request.title.as_str(), request.author.as_str()), ("The Lost Way", "Anne Smith"));
    assert!(!format!("{request:?}").contains("ses-1"), "the Debug form shows no session address");
    // The library marks the book playing.
    let library = wait_shown(&test, "the book marked", |s| list_of(s).is_some_and(|l| l.sections.iter().flat_map(|s| &s.rows).any(|r| r.id == A && r.mark.as_deref() == Some("▶"))));
    assert!(is_library(&library));
    assert!(test.calls().iter().all(|c| !matches!(c, HostCall::ReportPlaying(_))), "the plugin never reports its own audio");
}

#[test]
fn a_playing_book_reports_each_report_interval_from_position_events() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_millis(200), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    let started = Instant::now();
    let mut at = 1800.0;
    while started.elapsed() < Duration::from_millis(1_100) {
        std::thread::sleep(Duration::from_millis(50));
        at += 0.05;
        set(&place, at);
        player(&mut plugin, PlayerEvent::Position { at });
    }
    // The reports go out on the plugin's lane: the last ones land a moment after the events.
    std::thread::sleep(Duration::from_millis(400));
    let syncs = reported(&abs, "ses-1");
    println!("{} reports in 1.1 s of position events every 50 ms, one due each 200 ms", syncs.len());
    assert!((4..=6).contains(&syncs.len()), "{syncs:?}");
    assert!(syncs.windows(2).all(|w| w[0] < w[1]), "each from the player's place: {syncs:?}");
    // No position events, no reports: nothing runs on a timer.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(reported(&abs, "ses-1").len(), syncs.len());
}

#[test]
fn a_pause_from_anywhere_reports_the_place_and_keeps_the_session() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 1830.0);
    // Paused by a media key, Space or an AI client: the plugin only hears it.
    player(&mut plugin, PlayerEvent::Paused { at: 1830.0 });
    requests(&abs, "/api/session/ses-1/sync", 1);
    assert_eq!(reported(&abs, "ses-1"), [1830.0]);
    assert_eq!(abs.with(|s| s.place_of(A)).map(|p| p.0), Some(1830.0));
    std::thread::sleep(Duration::from_millis(100));
    assert!(abs.requests_to("/api/session/ses-1/close").is_empty() && abs.with(|s| s.sessions.contains("ses-1")), "the session stays open");
}

#[test]
fn p_on_a_book_paused_within_the_finish_margin_starts_it_again() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    // The book is 3000.5 s long: 5 s before its end, its page says "Finished.".
    set(&place, 2995.0);
    player(&mut plugin, PlayerEvent::Paused { at: 2995.0 });
    let again = press_play(&test, &mut plugin, A);
    assert_eq!(again.at, 0.0, "from the start, not the last 5 seconds");
}

#[test]
fn quitting_while_playing_always_writes_the_place() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 1850.0);
    // Even over a place moved on elsewhere: what plays here is newer still.
    abs.move_place_from_phone(A, 2400.0);
    let took = quit(&mut plugin);
    assert!(took < Duration::from_millis(1_800), "{took:?}");
    assert_eq!(commands(&test).last(), Some(&PlayerCommand::Pause), "paused at once by the event thread");
    requests(&abs, "/api/session/ses-1/close", 1);
    assert_eq!(reported(&abs, "ses-1"), [1850.0]);
    assert_eq!(abs.with(|s| s.place_of(A)).map(|p| p.0), Some(1850.0));
    assert_eq!(value_of(&test, "play_on"), Some(prestissimo_plugin::serde_json::json!(A)), "kept to play on after a hand-over");
}

/// A paused book that moved since its last report (a skip while paused) and quits.
fn quit_paused(phone: bool) -> (FakeAbs, TestHost) {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 1830.0);
    player(&mut plugin, PlayerEvent::Paused { at: 1830.0 });
    pause_reported(&abs, 1830.0);
    // Left while paused: the place moves back, and no event says so.
    set(&place, 1800.0);
    if phone {
        abs.move_place_from_phone(A, 2400.0);
    }
    let took = quit(&mut plugin);
    assert!(took < Duration::from_millis(1_800), "{took:?}");
    requests(&abs, "/api/session/ses-1/close", 1);
    assert!(value_of(&test, "play_on").filter(|v| !v.is_null()).is_none(), "a paused book does not play on");
    (abs, test)
}

#[test]
fn quitting_while_paused_writes_only_when_the_servers_place_is_ours() {
    // The server holds our own report: the place moved here is written.
    let (abs, _test) = quit_paused(false);
    assert_eq!(reported(&abs, "ses-1"), [1830.0, 1800.0]);
    assert_eq!(abs.with(|s| s.place_of(A)).map(|p| p.0), Some(1800.0));
    // Moved on by the phone meanwhile: the session closes without a report, and the phone's
    // place stays.
    let (abs, _test) = quit_paused(true);
    assert_eq!(reported(&abs, "ses-1"), [1830.0], "closed without a place");
    assert_eq!(abs.with(|s| s.place_of(A)).map(|p| p.0), Some(2400.0));
}

#[test]
fn a_book_stopped_by_another_plugin_closes_by_the_same_rules() {
    // Playing: its place is written.
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    abs.move_place_from_phone(A, 2400.0);
    *place.lock().unwrap() = None;
    player(&mut plugin, PlayerEvent::Stopped { at: 1850.0 });
    requests(&abs, "/api/session/ses-1/close", 1);
    assert_eq!(reported(&abs, "ses-1"), [1850.0]);
    assert!(!commands(&test).contains(&PlayerCommand::Stop), "the service stopped it already");
    wait_shown(&test, "the mark gone", |s| is_library(s) && list_of(s).unwrap().sections.iter().flat_map(|s| &s.rows).all(|r| r.mark.is_none()));

    // Paused, moved here since its report, and moved on by the phone: no report.
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 1830.0);
    player(&mut plugin, PlayerEvent::Paused { at: 1830.0 });
    pause_reported(&abs, 1830.0);
    abs.move_place_from_phone(A, 2400.0);
    *place.lock().unwrap() = None;
    player(&mut plugin, PlayerEvent::Stopped { at: 1800.0 });
    requests(&abs, "/api/session/ses-1/close", 1);
    assert_eq!(reported(&abs, "ses-1"), [1830.0]);
    assert_eq!(abs.with(|s| s.place_of(A)).map(|p| p.0), Some(2400.0));
    drop(test);
}

#[test]
fn a_resume_after_a_long_pause_moves_to_a_newer_place_elsewhere_before_any_report() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::ZERO, Duration::from_millis(100)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 1830.0);
    player(&mut plugin, PlayerEvent::Paused { at: 1830.0 });
    pause_reported(&abs, 1830.0);
    abs.move_place_from_phone(A, 2400.0);
    std::thread::sleep(Duration::from_millis(150));
    // Space resumes it: the service plays from where it paused, and its events say so.
    player(&mut plugin, PlayerEvent::Playing { at: 1830.0 });
    for i in 1..=5 {
        player(&mut plugin, PlayerEvent::Position { at: 1830.0 + i as f64 * 0.2 });
    }
    wait_call(&test, "the seek to the phone's place", |c| matches!(c, HostCall::Player(PlayerCommand::Seek(to)) if *to == 2400.0));
    let stale = |abs: &FakeAbs| reported(abs, "ses-1")[1..].iter().any(|&p| p < 2400.0);
    assert!(!stale(&abs), "nothing reported before the place was read: {:?}", reported(&abs, "ses-1"));
    set(&place, 2400.5);
    player(&mut plugin, PlayerEvent::Position { at: 2400.5 });
    eventually("a report from the phone's place", || reported(&abs, "ses-1").contains(&2400.5));
    assert!(!stale(&abs), "{:?}", reported(&abs, "ses-1"));
    assert!(abs.with(|s| s.place_of(A)).is_some_and(|p| p.0 >= 2400.0));
}

#[test]
fn events_of_a_stopped_book_never_reach_the_next_one() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::ZERO, Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 1900.0);
    let next = press_play(&test, &mut plugin, B);
    assert!(next.tracks[0].source.contains("/ses-2/"), "{next:?}");
    assert!(commands(&test).contains(&PlayerCommand::Stop), "the plugin stopped its own book first");
    requests(&abs, "/api/session/ses-1/close", 1);
    // The stopped book's last events arrive after the next one's play.
    player(&mut plugin, PlayerEvent::Position { at: 1900.0 });
    player(&mut plugin, PlayerEvent::Stopped { at: 1900.0 });
    // Then the next book's own.
    set(&place, 1800.0);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 1801.0);
    player(&mut plugin, PlayerEvent::Position { at: 1801.0 });
    requests(&abs, "/api/session/ses-2/sync", 1);
    assert!(reported(&abs, "ses-2").iter().all(|&p| p < 1850.0), "{:?}", reported(&abs, "ses-2"));
    assert!(abs.with(|s| s.sessions.contains("ses-2")), "the next book stays open");
    assert!(abs.requests_to("/api/session/ses-2/close").is_empty());
}

/// Four position events a second from `from`, playing on for `n` events, as the player sends
/// them. Returns the last place.
fn play_on(plugin: &mut audiobooks::Audiobooks, place: &Mutex<Option<f64>>, from: f64, n: usize) -> f64 {
    let mut at = from;
    for _ in 0..n {
        std::thread::sleep(Duration::from_millis(250));
        at += 0.25;
        set(place, at);
        player(plugin, PlayerEvent::Position { at });
    }
    at
}

#[test]
fn a_skip_while_playing_is_reported_at_once() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    // Playing on: nothing is due inside the report interval.
    let at = play_on(&mut plugin, &place, 1800.0, 4);
    std::thread::sleep(Duration::from_millis(100));
    assert!(reported(&abs, "ses-1").is_empty(), "{:?}", reported(&abs, "ses-1"));
    // Right, by the player's key: the service moves on 30 s, and its next position says so.
    let skipped = at + 30.0;
    set(&place, skipped);
    player(&mut plugin, PlayerEvent::Position { at: skipped });
    requests(&abs, "/api/session/ses-1/sync", 1);
    assert_eq!(reported(&abs, "ses-1"), [skipped]);
    // p, back to the chapter's start, by a media key or an AI client as well.
    set(&place, 1500.25);
    player(&mut plugin, PlayerEvent::Position { at: 1500.25 });
    requests(&abs, "/api/session/ses-1/sync", 2);
    assert_eq!(reported(&abs, "ses-1"), [skipped, 1500.25]);
    assert_eq!(abs.with(|s| s.place_of(A)).map(|p| p.0), Some(1500.25));
    // Playing on from there: nothing more inside the interval.
    play_on(&mut plugin, &place, 1500.25, 4);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(reported(&abs, "ses-1").len(), 2, "{:?}", reported(&abs, "ses-1"));
}

#[test]
fn a_skip_while_paused_is_reported_as_the_book_plays_on() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 1830.0);
    player(&mut plugin, PlayerEvent::Paused { at: 1830.0 });
    pause_reported(&abs, 1830.0);
    // Left while paused: the paused rules hold, so nothing is written yet.
    set(&place, 1815.0);
    player(&mut plugin, PlayerEvent::Position { at: 1815.0 });
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(reported(&abs, "ses-1"), [1830.0]);
    // Space: it plays on from there, written at once.
    player(&mut plugin, PlayerEvent::Playing { at: 1815.0 });
    requests(&abs, "/api/session/ses-1/sync", 2);
    assert_eq!(reported(&abs, "ses-1"), [1830.0, 1815.0]);

    // P on the book paused after a skip: the same.
    set(&place, 1820.0);
    player(&mut plugin, PlayerEvent::Paused { at: 1820.0 });
    requests(&abs, "/api/session/ses-1/sync", 3);
    set(&place, 1900.0);
    player(&mut plugin, PlayerEvent::Position { at: 1900.0 });
    plugin.event(Event::Action { key: 'P', row: Some(A.into()) });
    requests(&abs, "/api/session/ses-1/sync", 4);
    assert_eq!(reported(&abs, "ses-1"), [1830.0, 1815.0, 1820.0, 1900.0]);
    // Paused and played on where it was: no report but the pause's.
    player(&mut plugin, PlayerEvent::Playing { at: 1900.0 });
    set(&place, 1910.0);
    player(&mut plugin, PlayerEvent::Paused { at: 1910.0 });
    requests(&abs, "/api/session/ses-1/sync", 5);
    player(&mut plugin, PlayerEvent::Playing { at: 1910.0 });
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(reported(&abs, "ses-1"), [1830.0, 1815.0, 1820.0, 1900.0, 1910.0]);
}

/// The worker held up on a slow server while position events queue: playing on is still not a
/// jump, so the reports keep to the interval.
#[test]
fn a_worker_held_up_on_the_server_never_takes_playing_on_for_a_skip() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    // A skip, reported at once: the server takes 3 s to answer, while the book plays on and its
    // position events queue behind it.
    abs.with(|s| s.sync_delay = Some(Duration::from_secs(3)));
    set(&place, 1830.0);
    player(&mut plugin, PlayerEvent::Position { at: 1830.0 });
    play_on(&mut plugin, &place, 1830.0, 16);
    abs.with(|s| s.sync_delay = None);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(reported(&abs, "ses-1").len(), 1, "the skip's only: {:?}", reported(&abs, "ses-1"));
}

#[test]
fn the_page_of_the_book_playing_follows_its_chapter_and_time_left() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    plugin.event(Event::Row { list: "library".into(), row: A.into() });
    wait_shown(&test, "the page", |s| page_of(s).is_some_and(|p| p.list.id == format!("book/{A}")));
    plugin.event(Event::Action { key: 'P', row: None });
    wait_call(&test, "the play", |c| matches!(c, HostCall::Play(_)));
    // Chapters: One to 1000 s, Two to 2000 s, Three to 3000.5 s.
    let place_shown = |s: &prestissimo_plugin::Screen| {
        page_of(s).and_then(|p| Some((p.list.sections.first()?.rows.iter().position(|r| r.mark.is_some()), format!("{}, {}", p.status.clone().unwrap_or_default(), p.info[0].rsplit(" · ").next().unwrap_or("")))))
    };
    player(&mut plugin, PlayerEvent::Playing { at: 1830.0 });
    wait_shown(&test, "chapter two", |s| place_shown(s) == Some((Some(1), "Chapter 2 of 3, 19 min left".into())));
    // Playing on within the chapter and the minute: the page is not sent again.
    let shows = kit::shown(&test.calls()).len();
    play_on(&mut plugin, &place, 1830.0, 4);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(kit::shown(&test.calls()).len(), shows, "nothing changed on the page");
    // Into the next chapter: marked, with its time left.
    set(&place, 2000.25);
    player(&mut plugin, PlayerEvent::Position { at: 2000.25 });
    wait_shown(&test, "chapter three", |s| place_shown(s) == Some((Some(2), "Chapter 3 of 3, 16 min left".into())));
    // Another minute left.
    set(&place, 2041.0);
    player(&mut plugin, PlayerEvent::Position { at: 2041.0 });
    wait_shown(&test, "a minute on", |s| place_shown(s) == Some((Some(2), "Chapter 3 of 3, 15 min left".into())));
    let shows = kit::shown(&test.calls()).len();
    play_on(&mut plugin, &place, 2041.0, 4);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(kit::shown(&test.calls()).len(), shows);
    // Back to the library shows a screen at once.
    plugin.event(Event::Back);
    wait_shown(&test, "the library", is_library);
}

/// The row of the book playing says the page's time left, and follows it by the minute: a place
/// within the same minute sends no screen, a place a minute on sends one.
#[test]
fn the_row_of_the_book_playing_says_the_pages_time_left_and_moves_with_the_minute() {
    let abs = FakeAbs::start();
    with_books_to_play(&abs);
    // The library, the shelves and the book's own page agree on its length.
    abs.with(|s| {
        s.items[1]["media"]["duration"] = json!(3000.5);
        s.progress[0]["duration"] = json!(3000.5);
    });
    let test = signed_in(&abs);
    let place = answer_as_player(&test);
    let mut plugin = plugin_with(&test, config(Duration::from_secs(15), Duration::from_secs(60)));
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    press_play(&test, &mut plugin, A);
    set(&place, 1830.0);
    player(&mut plugin, PlayerEvent::Playing { at: 1830.0 });
    let left_of = |s: &prestissimo_plugin::Screen| rows_of(s).iter().find(|r| r.id == A).map(|r| r.cells[4].clone());
    // The place the server holds is 1,800 s; the row says where the player is.
    wait_shown(&test, "the row at the player's place", |s| is_library(s) && left_of(s).as_deref() == Some("19 min left"));
    let shows = kit::shown(&test.calls()).len();
    set(&place, 1850.0);
    player(&mut plugin, PlayerEvent::Position { at: 1850.0 });
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(kit::shown(&test.calls()).len(), shows, "the same minute sends nothing");
    // Skipped on: one library screen, and its row says what the page will.
    set(&place, 2041.0);
    player(&mut plugin, PlayerEvent::Position { at: 2041.0 });
    wait_shown(&test, "a minute on", |s| is_library(s) && left_of(s).as_deref() == Some("15 min left"));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(kit::shown(&test.calls()).len(), shows + 1, "one screen for the minute");
    // And on the book's page and back again, before any report need have landed.
    plugin.event(Event::Row { list: "library".into(), row: A.into() });
    let page = wait_shown(&test, "the page", |s| page_of(s).is_some_and(|p| p.list.id == format!("book/{A}") && !p.list.sections.is_empty()));
    assert!(page_of(&page).unwrap().info[0].ends_with("15 min left"), "{:?}", page_of(&page).unwrap().info);
    plugin.event(Event::Back);
    let library = wait_shown(&test, "the library again", is_library);
    assert_eq!(left_of(&library).as_deref(), Some("15 min left"), "the row says what the page said");
}

/// `▶` marks the chapter playing, `‖` while the book is held and paused; `P` is offered while it
/// is not playing here; the library marks the book the same way.
#[test]
fn the_page_marks_the_chapter_heard_and_offers_p_only_when_it_does_something() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    plugin.event(Event::Row { list: "library".into(), row: A.into() });
    let page = wait_shown(&test, "the page", |s| page_of(s).is_some_and(|p| p.list.id == format!("book/{A}") && !p.list.sections.is_empty()));
    // Started, not playing: the cursor at the place, no mark, P offered.
    assert_eq!(page_of(&page).unwrap().list.cursor.as_deref(), Some("1"));
    assert!(page_of(&page).unwrap().list.sections[0].rows.iter().all(|r| r.mark.is_none()));
    assert!(page.actions.iter().any(|a| (a.key, a.label.as_str()) == ('P', "resume")));
    plugin.event(Event::Action { key: 'P', row: None });
    wait_call(&test, "the play", |c| matches!(c, HostCall::Play(_)));
    set(&place, 1800.0);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    let marks = |s: &prestissimo_plugin::Screen| page_of(s).and_then(|p| Some(p.list.sections.first()?.rows.iter().map(|r| r.mark.clone()).collect::<Vec<_>>()));
    let playing = wait_shown(&test, "playing", |s| marks(s) == Some(vec![None, Some("▶".into()), None]));
    assert!(!playing.actions.iter().any(|a| a.key == 'P'), "{:?}", playing.actions);
    assert!(!page_of(&playing).unwrap().actions.clone().unwrap_or_default().contains("(P)"));
    // P while it plays does nothing, as before.
    let plays_before = plays(&test).len();
    plugin.event(Event::Action { key: 'P', row: None });
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(plays(&test).len(), plays_before);
    // Paused: ‖ on the chapter, and P resumes.
    player(&mut plugin, PlayerEvent::Paused { at: 1800.0 });
    let paused = wait_shown(&test, "paused", |s| marks(s) == Some(vec![None, Some("‖".into()), None]));
    assert!(paused.actions.iter().any(|a| (a.key, a.label.as_str()) == ('P', "resume")), "{:?}", paused.actions);
    assert!(page_of(&paused).unwrap().actions.clone().unwrap_or_default().starts_with("▶ Resume (P)"));
    // The library marks the held book the same way.
    plugin.event(Event::Back);
    let library = wait_shown(&test, "the library", is_library);
    assert_eq!(rows_of(&library).iter().find(|r| r.id == A).and_then(|r| r.mark.clone()).as_deref(), Some("‖"));
    plugin.event(Event::Action { key: 'P', row: Some(A.into()) });
    wait_call(&test, "playing on", |c| matches!(c, HostCall::Player(PlayerCommand::Resume)));
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    let library = wait_shown(&test, "playing again", |s| is_library(s) && rows_of(s).iter().find(|r| r.id == A).and_then(|r| r.mark.clone()).as_deref() == Some("▶"));
    assert!(is_library(&library));
}

/// A book held reads the same on every screen that marks it: its chapters in the play request
/// carry the names the page shows.
#[test]
fn chapter_names_reach_the_player_as_the_page_shows_them() {
    let abs = FakeAbs::start();
    with_books_to_play(&abs);
    abs.with(|s| {
        s.session_answer["chapters"] = json!([
            { "id": 0, "start": 0, "end": 1500.25, "title": "001" },
            { "id": 1, "start": 1500.25, "end": 3000.5, "title": "" }
        ])
    });
    let test = signed_in(&abs);
    answer_as_player(&test);
    let mut plugin = plugin_with(&test, config(Duration::from_secs(15), Duration::from_secs(60)));
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    let request = press_play(&test, &mut plugin, A);
    assert_eq!(request.chapters.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["Chapter 1", "Chapter 2"]);
}

/// Another plugin takes the player service while the worker is busy, and its `P` on the next
/// book comes before the stopped book's `Stopped`: the plugin's own Stop is refused, and that
/// late `Stopped` still never closes the next book.
#[test]
fn a_stopped_book_heard_late_never_closes_the_next_one_when_another_plugin_took_the_player() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::ZERO, Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 1801.0);
    player(&mut plugin, PlayerEvent::Position { at: 1801.0 });
    requests(&abs, "/api/session/ses-1/sync", 1);
    // Another plugin plays: the service lets the book go, so it refuses the plugin's Stop.
    *place.lock().unwrap() = None;
    let next = press_play(&test, &mut plugin, B);
    assert!(next.tracks[0].source.contains("/ses-2/"), "{next:?}");
    requests(&abs, "/api/session/ses-1/close", 1);
    // The stopped book's Stopped, then the next book's own events.
    player(&mut plugin, PlayerEvent::Stopped { at: 1900.0 });
    set(&place, 1800.0);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 1801.0);
    player(&mut plugin, PlayerEvent::Position { at: 1801.0 });
    requests(&abs, "/api/session/ses-2/sync", 1);
    std::thread::sleep(Duration::from_millis(100));
    assert!(reported(&abs, "ses-2").iter().all(|&p| p < 1850.0), "{:?}", reported(&abs, "ses-2"));
    assert!(abs.with(|s| s.sessions.contains("ses-2")), "the next book stays open");
    assert!(abs.requests_to("/api/session/ses-2/close").is_empty());
    // And its own Stopped still closes it.
    *place.lock().unwrap() = None;
    player(&mut plugin, PlayerEvent::Stopped { at: 1802.0 });
    requests(&abs, "/api/session/ses-2/close", 1);
    assert_eq!(reported(&abs, "ses-2").last(), Some(&1802.0));
}

#[test]
fn a_finished_book_closes_at_its_end() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 3000.5);
    player(&mut plugin, PlayerEvent::Ended);
    requests(&abs, "/api/session/ses-1/close", 1);
    assert_eq!(reported(&abs, "ses-1"), [3000.5]);
    wait_call(&test, "the notice", |c| matches!(c, HostCall::Notice { text } if text == "Finished The Lost Way."));
}

#[test]
fn a_play_overtaken_while_its_session_opens_never_starts() {
    // A second P while the first session opens.
    let abs = FakeAbs::start();
    let (test, mut plugin, _place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    abs.with(|s| s.session_delay = Some(Duration::from_millis(300)));
    plugin.event(Event::Action { key: 'P', row: Some(A.into()) });
    std::thread::sleep(Duration::from_millis(50));
    let second = press_play(&test, &mut plugin, B);
    assert!(second.tracks[0].source.contains("/ses-2/"), "{second:?}");
    assert_eq!(plays(&test).len(), 1, "the first never played");
    requests(&abs, "/api/session/ses-1/close", 1);
    assert!(reported(&abs, "ses-1").is_empty(), "closed without a report");

    // Apple Music starting while the session opens.
    plugin.event(Event::Action { key: 'P', row: Some(A.into()) });
    std::thread::sleep(Duration::from_millis(50));
    let apple = Playing { source: "apple-music".into(), title: "A Song".into(), artist: String::new(), album: String::new(), length: 200.0, position: 0.0, state: PlaybackState::Playing, at_ms: 0, speed: 1.0 };
    plugin.event(Event::Watch(apple));
    requests(&abs, "/api/session/ses-3/close", 1);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(plays(&test).len(), 1, "it never played");
    assert!(reported(&abs, "ses-3").is_empty());
}

#[test]
fn quit_returns_within_its_limit_with_a_server_that_never_answers() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 1850.0);
    abs.hang(true);
    let took = quit(&mut plugin);
    println!("Quit with a server that never answers returned in {took:?} (limit 1.8 s)");
    assert!(took < Duration::from_millis(1_900), "{took:?}");
    assert_eq!(commands(&test).last(), Some(&PlayerCommand::Pause), "the sound paused at once");

    // A worker held up by the server (stopping one book for another) quits in time too.
    abs.hang(false);
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 1850.0);
    abs.hang(true);
    plugin.event(Event::Action { key: 'P', row: Some(B.into()) });
    std::thread::sleep(Duration::from_millis(100));
    let took = quit(&mut plugin);
    println!("Quit with the worker waiting on the server returned in {took:?} (limit 1.8 s)");
    assert!(took < Duration::from_millis(1_900), "{took:?}");
    assert!(commands(&test).contains(&PlayerCommand::Pause) || commands(&test).contains(&PlayerCommand::Stop), "{:?}", commands(&test));
    abs.hang(false);
}

#[test]
fn speed_heard_from_the_player_is_kept_for_the_next_book_and_the_volume_is_not() {
    let abs = FakeAbs::start();
    let (test, mut plugin, _place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    player(&mut plugin, PlayerEvent::Speed { speed: 1.7 });
    let writes = |test: &TestHost| test.calls().iter().filter(|c| matches!(c, HostCall::SetSetting { .. })).count();
    // The speed is kept with the device id (made at the load, kept again by the save).
    assert!(test.wait_until(WAIT, |calls| calls.iter().filter(|c| matches!(c, HostCall::SetSetting { key, .. } if key == "device_id")).count() >= 2), "the speed was never kept");
    let before = writes(&test);
    for volume in [45, 50, 55] {
        player(&mut plugin, PlayerEvent::Volume { volume });
    }
    let next = press_play(&test, &mut plugin, B);
    assert_eq!(next.speed, 1.7);
    assert!(!test.calls().iter().any(|c| matches!(c, HostCall::SetSetting { key, .. } if key == "volume")), "a volume change writes nothing");
    assert_eq!(writes(&test), before, "no settings file write for the player's volume");
    assert_eq!(value_of(&test, "speed"), Some(prestissimo_plugin::serde_json::json!(1.7)));
}

#[test]
fn a_book_playing_at_quit_plays_on_after_play_on_from_the_servers_place() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_secs(15), Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    set(&place, 1850.0);
    quit(&mut plugin);
    requests(&abs, "/api/session/ses-1/close", 1);
    drop(plugin);

    // The window's plugin: it plays on before its mode ever opens.
    let mut window = plugin_with(&test, config(Duration::from_secs(15), Duration::from_secs(60)));
    let before = plays(&test).len();
    window.event(Event::PlayOn);
    assert!(test.wait_until(WAIT, |calls| calls.iter().filter(|c| matches!(c, HostCall::Play(_))).count() > before), "{:#?}", test.calls());
    let request = plays(&test).pop().unwrap();
    assert_eq!(request.at, 1850.0, "from the server's place");
    assert!(request.tracks[0].source.contains("/ses-2/"));

    // Paused at quit: nothing plays on.
    player(&mut window, PlayerEvent::Playing { at: 1850.0 });
    player(&mut window, PlayerEvent::Paused { at: 1850.0 });
    requests(&abs, "/api/session/ses-2/sync", 1);
    quit(&mut window);
    drop(window);
    let mut third = plugin_with(&test, config(Duration::from_secs(15), Duration::from_secs(60)));
    let before = plays(&test).len();
    third.event(Event::PlayOn);
    third.event(Event::ModeOpened);
    open_library(&test, &mut third);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(plays(&test).len(), before, "nothing played on");
}

#[test]
fn a_lost_session_opens_a_new_one_when_the_book_plays_on() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::ZERO, Duration::from_secs(60)));
    press_play(&test, &mut plugin, A);
    player(&mut plugin, PlayerEvent::Playing { at: 1800.0 });
    // The server restarts: the next report finds the session gone.
    abs.lose_sessions();
    set(&place, 1810.0);
    player(&mut plugin, PlayerEvent::Position { at: 1810.0 });
    requests(&abs, "/api/session/ses-1/sync", 1);
    // The fake records a request before it answers: wait until the plugin knows the session is
    // gone, or the pause and the play on below could come first.
    eventually("the plugin knowing the session is gone", || logs(&test).iter().any(|l| l.contains("no longer has this listening session")));
    set(&place, 1840.0);
    player(&mut plugin, PlayerEvent::Paused { at: 1840.0 });
    // Played on (Space): a new session, from here.
    let before = plays(&test).len();
    player(&mut plugin, PlayerEvent::Playing { at: 1840.0 });
    assert!(test.wait_until(WAIT, |calls| calls.iter().filter(|c| matches!(c, HostCall::Play(_))).count() > before), "{:#?}", test.calls());
    let request = plays(&test).pop().unwrap();
    assert_eq!(request.at, 1840.0);
    assert!(request.tracks[0].source.contains("/ses-2/"), "{request:?}");
    assert!(abs.with(|s| s.sessions.contains("ses-2")));
}

/// A book that plays on while the mode is closed moves its place: the next opening shows a screen
/// again at once (from the places known), not the one from before the mode closed.
#[test]
fn a_place_moved_while_the_mode_is_closed_is_shown_when_it_opens_again() {
    let abs = FakeAbs::start();
    let (test, mut plugin, place) = ready(&abs, config(Duration::from_millis(100), Duration::from_secs(3_600)));
    press_play(&test, &mut plugin, A);
    set(&place, 0.0);
    player(&mut plugin, PlayerEvent::Playing { at: 0.0 });
    plugin.event(Event::ModeClosed);
    let reports = abs.requests_to("/api/session/ses-1/sync").len();
    for i in 1..=8 {
        set(&place, 30.0 * i as f64);
        player(&mut plugin, PlayerEvent::Position { at: 30.0 * i as f64 });
        std::thread::sleep(Duration::from_millis(30));
    }
    eventually("a report of the moved place", || abs.requests_to("/api/session/ses-1/sync").len() > reports);
    std::thread::sleep(Duration::from_millis(300));
    // A slow server: whatever is shown in the first 300 ms comes from what is known.
    abs.with(|s| s.delay = Some(Duration::from_millis(650)));
    let before = test.calls().iter().filter(|c| matches!(c, HostCall::Show(_))).count();
    plugin.event(Event::ModeOpened);
    assert!(
        test.wait_until(Duration::from_millis(300), |calls| calls.iter().filter(|c| matches!(c, HostCall::Show(_))).count() > before),
        "no screen when the mode opened again"
    );
    plugin.event(Event::Quit);
}
