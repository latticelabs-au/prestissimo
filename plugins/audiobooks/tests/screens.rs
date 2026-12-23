//! The plugin's screens, as building blocks, from its own worker: the sign-in form, the library,
//! a book's page and the questions, against the fake Audiobookshelf (tests/support) through the
//! SDK's test host. The worker never makes the event thread wait: a hanging server holds up no
//! event, and a library of 5,000 books is built and shown within a frame. And the plugin keeps
//! the rules every plugin keeps (`check_rules`).

mod kit;
mod support;

use audiobooks::abs::{Auth, BookSummary, Credentials, Progress};
use audiobooks::library::Library;
use audiobooks::screens::{self, BookPage, Ctx, Held, HeldBook, OnThisPc};
use kit::*;
use prestissimo_plugin::testkit::TestHost;
use prestissimo_plugin::serde_json::json;
use prestissimo_plugin::{Body, Event, HostCall, Plugin, Search};
use std::collections::HashMap;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use support::*;

fn form(values: &[(&str, &str)]) -> Event {
    Event::Form { form: "sign-in".into(), values: values.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>() }
}

#[test]
fn nothing_reaches_the_network_before_the_mode_opens() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    abs.http.clear();
    let mut plugin = plugin(&test);
    // Started is handled: it watches what plays, and nothing more.
    wait_call(&test, "watch", |c| matches!(c, HostCall::Watch { on: true }));
    std::thread::sleep(Duration::from_millis(100));
    assert!(abs.requests().is_empty(), "{:?}", abs.requests());
    assert!(kit::shown(&test.calls()).is_empty(), "nothing is shown before the mode opens");

    plugin.event(Event::ModeOpened);
    let home = wait_shown(&test, "Home", is_home);
    assert!(!abs.requests().is_empty());
    let account = format!("{USER} · {}", abs.url().trim_start_matches("http://"));
    assert_eq!(home.header.as_deref(), Some(format!("Home\t{account}").as_str()), "the view, then the account at the right");
}

#[test]
fn signing_in_keeps_the_sign_in_and_never_the_password() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = TestHost::new();
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let first = wait_shown(&test, "the sign-in form", is_sign_in);
    let Body::Form(f) = &first.body else { unreachable!() };
    assert_eq!(f.title, "Sign in to Audiobookshelf");
    assert_eq!(f.submit, "Sign in");
    assert_eq!(f.fields.iter().map(|f| (f.id.as_str(), f.secret)).collect::<Vec<_>>(), [("server", false), ("username", false), ("password", true)]);
    assert_eq!(f.message.as_deref(), Some("Prestissimo keeps you signed in; your password is never stored."));
    assert_eq!(f.fields[0].hint.as_deref(), Some("https://abs.example.com"), "the example is a hint, not a value");

    // The old checks: every field filled in.
    plugin.event(form(&[("server", abs.url()), ("username", USER), ("password", "")]));
    wait_shown(&test, "the check", |s| matches!(&s.body, Body::Form(f) if f.message.as_deref() == Some("Fill in the server address, your username and your password.")));

    // A wrong password: the form again, with the server and username kept.
    plugin.event(form(&[("server", abs.url()), ("username", USER), ("password", "wrong")]));
    let refused = wait_shown(&test, "the refusal", |s| matches!(&s.body, Body::Form(f) if !f.busy && f.message.as_deref() == Some("That username and password were not accepted.")));
    let Body::Form(f) = &refused.body else { unreachable!() };
    assert_eq!((f.fields[0].value.as_str(), f.fields[1].value.as_str(), f.fields[2].value.as_str()), (abs.url(), USER, ""));

    plugin.event(form(&[("server", abs.url()), ("username", USER), ("password", PASSWORD)]));
    assert!(kit::shown(&test.calls()).iter().any(|s| matches!(&s.body, Body::Form(f) if f.busy && f.message.as_deref().is_some_and(|m| m.starts_with("Signing in to ") && m.ends_with("...")))), "busy while it runs, saying where");
    wait_shown(&test, "Home", is_home);
    let kept = test.host().secret("credentials").expect("the sign-in is kept");
    let credentials = Credentials::from_json(&kept).unwrap();
    assert!(matches!(credentials.auth, Auth::RefreshToken(_)), "{credentials:?}");
    assert!(!kept.contains(PASSWORD));
    let everything = every_form_of_every_call(&test);
    assert!(!everything.contains(PASSWORD), "the password is in no call, screen, log or secret");
    assert!(!format!("{:?}", form(&[("password", PASSWORD)])).contains(PASSWORD), "nor in an event's Debug form");
}

/// Waits for Home, and returns it.
fn home_of(test: &TestHost) -> prestissimo_plugin::Screen {
    wait_shown(test, "Home", is_home)
}

fn shelves_of(screen: &prestissimo_plugin::Screen) -> Vec<prestissimo_plugin::Shelf> {
    match &screen.body {
        Body::Shelves(s) => s.shelves.clone(),
        other => panic!("not shelves: {other:?}"),
    }
}

#[test]
fn the_mode_opens_on_home_with_the_servers_shelves_and_tabs() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let home = home_of(&test);
    assert_eq!(home.tabs.iter().map(|t| (t.key, t.label.as_str(), t.selected)).collect::<Vec<_>>(), [
        ('1', "Home", true),
        ('2', "Library", false),
        ('3', "Series", false),
        ('4', "Authors", false),
        ('5', "Downloads", false)
    ]);
    let shelves = shelves_of(&home);
    assert_eq!(shelves.iter().map(|s| (s.id.as_str(), s.title.as_str(), s.cards.len())).collect::<Vec<_>>(), [("continue-listening", "Continue Listening", 1), ("recently-added", "Recently Added", 3)], "in the order Home keeps; a shelf of authors is left out");
    let card = &shelves[0].cards[0];
    assert_eq!((card.id.as_str(), card.title.as_str(), card.subtitle.as_str()), ("li-00001", "Book 1", "Author 1"));
    assert_eq!(card.detail.as_deref(), Some("9 h 30 min left"), "the time left, from the longer of the place's length and the book's");
    assert!(card.progress.is_some_and(|p| (p - 0.05).abs() < 0.001), "{:?}", card.progress);
    let recent = &shelves[1].cards;
    assert_eq!(recent.iter().map(|c| (c.id.as_str(), c.detail.as_deref().unwrap_or(""))).collect::<Vec<_>>(), [("li-00002", "finished"), ("li-00001", "9 h 30 min left"), ("li-00000", "10 h 0 min")]);
    assert_eq!(home.actions.iter().map(|a| (a.key, a.on_row)).collect::<Vec<_>>(), [('P', true), ('r', false), ('X', false)]);
    // Enter on a card opens the book's page, shown at once from what is known.
    plugin.event(Event::Card { shelves: "home".into(), shelf: "recently-added".into(), card: "li-00000".into() });
    let page = wait_shown(&test, "the page", |s| page_of(s).is_some_and(|p| p.list.id == "book/li-00000"));
    assert_eq!(page.back.as_deref(), Some("home"));
    assert_eq!(page_of(&page).unwrap().title, "Book 0");
}

