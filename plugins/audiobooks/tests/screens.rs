//! The plugin's screens, as building blocks, from its own worker: the sign-in form, the library,
//! a book's page and the questions, against the fake Audiobookshelf (tests/support) through the
//! SDK's test host. The worker never makes the event thread wait: a hanging server holds up no
//! event, and a library of 5,000 books is built and shown within a frame. And the plugin keeps
//! the rules every plugin keeps (`check_rules`).

mod kit;
mod support;

use audiobooks::abs::{Auth, BookSummary, Credentials, Progress};
use audiobooks::screens::{self, Shelf};
use kit::*;
use prestissimo_plugin::testkit::TestHost;
use prestissimo_plugin::{Body, Event, HostCall, Plugin, Search};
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
    let library = wait_shown(&test, "the library", is_library);
    assert!(!abs.requests().is_empty());
    assert_eq!(library.header.as_deref(), Some(format!("{USER} · {}", abs.url().trim_start_matches("http://")).as_str()));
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

    // The old checks: every field filled in.
    plugin.event(form(&[("server", abs.url()), ("username", USER), ("password", "")]));
    wait_shown(&test, "the check", |s| matches!(&s.body, Body::Form(f) if f.message.as_deref() == Some("Fill in the server address, your username and your password.")));

    // A wrong password: the form again, with the server and username kept.
    plugin.event(form(&[("server", abs.url()), ("username", USER), ("password", "wrong")]));
    let refused = wait_shown(&test, "the refusal", |s| matches!(&s.body, Body::Form(f) if !f.busy && f.message.as_deref() == Some("That username and password were not accepted.")));
    let Body::Form(f) = &refused.body else { unreachable!() };
    assert_eq!((f.fields[0].value.as_str(), f.fields[1].value.as_str(), f.fields[2].value.as_str()), (abs.url(), USER, ""));

    plugin.event(form(&[("server", abs.url()), ("username", USER), ("password", PASSWORD)]));
    assert!(kit::shown(&test.calls()).iter().any(|s| matches!(&s.body, Body::Form(f) if f.busy)), "busy while it runs");
    wait_shown(&test, "the library", is_library);
    let kept = test.host().secret("credentials").expect("the sign-in is kept");
    let credentials = Credentials::from_json(&kept).unwrap();
    assert!(matches!(credentials.auth, Auth::RefreshToken(_)), "{credentials:?}");
    assert!(!kept.contains(PASSWORD));
    let everything = every_form_of_every_call(&test);
    assert!(!everything.contains(PASSWORD), "the password is in no call, screen, log or secret");
    assert!(!format!("{:?}", form(&[("password", PASSWORD)])).contains(PASSWORD), "nor in an event's Debug form");
}

#[test]
fn the_library_lists_continue_listening_first_with_places_and_searches_each_book_once() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    let screen = wait_shown(&test, "the library", is_library);
    let list = list_of(&screen).unwrap();
    assert_eq!(list.search, Search::Local);
    assert_eq!(list.sections.iter().map(|s| s.title.as_deref()).collect::<Vec<_>>(), [Some("Continue Listening"), Some("All Books")]);
    let continuing = &list.sections[0].rows;
    assert_eq!(continuing.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["c/li-00001"]);
    assert_eq!(continuing[0].text, "Book 1 · Author 1");
    assert_eq!(continuing[0].detail.as_deref(), Some("9 h 30 min left"), "the place as time left");
    assert_eq!(continuing[0].search.as_deref(), Some(""));
    let all = &list.sections[1].rows;
    assert_eq!(all.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["li-00000", "li-00001", "li-00002"], "by title");
    assert_eq!(all.iter().map(|r| r.detail.as_deref().unwrap_or("")).collect::<Vec<_>>(), ["10 h 0 min", "9 h 30 min left", "finished"]);
    assert!(all.iter().all(|r| r.mark.is_none()), "nothing plays");
    assert_eq!(
        screen.actions.iter().map(|a| (a.key, a.label.as_str(), a.on_row)).collect::<Vec<_>>(),
        [('P', "play", true), ('r', "refresh", false), ('X', "sign out", false)]
    );
    // A local search matches each book once: the Continue Listening row searches nothing.
    let found = |query: &str| -> Vec<String> {
        let words: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_owned).collect();
        list.sections.iter().flat_map(|s| &s.rows).filter(|r| words.iter().all(|w| r.search.as_deref().unwrap_or(&r.text).to_lowercase().contains(w.as_str()))).map(|r| r.id.clone()).collect()
    };
    assert_eq!(found("book 1"), ["li-00001"]);
    assert_eq!(found("reader cycle"), ["li-00000", "li-00001", "li-00002"], "narrators and series are searched");
}

