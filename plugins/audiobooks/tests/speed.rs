//! No key waits on the network (#10), with the plugin's real code against a fake server that
//! takes 650 ms to answer anything, and a library of 5,000 books: every key's screen comes within
//! a frame or two of the key, a book's page opens at once from what is known and fills in, a
//! play (its session opens on the server) holds up no other key, and a position tick sends
//! nothing at all.

mod kit;
mod support;

use audiobooks::{Clock, Config};
use kit::*;
use prestissimo_plugin::testkit::TestHost;
use prestissimo_plugin::{Event, HostCall, PlayerEvent, Plugin, Screen};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::*;

/// What the server takes to answer, as a far one does.
const SLOW: Duration = Duration::from_millis(650);
const BOOKS: usize = 5_000;
/// What a tab or sort key may take, from the key to its screen read by the player: a frame is
/// 16 ms (#11). The player's own side, setting the screen and drawing the frame, is held to its
/// frame in its tests (`tabs_shelves_and_tables_hold_a_frame_at_5000_books`).
const KEY: Duration = Duration::from_millis(16);
/// What a key whose screen is small may take to bring it: waking the worker, and no more.
const WAKE: Duration = Duration::from_millis(50);
/// From the mode opening to the first library screen on the first read: the sign-in's own
/// request before the libraries, the libraries, the first page of books, and the rest four pages
/// at a time are six answers in a row (3.9 s). The margin is smaller than one answer, so one
/// request added in series fails it.
const LIBRARY_BUDGET: Duration = Duration::from_millis(4_400);

fn big_library(abs: &FakeAbs) {
    with_books_to_play(abs);
    abs.with(|s| {
        s.items = (0..BOOKS).map(|i| light_item(i, 400, 8)).collect();
        s.shelves = json!([
            { "id": "continue-listening", "label": "Continue Listening", "type": "book", "entities": (0..20).map(|i| light_item(i, 400, 8)).collect::<Vec<_>>(), "total": 20 },
            { "id": "recently-added", "label": "Recently Added", "type": "book", "entities": (4_970..5_000).map(|i| light_item(i, 400, 8)).collect::<Vec<_>>(), "total": 30 },
        ]);
        // 300 books started; places saved by other apps, with no length of their own.
        let mut places: Vec<_> = (0..300).map(|i| progress_entry(&format!("li-{i:05}"), 600.0 + i as f64, false, None)).collect();
        for p in &mut places {
            p["duration"] = 0.into();
        }
        s.progress = places;
        s.books.insert("li-00005".into(), expanded_book("li-00005"));
    });
}

/// How many calls have been made (without copying them: the log holds 5,000-row screens).
fn count(test: &TestHost) -> usize {
    let n = std::cell::Cell::new(0);
    test.wait_until(Duration::ZERO, |calls| {
        n.set(calls.len());
        true
    });
    n.get()
}

/// How many screens have been shown.
fn shows(test: &TestHost) -> usize {
    let n = std::cell::Cell::new(0);
    test.wait_until(Duration::ZERO, |calls| {
        n.set(calls.iter().filter(|c| matches!(c, HostCall::Show(_))).count());
        true
    });
    n.get()
}

/// Sends `event`, and waits for the first screen after it that meets `is`: how long that took.
fn key_to_screen(test: &TestHost, plugin: &mut audiobooks::Audiobooks, event: Event, what: &str, is: impl Fn(&Screen) -> bool) -> Duration {
    let before = count(test);
    let started = Instant::now();
    plugin.event(event);
    assert!(test.wait_until(Duration::from_secs(10), |calls| calls[before..].iter().any(|c| matches!(c, HostCall::Show(s) if is(s)))), "no screen for {what}");
    started.elapsed()
}

/// What the player spends reading the latest screen shown, which crosses the boundary as JSON.
fn read_back(test: &TestHost) -> Duration {
    let json = prestissimo_plugin::serde_json::to_vec(&last_shown(test).unwrap()).unwrap();
    let started = Instant::now();
    let read: Screen = prestissimo_plugin::serde_json::from_slice(&json).unwrap();
    let took = started.elapsed();
    drop(read);
    took
}

fn tab(key: char) -> Event {
    Event::Action { key, row: None }
}