#[test]
fn the_library_is_a_table_that_s_sorts_and_that_searches_each_book_once() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let screen = open_library(&test, &mut plugin);
    let list = list_of(&screen).unwrap();
    assert_eq!(list.search, Search::Remote, "the Library's search is the plugin's: it answers with sections");
    assert_eq!(list.columns.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["Title", "Author", "Series", "Length", "Left"]);
    assert_eq!(screen.tabs.iter().filter(|t| t.selected).map(|t| t.label.as_str()).collect::<Vec<_>>(), ["Library"]);
    let rows = rows_of(&screen);
    assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["li-00000", "li-00001", "li-00002"], "by title");
    assert_eq!(rows[1].cells, ["Book 1", "Author 1", "Cycle #2", "10 h 0 min", "9 h 30 min left"]);
    assert_eq!(rows[0].cells[4], "", "not started");
    assert_eq!(rows[2].cells[4], "finished");
    assert!(rows.iter().all(|r| r.mark.is_none()), "nothing plays");
    assert_eq!(screen.actions.iter().map(|a| (a.key, a.label.as_str(), a.on_row)).collect::<Vec<_>>(), [
        ('P', "play", true),
        ('s', "sort: title", false),
        ('r', "refresh", false),
        ('X', "sign out", false)
    ]);
    // A local search matches each book once, in its title, author and series (its cells).
    let found = |query: &str| -> Vec<String> {
        let words: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_owned).collect();
        rows.iter().filter(|r| words.iter().all(|w| r.cells.join(" ").to_lowercase().contains(w.as_str()))).map(|r| r.id.clone()).collect()
    };
    assert_eq!(found("cycle #3"), ["li-00002"], "the series and its number are searched");
    assert_eq!(found("author cycle"), ["li-00000", "li-00001", "li-00002"], "the author and the series are searched");
    assert_eq!(found("reader"), Vec::<String>::new(), "a narrator is not in a cell");

    // s goes through the sorts, the same table each time under the same list id.
    let sorted = |plugin: &mut audiobooks::Audiobooks, label: &str| {
        plugin.event(Event::Action { key: 's', row: None });
        let screen = wait_shown(&test, label, |s| is_library(s) && s.actions.iter().any(|a| a.label == label));
        rows_of(&screen).iter().map(|r| r.id.clone()).collect::<Vec<_>>()
    };
    assert_eq!(sorted(&mut plugin, "sort: author"), ["li-00000", "li-00001", "li-00002"]);
    assert_eq!(sorted(&mut plugin, "sort: series"), ["li-00000", "li-00001", "li-00002"], "Cycle #1, #2, #3");
    assert_eq!(sorted(&mut plugin, "sort: recently added"), ["li-00002", "li-00001", "li-00000"], "newest first");
    assert_eq!(sorted(&mut plugin, "sort: length"), ["li-00000", "li-00001", "li-00002"]);
    assert_eq!(sorted(&mut plugin, "sort: title"), ["li-00000", "li-00001", "li-00002"], "round again");
}

#[test]
fn series_and_authors_have_their_tables_and_pages() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);

    plugin.event(Event::Action { key: '3', row: None });
    let series = wait_shown(&test, "the series", |s| matches!(&s.body, Body::List(l) if l.id == "series"));
    assert_eq!(list_of(&series).unwrap().columns.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["Series", "Books", "Finished"]);
    assert_eq!(rows_of(&series).iter().map(|r| r.cells.clone()).collect::<Vec<_>>(), [["Cycle", "3", "1"]]);
    plugin.event(Event::Row { list: "series".into(), row: "Cycle".into() });
    let page = wait_shown(&test, "the series page", |s| page_of(s).is_some_and(|p| p.list.id == "series-page"));
    let p = page_of(&page).unwrap();
    assert_eq!((p.title.as_str(), p.byline.as_deref()), ("Cycle", Some("3 books · 1 finished")));
    assert_eq!(p.list.sections[0].rows.iter().map(|r| (r.id.as_str(), r.cells[0].as_str(), r.cells[1].as_str(), r.cells[4].as_str())).collect::<Vec<_>>(), [
        ("li-00000", "1", "Book 0", ""),
        ("li-00001", "2", "Book 1", "9 h 30 min left"),
        ("li-00002", "3", "Book 2", "finished")
    ]);
    assert_eq!(page.back.as_deref(), Some("series"));
    plugin.event(Event::Back);
    wait_shown(&test, "the series again", |s| matches!(&s.body, Body::List(l) if l.id == "series"));

    plugin.event(Event::Action { key: '4', row: None });
    let authors = wait_shown(&test, "the authors", |s| matches!(&s.body, Body::List(l) if l.id == "authors"));
    assert_eq!(rows_of(&authors).iter().map(|r| r.cells.clone()).collect::<Vec<_>>(), [["Author 0", "1"], ["Author 1", "1"], ["Author 2", "1"]]);
    plugin.event(Event::Row { list: "authors".into(), row: "Author 1".into() });
    let page = wait_shown(&test, "the author's page", |s| matches!(&s.body, Body::Shelves(sh) if sh.id == "author"));
    assert!(page.header.as_deref().is_some_and(|h| h.starts_with("Authors › Author 1  1 book")), "{:?}", page.header);
    let shelves = shelves_of(&page);
    assert_eq!(shelves.iter().map(|s| (s.title.as_str(), s.cards.iter().map(|c| c.title.as_str()).collect::<Vec<_>>())).collect::<Vec<_>>(), [("Cycle", vec!["2. Book 1"])], "a shelf for the series");
    plugin.event(Event::Card { shelves: "author".into(), shelf: "series/Cycle".into(), card: "li-00001".into() });
    let page = wait_shown(&test, "the book's page", |s| page_of(s).is_some_and(|p| p.list.id == "book/li-00001"));
    assert_eq!(page.back.as_deref(), Some("author"));
    // Tab 2 from a page goes to the library's first page.
    plugin.event(Event::Action { key: '2', row: None });
    wait_shown(&test, "the library", is_library);
}

