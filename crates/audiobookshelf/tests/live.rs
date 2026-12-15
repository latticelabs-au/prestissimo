//! A live check against a real Audiobookshelf server. Ignored by default; it needs an account.
//! From PowerShell (quote the `--`, or PowerShell drops it before it reaches build.ps1):
//!
//! ```text
//! $env:PRESTISSIMO_ABS_SERVER = 'https://abs.example.com'; $env:PRESTISSIMO_ABS_USER = '...'; $env:PRESTISSIMO_ABS_PASSWORD = '...'
//! .\build.ps1 test --release -p prestissimo-audiobookshelf --test live '--' --ignored --nocapture
//! ```
//!
//! It signs in, renews once, lists the book libraries and every book in each, reads the user's
//! places and the Continue Listening shelf, and signs out (ending the session it made). Output is
//! counts and timings only: no titles, ids, names, tokens or passwords. Nothing is played, so the
//! user's places do not move.

use prestissimo_audiobookshelf::{AbsError, Client};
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

    // Saved credentials work on their own: a fresh client renews before its first call.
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
    println!("after signing out, the saved sign-in needs a password again: {}", AbsError::of(&err) == Some(&AbsError::SignInNeeded));
}