#[test]
fn no_key_waits_on_a_server_that_takes_650_ms_with_5000_books() {
    let abs = FakeAbs::start();
    big_library(&abs);
    abs.with(|s| s.delay = Some(SLOW));
    let test = signed_in_slowly(&abs);
    let (place, _store) = answer_as_services(&test);
    let mut plugin = plugin_with(&test, Config::standard());
    let _budget = budget_lock();

    // Opening the mode shows something at once, and Home when its half is read, while the books
    // still come.
    let opened_at = Instant::now();
    let took = key_to_screen(&test, &mut plugin, Event::ModeOpened, "the mode opening", |s| is_loading(s));
    println!("the mode opening: loading shown after {took:?}");
    assert!(took < WAKE, "{took:?}");
    let started = Instant::now();
    wait_shown(&test, "Home", is_home);
    println!("Home after {:?} (the server takes {SLOW:?} per answer)", started.elapsed());
    // A tab whose books are not in yet says so at once.
    let took = key_to_screen(&test, &mut plugin, tab('2'), "the Library while it loads", |s| is_loading(s));
    assert!(took < WAKE, "{took:?}");
    wait_shown(&test, "the library", is_library);
    let library_after = opened_at.elapsed();
    println!("the library after {:?}, from the mode opening (the server takes {SLOW:?} per answer, {BOOKS} books)", library_after);
    // Timed from the opening, where the read starts: the libraries, the first page, then the other
    // nine pages four at a time. The book pages start at once, with nothing asked before them.
    assert!(library_after < LIBRARY_BUDGET, "{library_after:?}");

    // Every tab, again and again, with the server slow: each key's screen within a frame or two.
    let mut worst = Duration::ZERO;
    for round in 0..4 {
        for (key, what, is) in [
            ('3', "Series", (|s: &Screen| matches!(&s.body, prestissimo_plugin::Body::List(l) if l.id == "series")) as fn(&Screen) -> bool),
            ('4', "Authors", |s| matches!(&s.body, prestissimo_plugin::Body::List(l) if l.id == "authors")),
            ('5', "Downloads", |s| matches!(&s.body, prestissimo_plugin::Body::List(l) if l.id == "downloads")),
            ('1', "Home", is_home),
            ('2', "Library", is_library),
        ] {
            let took = key_to_screen(&test, &mut plugin, tab(key), what, is) + read_back(&test);
            if round > 0 {
                worst = worst.max(took);
            }
        }
    }
    println!("worst of 15 tab keys with the server at 650 ms and 5,000 books, read by the player: {worst:?} (budget {KEY:?})");
    assert!(worst < KEY, "{worst:?}");

    // Sorting the 5,000 rows again, five times round.
    let mut worst = Duration::ZERO;
    for _ in 0..10 {
        let took = key_to_screen(&test, &mut plugin, Event::Action { key: 's', row: None }, "the sort", is_library) + read_back(&test);
        worst = worst.max(took);
    }
    println!("worst of 10 sort keys over 5,000 books: {worst:?} (budget {KEY:?})");
    assert!(worst < KEY, "{worst:?}");
    let sorted = last_shown(&test).unwrap();
    assert!(sorted.actions.iter().any(|a| a.label == "sort: title"), "ten sorts of five come round: {:?}", sorted.actions);

    // A book's page opens at once from what the library knows, and fills in when read.
    let opened = Instant::now();
    let took = key_to_screen(&test, &mut plugin, Event::Row { list: "library".into(), row: "li-00005".into() }, "the page", |s| page_of(s).is_some_and(|p| p.title == "Book 5"));
    println!("a book's page opened after {took:?}");
    assert!(took < WAKE, "{took:?}");
    wait_shown(&test, "the chapters", |s| page_of(s).is_some_and(|p| p.title == "The Lost Way" && p.list.sections.first().is_some_and(|s| !s.rows.is_empty())));
    assert!(opened.elapsed() > Duration::from_millis(600), "the chapters waited for the server: {:?}", opened.elapsed());

    // A play opens its session on the server (650 ms, then more), and holds up no other key.
    let before = plays(&test).len();
    plugin.event(Event::Action { key: 'P', row: None });
    let took = key_to_screen(&test, &mut plugin, tab('3'), "a tab while the session opens", |s| matches!(&s.body, prestissimo_plugin::Body::List(l) if l.id == "series"));
    println!("a tab pressed while the session opens: {took:?}");
    assert!(took < WAKE, "{took:?}");
    assert_eq!(plays(&test).len(), before, "the session had not opened yet");
    assert!(test.wait_until(WAIT, |calls| calls.iter().filter(|c| matches!(c, HostCall::Play(_))).count() > before), "it never played");
    *place.lock().unwrap() = Some(1200.0);
    plugin.event(Event::Player(PlayerEvent::Playing { at: 1200.0 }));

    // A pause reports on the server (650 ms); keys go on.
    plugin.event(Event::Player(PlayerEvent::Paused { at: 1210.0 }));
    let took = key_to_screen(&test, &mut plugin, tab('2'), "a tab while the report goes", is_library);
    assert!(took < WAKE, "{took:?}");
    plugin.event(Event::Player(PlayerEvent::Playing { at: 1210.0 }));

    // Nothing is sent for a position tick, on any tab and on the library: not the whole library,
    // not a screen at all. (A screen that says the time left in the book playing is sent again
    // once as the minute changes; these 400 ticks cover 40 s, inside one minute.)
    for key in ['2', '3', '1'] {
        key_to_screen(&test, &mut plugin, tab(key), "a tab", |_| true);
        std::thread::sleep(Duration::from_millis(50));
        // The screen may have been built a few seconds behind the first tick (the pause above
        // left the player at 1200 s): that one change of the minute is a screen, rightly. The
        // ticks that follow stay inside the minute and send none.
        *place.lock().unwrap() = Some(1210.0);
        plugin.event(Event::Player(PlayerEvent::Position { at: 1210.0 }));
        std::thread::sleep(Duration::from_millis(100));
        let before_ticks = shows(&test);
        let started = Instant::now();
        for i in 0..400 {
            *place.lock().unwrap() = Some(1210.0 + i as f64 * 0.1);
            plugin.event(Event::Player(PlayerEvent::Position { at: 1210.0 + i as f64 * 0.1 }));
        }
        let handed = started.elapsed();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(shows(&test), before_ticks, "a position tick sent a screen on tab {key}: {:?}", kit::shown(&test.calls()).iter().skip(before_ticks.saturating_sub(1)).map(|s| (s.header.clone(), s.tabs.iter().find(|t| t.selected).map(|t| t.label.clone()), s.loading)).collect::<Vec<_>>());
        assert!(handed < Duration::from_millis(20), "400 ticks handed over in {handed:?}");
    }
    println!("400 position ticks on three tabs sent no screen");

    // And Quit is still quick with the server slow.
    let started = Instant::now();
    plugin.event(Event::Quit);
    let took = started.elapsed();
    println!("Quit with the server at 650 ms: {took:?} (limit 1.8 s)");
    assert!(took < Duration::from_millis(1_900), "{took:?}");
}