#[test]
fn a_books_page_shows_what_is_known_at_once_then_its_chapters_place_and_download_line() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    abs.with(|s| s.delay = Some(Duration::from_millis(400)));
    let started = Instant::now();
    plugin.event(Event::Row { list: "library".into(), row: "li-00001".into() });
    // At once: from the library, without the chapters.
    let early = wait_shown(&test, "the page", |s| page_of(s).is_some_and(|p| p.list.id == "book/li-00001"));
    assert!(started.elapsed() < Duration::from_millis(300), "{:?}", started.elapsed());
    let p = page_of(&early).unwrap();
    assert_eq!(p.title, "Book 1");
    assert_eq!(p.info, ["10 h 0 min · 12 chapters · 9 h 30 min left"]);
    assert_eq!(p.status.as_deref(), Some("Reading the chapters..."));
    assert!(p.list.sections.is_empty(), "no rows are drawn while the chapters are read");
    // Then filled in.
    let screen = wait_shown(&test, "the chapters", |s| page_of(s).is_some_and(|p| p.title == "The Lost Way" && p.list.sections.first().is_some_and(|s| !s.rows.is_empty())));
    let page = page_of(&screen).unwrap();
    assert_eq!(page.byline.as_deref(), Some("Smith, Jr., Anne, Bo Li · read by Reader One · Wanderers #1 · 2014"));
    assert_eq!(page.info, ["50 min · 3 chapters · 30 min left"]);
    assert_eq!(page.actions.as_deref(), Some("▶ Resume (P)   ↓ Download (D)"), "the keys are in the action line, not in sentences");
    assert_eq!(page.list.columns.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["#", "Chapter", "Length"], "a chapter table with headings");
    assert_eq!(page.status.as_deref(), Some("Chapter 2 of 3"));
    assert_eq!(page.list.id, "book/li-00001");
    assert_eq!(page.list.cursor.as_deref(), Some("1"), "the cursor at the place");
    let rows = &page.list.sections[0].rows;
    // Started and not playing: the cursor at the place, and no mark, as nothing is heard.
    assert_eq!(rows.iter().map(|r| (r.cells.iter().map(String::as_str).collect::<Vec<_>>(), r.mark.as_deref())).collect::<Vec<_>>(), [
        (vec!["1", "One", "16:40"], None),
        (vec!["2", "Two", "16:40"], None),
        (vec!["3", "Three", "16:40"], None)
    ]);
    assert_eq!(screen.back.as_deref(), Some("library"));
    assert_eq!(screen.actions.iter().map(|a| (a.key, a.label.as_str())).collect::<Vec<_>>(), [('P', "resume"), ('D', "download")]);
    abs.with(|s| s.delay = None);

    plugin.event(Event::Back);
    wait_shown(&test, "the library again", is_library);
}

#[test]
fn a_place_at_or_past_the_end_reads_finished_and_a_place_without_a_length_reads_its_time_left() {
    let abs = FakeAbs::start();
    with_books_to_play(&abs);
    abs.with(|s| {
        s.progress = vec![
            // Saved without a length of its own.
            progress_entry("li-00000", 1800.0, false, None),
            // Within the margin of the end of the book (36,000.25 s), and past it.
            progress_entry("li-00001", 35_995.0, false, None),
            progress_entry("li-00002", 40_000.0, false, None),
        ];
        for p in &mut s.progress {
            p["duration"] = 0.into();
        }
    });
    let test = signed_in(&abs);
    answer_as_player(&test);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let screen = open_library(&test, &mut plugin);
    let left: Vec<String> = rows_of(&screen).iter().map(|r| r.cells[4].clone()).collect();
    assert_eq!(left, ["9 h 30 min left", "finished", "finished"], "never 0 s left");
    assert!(kit::shown(&test.calls()).iter().filter(|s| is_home(s)).all(|s| !format!("{s:?}").contains("0 s left")), "Home never says 0 s left");
    // P on a book at its end starts it again.
    plugin.event(Event::Action { key: 'P', row: Some("li-00001".into()) });
    wait_call(&test, "the play", |c| matches!(c, HostCall::Play(_)));
    assert_eq!(plays(&test)[0].at, 0.0, "from the start");
    // Its page says finished, and offers play.
    plugin.event(Event::Row { list: "library".into(), row: "li-00002".into() });
    let screen = wait_shown(&test, "the finished book's page", |s| page_of(s).is_some_and(|p| p.list.id == "book/li-00002" && p.status.as_deref() == Some("Finished.")));
    assert_eq!(screen.actions[0].label, "play");
}

#[test]
fn signing_out_is_asked_first() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    plugin.event(Event::Action { key: 'X', row: None });
    wait_call(&test, "the question", |c| matches!(c, HostCall::Ask { id, question } if id == "sign-out" && question == "Sign out of Audiobookshelf?"));
    plugin.event(Event::Answer { id: "sign-out".into(), yes: false });
    plugin.event(Event::Action { key: 'r', row: None });
    std::thread::sleep(Duration::from_millis(200));
    assert!(abs.requests_to("/logout").is_empty(), "a no keeps the sign-in");
    assert!(test.host().secret("credentials").is_some());

    plugin.event(Event::Action { key: 'X', row: None });
    plugin.event(Event::Answer { id: "sign-out".into(), yes: true });
    let form = wait_shown(&test, "the sign-in form", is_sign_in);
    assert!(matches!(&form.body, Body::Form(f) if f.fields.iter().all(|f| f.value.is_empty())), "{form:?}");
    eventually("signed out on the server", || abs.requests_to("/logout").len() == 1);
    assert_eq!(test.host().secret("credentials"), None, "and on this PC");
}

#[test]
fn an_answer_after_the_sign_in_was_lost_does_nothing() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    plugin.event(Event::Action { key: 'X', row: None });
    wait_call(&test, "the question", |c| matches!(c, HostCall::Ask { id, .. } if id == "sign-out"));
    // The sign-in stops working everywhere, and a refresh finds out.
    abs.sign_out_everywhere();
    plugin.event(Event::Action { key: 'r', row: None });
    let lost = wait_shown(&test, "the sign-in form", |s| matches!(&s.body, Body::Form(f) if f.message.as_deref() == Some("Sign in again.")));
    assert!(matches!(&lost.body, Body::Form(f) if f.fields[0].value == abs.url() && f.fields[1].value == USER), "{lost:?}");
    // The question left open is forgotten: a late yes signs nothing out.
    let before = test.calls().len();
    plugin.event(Event::Answer { id: "sign-out".into(), yes: true });
    plugin.event(Event::Action { key: 'r', row: None });
    std::thread::sleep(Duration::from_millis(200));
    assert!(abs.requests_to("/logout").is_empty());
    assert!(test.host().secret("credentials").is_some());
    assert!(test.calls()[before..].iter().all(|c| !matches!(c, HostCall::SetSecret { .. })), "{:?}", &test.calls()[before..]);
}

#[test]
fn events_return_at_once_while_the_server_hangs() {
    // A server that takes connections and never answers.
    let hanging = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server = format!("http://{}", hanging.local_addr().unwrap());
    let test = TestHost::new();
    let credentials = Credentials { server: server.clone(), username: "alice".into(), auth: Auth::RefreshToken("rt".into()) };
    test.host().set_secret("credentials", Some(&credentials.to_json()));
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    wait_shown(&test, "loading", |s| is_loading(s));

    let _budget = budget_lock();
    let events = [
        Event::Action { key: 'r', row: None },
        Event::Row { list: "library".into(), row: "li-1".into() },
        Event::Back,
        Event::ModeClosed,
        Event::ModeOpened,
        Event::Action { key: 'P', row: Some("li-1".into()) },
        Event::Player(prestissimo_plugin::PlayerEvent::Position { at: 10.0 }),
    ];
    let mut worst = Duration::ZERO;
    for i in 0..1_000 {
        let event = events[i % events.len()].clone();
        let started = Instant::now();
        plugin.event(event);
        worst = worst.max(started.elapsed());
    }
    println!("1,000 events while the server hangs: the slowest returned in {worst:?} (budget 1 ms)");
    assert!(worst < Duration::from_millis(1), "{worst:?}");
    // The worker answered what needs no server at once (a page opening, waiting for its book)
    // until a play held it up on the server.
    wait_call(&test, "the page opening", |c| matches!(c, HostCall::Show(s) if text_of(s).contains("Opening the book...")));
    // Quit still returns within its limit, with the worker held up.
    let started = Instant::now();
    plugin.event(Event::Quit);
    let took = started.elapsed();
    println!("Quit with the worker held up by the server returned in {took:?} (limit 1.8 s)");
    assert!(took < Duration::from_millis(1_900), "{took:?}");
    drop(hanging);
}

