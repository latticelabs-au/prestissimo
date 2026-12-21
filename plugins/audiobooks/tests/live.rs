//! Live checks against a real Audiobookshelf server. Ignored by default: they need an account,
//! and the second moves a book's place for a moment. Use a book nobody is listening to: the test
//! refuses a book in progress, and puts the place back only while the server still holds the
//! test's own (another app listening meanwhile wins).
//!
//! From PowerShell (quote the `--`, or PowerShell drops it before it reaches build.ps1):
//!
//! ```text
//! $env:PRESTISSIMO_ABS_SERVER = 'https://abs.example.com'; $env:PRESTISSIMO_ABS_USER = '...'; $env:PRESTISSIMO_ABS_PASSWORD = '...'
//! $env:PRESTISSIMO_ABS_BOOK = '<part of a title>'
//! .\build.ps1 test --release -p prestissimo-audiobooks --test live '--' --ignored --nocapture --test-threads=1
//! ```
//!
//! `live_finds_the_local_route` needs only `PRESTISSIMO_ABS_SERVER`, and passes only where the
//! server also answers on the local network (at home): it looks for it as the plugin does.
//!
//! Output is counts, places and timings only: no titles, ids, names, tokens or passwords.

mod kit;
mod support;

use audiobooks::abs::{AbsError, Client};
use audiobooks::Config;
use kit::*;
use prestissimo_plugin::testkit::TestHost;
use prestissimo_plugin::{Event, HostCall, PlayerEvent, Plugin};
use std::time::{Duration, Instant};

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name} to run the live test"))
}

/// Fails when `elapsed` is over `budget`.
fn within(what: &str, elapsed: Duration, budget: Duration) {
    println!("{what}: {elapsed:?} (budget {budget:?})");
    assert!(elapsed < budget, "{what} took {elapsed:?}, over its {budget:?} budget");
}

fn kind(e: &anyhow::Error) -> String {
    match AbsError::of(e) {
        Some(AbsError::Offline(_)) => "offline".into(),
        Some(AbsError::SignInNeeded) => "sign in needed".into(),
        Some(AbsError::LoginRefused) => "username or password refused".into(),
        Some(AbsError::Server { status, .. }) => format!("server status {status}"),
        Some(AbsError::BadAnswer(_)) => "not an Audiobookshelf answer".into(),
        Some(AbsError::BadAddress(_)) => "bad server address".into(),
        Some(_) | None => "another error".into(),
    }
}

/// Signs in, renews once, lists the book libraries and every book in each, reads the user's
/// places and the Continue Listening shelf, and signs out (ending the session it made). Nothing
/// is played, so the user's places do not move.
#[test]
#[ignore = "needs PRESTISSIMO_ABS_SERVER, PRESTISSIMO_ABS_USER and PRESTISSIMO_ABS_PASSWORD"]
fn live_sign_in_libraries_books_and_places() {
    let (server, user, password) = (env("PRESTISSIMO_ABS_SERVER"), env("PRESTISSIMO_ABS_USER"), env("PRESTISSIMO_ABS_PASSWORD"));

    let t = Instant::now();
    let client = match Client::sign_in(&server, &user, &password) {
        Ok(c) => c,
        // The kind of failure only: a message could name the server.
        Err(e) => panic!("sign in failed: {}", kind(&e)),
    };
    within("sign in", t.elapsed(), Duration::from_secs(10));
    let mut renewed = 0;
    let first = client.credentials();

    // Kept credentials work on their own: a fresh client renews before its first call.
    let again = Client::from_credentials(first.clone()).unwrap();
    let t = Instant::now();
    let libraries = again.libraries().expect("libraries");
    within("renew and list libraries", t.elapsed(), Duration::from_secs(10));
    if again.credentials() != first {
        renewed += 1;
    }
    println!("book libraries: {}; refresh token rotated on renewal: {}", libraries.len(), renewed == 1);

    for (n, library) in libraries.iter().enumerate() {
        let t = Instant::now();
        let books = again.books(&library.id).expect("books");
        let elapsed = t.elapsed();
        let pages = books.len().div_ceil(500).max(1) as u32;
        within(&format!("library {n}: {} books", books.len()), elapsed, Duration::from_secs(5) + Duration::from_secs(3) * pages);
        let playable = books.iter().filter(|b| b.playable()).count();
        let with_series = books.iter().filter(|b| !b.series.is_empty()).count();
        let with_narrators = books.iter().filter(|b| !b.narrators.is_empty()).count();
        let with_cover = books.iter().filter(|b| b.has_cover).count();
        println!("library {n}: playable {playable}, in a series {with_series}, with narrators {with_narrators}, with a cover {with_cover}");

        let t = Instant::now();
        let shelf = again.continue_listening(&library.id, 25).expect("continue listening");
        within(&format!("library {n}: continue listening ({} books)", shelf.len()), t.elapsed(), Duration::from_secs(10));

        if let Some(book) = shelf.first().or(books.iter().find(|b| b.playable())) {
            let t = Instant::now();
            let full = again.book(&book.id).expect("one book");
            within(&format!("library {n}: one book ({} chapters, {} files)", full.chapters.len(), full.audio_files.len()), t.elapsed(), Duration::from_secs(10));
            // What a download would carry: a token in its header, none in its address.
            let token = again.access_token().expect("a token");
            let url = again.file_url(&book.id, full.audio_files.first().map_or("0", |f| f.ino.as_str()));
            println!("library {n}: a file's address carries no token: {}", !url.contains(&token));
        }
    }

    let t = Instant::now();
    let places = again.places().expect("places");
    within("places", t.elapsed(), Duration::from_secs(10));
    let finished = places.iter().filter(|p| p.is_finished).count();
    println!("places: {} ({} finished, {} in progress)", places.len(), finished, places.len() - finished);
    if let Some(p) = places.first() {
        let one = again.place(&p.item_id).expect("one place");
        println!("one place read back: {}", one.is_some());
    }

    // End both sessions this test made, so no refresh token is left valid on the server.
    again.sign_out().expect("sign out");
    client.sign_out().ok();
    let err = Client::from_credentials(again.credentials()).unwrap().libraries().unwrap_err();
    println!("after signing out, the kept sign-in needs a password again: {}", AbsError::of(&err) == Some(&AbsError::SignInNeeded));
}