/// The last minute of a book: the time left reads "under 1 min" for all of it, so the 5,000-row
/// Library is not sent again for each second (#77).
#[test]
fn the_last_minute_of_a_book_sends_no_library_again() {
    let abs = FakeAbs::start();
    big_library(&abs);
    let test = signed_in(&abs);
    let (place, _store) = answer_as_services(&test);
    let mut plugin = plugin_with(&test, Config::standard());
    let _budget = budget_lock();
    plugin.event(Event::ModeOpened);
    wait_shown(&test, "Home", is_home);
    plugin.event(tab('2'));
    wait_shown(&test, "the library", is_library);
    let before = plays(&test).len();
    plugin.event(Event::Action { key: 'P', row: Some("li-00005".into()) });
    assert!(test.wait_until(WAIT, |calls| calls.iter().filter(|c| matches!(c, HostCall::Play(_))).count() > before), "it never played");
    // The book is 36,005 s long: 59 s are left at 35,946 s, and the ticks stop 15 s short of the end.
    *place.lock().unwrap() = Some(35_946.0);
    plugin.event(Event::Player(PlayerEvent::Playing { at: 35_946.0 }));
    std::thread::sleep(Duration::from_millis(300));
    let before_ticks = library_screens(&test);
    for i in 0..176 {
        let at = 35_946.0 + i as f64 * 0.25;
        *place.lock().unwrap() = Some(at);
        plugin.event(Event::Player(PlayerEvent::Position { at }));
    }
    std::thread::sleep(Duration::from_millis(300));
    let sent = library_screens(&test) - before_ticks;
    println!("the last minute of a book, in ticks of 0.25 s: {sent} library screens sent");
    assert!(sent <= 1, "the library was sent {sent} times in the last minute");
    let last = last_shown(&test).unwrap();
    let cells: Vec<_> = rows_of(&last).iter().filter(|r| r.id == "li-00005").map(|r| r.cells.clone()).collect();
    assert!(rows_of(&last).iter().any(|r| r.cells.last().is_some_and(|c| c == "under 1 min left")), "the row says the last minute in one word: {cells:?}");
}