fn book(n: usize) -> BookSummary {
    BookSummary {
        id: format!("li-{n:05}"),
        library_id: "lib-books".into(),
        title: format!("The Book of Things {n}"),
        subtitle: None,
        authors: vec![format!("Author {}", n % 400)],
        narrators: vec!["A Reader".into()],
        series: vec![audiobooks::abs::SeriesPosition { name: format!("Series {}", n / 8), sequence: Some((n % 8 + 1).to_string()) }],
        duration: 36_000.0,
        added_at_ms: n as i64,
        updated_at_ms: 0,
        has_cover: false,
        num_tracks: 1,
        num_chapters: 4,
        missing: false,
    }
}

fn place(id: &str, at: f64) -> Progress {
    Progress {
        item_id: id.into(),
        current_time: at,
        duration: 36_000.0,
        progress: at / 36_000.0,
        is_finished: false,
        finished_at_ms: None,
        started_at_ms: None,
        last_update_ms: 0,
        hidden_from_continue_listening: false,
    }
}

/// The largest plausible library: 5,000 books, 300 of them started. Each tab built as a screen,
/// written as JSON and read back as the player reads it, whole, in one frame: the worst of 20.
/// Also the pages that group books (an author who holds every book in 5,000 one-book series, a
/// series of 5,000 books) and a Downloads tab of 5,000 books. (What a key costs the player on its
/// own thread, with the frame drawn, is measured in the player's tests:
/// `tabs_shelves_and_tables_hold_a_frame_at_5000_books`.)
#[test]
fn every_tab_of_5000_books_is_published_within_a_frame() {
    let books: Vec<BookSummary> = (0..5_000).map(book).collect();
    let places: HashMap<String, Progress> = books.iter().take(300).map(|b| (b.id.clone(), place(&b.id, 1000.0))).collect();
    let started = Instant::now();
    let library = Library::new(books.clone());
    println!("5,000 books sorted five ways, grouped into series and authors, once: {:?}", started.elapsed());
    assert_eq!((library.series.len(), library.authors.len()), (625, 400));
    // One author with all 5,000 books, each in a series of its own: the worst case for a page.
    let prolific = Library::new(
        books
            .iter()
            .enumerate()
            .map(|(i, b)| BookSummary { authors: vec!["Various".into()], series: vec![audiobooks::abs::SeriesPosition { name: format!("Series {i}"), sequence: Some("1".into()) }], ..b.clone() })
            .collect(),
    );
    // And one series of all 5,000 books.
    let long_series = Library::new(books.iter().map(|b| BookSummary { series: vec![audiobooks::abs::SeriesPosition { name: "Long".into(), sequence: Some(b.id.len().to_string()) }], ..b.clone() }).collect());
    let jobs: Vec<prestissimo_plugin::DownloadStatus> = books.iter().map(|b| prestissimo_plugin::DownloadStatus { job: b.id.clone(), state: prestissimo_plugin::DownloadState::Whole, done: 3000, total: 3000, waiting: false }).collect();
    let shelves: Vec<audiobooks::abs::PersonalShelf> = ["continue-listening", "recently-added", "listen-again"].iter().map(|id| audiobooks::abs::PersonalShelf { id: (*id).into(), label: (*id).into(), books: books[..30].to_vec() }).collect();
    let test = TestHost::new();
    let host = test.host();
    let _budget = budget_lock();
    let here = |id: &str| if id == "li-00007" { OnThisPc::Whole } else { OnThisPc::Nothing };
    let held = HeldBook { id: "li-00003", state: Held::Playing, at: 1000.0 };
    let ctx = Ctx { header: "alice · books.example", held: Some(held), places: &places, here: &here, note: None, failed: &HashMap::new(), library: None };
    let screens: Vec<(&str, Box<dyn Fn() -> prestissimo_plugin::Screen>)> = vec![
        ("Home", Box::new(|| screens::home(&ctx, &shelves))),
        ("Library", Box::new(|| screens::library_table(&ctx, &library, audiobooks::library::Sort::Title))),
        ("Library by length", Box::new(|| screens::library_table(&ctx, &library, audiobooks::library::Sort::Length))),
        ("Series", Box::new(|| screens::series_table(&ctx, &library))),
        ("Authors", Box::new(|| screens::authors_table(&ctx, &library))),
        ("Downloads", Box::new(|| screens::downloads_table(&ctx, &jobs, Some(&library)))),
        ("an author of every book", Box::new(|| screens::author_page(&ctx, &prolific, "Various", "authors"))),
        ("a series of every book", Box::new(|| screens::series_page(&ctx, &long_series, "Long", "series"))),
    ];
    for (name, build) in &screens {
        // Once untimed: the first pass also pays for the allocator's first growth.
        host.show(build());
        // 20 whole publishes: building the screen, writing it as JSON and reading it back.
        let mut took: Vec<Duration> = (0..20)
            .map(|_| {
                let started = Instant::now();
                let json = prestissimo_plugin::serde_json::to_vec(&build()).unwrap();
                let read: prestissimo_plugin::Screen = prestissimo_plugin::serde_json::from_slice(&json).unwrap();
                drop(read);
                started.elapsed()
            })
            .collect();
        took.sort();
        println!("{name} of 5,000 books: built, written and read back in {:?} (median of 20, worst {:?}); budget 16 ms", took[10], took[19]);
        assert!(took[19] < Duration::from_millis(16), "{name}: {:?}", took[19]);
    }
    let calls = test.calls();
    let screen = kit::shown(&calls).into_iter().find(is_library).unwrap();
    let marked: Vec<(&str, Option<&str>)> = rows_of_ref(&screen).into_iter().filter(|(_, mark)| mark.is_some()).collect();
    assert_eq!(marked, [("li-00003", Some("▶")), ("li-00007", Some("↓"))]);
}

fn rows_of_ref(screen: &prestissimo_plugin::Screen) -> Vec<(&str, Option<&str>)> {
    list_of(screen).unwrap().sections.iter().flat_map(|s| &s.rows).map(|r| (r.id.as_str(), r.mark.as_deref())).collect()
}

/// The rules every plugin keeps, as the template's example checks them: quick events, a screen
/// (the sign-in form) within a second of the mode opening, a Pause reflected at once, and a quit
/// within 2 seconds.
#[test]
fn it_keeps_the_rules() {
    let _budget = budget_lock();
    assert_eq!(prestissimo_plugin::testkit::check_rules::<audiobooks::Audiobooks>(&TestHost::new(), true), Ok(()));
}

/// Nothing downloaded: the title row counts "0 books", and the next step is the list's own, which
/// Prestissimo draws under "Nothing here yet" as it does for Apple Music's empty lists.
#[test]
fn an_empty_downloads_tab_gives_its_next_step_to_the_list_not_the_title_row() {
    let places = std::collections::HashMap::new();
    let here = |_: &str| OnThisPc::Nothing;
    let ctx = Ctx { header: "alice · books.example", held: None, places: &places, here: &here, note: None, failed: &HashMap::new(), library: None };
    let screen = screens::downloads_table(&ctx, &[], None);
    let prestissimo_plugin::Body::List(list) = &screen.body else { panic!("a list") };
    assert!(list.sections.iter().all(|s| s.rows.is_empty()));
    assert_eq!(list.empty.join(" "), "D on a book's page downloads it");
    assert!(!format!("{:?}", screen.header).contains("nothing yet"), "{:?}", screen.header);
}

