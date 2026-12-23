//! The client against a fake Audiobookshelf 2.38 on localhost (tests/support): signing in,
//! staying signed in, every call's request and answer, and failures mapped to their typed causes.
//! The budget test reads a 5,000-book library through the fake server against the clock.
//!
//! The plugin keeps the sign-in as a host secret, so the client no longer writes the credentials
//! file: these tests keep it with [`save`], as the plugin keeps its secret.

mod support;

use audiobooks::abs::*;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::*;

fn cause(e: &anyhow::Error) -> AbsError {
    AbsError::of(e).cloned().unwrap_or_else(|| panic!("no typed cause in {e:#}"))
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("prestissimo-abs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Keeps credentials in the file a store reads, as their JSON form.
fn save(store: &CredentialStore, credentials: &Credentials) {
    if let Some(dir) = store.path().parent() {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(store.path(), credentials.to_json()).unwrap();
}

fn signed_in(abs: &FakeAbs) -> Client {
    Client::sign_in(abs.url(), USER, PASSWORD).unwrap()
}

/// The refresh token in a client's credentials.
fn refresh_of(c: &Client) -> String {
    match c.credentials().auth {
        Auth::RefreshToken(t) => t,
        other => panic!("expected a refresh token, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------
// Signing in
// ---------------------------------------------------------------------------------------------

#[test]
fn sign_in_asks_for_tokens_and_keeps_the_refresh_token_never_the_password() {
    let abs = FakeAbs::start();
    let client = signed_in(&abs);

    let login = &abs.requests_to("/login")[0];
    assert_eq!(login.method, "POST");
    assert_eq!(login.header("x-return-tokens"), Some("true"));
    assert_eq!(login.json(), json!({ "username": USER, "password": PASSWORD }));

    let creds = client.credentials();
    assert_eq!(creds.server, abs.url());
    assert_eq!(creds.username, USER);
    let refresh = refresh_of(&client);
    assert!(abs.with(|s| s.refresh.contains(&refresh)), "the refresh token the server handed out");

    // Saved: the refresh token, never the password, and not the access token either.
    let dir = temp_dir("sign-in");
    let store = CredentialStore::at(dir.join("audiobookshelf.json"));
    save(&store, &creds);
    let text = std::fs::read_to_string(store.path()).unwrap();
    assert!(text.contains(&refresh), "the refresh token is saved");
    assert!(!text.contains(PASSWORD) && !text.to_lowercase().contains("password"), "no password in {text}");
    let access = login_access_token(&abs);
    assert!(!text.contains(&access), "the short-lived access token is not saved");
    assert!(!format!("{creds:?} {client:?}").contains(&refresh), "debug output hides the token");
    let _ = std::fs::remove_dir_all(&dir);
}

fn login_access_token(abs: &FakeAbs) -> String {
    abs.with(|s| s.access.iter().next().cloned().unwrap())
}

#[test]
fn a_wrong_password_is_login_refused() {
    let abs = FakeAbs::start();
    let err = Client::sign_in(abs.url(), USER, "wrong").unwrap_err();
    assert_eq!(cause(&err), AbsError::LoginRefused);
    assert!(cause(&err).needs_sign_in());
    assert!(!format!("{err:#}").contains("wrong"), "the password is not in the message");
}

#[test]
fn a_bad_address_is_refused_before_any_request() {
    let err = Client::sign_in("ftp://abs.example.com", USER, PASSWORD).unwrap_err();
    assert!(matches!(cause(&err), AbsError::BadAddress(_)), "{err:#}");
}

#[test]
fn the_first_call_from_saved_credentials_renews_and_the_new_refresh_token_is_saved() {
    let abs = FakeAbs::start();
    let first = signed_in(&abs);
    let saved = first.credentials();
    let old = refresh_of(&first);
    drop(first);

    let dir = temp_dir("first-call");
    let store = CredentialStore::at(dir.join("audiobookshelf.json"));
    save(&store, &saved);

    let client = Client::from_credentials(store.load().unwrap().unwrap()).unwrap();
    let saver = store.clone();
    client.on_renewed(move |c| save(&saver, c));
    abs.http.clear();
    client.libraries().unwrap();

    let paths: Vec<String> = abs.requests().iter().map(|r| r.path().to_string()).collect();
    assert_eq!(paths, ["/auth/refresh", "/api/libraries"], "renews first: no access token is saved");
    assert_eq!(abs.requests_to("/auth/refresh")[0].header("x-refresh-token"), Some(old.as_str()));
    let new = refresh_of(&client);
    assert_ne!(new, old, "the server rotated the refresh token");
    assert_eq!(store.load().unwrap().unwrap().auth, Auth::RefreshToken(new), "the rotated token was saved at once");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_refused_access_token_is_renewed_once_the_call_retried_once_and_the_rotation_saved() {
    let abs = FakeAbs::start();
    abs.with(|s| s.libraries = json!({ "libraries": [{ "id": "lib-books", "name": "Books", "mediaType": "book", "displayOrder": 1 }] }));
    let client = signed_in(&abs);
    let dir = temp_dir("rotation");
    let store = CredentialStore::at(dir.join("audiobookshelf.json"));
    save(&store, &client.credentials());
    let saves = Arc::new(Mutex::new(0));
    {
        let (store, saves) = (store.clone(), saves.clone());
        client.on_renewed(move |c| {
            save(&store, c);
            *saves.lock().unwrap() += 1;
        });
    }
    let old_refresh = refresh_of(&client);
    let old_access = login_access_token(&abs);

    abs.expire_access_tokens();
    abs.http.clear();
    let libs = client.libraries().unwrap();
    assert_eq!(libs.len(), 1);

    let reqs = abs.requests();
    let paths: Vec<&str> = reqs.iter().map(|r| r.path()).collect();
    assert_eq!(paths, ["/api/libraries", "/auth/refresh", "/api/libraries"], "401, renew, retry");
    assert_eq!(reqs[0].header("authorization"), Some(format!("Bearer {old_access}").as_str()));
    assert_eq!(reqs[1].header("x-refresh-token"), Some(old_refresh.as_str()));
    let new_access = reqs[2].token().unwrap();
    assert_ne!(new_access, old_access);
    assert!(abs.with(|s| s.access.contains(&new_access)), "the retry carries the renewed token");

    let new_refresh = refresh_of(&client);
    assert_ne!(new_refresh, old_refresh);
    assert_eq!(*saves.lock().unwrap(), 1);
    assert_eq!(store.load().unwrap().unwrap().auth, Auth::RefreshToken(new_refresh.clone()));
    assert!(!std::fs::read_to_string(store.path()).unwrap().contains(&old_refresh), "the old token is gone from the file");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_refused_renewal_is_sign_in_needed_and_nothing_is_retried() {
    let abs = FakeAbs::start();
    let client = signed_in(&abs);
    abs.sign_out_everywhere();
    abs.http.clear();
    let err = client.libraries().unwrap_err();
    assert_eq!(cause(&err), AbsError::SignInNeeded);
    assert_eq!(abs.requests_to("/api/libraries").len(), 1, "no retry without a new token");
    assert_eq!(abs.refresh_calls(), 1);

    // Saved credentials whose refresh token the server no longer knows.
    let stale = Credentials { server: abs.url().into(), username: USER.into(), auth: Auth::RefreshToken(jwt("refresh", 60)) };
    let err = Client::from_credentials(stale).unwrap().places().unwrap_err();
    assert_eq!(cause(&err), AbsError::SignInNeeded);
}

#[test]
fn a_second_refusal_after_renewing_is_sign_in_needed_after_exactly_one_retry() {
    let abs = FakeAbs::start();
    let client = signed_in(&abs);
    abs.with(|s| s.refuse_all_access = true);
    abs.http.clear();
    let err = client.libraries().unwrap_err();
    assert_eq!(cause(&err), AbsError::SignInNeeded);
    let paths: Vec<String> = abs.requests().iter().map(|r| r.path().to_string()).collect();
    assert_eq!(paths, ["/api/libraries", "/auth/refresh", "/api/libraries"]);
}

#[test]
fn a_token_about_to_expire_is_renewed_before_the_call() {
    let abs = FakeAbs::start();
    abs.with(|s| {
        s.omit_iat = true; // the expiry comes from `exp` alone
        s.access_ttl = 30; // under the client's one-minute margin
    });
    let client = signed_in(&abs);
    abs.with(|s| s.access_ttl = 3600);
    abs.http.clear();
    client.libraries().unwrap();
    let paths: Vec<String> = abs.requests().iter().map(|r| r.path().to_string()).collect();
    assert_eq!(paths, ["/auth/refresh", "/api/libraries"], "no refused request first");
}

#[test]
fn a_failed_early_renewal_keeps_using_the_token_while_it_still_works() {
    let abs = FakeAbs::start();
    abs.with(|s| {
        s.omit_iat = true;
        s.access_ttl = 30; // inside the one-minute margin, but still working
    });
    let client = signed_in(&abs);
    abs.with(|s| s.refresh_fails_with = Some(429));
    client.libraries().unwrap();
    assert_eq!(abs.refresh_calls(), 1, "tried to renew early");
    assert_eq!(abs.requests_to("/api/libraries").len(), 1, "and went on with the token it had");

    // Refused for real while renewing is rate limited: the server's own error.
    abs.expire_access_tokens();
    let err = client.libraries().unwrap_err();
    assert_eq!(cause(&err), AbsError::Server { status: 429, message: "Too many authentication requests".into() });

    // Renewing works again: so does the call.
    abs.with(|s| s.refresh_fails_with = None);
    client.libraries().unwrap();
}

#[test]
fn the_client_is_shared_between_threads() {
    fn shareable<T: Send + Sync + Clone + 'static>() {}
    shareable::<Client>();
    shareable::<CredentialStore>();
    shareable::<Credentials>();
}

#[test]
fn short_lived_tokens_are_renewed_at_half_their_life_not_before_every_call() {
    let abs = FakeAbs::start();
    abs.with(|s| s.access_ttl = 4); // a server set to 4-second tokens
    let client = signed_in(&abs);
    client.libraries().unwrap();
    assert_eq!(abs.refresh_calls(), 0, "a fresh token is used as it is");
    std::thread::sleep(Duration::from_millis(2_500));
    abs.http.clear();
    client.libraries().unwrap();
    let paths: Vec<String> = abs.requests().iter().map(|r| r.path().to_string()).collect();
    assert_eq!(paths, ["/auth/refresh", "/api/libraries"], "renewed at half its life, before the server refuses it");
}

#[test]
fn a_pc_clock_that_is_off_neither_renews_every_call_nor_misses_an_expiry() {
    // The server's clock is two hours behind this PC's: by the PC's clock its one-hour tokens
    // expired an hour ago. The client counts the token's lifetime from when it arrived instead.
    let abs = FakeAbs::start();
    abs.with(|s| s.clock_offset = -7_200);
    let client = signed_in(&abs);
    for _ in 0..5 {
        client.libraries().unwrap();
    }
    assert_eq!(abs.refresh_calls(), 0, "no renewal storm");
    let session_free = client.cover_url("li-1", None); // no network
    assert!(!session_free.contains("token"));

    // Two hours ahead: tokens look valid for three hours by the PC's clock, but the stream URL's
    // expiry still says one hour from now.
    let abs = FakeAbs::start();
    abs.with(|s| {
        s.clock_offset = 7_200;
        s.books.insert("li-00001".into(), expanded_book("li-00001"));
        s.session_answer = session_answer("ses-9");
    });
    let client = signed_in(&abs);
    let session = client.play("li-00001", "pc").unwrap();
    let url = client.track_url(&session.audio_tracks[0]).unwrap();
    let exp = url.expires_at.unwrap();
    assert!(exp > now() + 3_500 && exp <= now() + 3_600, "an hour from now on this PC's clock, not three");
}

#[test]
fn threads_that_find_the_token_refused_together_renew_once() {
    let abs = FakeAbs::start();
    let client = signed_in(&abs);
    let renewals = Arc::new(Mutex::new(0));
    {
        let renewals = renewals.clone();
        client.on_renewed(move |_| *renewals.lock().unwrap() += 1);
    }
    abs.expire_access_tokens();
    std::thread::scope(|s| {
        for _ in 0..8 {
            let c = client.clone();
            s.spawn(move || c.libraries().unwrap());
        }
    });
    assert_eq!(abs.refresh_calls(), 1, "one renewal for eight refused calls");
    assert_eq!(*renewals.lock().unwrap(), 1);
}

#[test]
fn signing_out_ends_the_refresh_token_on_the_server() {
    let abs = FakeAbs::start();
    let client = signed_in(&abs);
    let refresh = refresh_of(&client);
    client.sign_out().unwrap();
    assert_eq!(abs.requests_to("/logout")[0].header("x-refresh-token"), Some(refresh.as_str()));
    assert!(abs.with(|s| !s.refresh.contains(&refresh)));
}

// ---------------------------------------------------------------------------------------------
// API keys
// ---------------------------------------------------------------------------------------------

#[test]
fn an_api_key_is_sent_as_a_bearer_token_and_never_renewed() {
    let abs = FakeAbs::start();
    let key = abs.add_api_key();
    let client = Client::sign_in_with_api_key(abs.url(), &key).unwrap();
    assert_eq!(client.username(), USER, "asked the server who the key belongs to");
    assert_eq!(client.credentials().auth, Auth::ApiKey(key.clone()));
    client.libraries().unwrap();
    for r in abs.requests() {
        assert_eq!(r.header("authorization"), Some(format!("Bearer {key}").as_str()), "{}", r.target);
    }
    assert!(abs.requests_to("/login").is_empty() && abs.refresh_calls() == 0);

    // Revoked: sign in again, with nothing to renew.
    abs.with(|s| s.api_keys.clear());
    let err = client.libraries().unwrap_err();
    assert_eq!(cause(&err), AbsError::SignInNeeded);
    assert_eq!(abs.refresh_calls(), 0);

    // A key the server does not know is refused at sign-in.
    let err = Client::sign_in_with_api_key(abs.url(), "not-a-key").unwrap_err();
    assert_eq!(cause(&err), AbsError::LoginRefused);

    // Saved and loaded: still a key, still never renewed.
    let key2 = abs.add_api_key();
    let saved = Credentials { server: abs.url().into(), username: USER.into(), auth: Auth::ApiKey(key2) };
    let c = Client::from_credentials(Credentials::from_json(&saved.to_json()).unwrap()).unwrap();
    c.places().unwrap();
    assert_eq!(abs.refresh_calls(), 0);
}

// ---------------------------------------------------------------------------------------------
// Books
// ---------------------------------------------------------------------------------------------

#[test]
fn libraries_are_the_book_libraries_in_order() {
    let abs = FakeAbs::start();
    abs.with(|s| {
        s.libraries = json!({ "libraries": [
            { "id": "lib-pods", "name": "Podcasts", "mediaType": "podcast", "displayOrder": 1, "folders": [], "settings": {} },
            { "id": "lib-2", "name": "Second", "mediaType": "book", "displayOrder": 3, "folders": [], "settings": {} },
            { "id": "lib-1", "name": "Audiobooks", "mediaType": "book", "displayOrder": 2, "folders": [], "settings": {} }
        ]})
    });
    let libs = signed_in(&abs).libraries().unwrap();
    assert_eq!(
        libs,
        [
            Library { id: "lib-1".into(), name: "Audiobooks".into(), display_order: 2, updated_ms: None },
            Library { id: "lib-2".into(), name: "Second".into(), display_order: 3, updated_ms: None }
        ]
    );
}

#[test]
fn a_whole_library_is_read_in_pages_of_minified_books() {
    let abs = FakeAbs::start();
    abs.with(|s| s.items = (0..1_234).map(list_item).collect());
    let client = signed_in(&abs);
    abs.http.clear();
    let books = client.books("lib-books").unwrap();
    assert_eq!(books.len(), 1_234);
    let ids: Vec<String> = (0..1_234).map(|i| format!("li-{i:05}")).collect();
    assert_eq!(books.iter().map(|b| b.id.clone()).collect::<Vec<_>>(), ids, "oldest added first, each once");

    let mut pages: Vec<String> = abs.requests_to("/api/libraries/lib-books/items").iter().map(|r| r.query("page").unwrap()).collect();
    pages.sort();
    assert_eq!(pages, ["0", "1", "2"]);
    for r in abs.requests_to("/api/libraries/lib-books/items") {
        assert_eq!((r.query("limit").as_deref(), r.query("minified").as_deref(), r.query("sort").as_deref()), (Some("500"), Some("1"), Some("addedAt")));
    }

    let b = &books[8];
    assert_eq!(b.title, "Book 8");
    assert_eq!(b.authors, ["Author 8"]);
    assert_eq!(b.narrators, ["Reader One", "Reader Two"]);
    assert_eq!(b.series, [SeriesPosition { name: "Cycle".into(), sequence: Some("2".into()) }]);
    assert_eq!(b.duration, 36_000.25);
    assert_eq!(b.added_at_ms, 1_700_000_008_000);
    assert!(b.has_cover && b.playable());

    // One page on its own.
    let page = client.books_page("lib-books", 2, 100).unwrap();
    assert_eq!((page.total, page.books.len(), page.books[0].id.as_str()), (1_234, 100, "li-00200"));
}

#[test]
fn continue_listening_is_the_continue_listening_shelf() {
    let abs = FakeAbs::start();
    abs.with(|s| {
        s.shelves = json!([
            { "id": "recently-added", "label": "Recently Added", "type": "book", "entities": [list_item(9)], "total": 1 },
            { "id": "continue-listening", "label": "Continue Listening", "labelStringKey": "LabelContinueListening", "type": "book",
              "entities": [list_item(3), list_item(1)], "total": 2 },
            { "id": "recent-series", "label": "Recent Series", "type": "series", "entities": [{ "id": "se-1", "name": "S", "books": [] }], "total": 1 }
        ])
    });
    let client = signed_in(&abs);
    let books = client.continue_listening("lib-books", 25).unwrap();
    assert_eq!(books.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(), ["li-00003", "li-00001"]);
    let req = &abs.requests_to("/api/libraries/lib-books/personalized")[0];
    assert_eq!(req.query("limit").as_deref(), Some("25"));

    // Nothing in progress: the server leaves the shelf out.
    abs.with(|s| s.shelves = json!([{ "id": "recently-added", "type": "book", "entities": [list_item(9)] }]));
    assert!(client.continue_listening("lib-books", 25).unwrap().is_empty());
}

#[test]
fn the_personalized_shelves_are_the_books_shelves_in_the_servers_order() {
    let abs = FakeAbs::start();
    abs.with(|s| {
        s.shelves = json!([
            { "id": "recently-added", "label": "Recently Added", "type": "book", "entities": [list_item(9)], "total": 1 },
            { "id": "continue-listening", "label": "Continue Listening", "type": "book", "entities": [list_item(3), list_item(1)], "total": 2 },
            { "id": "recent-series", "label": "Recent Series", "type": "series", "entities": [{ "id": "se-1", "name": "S", "books": [] }], "total": 1 },
            { "id": "listen-again", "label": "Listen Again", "type": "book", "entities": [], "total": 0 },
            { "id": "discover", "label": "Discover", "type": "book", "entities": null }
        ])
    });
    let client = signed_in(&abs);
    let shelves = client.personalized("lib-books", 30).unwrap();
    assert_eq!(shelves.iter().map(|s| (s.id.as_str(), s.label.as_str(), s.books.iter().map(|b| b.id.as_str()).collect::<Vec<_>>())).collect::<Vec<_>>(), [
        ("recently-added", "Recently Added", vec!["li-00009"]),
        ("continue-listening", "Continue Listening", vec!["li-00003", "li-00001"])
    ], "series and empty shelves are left out");
    assert_eq!(abs.requests_to("/api/libraries/lib-books/personalized")[0].query("limit").as_deref(), Some("30"));
}

/// A chapter named only by its number reads "Chapter 15" (no leading zeros), an unnamed one
/// "Chapter <position>", and any other title as the server sent it. The rule is in the parse, so
/// the page, the play request and the bar all say the same.
#[test]
fn chapter_titles_that_are_only_numbers_or_empty_are_named_once_in_the_parse() {
    let abs = FakeAbs::start();
    let titled = |chapters: serde_json::Value| {
        let mut book = expanded_book("li-00001");
        book["media"]["chapters"] = chapters;
        book
    };
    let list = json!([
        { "id": 0, "start": 0.0, "end": 100.0, "title": "001" },
        { "id": 1, "start": 100.0, "end": 200.0, "title": " 015 " },
        { "id": 2, "start": 200.0, "end": 300.0, "title": "" },
        { "id": 3, "start": 300.0, "end": 400.0, "title": "Prologue" },
        { "id": 4, "start": 400.0, "end": 500.0, "title": "000" },
        { "id": 5, "start": 500.0, "end": 600.0, "title": "Chapter 7: 2" }
    ]);
    abs.with(|s| {
        s.books.insert("li-00001".into(), titled(list.clone()));
        s.session_answer = session_answer("ses-1");
        s.session_answer["chapters"] = list.clone();
    });
    let client = signed_in(&abs);
    let want = ["Chapter 1", "Chapter 15", "Chapter 3", "Prologue", "Chapter 0", "Chapter 7: 2"];
    let book = client.book("li-00001").unwrap();
    assert_eq!(book.chapters.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), want);
    let session = client.play("li-00001", "pc-7f3a").unwrap();
    assert_eq!(session.chapters.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), want);
}

#[test]
fn one_book_in_full_has_its_chapters_files_and_place() {
    let abs = FakeAbs::start();
    abs.with(|s| s.books.insert("li-00001".into(), expanded_book("li-00001")));
    let client = signed_in(&abs);
    let book = client.book("li-00001").unwrap();
    let req = &abs.requests_to("/api/items/li-00001")[0];
    assert_eq!((req.query("expanded").as_deref(), req.query("include").as_deref()), (Some("1"), Some("progress")));

    assert_eq!(book.summary.title, "The Lost Way");
    assert_eq!(book.summary.subtitle.as_deref(), Some("A Novel"));
    assert_eq!(book.summary.authors, ["Smith, Jr., Anne", "Bo Li"], "exact names from the expanded answer");
    assert_eq!(book.summary.narrators, ["Reader One"]);
    assert_eq!(
        book.summary.series,
        [SeriesPosition { name: "Wanderers".into(), sequence: Some("1".into()) }, SeriesPosition { name: "Omnibus".into(), sequence: None }]
    );
    assert_eq!(book.summary.duration, 3000.5);
    assert_eq!(book.description.as_deref(), Some("A ship & its crew."));
    assert_eq!(book.chapters.iter().map(|c| (c.id, c.start, c.title.as_str())).collect::<Vec<_>>(), [(0, 0.0, "One"), (1, 1000.0, "Two"), (2, 2000.0, "Three")]);
    assert_eq!(book.chapters[2].end, 3000.5);
    assert_eq!(book.audio_files.iter().map(|f| (f.index, f.ino.as_str(), f.filename.as_str())).collect::<Vec<_>>(), [(1, "111", "part1.mp3"), (2, "222", "part2.mp3")], "in order, the excluded file left out");
    assert_eq!(book.audio_files[0].mime_type.as_deref(), Some("audio/mpeg"));
    let p = book.progress.unwrap();
    assert_eq!((p.item_id.as_str(), p.current_time, p.progress, p.is_finished), ("li-00001", 1200.5, 0.4, false));

    let err = client.book("li-nothing").unwrap_err();
    assert_eq!(cause(&err).status(), Some(404));
}

#[test]
fn cover_urls_need_no_token() {
    let abs = FakeAbs::start();
    let client = signed_in(&abs);
    let url = client.cover_url("li-00001", Some(400));
    assert_eq!(url, format!("{}/api/items/li-00001/cover?format=jpeg&width=400", abs.url()));
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    assert_eq!(agent.get(&url).call().unwrap().status().as_u16(), 200);
}

// ---------------------------------------------------------------------------------------------
// Places
// ---------------------------------------------------------------------------------------------

#[test]
fn places_are_read_from_me_and_one_place_from_its_own_route() {
    let abs = FakeAbs::start();
    abs.with(|s| {
        s.progress = vec![
            progress_entry("li-00001", 1800.0, false, None),
            progress_entry("li-00002", 3600.0, true, None),
            progress_entry("li-pod", 10.0, false, Some("ep-1")),
        ]
    });
    let client = signed_in(&abs);
    let places = client.places().unwrap();
    assert_eq!(places.iter().map(|p| p.item_id.as_str()).collect::<Vec<_>>(), ["li-00001", "li-00002"], "podcast episodes left out");
    assert_eq!((places[0].current_time, places[0].progress, places[0].is_finished, places[0].finished_at_ms), (1800.0, 0.5, false, None));
    assert_eq!((places[1].is_finished, places[1].finished_at_ms, places[1].last_update_ms), (true, Some(1_700_001_000_000), 1_700_001_000_000));

    let one = client.place("li-00001").unwrap().unwrap();
    assert_eq!(one.current_time, 1800.0);
    assert!(client.place("li-never-started").unwrap().is_none(), "404 means not started");
}

// ---------------------------------------------------------------------------------------------
// Listening
// ---------------------------------------------------------------------------------------------

fn with_session(abs: &FakeAbs) {
    abs.with(|s| {
        s.books.insert("li-00001".into(), expanded_book("li-00001"));
        s.session_answer = session_answer("ses-42");
    });
}

#[test]
fn play_sends_the_device_and_direct_play_and_answers_the_typed_session() {
    let abs = FakeAbs::start();
    with_session(&abs);
    let client = signed_in(&abs);
    let session = client.play("li-00001", "pc-7f3a").unwrap();

    let req = &abs.requests_to("/api/items/li-00001/play")[0];
    assert_eq!(req.method, "POST");
    assert_eq!(
        req.json(),
        json!({
            "deviceInfo": { "clientName": "Prestissimo", "clientVersion": env!("CARGO_PKG_VERSION"), "deviceId": "pc-7f3a" },
            "mediaPlayer": "prestissimo",
            "forceDirectPlay": true,
            "forceTranscode": false,
            "supportedMimeTypes": ["audio/mp4", "audio/x-m4b", "audio/mpeg", "audio/flac", "audio/aac"]
        })
    );

    assert_eq!(session.id, "ses-42");
    assert_eq!(session.item_id, "li-00001");
    assert_eq!((session.current_time, session.duration, session.play_method), (1200.5, 3000.5, 0));
    assert_eq!((session.display_title.as_str(), session.display_author.as_str()), ("The Lost Way", "Anne Smith"));
    assert_eq!(
        session.audio_tracks.iter().map(|t| (t.index, t.start_offset, t.content_url.as_str())).collect::<Vec<_>>(),
        [(1, 0.0, "/api/items/li-00001/file/111"), (2, 1500.25, "/api/items/li-00001/file/222")],
        "in book order"
    );
    assert_eq!(session.chapters.len(), 2);
    let (track, at) = session.track_at(2000.0).unwrap();
    assert_eq!((track.index, at), (2, 499.75));
    assert_eq!(session.track_at(-5.0).unwrap().0.index, 1);
    assert_eq!(session.chapter_at(1600.0).unwrap().title, "Two");

    let err = client.play("li-no-audio", "pc-7f3a").unwrap_err();
    assert_eq!(cause(&err).status(), Some(404));
}

#[test]
fn sync_and_close_send_place_listened_time_and_duration() {
    let abs = FakeAbs::start();
    with_session(&abs);
    let client = signed_in(&abs);
    let session = client.play("li-00001", "pc").unwrap();
    client.sync(&session.id, &ListeningReport { current_time: 1230.5, time_listened: 30.0, duration: 3000.5 }).unwrap();
    client.close(&session.id, &ListeningReport { current_time: 1240.0, time_listened: 9.5, duration: 3000.5 }).unwrap();

    let sync = &abs.requests_to("/api/session/ses-42/sync")[0];
    assert_eq!(sync.method, "POST");
    assert_eq!(sync.json(), json!({ "currentTime": 1230.5, "timeListened": 30.0, "duration": 3000.5 }));
    let close = &abs.requests_to("/api/session/ses-42/close")[0];
    assert_eq!(close.json(), json!({ "currentTime": 1240.0, "timeListened": 9.5, "duration": 3000.5 }));

    // Closed: the server no longer knows the session.
    let err = client.sync(&session.id, &ListeningReport { current_time: 1.0, time_listened: 1.0, duration: 3000.5 }).unwrap_err();
    assert_eq!(cause(&err), AbsError::Server { status: 404, message: "Not Found".into() });
}

#[test]
fn a_track_url_carries_the_token_in_the_query_and_opens_with_no_headers() {
    let abs = FakeAbs::start();
    with_session(&abs);
    let client = signed_in(&abs);
    let session = client.play("li-00001", "pc").unwrap();
    let stream = client.track_url(&session.audio_tracks[0]).unwrap();
    let token = login_access_token(&abs);
    assert_eq!(stream.url, format!("{}/api/items/li-00001/file/111?token={token}", abs.url()));
    let exp = stream.expires_at.unwrap();
    assert!(exp > now() + 3000 && exp <= now() + 3600, "an hour, as the token says");
    assert!(!format!("{stream:?}").contains(&token), "debug output hides the token");

    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    let mut resp = agent.get(&stream.url).call().unwrap();
    assert_eq!(resp.status().as_u16(), 200, "the server takes ?token=");
    assert_eq!(resp.body_mut().read_to_string().unwrap(), "AUDIO");
    let fetched = abs.requests_to("/api/items/li-00001/file/111");
    assert!(fetched[0].header("authorization").is_none(), "no header was needed");

    // Expired: refused until a fresh URL is asked for.
    abs.expire_access_tokens();
    assert_eq!(agent.get(&stream.url).call().unwrap().status().as_u16(), 401);
    abs.with(|s| {
        // A token with 5 minutes left by its `exp` (no `iat`, so its lifetime is unknown): under
        // the ten minutes a stream URL wants.
        s.access_ttl = 300;
        s.omit_iat = true;
    });
    client.libraries().unwrap(); // renews (401) and gets that token
    abs.with(|s| {
        s.access_ttl = 3600;
        s.omit_iat = false;
    });
    let before = abs.refresh_calls();
    let fresh = client.track_url(&session.audio_tracks[0]).unwrap();
    assert_eq!(abs.refresh_calls(), before + 1, "a token with under 10 minutes left is renewed for a stream");
    assert_eq!(agent.get(&fresh.url).call().unwrap().status().as_u16(), 200);

    // The session's own track URL needs no token while the session is open.
    let open = client.session_track_url(&session.id, 1);
    assert_eq!(open, format!("{}/public/session/ses-42/track/1", abs.url()));
    assert_eq!(agent.get(&open).call().unwrap().status().as_u16(), 200);
}

// ---------------------------------------------------------------------------------------------
// Failures
// ---------------------------------------------------------------------------------------------

/// An address where nothing listens: a port that was just free.
fn dead_address() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    format!("http://127.0.0.1:{port}")
}

#[test]
fn a_server_that_does_not_answer_is_offline() {
    let dead = dead_address();
    let err = Client::sign_in(&dead, USER, PASSWORD).unwrap_err();
    assert!(cause(&err).is_offline(), "{err:#}");
    assert!(!format!("{err:#}").contains(PASSWORD));

    let saved = Credentials { server: dead.clone(), username: USER.into(), auth: Auth::RefreshToken("rt".into()) };
    let err = Client::from_credentials(saved).unwrap().books("lib").unwrap_err();
    assert!(matches!(cause(&err), AbsError::Offline(_)), "{err:#}");

    let keyed = Credentials { server: dead, username: USER.into(), auth: Auth::ApiKey("k".into()) };
    let err = Client::from_credentials(keyed).unwrap().places().unwrap_err();
    assert!(cause(&err).is_offline(), "{err:#}");
}

#[test]
fn a_redirect_is_reported_with_the_new_address_not_followed() {
    let abs = FakeAbs::start();
    abs.with(|s| s.redirect_to = Some("https://abs.example.com".into()));
    let err = signed_in(&abs).libraries().unwrap_err();
    match cause(&err) {
        // The host only: never the path, a port or an address of this PC.
        AbsError::Server { status: 301, message } => assert_eq!(message, "abs.example.com"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_answer_that_is_not_audiobookshelf_is_a_bad_answer() {
    let http = HttpServer::start(|_| Response::text(200, "<html>a router's login page</html>"));
    let err = Client::sign_in(&http.base, USER, PASSWORD).unwrap_err();
    assert!(matches!(cause(&err), AbsError::BadAnswer(_)), "{err:#}");
    let msg = format!("{err:#}");
    assert!(!msg.contains(PASSWORD), "{msg}");
}

#[test]
fn too_many_sign_in_attempts_are_a_server_error_with_its_message() {
    let http = HttpServer::start(|_| Response::json(429, &json!({ "error": "Too many authentication requests" })));
    let err = Client::sign_in(&http.base, USER, PASSWORD).unwrap_err();
    assert_eq!(cause(&err), AbsError::Server { status: 429, message: "Too many authentication requests".into() });
}

// ---------------------------------------------------------------------------------------------
// Budget
// ---------------------------------------------------------------------------------------------

/// The largest plausible library, 5,000 books, read whole through the HTTP client: ten pages of
/// 500 (about 9 MB of JSON), four in flight. The fake answers at once, so this times the client
/// (requests, reading, parsing, assembling), not a real server's database.
#[test]
fn budget_reading_a_5000_book_library() {
    let abs = FakeAbs::start();
    abs.with(|s| s.items = (0..5_000).map(list_item).collect());
    let client = signed_in(&abs);
    client.libraries().unwrap_or_default(); // the first connection, outside the clock
    let budget = Duration::from_millis(1_500);
    let t = Instant::now();
    let books = client.books("lib-books").unwrap();
    let elapsed = t.elapsed();
    assert_eq!(books.len(), 5_000);
    println!("reading 5,000 books through HTTP: {elapsed:?} (budget {budget:?})");
    assert!(elapsed < budget, "reading 5,000 books took {elapsed:?}, over the {budget:?} budget");
}

// ---------------------------------------------------------------------------------------------
// For the download service: a bearer token and a file's address
// ---------------------------------------------------------------------------------------------

/// A download's sign-in goes in its header, so its address carries none. The token is renewed
/// first when it has under 10 minutes left, as a stream address's is.
#[test]
fn an_access_token_is_renewed_near_its_expiry_and_a_file_url_carries_none() {
    let abs = FakeAbs::start();
    let client = signed_in(&abs);
    let login = login_access_token(&abs);
    abs.http.clear();
    // An hour left: the token as it is, with no call to the server.
    assert_eq!(client.access_token().unwrap(), login);
    assert!(abs.requests().is_empty(), "{:?}", abs.requests());

    // Five minutes left: renewed first.
    let abs = FakeAbs::start();
    abs.with(|s| {
        s.omit_iat = true; // the expiry comes from `exp` alone
        s.access_ttl = 300;
    });
    let client = signed_in(&abs);
    let login = login_access_token(&abs);
    abs.http.clear();
    let token = client.access_token().unwrap();
    assert_eq!(abs.refresh_calls(), 1, "renewed before it was handed out");
    assert_ne!(token, login);
    assert!(abs.with(|s| s.access.contains(&token)), "the renewed token");

    let url = client.file_url("li-00001", "ino-5");
    assert_eq!(url, format!("{}/api/items/li-00001/file/ino-5", abs.url()));
    assert!(!url.contains("token") && !url.contains(&token), "{url}");
}

/// A download's 401: the token it carried is renewed, unless another call renewed it already.
#[test]
fn a_token_refused_for_a_download_is_renewed_unless_renewed_already() {
    let abs = FakeAbs::start();
    let client = signed_in(&abs);
    let first = client.access_token().unwrap();
    let renewed = client.renewed_access_token(&first).unwrap();
    assert_ne!(renewed, first);
    assert_eq!(abs.refresh_calls(), 1);
    assert_eq!(client.renewed_access_token(&first).unwrap(), renewed, "renewed already: the new one");
    assert_eq!(abs.refresh_calls(), 1);
    // An API key is never renewed: a refused one is a sign-in to make again.
    let key = abs.add_api_key();
    let with_key = Client::sign_in_with_api_key(abs.url(), &key).unwrap();
    assert_eq!(cause(&with_key.renewed_access_token(&key).unwrap_err()), AbsError::SignInNeeded);
}