/// A test host signed in to the fake: the sign-in is made before the fake is slow.
fn signed_in_slowly(abs: &FakeAbs) -> TestHost {
    let delay = abs.with(|s| s.delay.take());
    let test = signed_in(abs);
    abs.with(|s| s.delay = delay);
    test
}

/// How many pages of the book list were read.
fn page_reads(abs: &FakeAbs) -> usize {
    abs.requests_to("/api/libraries/lib-books/items").len()
}

/// How many screens carrying the 5,000-row library have been shown.
fn library_screens(test: &TestHost) -> usize {
    let n = std::cell::Cell::new(0);
    test.wait_until(Duration::ZERO, |calls| {
        n.set(calls.iter().filter(|c| matches!(c, HostCall::Show(s) if is_library(s))).count());
        true
    });
    n.get()
}

/// A clock a test moves by hand.
fn hand_clock() -> (Clock, Arc<AtomicU64>) {
    let (base, moved) = (Instant::now(), Arc::new(AtomicU64::new(0)));
    let seen = Arc::clone(&moved);
    (Clock::from_fn(move || base + Duration::from_secs(seen.load(Ordering::SeqCst))), moved)
}

/// The mode opening again and again (#10) reads only the places and the shelves: with the
/// server at 650 ms and 5,000 books, ten openings within ten minutes read no book list, build no
/// Library and send no screen.
#[test]
fn ten_reopens_within_ten_minutes_read_no_books_and_send_no_screen() {
    let abs = FakeAbs::start();
    big_library(&abs);
    abs.with(|s| s.delay = Some(SLOW));
    let test = signed_in_slowly(&abs);
    let (_place, _store) = answer_as_services(&test);
    let (clock, moved) = hand_clock();
    let mut plugin = plugin_with(&test, Config { clock, ..Config::standard() });
    let _budget = budget_lock();

    plugin.event(Event::ModeOpened);
    plugin.event(tab('2'));
    wait_shown(&test, "the library", is_library);
    assert_eq!(page_reads(&abs), BOOKS.div_ceil(500), "the first opening reads every book");
    // The read is done as its screen is shown.
    std::thread::sleep(Duration::from_millis(200));
    let (reads, screens, all) = (page_reads(&abs), library_screens(&test), shows(&test));

    for i in 0..10 {
        // Nine minutes in all, a minute at a time: still within ten.
        moved.store(i * 60, Ordering::SeqCst);
        plugin.event(Event::ModeClosed);
        let started = Instant::now();
        plugin.event(Event::ModeOpened);
        assert!(started.elapsed() < WAKE, "an opening is handed over at once: {:?}", started.elapsed());
        std::thread::sleep(Duration::from_millis(150));
    }
    // Every look is done: the last one was asked for within the last 650 ms.
    std::thread::sleep(SLOW * 4);
    assert_eq!(page_reads(&abs), reads, "no book list read again");
    assert_eq!(library_screens(&test), screens, "no 5,000-row screen sent again");
    assert_eq!(shows(&test), all, "nothing changed, so no screen at all");
    plugin.event(Event::Quit);
}