// ---- a read that failed says so, in place of "Loading..." (#42) and on a book's page (#73) ----

/// Waits for a screen that says why, not "Loading...", with `why` in its text.
fn wait_failure(test: &TestHost, why: &str) -> prestissimo_plugin::Screen {
    wait_shown(test, why, |s| !s.loading && matches!(&s.body, Body::Text(_)) && text_of(s).contains(why))
}

#[test]
fn a_library_that_cannot_load_says_why_and_r_tries_again() {
    let abs = FakeAbs::start();
    // The default fake has no library at all.
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let failure = wait_failure(&test, "The server has no book library.");
    assert!(text_of(&failure).contains("r tries again"), "{}", text_of(&failure));
    assert!(!failure.loading);
    assert_eq!(failure.tabs.iter().filter(|t| t.selected).map(|t| t.label.as_str()).collect::<Vec<_>>(), ["Home"], "the tabs stay");
    assert!(failure.header.as_deref().is_some_and(|h| h.starts_with("Home\t")), "{:?}", failure.header);
    assert_eq!(failure.actions.iter().map(|a| (a.key, a.label.as_str())).collect::<Vec<_>>(), [('r', "refresh"), ('X', "sign out")]);
    // The same on every tab that needs the books, and still shown after another event.
    plugin.event(Event::Action { key: '2', row: None });
    let library = wait_shown(&test, "the failure on Library", |s| !s.loading && text_of(s).contains("The server has no book library.") && s.tabs.iter().any(|t| t.selected && t.label == "Library"));
    assert_eq!(library.tabs.iter().filter(|t| t.selected).map(|t| t.label.as_str()).collect::<Vec<_>>(), ["Library"]);
    for key in ['3', '4'] {
        plugin.event(Event::Action { key, row: None });
        wait_shown(&test, "the failure on each tab", |s| !s.loading && text_of(s).contains("r tries again") && s.tabs.iter().any(|t| t.selected && t.key == key));
    }
    plugin.event(Event::Action { key: '1', row: None });
    wait_shown(&test, "the failure on Home", |s| !s.loading && text_of(s).contains("r tries again") && s.tabs.iter().any(|t| t.selected && t.label == "Home"));
    assert!(notices(&test).is_empty(), "the screen says it: {:?}", notices(&test));

    // The server has a library now: r shows Loading... again, then Home.
    with_library(&abs);
    let before = kit::shown(&test.calls()).len();
    plugin.event(Event::Action { key: 'r', row: None });
    let home = wait_shown(&test, "Home", is_home);
    assert!(!shelves_of(&home).is_empty());
    let after = kit::shown(&test.calls());
    assert!(after[before..].iter().any(is_loading), "Loading... shows while it reads again");
    plugin.event(Event::Action { key: '2', row: None });
    wait_shown(&test, "the library", is_library);
}

#[test]
fn a_server_that_cannot_be_reached_says_so_on_the_tab() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    drop(abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let failure = wait_failure(&test, "could not be reached");
    assert!(text_of(&failure).contains("r tries again"), "{}", text_of(&failure));
}

#[test]
fn shelves_that_fail_mark_home_alone_and_the_books_still_show() {
    let abs = FakeAbs::start();
    with_library(&abs);
    abs.with(|s| s.personalized_fails = 1);
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let failure = wait_shown(&test, "Home failed", |s| !s.loading && text_of(s).contains("r tries again"));
    assert!(text_of(&failure).contains("503") || text_of(&failure).len() > "r tries again".len() + 3, "{}", text_of(&failure));
    assert!(notices(&test).is_empty(), "{:?}", notices(&test));
    plugin.event(Event::Action { key: '2', row: None });
    let table = wait_shown(&test, "the table", is_library);
    assert_eq!(rows_of(&table).len(), 3);
    // r reads again: the shelves come now.
    plugin.event(Event::Action { key: '1', row: None });
    wait_shown(&test, "Home failed", |s| !s.loading && text_of(s).contains("r tries again") && s.tabs.iter().any(|t| t.selected && t.label == "Home"));
    plugin.event(Event::Action { key: 'r', row: None });
    wait_shown(&test, "Home", is_home);
}

#[test]
fn a_book_that_cannot_be_read_keeps_its_page_and_r_reads_it_again() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    // Book 0 is in the library, but the server answers 404 for its page.
    plugin.event(Event::Row { list: "library".into(), row: "li-00000".into() });
    let page = wait_shown(&test, "the failed page", |s| page_of(s).is_some_and(|p| p.status.as_deref().is_some_and(|t| t.contains("could not be read"))));
    let p = page_of(&page).unwrap();
    assert_eq!(p.title, "Book 0", "what is known stays");
    assert!(p.status.as_deref().unwrap().starts_with("The chapters could not be read: "), "{:?}", p.status);
    assert!(!p.status.as_deref().unwrap().contains(".."), "{:?}", p.status);
    assert!(page.actions.iter().any(|a| (a.key, a.label.as_str()) == ('r', "try again")), "{:?}", page.actions);
    assert!(page.actions.iter().any(|a| a.key == 'P') && page.actions.iter().any(|a| a.key == 'D'));
    assert!(p.list.sections.is_empty());
    assert!(notices(&test).is_empty(), "{:?}", notices(&test));
    // Still there after another event.
    plugin.event(Event::Player(prestissimo_plugin::PlayerEvent::Position { at: 5.0 }));
    plugin.event(Event::ModeClosed);
    plugin.event(Event::ModeOpened);
    std::thread::sleep(Duration::from_millis(100));
    assert!(last_shown(&test).and_then(|s| page_of(&s).and_then(|p| p.status.clone())).is_some_and(|t| t.contains("could not be read")));

    // The server has it now: r reads it again.
    abs.with(|s| s.books.insert("li-00000".into(), expanded_book("li-00000")));
    let before = kit::shown(&test.calls()).len();
    plugin.event(Event::Action { key: 'r', row: None });
    let page = wait_shown(&test, "the chapters", |s| page_of(s).is_some_and(|p| p.title == "The Lost Way" && !p.list.sections.is_empty()));
    assert_eq!(page_of(&page).unwrap().list.sections[0].rows.len(), 3);
    assert!(kit::shown(&test.calls())[before..].iter().any(|s| page_of(s).is_some_and(|p| p.status.as_deref() == Some("Reading the chapters..."))), "the status goes back to reading");
    assert!(!page.actions.iter().any(|a| a.key == 'r'));
}

#[test]
fn a_book_the_library_does_not_know_says_why_and_r_tries_again() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    plugin.event(Event::Row { list: "library".into(), row: "li-99999".into() });
    let failure = wait_shown(&test, "the failure", |s| !s.loading && matches!(&s.body, Body::Text(_)) && text_of(s).contains("r tries again"));
    assert_eq!(failure.back.as_deref(), Some("library"), "Esc goes back");
    assert!(text_of(&failure).lines().next().is_some_and(|l| !l.is_empty() && l != "r tries again"), "{}", text_of(&failure));
    abs.with(|s| s.books.insert("li-99999".into(), expanded_book("li-99999")));
    plugin.event(Event::Action { key: 'r', row: None });
    wait_shown(&test, "the page", |s| page_of(s).is_some_and(|p| p.title == "The Lost Way"));
    plugin.event(Event::Back);
    wait_shown(&test, "the library", is_library);
}