/// The plugin, through a test host that plays nothing (the test sends the player service's
/// events): signs in, plays a book from its place for 20 s as Prestissimo would (a position event
/// every 250 ms), pauses, checks the server's place moved on with it, then puts the place back by
/// the plugin's own rules (moved while paused, and the server's place is ours) as it quits.
#[test]
#[ignore = "a real Audiobookshelf server; moves a book's place for a moment and puts it back"]
fn live_play_a_book_and_the_server_follows() {
    let (server, user, password) = (env("PRESTISSIMO_ABS_SERVER"), env("PRESTISSIMO_ABS_USER"), env("PRESTISSIMO_ABS_PASSWORD"));
    let wanted = env("PRESTISSIMO_ABS_BOOK").to_lowercase();
    let started = Instant::now();
    let say = |what: &str| println!("[{:>6} ms] {what}", started.elapsed().as_millis());
    let wait = Duration::from_secs(60);

    let test = TestHost::new();
    let (place, _store) = answer_as_services(&test);
    let mut plugin = plugin_with(&test, Config::standard());
    plugin.event(Event::ModeOpened);
    assert!(test.wait_until(Duration::from_secs(10), |calls| calls.iter().any(|c| matches!(c, HostCall::Show(s) if is_sign_in(s)))), "no sign-in form");
    let values = [("server", server.as_str()), ("username", user.as_str()), ("password", password.as_str())].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    plugin.event(Event::Form { form: "sign-in".into(), values });
    assert!(
        test.wait_until(wait, |calls| calls.iter().any(|c| matches!(c, HostCall::Show(s) if is_home(s)))),
        "the library did not load: {:?}",
        notices(&test)
    );
    plugin.event(Event::Action { key: '2', row: None });
    assert!(test.wait_until(wait, |calls| calls.iter().rev().find_map(|c| if let HostCall::Show(s) = c { Some(s) } else { None }).is_some_and(is_library)), "the library did not show");
    let library = last_shown(&test).filter(is_library).expect("the library");
    let rows: Vec<_> = rows_of(&library);
    say(&format!("signed in; {} books", rows.len()));
    let book = rows.iter().find(|r| r.cells[0].to_lowercase().contains(&wanted)).map(|r| r.id.clone()).expect("PRESTISSIMO_ABS_BOOK not found");

    let check = Client::sign_in(&server, &user, &password).expect("a second sign-in, to check the server");
    let before = check.place(&book).unwrap();
    let in_progress = before.as_ref().is_some_and(|p| p.current_time > 0.0 && !p.is_finished);
    assert!(!in_progress, "PRESTISSIMO_ABS_BOOK is a book in progress: pick one nobody is listening to");
    let before = before.map_or(0.0, |p| p.current_time);
    say(&format!("the book's place: {before:.1} s"));

    let asked = Instant::now();
    plugin.event(Event::Action { key: 'P', row: Some(book.clone()) });
    assert!(test.wait_until(wait, |calls| calls.iter().any(|c| matches!(c, HostCall::Play(_)))), "it did not start: {:?}", notices(&test));
    let request = plays(&test).pop().unwrap();
    say(&format!("asked to play after {:?}, from {:.1} s, {} tracks", asked.elapsed(), request.at, request.tracks.len()));
    let mut at = request.at;
    plugin.event(Event::Player(PlayerEvent::Playing { at }));
    let played = Instant::now();
    while played.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(250));
        at += 0.25;
        *place.lock().unwrap() = Some(at);
        plugin.event(Event::Player(PlayerEvent::Position { at }));
    }
    plugin.event(Event::Player(PlayerEvent::Paused { at }));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut on_server = 0.0;
    while Instant::now() < deadline {
        on_server = check.place(&book).unwrap().map_or(0.0, |p| p.current_time);
        if (on_server - at).abs() < 2.0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    say(&format!("paused at {at:.1} s; the server holds {on_server:.1} s"));
    assert!((on_server - at).abs() < 2.0, "the server did not follow");
    assert!(on_server > request.at + 15.0, "the place did not move on by the 20 s played");

    // Put the place back, unless another app moved the book on meanwhile: moved here while
    // paused, the plugin writes it as the book stops (signing out stops it) only while the
    // server's place is its own. Signing out also ends the session the plugin made.
    let now = check.place(&book).unwrap().map_or(0.0, |p| p.current_time);
    let ours = (now - on_server).abs() <= 2.0;
    if !ours {
        say("another app moved the book on meanwhile: its place stays");
    }
    *place.lock().unwrap() = Some(if ours { before } else { at });
    plugin.event(Event::Action { key: 'X', row: None });
    assert!(test.wait_until(Duration::from_secs(10), |calls| calls.iter().any(|c| matches!(c, HostCall::Ask { id, .. } if id == "sign-out"))));
    plugin.event(Event::Answer { id: "sign-out".into(), yes: true });
    assert!(test.wait_until(wait, |calls| calls.iter().rev().find_map(|c| if let HostCall::Show(s) = c { Some(s) } else { None }).is_some_and(is_sign_in)), "never signed out");
    std::thread::sleep(Duration::from_secs(2));
    let restored = check.place(&book).unwrap().map_or(0.0, |p| p.current_time);
    say(&format!("after signing out, the server holds {restored:.1} s"));
    if ours {
        assert!((restored - before).abs() < 3.0, "the place was not put back");
    }
    let quit = Instant::now();
    plugin.event(Event::Quit);
    within("quit", quit.elapsed(), Duration::from_millis(1_900));
    let _ = check.sign_out();
    drop(plugin);
}