/// An opening more than ten minutes after the last complete read reads the books again in the
/// background: once, and a screen is sent only when the list changed (an edit made elsewhere, or
/// a book added).
#[test]
fn a_reopen_after_ten_minutes_reads_the_books_once_and_shows_only_what_changed() {
    let abs = FakeAbs::start();
    big_library(&abs);
    abs.with(|s| s.delay = Some(SLOW));
    let test = signed_in_slowly(&abs);
    let (_place, _store) = answer_as_services(&test);
    let (clock, moved) = hand_clock();
    let mut plugin = plugin_with(&test, Config { clock, ..Config::standard() });
    let _budget = budget_lock();

    plugin.event(Event::ModeOpened);
    plugin.event(tab('2'));
    wait_shown(&test, "the library", is_library);
    std::thread::sleep(Duration::from_millis(200));

    // Eleven minutes on, nothing changed: one background read, the opening handed over at once,
    // and no screen at all.
    for (round, minutes) in [11u64, 22].into_iter().enumerate() {
        let (reads, all) = (page_reads(&abs), shows(&test));
        moved.store(minutes * 60, Ordering::SeqCst);
        plugin.event(Event::ModeClosed);
        let started = Instant::now();
        plugin.event(Event::ModeOpened);
        assert!(started.elapsed() < WAKE, "an opening is handed over at once: {:?}", started.elapsed());
        std::thread::sleep(SLOW * 8);
        assert_eq!(page_reads(&abs), reads + BOOKS.div_ceil(500), "one read of the books (round {round})");
        assert_eq!(shows(&test), all, "the same list sends no screen (round {round})");
    }

    // A book edited in the server's web page: its `updatedAt` and title move. Within ten minutes
    // of the last read nothing is read; after them the edit is read and shown, once.
    abs.with(|s| {
        s.items[7]["updatedAt"] = json!(1_700_000_900_000i64);
        s.items[7]["media"]["metadata"]["title"] = json!("Book 7, second edition");
    });
    let (reads, screens) = (page_reads(&abs), library_screens(&test));
    moved.store((22 + 5) * 60, Ordering::SeqCst);
    plugin.event(Event::ModeClosed);
    plugin.event(Event::ModeOpened);
    std::thread::sleep(SLOW * 3);
    assert_eq!(page_reads(&abs), reads, "five minutes on: no read");
    moved.store((22 + 11) * 60, Ordering::SeqCst);
    plugin.event(Event::ModeClosed);
    plugin.event(Event::ModeOpened);
    let waited = test.wait_until(Duration::from_secs(10), |calls| calls.iter().filter(|c| matches!(c, HostCall::Show(s) if is_library(s))).count() > screens);
    assert!(waited, "the edited library was never shown");
    std::thread::sleep(SLOW * 3);
    assert_eq!(page_reads(&abs), reads + BOOKS.div_ceil(500), "read again once after the edit");
    assert_eq!(library_screens(&test), screens + 1, "one screen for the edit");

    // `r` reads at once, however recent the last read was.
    let reads = page_reads(&abs);
    let screens = library_screens(&test);
    plugin.event(Event::Action { key: 'r', row: None });
    std::thread::sleep(SLOW * 8);
    assert_eq!(page_reads(&abs), reads + BOOKS.div_ceil(500), "r reads every book again");
    assert_eq!(library_screens(&test), screens, "r on an unchanged list sends no library screen");
    plugin.event(Event::Quit);
}

/// Opening the mode again while the first read of the books is still under way starts no second
/// read, even after the short threads those openings start have finished: the in-flight marker
/// belongs to the thread that reads the books alone. The books are read once and one library
/// screen is sent.
#[test]
fn reopens_during_a_read_of_the_books_start_no_second_read() {
    let abs = FakeAbs::start();
    big_library(&abs);
    abs.with(|s| s.delay = Some(SLOW));
    let test = signed_in_slowly(&abs);
    let (_place, _store) = answer_as_services(&test);
    let mut plugin = plugin_with(&test, Config::standard());
    let _budget = budget_lock();

    plugin.event(Event::ModeOpened);
    plugin.event(tab('2'));
    // An early reopen: its short thread reads the libraries, the shelves and the places, and is
    // done at about 1.3 s, with the books still coming (about 3.25 s).
    std::thread::sleep(Duration::from_millis(100));
    plugin.event(Event::ModeClosed);
    plugin.event(Event::ModeOpened);
    std::thread::sleep(Duration::from_millis(1_500));
    for _ in 0..3 {
        plugin.event(Event::ModeClosed);
        plugin.event(Event::ModeOpened);
        std::thread::sleep(Duration::from_millis(300));
    }
    wait_shown(&test, "the library", is_library);
    // Every look is done.
    std::thread::sleep(SLOW * 6);
    assert_eq!(page_reads(&abs), BOOKS.div_ceil(500), "the books were read once");
    assert_eq!(library_screens(&test), 1, "one library screen");
    plugin.event(Event::Quit);
}