// ---- a book with no chapters, and chapter names (#64, #62) ----

#[test]
fn a_book_with_no_chapters_is_one_row_that_enter_plays_from_the_place() {
    let abs = FakeAbs::start();
    with_books_to_play(&abs);
    abs.with(|s| s.books.get_mut("li-00001").unwrap()["media"]["chapters"] = json!([]));
    let test = signed_in(&abs);
    answer_as_player(&test);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    plugin.event(Event::Row { list: "library".into(), row: "li-00001".into() });
    let screen = wait_shown(&test, "the page", |s| page_of(s).is_some_and(|p| p.title == "The Lost Way" && !p.list.sections.is_empty()));
    let page = page_of(&screen).unwrap();
    let rows = &page.list.sections[0].rows;
    assert_eq!(rows.iter().map(|r| (r.id.as_str(), r.cells.iter().map(String::as_str).collect::<Vec<_>>())).collect::<Vec<_>>(), [("whole", vec!["1", "The Lost Way", "50:00"])]);
    assert_eq!(page.list.cursor.as_deref(), Some("whole"));
    assert!(!page.info[0].contains("chapters"), "{:?}", page.info);
    plugin.event(Event::Row { list: "book/li-00001".into(), row: "whole".into() });
    wait_call(&test, "the play", |c| matches!(c, HostCall::Play(_)));
    assert_eq!(plays(&test)[0].at, 1800.0, "from the place, as P does");
}

#[test]
fn chapters_named_by_their_number_read_chapter_n_on_the_page() {
    let abs = FakeAbs::start();
    with_library(&abs);
    abs.with(|s| {
        s.books.get_mut("li-00001").unwrap()["media"]["chapters"] = json!([
            { "id": 0, "start": 0.0, "end": 1000.0, "title": "001" },
            { "id": 1, "start": 1000.0, "end": 2000.0, "title": "" },
            { "id": 2, "start": 2000.0, "end": 3000.5, "title": "Epilogue" }
        ])
    });
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    plugin.event(Event::Row { list: "library".into(), row: "li-00001".into() });
    let screen = wait_shown(&test, "the page", |s| page_of(s).is_some_and(|p| p.title == "The Lost Way" && !p.list.sections.is_empty()));
    let titles: Vec<&str> = page_of(&screen).unwrap().list.sections[0].rows.iter().map(|r| r.cells[1].as_str()).collect();
    assert_eq!(titles, ["Chapter 1", "Chapter 2", "Epilogue"]);
}

// ---- marks, labels and empty lists (#75, #46, #50) ----

#[test]
fn a_finished_book_opens_on_chapter_one_with_no_mark() {
    let abs = FakeAbs::start();
    with_library(&abs);
    abs.with(|s| {
        let mut finished = expanded_book("li-00002");
        finished["userMediaProgress"]["isFinished"] = json!(true);
        finished["userMediaProgress"]["currentTime"] = json!(3000.5);
        s.books.insert("li-00002".into(), finished);
    });
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    plugin.event(Event::Row { list: "library".into(), row: "li-00002".into() });
    let screen = wait_shown(&test, "the finished page", |s| page_of(s).is_some_and(|p| p.title == "The Lost Way" && !p.list.sections.is_empty() && p.status.as_deref() == Some("Finished.")));
    let page = page_of(&screen).unwrap();
    assert_eq!(page.list.cursor.as_deref(), Some("0"));
    assert!(page.list.sections[0].rows.iter().all(|r| r.mark.is_none()), "{:?}", page.list.sections[0].rows);
    assert_eq!(screen.actions[0].label, "play", "P starts it again");
}

fn page_keys(here: OnThisPc, held: Option<HeldBook<'_>>) -> (Vec<(char, String)>, Option<String>) {
    let summary = book(1);
    let place = Progress { current_time: 1800.0, ..place("li-00001", 0.0) };
    let screen = screens::book_page(&BookPage { account: "alice · books.example", summary: &summary, book: None, place: Some(&place), held, here, back: "library", tab: screens::Tab::Library, failure: None });
    let line = page_of(&screen).and_then(|p| p.actions.clone());
    (screen.actions.iter().map(|a| (a.key, a.label.clone())).collect(), line)
}

/// One action per key, the same words in the hint row and the action line, in every state of a
/// download. `D` never removes; `x` removes the download whenever any of it is here; `P` is not
/// offered while the book plays here.
#[test]
fn the_pages_keys_say_the_same_words_in_the_hints_and_the_action_line_in_every_state() {
    let k = |keys: &[(char, &str)]| keys.iter().map(|(c, l)| (*c, l.to_string())).collect::<Vec<_>>();
    let cases: [(OnThisPc, &[(char, &str)], &str); 5] = [
        (OnThisPc::Nothing, &[('P', "resume"), ('D', "download")], "▶ Resume (P)   ↓ Download (D)"),
        (OnThisPc::Partial(10), &[('P', "resume"), ('D', "carry on"), ('x', "remove download")], "▶ Resume (P)   ↓ Carry on (D)   ✕ Remove download (x)"),
        (OnThisPc::Downloading { done: 1, total: 2, waiting: false }, &[('P', "resume"), ('D', "stop download"), ('x', "remove download")], "▶ Resume (P)   ↓ Stop download (D)   ✕ Remove download (x)"),
        (OnThisPc::Waiting, &[('P', "resume"), ('D', "cancel download"), ('x', "remove download")], "▶ Resume (P)   ↓ Cancel download (D)   ✕ Remove download (x)"),
        (OnThisPc::Whole, &[('P', "resume"), ('x', "remove download")], "▶ Resume (P)   ✕ Remove download (x)"),
    ];
    for (here, keys, line) in cases {
        let (actions, shown_line) = page_keys(here, None);
        assert_eq!(actions, k(keys), "{here:?}");
        assert_eq!(shown_line.as_deref(), Some(line), "{here:?}");
    }
    // Playing here: no P in the hints and none in the line; Space, the player's, pauses it.
    let playing = HeldBook { id: "li-00001", state: Held::Playing, at: 1900.0 };
    let (actions, line) = page_keys(OnThisPc::Nothing, Some(playing));
    assert_eq!(actions, k(&[('D', "download")]));
    assert_eq!(line.as_deref(), Some("↓ Download (D)"));
    let (actions, line) = page_keys(OnThisPc::Whole, Some(playing));
    assert_eq!(actions, k(&[('x', "remove download")]));
    assert_eq!(line.as_deref(), Some("✕ Remove download (x)"));
    // Held and paused: resume. Another book held: this one is its own.
    let paused = HeldBook { state: Held::Paused, ..playing };
    assert_eq!(page_keys(OnThisPc::Nothing, Some(paused)).0, k(&[('P', "resume"), ('D', "download")]));
    let other = HeldBook { id: "li-00009", ..playing };
    assert_eq!(page_keys(OnThisPc::Nothing, Some(other)).0, k(&[('P', "resume"), ('D', "download")]));
}

