//! No key waits on the network (#10), with the plugin's real code against a fake server that
//! takes 650 ms to answer anything, and a library of 5,000 books: every key's screen comes within
//! a frame or two of the key, a book's page opens at once from what is known and fills in, a
//! play (its session opens on the server) holds up no other key, and a position tick sends
//! nothing at all.

mod kit;
mod support;

use audiobooks::Config;
use kit::*;
use prestissimo_plugin::testkit::TestHost;
use prestissimo_plugin::{Event, HostCall, PlayerEvent, Plugin, Screen};
use serde_json::json;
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
    println!("the library after {:?}", started.elapsed());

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
    wait_shown(&test, "the chapters", |s| page_of(s).is_some_and(|p| p.title == "The Lost Way" && !p.list.sections[0].rows.is_empty()));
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
    // not a screen at all.
    for key in ['2', '3', '1'] {
        key_to_screen(&test, &mut plugin, tab(key), "a tab", |_| true);
        std::thread::sleep(Duration::from_millis(50));
        let before_ticks = shows(&test);
        let started = Instant::now();
        for i in 0..400 {
            *place.lock().unwrap() = Some(1210.0 + i as f64 * 0.25);
            plugin.event(Event::Player(PlayerEvent::Position { at: 1210.0 + i as f64 * 0.25 }));
        }
        let handed = started.elapsed();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(shows(&test), before_ticks, "a position tick sent a screen on tab {key}");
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

/// A test host signed in to the fake: the sign-in is made before the fake is slow.
fn signed_in_slowly(abs: &FakeAbs) -> TestHost {
    let delay = abs.with(|s| s.delay.take());
    let test = signed_in(abs);
    abs.with(|s| s.delay = delay);
    test
}

/// How many full pages of the book list were read (the one-book page that asks the count is not
/// one).
fn page_reads(abs: &FakeAbs) -> usize {
    abs.requests_to("/api/libraries/lib-books/items").iter().filter(|r| r.query("limit").as_deref() != Some("1")).count()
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

/// The mode opening again and again (#10) reads only the places and the shelves: with the
/// server at 650 ms and 5,000 books, ten openings read no book list, build no Library and send no
/// screen, whether the server dates its library or only counts its books. A library the server
/// says changed is read again, and its screen is sent.
#[test]
fn opening_the_mode_again_reads_no_books_and_sends_no_screen_until_the_library_changes() {
    for dated in [true, false] {
        let abs = FakeAbs::start();
        big_library(&abs);
        abs.with(|s| {
            if dated {
                s.libraries["libraries"][0]["lastUpdate"] = json!(1_700_000_000_000i64);
            }
            s.delay = Some(SLOW);
        });
        let test = signed_in_slowly(&abs);
        let (_place, _store) = answer_as_services(&test);
        let mut plugin = plugin_with(&test, Config::standard());
        let _budget = budget_lock();

        plugin.event(Event::ModeOpened);
        plugin.event(tab('2'));
        wait_shown(&test, "the library", is_library);
        assert_eq!(page_reads(&abs), BOOKS.div_ceil(500), "the first opening reads every book");
        let (reads, screens, all) = (page_reads(&abs), library_screens(&test), shows(&test));

        for _ in 0..10 {
            plugin.event(Event::ModeClosed);
            let started = Instant::now();
            plugin.event(Event::ModeOpened);
            assert!(started.elapsed() < WAKE, "an opening is handed over at once: {:?}", started.elapsed());
            // The server answers each look in about two of its 650 ms.
            std::thread::sleep(Duration::from_millis(150));
        }
        // Every look is done: the last one was asked for within the last 650 ms.
        std::thread::sleep(SLOW * 4);
        assert_eq!(page_reads(&abs), reads, "no book list read again (dated: {dated})");
        assert_eq!(library_screens(&test), screens, "no 5,000-row screen sent again (dated: {dated})");
        assert_eq!(shows(&test), all, "nothing changed, so no screen at all (dated: {dated})");

        // A book is added, as the server's folder watcher does it: a dated library keeps its
        // `lastUpdate`. The next opening still reads the books and shows them.
        abs.with(|s| s.items.push(light_item(BOOKS, 400, 8)));
        plugin.event(Event::ModeClosed);
        plugin.event(Event::ModeOpened);
        let waited = test.wait_until(Duration::from_secs(10), |calls| calls.iter().filter(|c| matches!(c, HostCall::Show(s) if is_library(s))).count() > screens);
        assert!(waited, "the changed library was never shown (dated: {dated})");
        assert_eq!(page_reads(&abs), reads + (BOOKS + 1).div_ceil(500), "read again, once (dated: {dated})");

        // A book edited in the web page: no new book, the library's date unmoved, the count the
        // same. It is the book changed most lately now, so it is seen all the same.
        std::thread::sleep(SLOW * 3);
        let (reads, screens) = (page_reads(&abs), library_screens(&test));
        abs.with(|s| s.items[7]["updatedAt"] = json!(1_700_000_900_000i64));
        plugin.event(Event::ModeClosed);
        plugin.event(Event::ModeOpened);
        let waited = test.wait_until(Duration::from_secs(10), |calls| calls.iter().filter(|c| matches!(c, HostCall::Show(s) if is_library(s))).count() > screens);
        assert!(waited, "the edited library was never shown (dated: {dated})");
        assert_eq!(page_reads(&abs), reads + (BOOKS + 1).div_ceil(500), "read again after an edit (dated: {dated})");
        plugin.event(Event::Quit);
    }
}

/// Opening the mode again while the first read of the books is still under way starts no second
/// read: five openings in that time read the 5,000 books once and send one library screen.
#[test]
fn opening_the_mode_again_while_the_books_are_being_read_starts_no_second_read() {
    let abs = FakeAbs::start();
    big_library(&abs);
    abs.with(|s| s.delay = Some(SLOW));
    let test = signed_in_slowly(&abs);
    let (_place, _store) = answer_as_services(&test);
    let mut plugin = plugin_with(&test, Config::standard());
    let _budget = budget_lock();

    plugin.event(Event::ModeOpened);
    plugin.event(tab('2'));
    for _ in 0..5 {
        plugin.event(Event::ModeClosed);
        plugin.event(Event::ModeOpened);
        std::thread::sleep(Duration::from_millis(100));
    }
    wait_shown(&test, "the library", is_library);
    // Every look is done.
    std::thread::sleep(SLOW * 6);
    assert_eq!(page_reads(&abs), BOOKS.div_ceil(500), "the books were read once");
    assert_eq!(library_screens(&test), 1, "one library screen");
    plugin.event(Event::Quit);
}