/// The authors' and series' names live in the server's own tables: renaming one does not move the
/// book's `updatedAt`. The list read again must still show it, with `r` at once and on a reopen
/// after ten minutes, in one new screen each.
#[test]
fn a_rename_that_leaves_updated_at_alone_is_shown_by_r_and_by_a_late_reopen() {
    let abs = FakeAbs::start();
    big_library(&abs);
    abs.with(|s| s.delay = Some(SLOW));
    let test = signed_in_slowly(&abs);
    let (_place, _store) = answer_as_services(&test);
    let (clock, moved) = hand_clock();
    let mut plugin = plugin_with(&test, Config { clock, ..Config::standard() });
    let _budget = budget_lock();

    plugin.event(Event::ModeOpened);
    plugin.event(tab('2'));
    wait_shown(&test, "the library", is_library);
    std::thread::sleep(SLOW * 3);

    // An author renamed, `updatedAt` unmoved: the signature covers the names, so `r` shows it at once.
    abs.with(|s| s.items[9]["media"]["metadata"]["authorName"] = json!("Renamed Author"));
    let screens = library_screens(&test);
    plugin.event(Event::Action { key: 'r', row: None });
    assert!(test.wait_until(Duration::from_secs(10), |calls| calls.iter().filter(|c| matches!(c, HostCall::Show(s) if is_library(s))).count() > screens), "r showed nothing");
    std::thread::sleep(SLOW * 8);
    assert_eq!(library_screens(&test), screens + 1, "one screen for r");

    // A series renamed, `updatedAt` unmoved: a reopen after ten minutes shows it, once.
    abs.with(|s| s.items[11]["media"]["metadata"]["seriesName"] = json!("The Renamed Saga #1"));
    let screens = library_screens(&test);
    moved.store(11 * 60, Ordering::SeqCst);
    plugin.event(Event::ModeClosed);
    plugin.event(Event::ModeOpened);
    assert!(test.wait_until(Duration::from_secs(10), |calls| calls.iter().filter(|c| matches!(c, HostCall::Show(s) if is_library(s))).count() > screens), "the reopen showed nothing");
    std::thread::sleep(SLOW * 8);
    assert_eq!(library_screens(&test), screens + 1, "one screen for the reopen");
    plugin.event(Event::Quit);
}

/// A failing shelves request does not make the book read incomplete: every book was read, so a
/// reopen within ten minutes reads no book page.
#[test]
fn a_failing_shelves_request_does_not_make_every_reopen_read_the_books() {
    let abs = FakeAbs::start();
    big_library(&abs);
    abs.with(|s| {
        s.delay = Some(SLOW);
        s.personalized_fails = 1;
    });
    let test = signed_in_slowly(&abs);
    let (_place, _store) = answer_as_services(&test);
    let (clock, moved) = hand_clock();
    let mut plugin = plugin_with(&test, Config { clock, ..Config::standard() });
    let _budget = budget_lock();

    plugin.event(Event::ModeOpened);
    plugin.event(tab('2'));
    wait_shown(&test, "the library", is_library);
    std::thread::sleep(SLOW * 3);
    assert_eq!(page_reads(&abs), BOOKS.div_ceil(500), "the first opening reads every book");
    for i in 1..4 {
        moved.store(i * 60, Ordering::SeqCst);
        plugin.event(Event::ModeClosed);
        plugin.event(Event::ModeOpened);
        std::thread::sleep(SLOW * 3);
    }
    assert_eq!(page_reads(&abs), BOOKS.div_ceil(500), "no book page read again within ten minutes");
    plugin.event(Event::Quit);
}

/// Typing in the Library's search over 5,000 books: each query, from the key to its sections read
/// by the player, takes no longer than a frame.
#[test]
fn each_search_key_is_answered_within_a_frame_with_5000_books() {
    let abs = FakeAbs::start();
    big_library(&abs);
    let test = signed_in(&abs);
    let _ = answer_as_services(&test);
    let mut plugin = plugin_with(&test, Config::standard());
    let _budget = budget_lock();
    plugin.event(Event::ModeOpened);
    wait_shown(&test, "Home", is_home);
    plugin.event(tab('2'));
    wait_shown(&test, "the library", is_library);
    let mut worst = Duration::ZERO;
    for round in 0..3 {
        // The queries of someone typing, and ones that match nearly everything.
        for query in ["b", "bo", "boo", "book", "book 4", "book 49", "o", "a", "series 1", "series 12", "author 3", "author 39", "zzz", ""] {
            let search = Event::Search { list: "library".into(), query: query.into() };
            let took = key_to_screen(&test, &mut plugin, search, query, |s| is_library(s) && s.header.as_deref().is_some_and(|h| !h.is_empty())) + read_back(&test);
            if round > 0 {
                worst = worst.max(took);
            }
        }
    }
    println!("worst of 28 search keys over 5,000 books, read by the player: {worst:?} (budget {KEY:?})");
    assert!(worst < KEY, "{worst:?}");
}