#[test]
fn a_books_page_shows_its_chapters_place_and_download_line() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    wait_shown(&test, "the library", is_library);
    plugin.event(Event::Row { list: "library".into(), row: "c/li-00001".into() });
    let screen = wait_shown(&test, "the book's page", |s| page_of(s).is_some());
    let page = page_of(&screen).unwrap();
    assert_eq!(page.title, "The Lost Way");
    assert_eq!(page.byline.as_deref(), Some("Smith, Jr., Anne, Bo Li · read by Reader One · Wanderers #1"));
    assert_eq!(page.status.as_deref(), Some("Chapter 2 of 3, 30 min left of 50 min"));
    assert_eq!(page.info, ["D downloads it (0 MB) to play from this PC."]);
    assert_eq!(page.list.id, "book/li-00001");
    assert_eq!(page.list.cursor.as_deref(), Some("1"), "the cursor at the place");
    let rows = &page.list.sections[0].rows;
    assert_eq!(rows.iter().map(|r| (r.text.as_str(), r.detail.as_deref().unwrap_or(""), r.mark.as_deref())).collect::<Vec<_>>(), [
        ("One", "16:40", None),
        ("Two", "16:40", Some("▶")),
        ("Three", "16:40", None)
    ]);
    assert_eq!(screen.back.as_deref(), Some("library"));
    assert_eq!(screen.actions.iter().map(|a| (a.key, a.label.as_str())).collect::<Vec<_>>(), [('P', "resume"), ('D', "download")]);

    plugin.event(Event::Back);
    wait_shown(&test, "the library again", is_library);
}

#[test]
fn signing_out_is_asked_first() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let test = signed_in(&abs);
    let mut plugin = plugin(&test);
    plugin.event(Event::ModeOpened);
    wait_shown(&test, "the library", is_library);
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
    wait_shown(&test, "the library", is_library);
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
    wait_shown(&test, "loading", |s| text_of(s).contains("Loading your books..."));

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
        series: Vec::new(),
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

/// The largest plausible library: 5,000 books, 300 of them started, 20 in Continue Listening.
/// Built as a screen and shown through the boundary (JSON both ways), the worst of 20 within a
/// frame.
#[test]
fn a_library_of_5000_books_is_published_within_a_frame() {
    let books: Vec<BookSummary> = (0..5_000).map(book).collect();
    let places = books.iter().take(300).map(|b| (b.id.clone(), place(&b.id, 1000.0))).collect();
    let shelf = Shelf::new(books[..20].to_vec(), books, places);
    let test = TestHost::new();
    let host = test.host();
    let _budget = budget_lock();
    let build = || screens::library("alice · books.example", &shelf, Some("li-00003"), |id| (id == "li-00007").then_some("↓"));
    // Once untimed: the first pass also pays for the allocator's first growth, while the other
    // tests of this file start up beside it.
    host.show(build());
    let mut worst = Duration::ZERO;
    for _ in 0..20 {
        let started = Instant::now();
        host.show(build());
        worst = worst.max(started.elapsed());
    }
    let calls = test.calls();
    assert_eq!(kit::shown(&calls).len(), 21);
    let screen = kit::shown(&calls).pop().unwrap();
    let list = list_of(&screen).unwrap();
    assert_eq!(list.sections.iter().map(|s| s.rows.len()).collect::<Vec<_>>(), [20, 5_000]);
    let marked: Vec<(&str, Option<&str>, Option<&str>)> = list.sections[1].rows.iter().filter(|r| r.mark.is_some() || r.detail.as_deref().is_some_and(|d| d.starts_with('↓'))).map(|r| (r.id.as_str(), r.mark.as_deref(), r.detail.as_deref())).collect();
    assert_eq!(marked, [("li-00003", Some("▶"), Some("9 h 43 min left")), ("li-00007", None, Some("↓  9 h 43 min left"))]);
    println!("5,000 books built and shown through the boundary: the worst of 20 took {worst:?} (budget 16 ms)");
    assert!(worst < Duration::from_millis(16), "{worst:?}");
}

/// The rules every plugin keeps, as the template's example checks them: quick events, a screen
/// (the sign-in form) within a second of the mode opening, a Pause reflected at once, and a quit
/// within 2 seconds.
#[test]
fn it_keeps_the_rules() {
    let _budget = budget_lock();
    assert_eq!(prestissimo_plugin::testkit::check_rules::<audiobooks::Audiobooks>(&TestHost::new(), true), Ok(()));
}