/// A library with no books says what to do, and offers no `P` for a row that is not there.
#[test]
fn an_empty_library_gives_its_next_step_to_the_list() {
    let abs = FakeAbs::start();
    with_library(&abs);
    abs.with(|s| s.items = Vec::new());
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let screen = open_library(&test, &mut plugin);
    let list = list_of(&screen).unwrap();
    assert!(list.sections.iter().all(|s| s.rows.is_empty()));
    assert_eq!(list.empty, ["Books added on the server", "show here after r"]);
    assert!(screen.header.as_deref().is_some_and(|h| h.contains("0 books")), "{:?}", screen.header);
    plugin.event(Event::Action { key: '3', row: None });
    let series = wait_shown(&test, "the series", |s| matches!(&s.body, Body::List(l) if l.id == "series"));
    assert_eq!(list_of(&series).unwrap().empty, ["Books in a series on the server", "show here after r"]);
    plugin.event(Event::Action { key: '4', row: None });
    let authors = wait_shown(&test, "the authors", |s| matches!(&s.body, Body::List(l) if l.id == "authors"));
    assert_eq!(list_of(&authors).unwrap().empty, ["Books added on the server", "show their authors here after r"]);
}

/// Back from a book's page publishes the plain library again, with no cursor of its own: the
/// player puts the row, the scroll and the search back (see its `back_returns_to_the_row_and_the_search_it_left`),
/// so the plugin needs nothing for it.
#[test]
fn back_from_a_page_publishes_the_library_and_leaves_the_place_to_the_player() {
    let abs = FakeAbs::start();
    with_library(&abs);
    abs.with(|s| s.items = (0..40).map(list_item).collect());
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let library = open_library(&test, &mut plugin);
    let books = rows_of(&library);
    assert!(books.len() >= 30, "{}", books.len());
    let id = books[29].id.clone();
    plugin.event(Event::Row { list: "library".into(), row: id.clone() });
    let page = wait_shown(&test, "the book's page", |s| page_of(s).is_some());
    assert_eq!(page.back.as_deref(), Some("library"));
    let before = kit::shown(&test.calls()).len();
    plugin.event(Event::Back);
    let again = wait_shown(&test, "the library again", |s| is_library(s));
    assert!(kit::shown(&test.calls()).len() > before);
    assert_eq!(list_of(&again).unwrap().cursor, None, "the plugin sets no cursor: the player keeps the row {id}");
    assert_eq!(rows_of(&again).len(), books.len());
}

/// A server that moved its address: the Library says so in its title row, in words, and the
/// note stays through a key until a read works. Never a path or an address of this PC.
#[test]
fn a_moved_server_is_a_note_in_the_title_row_that_survives_a_key() {
    let abs = FakeAbs::start();
    with_library(&abs);
    abs.with(|s| s.redirect_to = Some("https://abs.example.com".into()));
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let failure = wait_shown(&test, "the failure", |s| !s.loading && matches!(&s.body, Body::Text(_)) && text_of(s).contains("moved"));
    assert!(text_of(&failure).contains("Audiobookshelf moved to abs.example.com: change it in Audiobooks' settings."), "{}", text_of(&failure));
    assert!(failure.header.as_deref().is_some_and(|h| h.starts_with("Home  address wrong\t")), "{:?}", failure.header);
    assert!(notices(&test).is_empty(), "the screen says it: {:?}", notices(&test));
    // A key later: the Library's own failure has the note too.
    plugin.event(Event::Action { key: '2', row: None });
    let library = wait_shown(&test, "the Library's failure", |s| !s.loading && text_of(s).contains("moved") && s.tabs.iter().any(|t| t.selected && t.label == "Library"));
    assert!(library.header.as_deref().is_some_and(|h| h.starts_with("Library  address wrong\t")), "{:?}", library.header);
    for screen in kit::shown(&test.calls()) {
        // The body says it in words: the account in the title row is the user's own address.
        let text = text_of(&screen);
        assert!(!text.contains("127.0.0.1") && !text.contains("http://"), "{text}");
    }
    // The server answers again: the note clears.
    abs.with(|s| s.redirect_to = None);
    plugin.event(Event::Action { key: 'r', row: None });
    let library = wait_shown(&test, "the library", is_library);
    assert!(!library.header.as_deref().unwrap_or_default().contains("address wrong"), "{:?}", library.header);
}

#[test]
fn a_server_that_is_gone_is_a_note_that_says_server_not_reached() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    drop(abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let failure = wait_failure(&test, "could not be reached");
    assert!(failure.header.as_deref().is_some_and(|h| h.starts_with("Home  server not reached\t")), "{:?}", failure.header);
}

/// Two book libraries: the header names the one shown, `L` moves to the next with "Loading..."
/// between, the choice is kept for the next start, and a server with one library has no `L`.
#[test]
fn l_moves_between_the_servers_book_libraries_and_the_choice_is_kept() {
    let abs = FakeAbs::start();
    with_library(&abs);
    abs.with(|s| {
        s.libraries = json!({ "libraries": [
            { "id": "lib-fiction", "name": "Fiction", "mediaType": "book", "displayOrder": 1 },
            { "id": "lib-facts", "name": "Facts", "mediaType": "book", "displayOrder": 2 }
        ] });
        s.library_items.insert("lib-fiction".into(), (0..3).map(list_item).collect());
        s.library_items.insert("lib-facts".into(), (10..12).map(list_item).collect());
    });
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let library = open_library(&test, &mut plugin);
    let ids = |s: &prestissimo_plugin::Screen| rows_of(s).iter().map(|r| r.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&library), ["li-00000", "li-00001", "li-00002"]);
    assert!(library.header.as_deref().is_some_and(|h| h.contains("\tFiction · alice")), "{:?}", library.header);
    assert_eq!(library.actions.iter().find(|a| a.key == 'L').map(|a| a.label.as_str()), Some("library: Fiction"));
    // Every tab's first page has it; a page does not.
    plugin.event(Event::Action { key: '3', row: None });
    let series = wait_shown(&test, "the series", |s| matches!(&s.body, Body::List(l) if l.id == "series"));
    assert!(series.actions.iter().any(|a| a.key == 'L'));
    plugin.event(Event::Action { key: '2', row: None });
    wait_shown(&test, "the library", is_library);

    let before = kit::shown(&test.calls()).len();
    plugin.event(Event::Action { key: 'L', row: None });
    let facts = wait_shown(&test, "the second library", |s| is_library(s) && rows_of(s).iter().any(|r| r.id == "li-00010"));
    assert!(kit::shown(&test.calls())[before..].iter().any(is_loading), "Loading... shows between");
    assert_eq!(ids(&facts), ["li-00010", "li-00011"]);
    assert!(facts.header.as_deref().is_some_and(|h| h.contains("\tFacts · alice")), "{:?}", facts.header);
    assert_eq!(facts.actions.iter().find(|a| a.key == 'L').map(|a| a.label.as_str()), Some("library: Facts"));
    assert_eq!(value_of(&test, "library"), Some(json!("lib-facts")));

    // A new plugin on the same host opens on the second library.
    drop(plugin);
    let mut again = self::plugin(&test);
    again.event(Event::ModeOpened);
    let opened = open_library(&test, &mut again);
    assert_eq!(ids(&opened), ["li-00010", "li-00011"]);

    // L again is the first.
    again.event(Event::Action { key: 'L', row: None });
    wait_shown(&test, "the first library again", |s| is_library(s) && rows_of(s).iter().any(|r| r.id == "li-00000"));

    // A kept id the server no longer has falls back to the first library.
    drop(again);
    test.host().set_setting("library", json!("lib-gone"));
    let mut third = self::plugin(&test);
    third.event(Event::ModeOpened);
    let fallen = open_library(&test, &mut third);
    assert_eq!(ids(&fallen), ["li-00000", "li-00001", "li-00002"]);
}