/// Looks for the server on the local network as the plugin does, and checks the address found
/// with one `/ping` there and one the public way. Run it at home. Prints whether it was found
/// and the timings only, never an address.
#[test]
#[ignore = "needs PRESTISSIMO_ABS_SERVER, and a network on which the server also answers"]
fn live_finds_the_local_route() {
    use audiobooks::local::{find, ping, LocalSearch};
    let server = audiobooks::abs::normalize_server(&env("PRESTISSIMO_ABS_SERVER")).expect("a server address");
    let search = LocalSearch::standard();
    assert!(search.network.worth_looking(&server), "the address is not https with a name pointing to the internet: there is nothing to look for");
    let t = Instant::now();
    let found = find(&server, &search);
    within("the look", t.elapsed(), search.scan + search.verify + Duration::from_millis(500));
    let at = found.expect("the server was not found on this network");
    println!("found on the local network");
    let t = Instant::now();
    assert!(ping(&server, at, search.verify), "it answers /ping there");
    println!("/ping on the local network: {:?}", t.elapsed());
    let (_, host, port) = audiobooks::local::parts(&server).unwrap();
    if let Some(public) = search.network.resolve(&host, port).into_iter().next() {
        let t = Instant::now();
        let answered = ping(&server, std::net::SocketAddr::new(public, port), Duration::from_secs(10));
        println!("/ping the public way: {:?} (answered: {answered})", t.elapsed());
    }
}