#[test]
fn a_server_with_one_book_library_has_no_l_action_and_no_library_in_the_header() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let library = open_library(&test, &mut plugin);
    assert!(!library.actions.iter().any(|a| a.key == 'L'));
    let account = format!("{USER} · {}", abs.url().trim_start_matches("http://"));
    assert_eq!(library.header.as_deref().and_then(|h| h.split('\t').nth(1)), Some(account.as_str()));
}

/// Typing in the Library's search shows sections as Apple Music's search does: "Books" (title
/// matches), "Series" (a matching series in reading order, as "#n Title") and "Authors". The
/// title row counts them, and nothing found says so in words.
#[test]
fn a_search_shows_books_series_and_authors_in_sections_and_says_when_nothing_matches() {
    let abs = FakeAbs::start();
    with_library(&abs);
    // A series of seven books whose titles sort out of order, and one title that holds "cycle".
    abs.with(|s| {
        s.items = (0..7)
            .map(|i| {
                let mut item = list_item(i);
                item["media"]["metadata"]["title"] = json!(if i == 3 { "Cycle Breaker".to_owned() } else { format!("T{}", (i * 3) % 7) });
                item
            })
            .collect();
    });
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let library = open_library(&test, &mut plugin);
    assert_eq!(list_of(&library).unwrap().search, Search::Remote);
    let search = |plugin: &mut audiobooks::Audiobooks, query: &str| plugin.event(Event::Search { list: "library".into(), query: query.into() });
    let sections = |s: &prestissimo_plugin::Screen| list_of(s).map(|l| l.sections.iter().map(|x| x.title.clone().unwrap_or_default()).collect::<Vec<_>>()).unwrap_or_default();

    search(&mut plugin, "cycle");
    let found = wait_shown(&test, "the sections", |s| is_library(s) && sections(s) == ["Books", "Series"]);
    let list = list_of(&found).unwrap();
    assert_eq!(list.sections[0].rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["li-00003"], "Books holds the title matches only");
    let series: Vec<(&str, &str)> = list.sections[1].rows.iter().map(|r| (r.id.as_str(), r.cells[0].as_str())).collect();
    assert_eq!(series, [
        ("li-00000", "#1 T0"), ("li-00001", "#2 T3"), ("li-00002", "#3 T6"), ("li-00003", "#4 Cycle Breaker"),
        ("li-00004", "#5 T5"), ("li-00005", "#6 T1"), ("li-00006", "#7 T4")
    ], "the series in reading order, whatever the titles sort to");
    assert_eq!(list.sections[1].rows[1].cells[2], "Cycle #2");
    assert!(found.header.as_deref().is_some_and(|h| h.starts_with("Library  1 book · 1 series\t")), "{:?}", found.header);

    search(&mut plugin, "author 2");
    let found = wait_shown(&test, "the author", |s| is_library(s) && sections(s) == ["Authors"]);
    assert_eq!(rows_of(&found).iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["li-00002"]);
    assert!(found.header.as_deref().is_some_and(|h| h.starts_with("Library  1 author\t")), "{:?}", found.header);

    // An author and a title together match no section alone: the books that hold both.
    search(&mut plugin, "author 2 t6");
    let found = wait_shown(&test, "the spanning query", |s| is_library(s) && sections(s) == ["Books"]);
    assert_eq!(rows_of(&found).iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["li-00002"]);

    search(&mut plugin, "zzz");
    let found = wait_shown(&test, "no match", |s| is_library(s) && sections(s).is_empty());
    assert_eq!(list_of(&found).unwrap().none_found.as_deref(), Some("No books match"));
    assert!(found.header.as_deref().is_some_and(|h| h.starts_with("Library  no matches\t")), "{:?}", found.header);

    // The box closes: the plain table again, and a re-send meanwhile keeps the search.
    search(&mut plugin, "");
    let plain = wait_shown(&test, "the table", |s| is_library(s) && sections(s) == [""]);
    assert_eq!(rows_of(&plain).len(), 7);
    assert!(plain.header.as_deref().is_some_and(|h| h.starts_with("Library  7 books\t")), "{:?}", plain.header);
}

/// A book opened from the Library's search goes back to the search results: the plugin keeps the
/// query across the page, and hears it again when the player puts it back in the box.
#[test]
fn back_from_a_book_found_by_a_search_shows_the_results_again() {
    let abs = FakeAbs::start();
    with_library(&abs);
    abs.with(|s| {
        s.items = (0..7).map(|i| {
            let mut item = list_item(i);
            item["media"]["metadata"]["title"] = json!(if i == 3 { "Cycle Breaker".to_owned() } else { format!("T{i}") });
            item
        }).collect();
    });
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    let found_only = |s: &prestissimo_plugin::Screen| is_library(s) && list_of(s).is_some_and(|l| l.sections.iter().any(|x| x.title.as_deref() == Some("Books")));
    plugin.event(Event::Search { list: "library".into(), query: "cycle".into() });
    wait_shown(&test, "the results", found_only);
    plugin.event(Event::Row { list: "library".into(), row: "li-00003".into() });
    wait_shown(&test, "the book's page", |s| page_of(s).is_some());
    plugin.event(Event::Back);
    let again = wait_shown(&test, "the results again", |s| is_library(s) && list_of(s).is_some_and(|l| l.sections.iter().any(|x| x.title.as_deref() == Some("Books"))));
    assert_eq!(list_of(&again).unwrap().sections[0].rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["li-00003"]);
    // The player sends the query again as it restores the box: nothing changes.
    let before = kit::shown(&test.calls()).len();
    plugin.event(Event::Search { list: "library".into(), query: "cycle".into() });
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(kit::shown(&test.calls()).len(), before, "the same query publishes nothing again");
}

/// A search that matches nearly every book sends at most 500 rows a section.
#[test]
fn a_search_sends_at_most_five_hundred_rows_a_section() {
    let abs = FakeAbs::start();
    with_library(&abs);
    abs.with(|s| s.items = (0..2_000).map(|i| light_item(i, 400, 8)).collect());
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    open_library(&test, &mut plugin);
    plugin.event(Event::Search { list: "library".into(), query: "o".into() });
    let found = wait_shown(&test, "the capped sections", |s| is_library(s) && list_of(s).is_some_and(|l| l.sections.len() >= 2));
    let list = list_of(&found).unwrap();
    for section in &list.sections {
        assert!(section.rows.len() <= 500, "{:?}: {}", section.title, section.rows.len());
    }
    assert!(found.header.as_deref().is_some_and(|h| h.contains("2,000 books")), "the count is of every match: {:?}", found.header);
}
