use super::*;
use prestissimo_audiobookshelf::Book;
use prestissimo_bookplayer::NullOutput;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;
use std::time::Duration;

fn plugin() -> (Audiobooks, mpsc::Receiver<Work>) {
    let (tx, rx) = mpsc::channel();
    let config = worker::Config { store: None, settings_path: None, output: Arc::new(|| Box::new(NullOutput::unpaced()) as _), downloads: None, stall_after: worker::STALL_AFTER };
    let mut p = Audiobooks::with_config(config);
    p.attach(Mailbox::new(|_| {}));
    p.worker = Some(tx);
    p.open = true;
    (p, rx)
}

fn requests(rx: &mpsc::Receiver<Work>) -> Vec<Request> {
    rx.try_iter().filter_map(|w| if let Work::Request(r) = w { Some(r) } else { None }).collect()
}

fn press(p: &mut Audiobooks, code: KeyCode) -> Reply {
    p.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn typed(p: &mut Audiobooks, text: &str) {
    for c in text.chars() {
        assert_eq!(press(p, KeyCode::Char(c)), Reply::Handled, "{c}");
    }
}

fn summary(n: usize, title: &str, author: &str) -> BookSummary {
    BookSummary {
        id: format!("b{n}"),
        library_id: "lib".into(),
        title: title.into(),
        subtitle: None,
        authors: vec![author.into()],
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

fn place(id: &str, at: f64, finished: bool) -> Progress {
    Progress {
        item_id: id.into(),
        current_time: at,
        duration: 36_000.0,
        progress: at / 36_000.0,
        is_finished: finished,
        finished_at_ms: None,
        started_at_ms: None,
        last_update_ms: 0,
        hidden_from_continue_listening: false,
    }
}

fn chapters() -> Vec<Chapter> {
    (0..4).map(|i| Chapter { id: i, start: i as f64 * 9000.0, end: (i + 1) as f64 * 9000.0, title: format!("Chapter {}", i + 1) }).collect()
}

fn library(p: &mut Audiobooks) {
    p.update(Update::SignedIn { server: "https://books.example".into(), username: "reader".into() });
    let books = vec![summary(1, "Song of Embers", "Brandon Marlow"), summary(2, "Lantern", "Will Hart"), summary(3, "Mistfall", "Brandon Marlow")];
    let places = [("b1".to_owned(), place("b1", 15_052.8, false)), ("b2".to_owned(), place("b2", 36_000.0, true))].into_iter().collect();
    p.update(Update::Library { continuing: vec![books[0].clone()], books, places });
}

fn text(p: &Audiobooks, w: u16, h: u16) -> String {
    let area = Rect::new(0, 0, w, h);
    let mut buf = Buffer::empty(area);
    p.draw(&mut buf, area, Instant::now());
    buf.content.iter().map(|c| c.symbol()).collect()
}

#[test]
fn opening_tries_the_saved_sign_in_and_nothing_reaches_the_network_before() {
    let (tx, rx) = mpsc::channel();
    let config = worker::Config { store: None, settings_path: None, output: Arc::new(|| Box::new(NullOutput::unpaced()) as _), downloads: None, stall_after: worker::STALL_AFTER };
    let mut p = Audiobooks::with_config(config);
    p.attach(Mailbox::new(|_| {}));
    p.worker = Some(tx);
    assert!(requests(&rx).is_empty());
    assert_eq!(press(&mut p, KeyCode::Char('x')), Reply::Ignored, "a closed screen takes no keys");
    p.open();
    assert_eq!(requests(&rx), [Request::Restore]);
    assert!(!p.holds_audio());
}

#[test]
fn the_sign_in_form_takes_every_key_and_never_shows_the_password() {
    let (mut p, rx) = plugin();
    p.update(Update::NeedSignIn { server: String::new(), username: String::new(), message: None });
    typed(&mut p, "https://books.example");
    press(&mut p, KeyCode::Tab);
    typed(&mut p, "reader q1");
    press(&mut p, KeyCode::Tab);
    typed(&mut p, "s3cret-pass");
    let s = text(&p, 80, 16);
    assert!(s.contains("books.example") && s.contains("reader q1"));
    assert!(!s.contains("s3cret"), "the password is never drawn");
    assert_eq!(press(&mut p, KeyCode::Esc), Reply::Ignored, "Esc leaves the screen");
    press(&mut p, KeyCode::Enter);
    assert_eq!(
        requests(&rx),
        [Request::SignIn { server: "https://books.example".into(), username: "reader q1".into(), password: "s3cret-pass".into() }]
    );
    assert!(p.form.fields[2].is_empty(), "the password is not kept once sent");
    p.update(Update::NeedSignIn { server: "https://books.example".into(), username: "reader q1".into(), message: Some("That username and password were not accepted.".into()) });
    assert_eq!(p.form.focus, 2, "back on the password");
    assert!(text(&p, 80, 16).contains("not accepted"));
}

#[test]
fn the_library_lists_continue_listening_first_with_places_and_searches_as_you_type() {
    let (mut p, rx) = plugin();
    library(&mut p);
    let s = text(&p, 100, 20);
    assert!(s.contains("Continue Listening") && s.contains("All Books"), "{s}");
    assert!(s.contains("5 h 49 min left"), "the place shows as time left: {s}");
    assert!(s.contains("finished"));
    assert_eq!(p.shelf.selected().unwrap().title, "Song of Embers", "the cursor starts on the first book, not a heading");
    press(&mut p, KeyCode::Char('/'));
    typed(&mut p, "marlow mist");
    assert_eq!(p.shelf.rows, [Row::Book(1)], "every word must match: {:?}", p.shelf.rows);
    assert_eq!(p.shelf.selected().unwrap().title, "Mistfall");
    press(&mut p, KeyCode::Enter);
    assert_eq!(requests(&rx), [Request::Open("b3".into())]);
    assert!(matches!(p.screen, Screen::Book));
    press(&mut p, KeyCode::Esc);
    assert!(matches!(p.screen, Screen::Library));
    press(&mut p, KeyCode::Esc);
    assert!(p.shelf.search.is_none(), "Esc clears the search first");
    assert_eq!(press(&mut p, KeyCode::Esc), Reply::Ignored, "then Esc leaves the screen");
    for code in [KeyCode::Char('q'), KeyCode::Char('3'), KeyCode::Char(',')] {
        assert_eq!(press(&mut p, code), Reply::Ignored, "{code:?} is the player's");
    }
}

#[test]
fn playing_takes_the_speakers_at_once_and_letting_go_gives_them_back() {
    let (mut p, rx) = plugin();
    library(&mut p);
    press(&mut p, KeyCode::Char('P'));
    assert!(p.holds_audio(), "the player stops Apple Music while the book opens");
    assert_eq!(requests(&rx), [Request::Play { book: "b1".into(), at: None, epoch: p.epoch }]);
    assert_eq!(p.now_playing(Instant::now()).unwrap().state, "loading");
    p.update(Update::Now { epoch: p.epoch, now: Some(Now {
        book_id: "b1".into(),
        title: "Song of Embers".into(),
        author: "Brandon Marlow".into(),
        chapters: Arc::new(chapters()),
        duration: 36_000.0,
        position: 15_052.8,
        state: State::Playing,
        speed: 1.0,
        volume: 80,
    }) });
    let now = p.now_playing(Instant::now()).unwrap();
    assert_eq!((now.song.name.as_str(), now.song.album.as_str(), now.state.as_str()), ("Chapter 2", "Song of Embers", "playing"));
    assert!((now.position - 6052.8).abs() < 0.01 && now.duration == 9000.0, "the bar shows the chapter: {now:?}");
    assert!(now.song.catalog_id.is_none());
    p.release_audio();
    assert!(!p.holds_audio());
    assert_eq!(requests(&rx), [Request::Release { epoch: p.epoch }]);
    p.release_audio();
    assert!(requests(&rx).is_empty(), "letting go twice asks once");
    assert!(p.command(Command::Play).is_err(), "nothing to control once let go");
}

#[test]
fn transport_keys_and_commands_reach_the_worker_while_a_book_holds_the_speakers() {
    let (mut p, rx) = plugin();
    library(&mut p);
    assert_eq!(press(&mut p, KeyCode::Left), Reply::Ignored, "no book playing: Left is not a skip");
    p.update(Update::Now { epoch: p.epoch, now: Some(Now {
        book_id: "b1".into(),
        title: "Song of Embers".into(),
        author: "A".into(),
        chapters: Arc::new(chapters()),
        duration: 36_000.0,
        position: 100.0,
        state: State::Playing,
        speed: 1.5,
        volume: 80,
    }) });
    for code in [KeyCode::Char(' '), KeyCode::Left, KeyCode::Right, KeyCode::Char('n'), KeyCode::Char('p'), KeyCode::Char(']'), KeyCode::Char('['), KeyCode::Char('-')] {
        assert_eq!(press(&mut p, code), Reply::Handled, "{code:?}");
    }
    assert_eq!(
        requests(&rx),
        [
            Request::Transport(Command::Pause),
            Request::Transport(Command::Back),
            Request::Transport(Command::Forward),
            Request::Transport(Command::Next),
            Request::Transport(Command::Previous),
            Request::Speed(1.6),
            Request::Speed(1.4),
            Request::Transport(Command::SetVolume(75)),
        ]
    );
    assert_eq!(p.command(Command::Seek(30.0)), Ok(()));
    assert_eq!(requests(&rx), [Request::Transport(Command::Seek(30.0))]);
}

#[test]
fn a_books_page_plays_from_a_chapter_or_resumes() {
    let (mut p, rx) = plugin();
    library(&mut p);
    press(&mut p, KeyCode::Enter);
    requests(&rx);
    let book = Book {
        summary: summary(1, "Song of Embers", "Brandon Marlow"),
        description: None,
        publisher: None,
        published_year: None,
        genres: Vec::new(),
        language: None,
        chapters: chapters(),
        audio_files: Vec::new(),
        progress: Some(place("b1", 15_052.8, false)),
    };
    p.update(Update::Book(Box::new(book)));
    assert_eq!(p.page.as_ref().unwrap().cursor, 1, "the cursor starts on the chapter of the place");
    let s = text(&p, 100, 20);
    assert!(s.contains("Chapter 2 of 4") && s.contains("read by A Reader"), "{s}");
    press(&mut p, KeyCode::Down);
    press(&mut p, KeyCode::Enter);
    assert_eq!(requests(&rx), [Request::Play { book: "b1".into(), at: Some(18_000.0), epoch: p.epoch }]);
    p.release_audio();
    requests(&rx);
    press(&mut p, KeyCode::Char('P'));
    assert_eq!(requests(&rx), [Request::Play { book: "b1".into(), at: None, epoch: p.epoch }], "P resumes from the place");
}

#[test]
fn signing_out_is_asked_first() {
    let (mut p, rx) = plugin();
    library(&mut p);
    press(&mut p, KeyCode::Char('X'));
    assert!(text(&p, 100, 20).contains("Sign out of Audiobookshelf?"));
    press(&mut p, KeyCode::Char('n'));
    assert!(requests(&rx).is_empty());
    press(&mut p, KeyCode::Char('X'));
    press(&mut p, KeyCode::Char('y'));
    assert_eq!(requests(&rx), [Request::SignOut]);
}

#[test]
fn every_screen_draws_in_small_areas() {
    let (mut p, _rx) = plugin();
    for (w, h) in [(0, 0), (5, 3), (24, 8), (40, 10), (120, 40)] {
        text(&p, w, h);
    }
    library(&mut p);
    p.update(Update::Now { epoch: p.epoch, now: Some(Now {
        book_id: "b1".into(),
        title: "Song of Embers".into(),
        author: "A".into(),
        chapters: Arc::new(chapters()),
        duration: 36_000.0,
        position: 100.0,
        state: State::Paused,
        speed: 1.0,
        volume: 80,
    }) });
    for (w, h) in [(0, 0), (5, 3), (24, 8), (40, 10), (120, 40)] {
        text(&p, w, h);
    }
}

/// The largest plausible library: 5,000 books. Each search keystroke plus a frame, and each
/// cursor move plus a frame, stays within a frame.
#[test]
fn five_thousand_books_search_and_scroll_within_a_frame() {
    let _budget = crate::budget_lock();
    let (mut p, _rx) = plugin();
    p.update(Update::SignedIn { server: "https://books.example".into(), username: "reader".into() });
    let books: Vec<BookSummary> = (0..5000).map(|n| summary(n, &format!("The Book of Things {n}"), &format!("Author {}", n % 400))).collect();
    let places = books.iter().take(300).map(|b| (b.id.clone(), place(&b.id, 1000.0, false))).collect();
    let t = Instant::now();
    p.update(Update::Library { continuing: books[..20].to_vec(), books, places });
    let load = t.elapsed();
    let area = Rect::new(0, 0, 200, 60);
    let mut buf = Buffer::empty(area);
    let mut worst = Duration::ZERO;
    press(&mut p, KeyCode::Char('/'));
    for c in "author 12 things".chars() {
        let t = Instant::now();
        press(&mut p, KeyCode::Char(c));
        buf.reset();
        p.draw(&mut buf, area, Instant::now());
        worst = worst.max(t.elapsed());
    }
    press(&mut p, KeyCode::Esc);
    for n in 0..1000 {
        let t = Instant::now();
        press(&mut p, if n % 3 == 0 { KeyCode::PageDown } else { KeyCode::Down });
        buf.reset();
        p.draw(&mut buf, area, Instant::now());
        worst = worst.max(t.elapsed());
    }
    eprintln!("5,000 books: loaded in {load:?}; worst key plus frame {worst:?}");
    assert!(load < Duration::from_millis(100), "{load:?}");
    assert!(worst < Duration::from_millis(16), "{worst:?}");
}

/// Live, against a real Audiobookshelf server, through a silent output (no speakers needed):
/// signs in, plays a book from its place for 20 s as Prestissimo would, checks the server's place
/// moved on, then puts the place back where it was. Prints timings and counts, never a title.
///
/// Use a book nobody is listening to: the test refuses a book in progress, and only puts a place
/// back when the server still holds the test's own (another app listening meanwhile wins).
///
/// ```text
/// $env:PRESTISSIMO_ABS_SERVER = "https://..."; $env:PRESTISSIMO_ABS_USER = "..."; $env:PRESTISSIMO_ABS_PASSWORD = "..."
/// $env:PRESTISSIMO_ABS_BOOK = "<part of a title>"
/// .\build.ps1 test --release -p prestissimo-audiobooks --lib live '--' --ignored --nocapture
/// ```
#[test]
#[ignore = "a real Audiobookshelf server; moves a book's place for a moment and puts it back"]
fn live_play_a_book_and_the_server_follows() {
    use prestissimo_audiobookshelf::Client;
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
    let (server, user, password) = (env("PRESTISSIMO_ABS_SERVER"), env("PRESTISSIMO_ABS_USER"), env("PRESTISSIMO_ABS_PASSWORD"));
    let wanted = env("PRESTISSIMO_ABS_BOOK").to_lowercase();
    let dir = std::env::temp_dir().join(format!("prs-audiobooks-live-{}", std::process::id()));
    let config = worker::Config {
        store: Some(prestissimo_audiobookshelf::CredentialStore::at(dir.join("audiobookshelf.json"))),
        settings_path: Some(dir.join("audiobooks.json")),
        output: Arc::new(|| Box::new(NullOutput::paced(1.0)) as _),
        downloads: None,
        stall_after: worker::STALL_AFTER,
    };
    let (tx, rx) = mpsc::channel::<Box<dyn Any + Send>>();
    let tx = std::sync::Mutex::new(tx);
    let mut p = Audiobooks::with_config(config);
    p.attach(Mailbox::new(move |m| {
        let _ = tx.lock().unwrap().send(m);
    }));
    let started = Instant::now();
    let say = |what: &str| eprintln!("[{:>6} ms] {what}", started.elapsed().as_millis());
    let pump = |p: &mut Audiobooks, limit: Duration, done: &dyn Fn(&Audiobooks) -> bool| -> bool {
        let end = Instant::now() + limit;
        while !done(p) {
            let Some(left) = end.checked_duration_since(Instant::now()) else { return false };
            if let Ok(m) = rx.recv_timeout(left) {
                p.message(m);
            }
        }
        true
    };
    p.open();
    assert!(pump(&mut p, Duration::from_secs(10), &|p| matches!(p.screen, Screen::SignIn)), "no sign-in screen");
    p.ask(Request::SignIn { server: server.clone(), username: user.clone(), password: password.clone() });
    assert!(pump(&mut p, Duration::from_secs(30), &|p| p.shelf.loaded), "the library did not load: {:?}", p.notice);
    say(&format!("signed in; {} books, {} continuing, {} places", p.shelf.books.len(), p.shelf.continuing.len(), p.shelf.places.len()));
    let book = p.shelf.books.iter().find(|b| b.title.to_lowercase().contains(&wanted)).cloned().expect("PRESTISSIMO_ABS_BOOK not found");
    let before = p.shelf.places.get(&book.id).map_or(0.0, |x| x.current_time);
    let in_progress = p.shelf.places.get(&book.id).is_some_and(|x| x.current_time > 0.0 && !x.is_finished);
    assert!(!in_progress, "PRESTISSIMO_ABS_BOOK is a book in progress: pick one nobody is listening to");
    say(&format!("the book's place: {before:.1} s"));
    p.play(&book, None);
    let opened = Instant::now();
    assert!(pump(&mut p, Duration::from_secs(60), &|p| p.now.as_ref().is_some_and(|n| n.state == State::Playing)), "it did not start: {:?}", p.notice);
    say(&format!("playing after {:?}, from {:.1} s", opened.elapsed(), p.now.as_ref().unwrap().position));
    pump(&mut p, Duration::from_secs(20), &|_| false);
    p.command(Command::Pause).unwrap();
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.now.as_ref().is_some_and(|n| n.state == State::Paused)));
    let heard = p.now.as_ref().unwrap().position;
    let check = Client::sign_in(&server, &user, &password).unwrap();
    let on_server = check.place(&book.id).unwrap().map_or(0.0, |x| x.current_time);
    say(&format!("paused at {heard:.1} s; the server holds {on_server:.1} s"));
    assert!((on_server - heard).abs() < 2.0, "the server did not follow");
    assert!(on_server > before + 15.0, "the place did not move on by the 20 s played");
    // Letting go while the book still plays (no pause first) reports the place it got to.
    p.release_audio();
    pump(&mut p, Duration::from_secs(3), &|_| false);
    p.play(&book, None);
    assert!(pump(&mut p, Duration::from_secs(60), &|p| p.now.as_ref().is_some_and(|n| n.state == State::Playing)));
    let from = p.now.as_ref().unwrap().position;
    pump(&mut p, Duration::from_secs(8), &|_| false);
    p.release_audio();
    pump(&mut p, Duration::from_secs(4), &|_| false);
    let let_go = check.place(&book.id).unwrap().map_or(0.0, |x| x.current_time);
    say(&format!("let go while playing from {from:.1} s; the server holds {let_go:.1} s"));
    assert!(let_go > from + 5.0, "letting go while playing lost the place");
    // Put the place back, unless another app moved the book on meanwhile.
    pump(&mut p, Duration::from_secs(2), &|_| false);
    if (check.place(&book.id).unwrap().map_or(0.0, |x| x.current_time) - let_go).abs() > 2.0 {
        say("another app moved the book on meanwhile: its place stays");
        let _ = check.sign_out();
        return;
    }
    p.play(&book, Some(before));
    assert!(pump(&mut p, Duration::from_secs(60), &|p| p.now.as_ref().is_some_and(|n| n.state == State::Playing)));
    p.command(Command::Pause).unwrap();
    pump(&mut p, Duration::from_secs(3), &|_| false);
    p.release_audio();
    pump(&mut p, Duration::from_secs(5), &|_| false);
    let restored = check.place(&book.id).unwrap().map_or(0.0, |x| x.current_time);
    say(&format!("place put back: {restored:.1} s"));
    assert!((restored - before).abs() < 3.0, "the place was not put back");
    let _ = check.sign_out();
    drop(p);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn what_the_worker_sent_before_letting_go_never_takes_the_speakers_back() {
    let (mut p, rx) = plugin();
    library(&mut p);
    press(&mut p, KeyCode::Char('P'));
    let playing_epoch = p.epoch;
    let now = |state| Some(Now {
        book_id: "b1".into(),
        title: "Song of Embers".into(),
        author: "A".into(),
        chapters: Arc::new(chapters()),
        duration: 36_000.0,
        position: 100.0,
        state,
        speed: 1.0,
        volume: 80,
    });
    p.update(Update::Now { epoch: playing_epoch, now: now(State::Playing) });
    assert!(p.holds_audio());
    p.release_audio();
    assert!(!p.holds_audio());
    // A position report the worker sent before it saw the release arrives late.
    p.update(Update::Now { epoch: playing_epoch, now: now(State::Playing) });
    assert!(!p.holds_audio(), "a stale update must not take the speakers back");
    p.update(Update::Now { epoch: p.epoch, now: None });
    assert!(!p.holds_audio());
    let sent = requests(&rx);
    assert!(matches!(sent.last(), Some(Request::Release { epoch }) if *epoch == p.epoch), "{sent:?}");
}

#[test]
fn altgr_characters_are_typed_and_ctrl_or_alt_alone_are_the_players() {
    let (mut p, _rx) = plugin();
    p.update(Update::NeedSignIn { server: String::new(), username: String::new(), message: None });
    let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
    for c in ['p', 'w', '@', '{', '~'] {
        assert_eq!(p.key(KeyEvent::new(KeyCode::Char(c), if c.is_alphanumeric() { KeyModifiers::NONE } else { altgr })), Reply::Handled);
    }
    assert_eq!(p.form.fields[0], "pw@{~");
    assert_eq!(p.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)), Reply::Ignored);
    assert_eq!(p.key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::ALT)), Reply::Ignored);
}

fn a_book(id: &str, files: Vec<prestissimo_audiobookshelf::AudioFile>) -> Book {
    let mut summary = summary(1, "Song of Embers", "Brandon Marlow");
    summary.id = id.into();
    Book {
        summary,
        description: None,
        publisher: None,
        published_year: None,
        genres: Vec::new(),
        language: None,
        chapters: chapters(),
        audio_files: files,
        progress: None,
    }
}

#[test]
fn d_downloads_a_book_stops_a_download_and_asks_before_removing_one() {
    let (mut p, rx) = plugin();
    library(&mut p);
    press(&mut p, KeyCode::Enter);
    requests(&rx);
    let file = prestissimo_audiobookshelf::AudioFile { index: 1, ino: "1".into(), filename: "a.m4b".into(), duration: 60.0, mime_type: None, codec: None, size: 713_000_000 };
    p.update(Update::Book(Box::new(a_book("b1", vec![file]))));
    assert!(text(&p, 100, 20).contains("D downloads it (713 MB)"), "{}", text(&p, 100, 20));
    press(&mut p, KeyCode::Char('D'));
    assert_eq!(requests(&rx), [Request::Download("b1".into())]);

    p.update(Update::Downloads(DownloadsView { active: Some(("b1".into(), 356_600_000, 713_000_000)), ..Default::default() }));
    let s = text(&p, 100, 20);
    assert!(s.contains("Downloading 50% (357 MB of 713 MB). D stops."), "{s}");
    press(&mut p, KeyCode::Char('D'));
    assert_eq!(requests(&rx), [Request::StopDownload("b1".into())]);

    p.update(Update::Downloads(DownloadsView { waiting: vec!["b1".into()], ..Default::default() }));
    assert!(text(&p, 100, 20).contains("Waiting to download. D cancels."));
    press(&mut p, KeyCode::Char('D'));
    assert_eq!(requests(&rx), [Request::StopDownload("b1".into())]);

    p.update(Update::Downloads(DownloadsView { done: ["b1".to_owned()].into(), ..Default::default() }));
    assert!(text(&p, 100, 20).contains("Downloaded: plays from this PC."));
    press(&mut p, KeyCode::Char('D'));
    assert!(text(&p, 100, 20).contains("Remove this book's download from this PC?"));
    press(&mut p, KeyCode::Char('n'));
    assert!(requests(&rx).is_empty(), "any other key keeps it");
    press(&mut p, KeyCode::Char('D'));
    press(&mut p, KeyCode::Char('y'));
    assert_eq!(requests(&rx), [Request::RemoveDownload("b1".into())]);
    // Closing the screen forgets a question left open.
    press(&mut p, KeyCode::Char('D'));
    p.close();
    p.open = true;
    assert!(!text(&p, 100, 20).contains("Remove this book's download"));
}

#[test]
fn the_library_marks_downloaded_and_downloading_books() {
    let (mut p, _rx) = plugin();
    library(&mut p);
    let ids: Vec<String> = p.shelf.books.iter().map(|b| b.id.clone()).collect();
    p.update(Update::Downloads(DownloadsView {
        done: [ids[0].clone()].into(),
        partial: HashMap::new(),
        active: Some((ids[1].clone(), 25, 100)),
        waiting: vec![ids[2].clone()],
    }));
    let s = text(&p, 120, 30);
    assert!(s.contains("↓  ") && s.contains("↓ 25%") && s.contains("↓ waiting"), "{s}");
    p.update(Update::Downloads(DownloadsView { partial: [(ids[1].clone(), 40)].into(), ..Default::default() }));
    assert!(text(&p, 120, 30).contains("↓ stopped"));
}

#[test]
fn a_partial_download_carries_on_with_d_and_is_removed_with_delete() {
    let (mut p, rx) = plugin();
    library(&mut p);
    press(&mut p, KeyCode::Enter);
    requests(&rx);
    let file = prestissimo_audiobookshelf::AudioFile { index: 1, ino: "1".into(), filename: "a.m4b".into(), duration: 60.0, mime_type: None, codec: None, size: 1_400_000_000 };
    p.update(Update::Book(Box::new(a_book("b1", vec![file]))));
    // Nothing here: Delete has nothing to remove.
    assert_eq!(press(&mut p, KeyCode::Delete), Reply::Handled);
    assert!(p.confirm_remove.is_none() && requests(&rx).is_empty());
    p.update(Update::Downloads(DownloadsView { partial: [("b1".to_owned(), 630_000_000)].into(), ..Default::default() }));
    let s = text(&p, 120, 20);
    assert!(s.contains("Download stopped with 630 MB of 1.4 GB here. D carries on, Delete removes it."), "{s}");
    press(&mut p, KeyCode::Char('D'));
    assert_eq!(requests(&rx), [Request::Download("b1".into())], "D carries on");
    press(&mut p, KeyCode::Delete);
    assert!(text(&p, 120, 20).contains("Remove this book's download from this PC?"));
    press(&mut p, KeyCode::Char('y'));
    assert_eq!(requests(&rx), [Request::RemoveDownload("b1".into())]);
    // While it downloads, Delete stops it and removes what arrived (asked first).
    p.update(Update::Downloads(DownloadsView { active: Some(("b1".into(), 1, 2)), ..Default::default() }));
    press(&mut p, KeyCode::Char('x'));
    press(&mut p, KeyCode::Char('y'));
    assert_eq!(requests(&rx), [Request::RemoveDownload("b1".into())]);
}

#[test]
fn losing_the_sign_in_drops_a_question_left_open() {
    let (mut p, rx) = plugin();
    library(&mut p);
    press(&mut p, KeyCode::Enter);
    requests(&rx);
    p.update(Update::Book(Box::new(a_book("b1", Vec::new()))));
    p.update(Update::Downloads(DownloadsView { done: ["b1".to_owned()].into(), ..Default::default() }));
    press(&mut p, KeyCode::Char('D'));
    assert!(p.confirm_remove.is_some());
    p.update(Update::NeedSignIn { server: "https://books.example".into(), username: "reader".into(), message: Some("Sign in again.".into()) });
    let s = text(&p, 100, 20);
    assert!(!s.contains("Remove this book's download") && s.contains("Tab next field"), "the form's own hints: {s}");
    p.update(Update::SignedIn { server: "https://books.example".into(), username: "reader".into() });
    assert!(matches!(p.screen, Screen::Library));
    press(&mut p, KeyCode::Char('y'));
    assert!(requests(&rx).is_empty(), "the first key after signing in removes nothing");
    press(&mut p, KeyCode::Char('X'));
    p.update(Update::NeedSignIn { server: String::new(), username: String::new(), message: None });
    assert!(!p.confirm_sign_out);
}

/// The real plugin with its worker, signed in to the client's fake server on a library of one
/// book (two audio files, `111` of 1,000 bytes and `222` of `big` bytes), with its book page open.
/// Also gives the pump for its messages, and a count of the download updates it got.
fn signed_in_to_fake(abs: &crate::fake_abs::FakeAbs, dir: &std::path::Path, big: usize, stall_after: Duration) -> (Audiobooks, Pump, Arc<AtomicUsize>) {
    use crate::fake_abs::{expanded_book, list_item, session_answer};
    abs.with(|s| {
        s.libraries = serde_json::json!({ "libraries": [{ "id": "lib-books", "name": "Audiobooks", "mediaType": "book", "displayOrder": 1, "folders": [], "settings": {} }] });
        s.items = vec![list_item(1)];
        let mut book = expanded_book("li-00001");
        book["media"]["audioFiles"][0]["metadata"]["size"] = big.into();
        s.books.insert("li-00001".into(), book);
        s.session_answer = session_answer("ses-1");
        s.files.insert("111".into(), vec![1u8; 1000]);
        s.files.insert("222".into(), (0..big).map(|i| (i % 251) as u8).collect());
    });
    let _ = std::fs::remove_dir_all(dir);
    open_signed_in(abs, dir, stall_after)
}

type Pump = Box<dyn Fn(&mut Audiobooks, Duration, &dyn Fn(&Audiobooks) -> bool) -> bool>;

/// [`signed_in_to_fake`] on what the fake and the downloads folder already hold.
fn open_signed_in(abs: &crate::fake_abs::FakeAbs, dir: &std::path::Path, stall_after: Duration) -> (Audiobooks, Pump, Arc<AtomicUsize>) {
    use crate::fake_abs::{PASSWORD, USER};
    let config = worker::Config {
        store: None,
        settings_path: None,
        output: Arc::new(|| Box::new(NullOutput::paced(1.0)) as _),
        downloads: Some(crate::downloads::Downloads::at(dir.join("books"))),
        stall_after,
    };
    let (tx, rx) = mpsc::channel::<Box<dyn Any + Send>>();
    let tx = std::sync::Mutex::new(tx);
    let sent = Arc::new(AtomicUsize::new(0));
    let counted = sent.clone();
    let mut p = Audiobooks::with_config(config);
    p.attach(Mailbox::new(move |m| {
        if matches!(m.downcast_ref::<Update>(), Some(Update::Downloads(_))) {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let _ = tx.lock().unwrap().send(m);
    }));
    let rx = std::sync::Mutex::new(rx);
    let pump: Pump = Box::new(move |p: &mut Audiobooks, limit: Duration, done: &dyn Fn(&Audiobooks) -> bool| -> bool {
        let end = Instant::now() + limit;
        while !done(p) {
            let Some(left) = end.checked_duration_since(Instant::now()) else { return false };
            if let Ok(m) = rx.lock().unwrap().recv_timeout(left) {
                p.message(m);
            }
        }
        true
    });
    p.open();
    assert!(pump(&mut p, Duration::from_secs(10), &|p| matches!(p.screen, Screen::SignIn)));
    p.ask(Request::SignIn { server: abs.url().into(), username: USER.into(), password: PASSWORD.into() });
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.shelf.loaded), "{:?}", p.notice);
    press(&mut p, KeyCode::Enter);
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.page.as_ref().is_some_and(|g| g.book.is_some())));
    (p, pump, sent)
}

/// Makes the fake's book playable: its two files ten-second WAVs, the session from the start.
fn playable(abs: &crate::fake_abs::FakeAbs, id: &str) -> Vec<u8> {
    let w = wav(10);
    abs.with(|s| {
        s.files.insert("111".into(), w.clone());
        s.files.insert("222".into(), w.clone());
        let book = s.books.get_mut(id).unwrap();
        for f in book["media"]["audioFiles"].as_array_mut().unwrap() {
            f["metadata"]["size"] = w.len().into();
            f["metadata"]["filename"] = "part.wav".into();
            f["duration"] = 10.0.into();
        }
        let a = &mut s.session_answer;
        (a["currentTime"], a["startTime"], a["duration"]) = (0.0.into(), 0.0.into(), 20.0.into());
        for t in a["audioTracks"].as_array_mut().unwrap() {
            t["duration"] = 10.0.into();
            if t["index"] == 2 {
                t["startOffset"] = 10.0.into();
            }
        }
    });
    w
}

#[test]
fn a_stopped_or_stalled_download_lets_go_at_once_and_never_writes_again() {
    use std::sync::atomic::AtomicBool;
    let abs = crate::fake_abs::FakeAbs::start();
    let dir = std::env::temp_dir().join(format!("prs-audiobooks-stall-{}", std::process::id()));
    let (mut p, pump, _) = signed_in_to_fake(&abs, &dir, 2000, Duration::from_secs(2));
    let id = "li-00001";
    let whole = playable(&abs, id);
    let first = Arc::new(AtomicBool::new(false));
    abs.with(|s| s.stall = Some(("222".into(), 50_000, first.clone())));

    // D starts it; the second file stalls part way; D stops it at once, though the connection hangs.
    press(&mut p, KeyCode::Char('D'));
    let end = Instant::now() + Duration::from_secs(10);
    while abs.requests_to("/api/items/li-00001/file/222").is_empty() && Instant::now() < end {
        pump(&mut p, Duration::from_millis(20), &|_| false);
    }
    pump(&mut p, Duration::from_millis(300), &|_| false);
    assert!(p.downloads.active.is_some(), "{:?} {:?}", p.downloads, p.notice);
    press(&mut p, KeyCode::Char('D'));
    let t = Instant::now();
    assert!(pump(&mut p, Duration::from_secs(1), &|p| p.downloads.active.is_none()), "stopping waits on nothing");
    assert!(t.elapsed() < Duration::from_millis(500), "{:?}", t.elapsed());
    assert_eq!(p.downloads.partial.get(id), Some(&(whole.len() as u64)), "the first file is kept, to carry on or remove");

    // Started again, it finishes while the first connection still hangs (the fake stalls once).
    press(&mut p, KeyCode::Char('D'));
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.downloads.done.contains(id)), "{:?}", p.notice);
    assert!(p.downloads.partial.is_empty());
    let dest = dir.join("books").join(id).join("222.wav");
    assert_eq!(std::fs::read(&dest).unwrap(), whole);
    // The download let go holds nothing open on that file: the book plays from it, from this PC.
    abs.http.clear();
    let book = p.shelf.books[0].clone();
    p.play(&book, Some(12.0));
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.now.as_ref().is_some_and(|n| n.state == State::Playing)), "{:?} {:?}", p.notice, p.now);
    assert!(p.notice.is_none() && p.now.as_ref().is_some_and(|n| n.position >= 12.0), "{:?} {:?}", p.notice, p.now);
    assert!(!abs.requests().iter().any(|r| r.path().starts_with("/public/session/")), "it plays from disk");
    p.release_audio();
    pump(&mut p, Duration::from_millis(300), &|_| false);
    // The hung connection now sends the rest: the stopped download writes none of it.
    first.store(true, std::sync::atomic::Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(std::fs::read(&dest).unwrap(), whole, "the stopped download wrote after its stop");

    // A stall nobody stops is let go by itself, with a notice.
    press(&mut p, KeyCode::Char('D'));
    press(&mut p, KeyCode::Char('y'));
    assert!(pump(&mut p, Duration::from_secs(5), &|p| !p.downloads.done.contains(id)));
    let second = Arc::new(AtomicBool::new(false));
    abs.with(|s| s.stall = Some(("222".into(), 50_000, second.clone())));
    p.notice = None;
    press(&mut p, KeyCode::Char('D'));
    let t = Instant::now();
    let let_go = |p: &Audiobooks| p.notice.as_deref().is_some_and(|n| n.contains("stalled")) && p.downloads.active.is_none();
    assert!(pump(&mut p, Duration::from_secs(10), &let_go), "{:?} {:?}", p.notice, p.downloads);
    assert!(t.elapsed() >= Duration::from_secs(2), "not before the limit: {:?}", t.elapsed());
    assert!(p.downloads.active.is_none() && !p.downloads.done.contains(id));
    second.store(true, std::sync::atomic::Ordering::SeqCst);
    drop(p);
    let _ = std::fs::remove_dir_all(dir);
}

/// A download stopped part way is known after a restart, and Delete removes what arrived.
#[test]
fn a_stopped_download_is_known_after_a_restart_and_can_be_removed() {
    use std::sync::atomic::AtomicBool;
    let abs = crate::fake_abs::FakeAbs::start();
    let dir = std::env::temp_dir().join(format!("prs-audiobooks-partial-{}", std::process::id()));
    let (mut p, pump, _) = signed_in_to_fake(&abs, &dir, 300_000, worker::STALL_AFTER);
    let id = "li-00001";
    let hang = Arc::new(AtomicBool::new(false));
    abs.with(|s| s.stall = Some(("222".into(), 50_000, hang.clone())));
    press(&mut p, KeyCode::Char('D'));
    let end = Instant::now() + Duration::from_secs(10);
    while abs.requests_to("/api/items/li-00001/file/222").is_empty() && Instant::now() < end {
        pump(&mut p, Duration::from_millis(20), &|_| false);
    }
    press(&mut p, KeyCode::Char('D'));
    assert!(pump(&mut p, Duration::from_secs(1), &|p| p.downloads.partial.contains_key(id)), "{:?}", p.downloads);
    hang.store(true, std::sync::atomic::Ordering::SeqCst);
    drop(p);

    let (mut p, pump, _) = open_signed_in(&abs, &dir, worker::STALL_AFTER);
    assert!(pump(&mut p, Duration::from_secs(5), &|p| p.downloads.partial.contains_key(id)), "{:?}", p.downloads);
    assert!(text(&p, 120, 20).contains("Download stopped with"), "{}", text(&p, 120, 20));
    press(&mut p, KeyCode::Delete);
    press(&mut p, KeyCode::Char('y'));
    assert!(pump(&mut p, Duration::from_secs(5), &|p| p.downloads.partial.is_empty()), "{:?}", p.downloads);
    assert!(!dir.join("books").join(id).exists(), "what arrived is gone");
    drop(p);
    let _ = std::fs::remove_dir_all(dir);
}

/// With the screen closed, a download's progress is not sent: each message redraws the player.
#[test]
fn a_download_with_the_screen_closed_sends_only_its_start_and_end() {
    let abs = crate::fake_abs::FakeAbs::start();
    let dir = std::env::temp_dir().join(format!("prs-audiobooks-closed-{}", std::process::id()));
    let (mut p, pump, sent) = signed_in_to_fake(&abs, &dir, 300_000, worker::STALL_AFTER);
    let id = "li-00001";
    let count = || sent.load(std::sync::atomic::Ordering::SeqCst);
    p.close();
    let before = count();
    p.ask(Request::Download(id.into()));
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.downloads.done.contains(id)), "{:?}", p.notice);
    pump(&mut p, Duration::from_millis(200), &|_| false);
    assert_eq!(count() - before, 2, "started, then done");
    // Open, the progress shows.
    p.open();
    p.ask(Request::RemoveDownload(id.into()));
    assert!(pump(&mut p, Duration::from_secs(5), &|p| !p.downloads.done.contains(id)));
    let before = count();
    p.ask(Request::Download(id.into()));
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.downloads.done.contains(id)), "{:?}", p.notice);
    pump(&mut p, Duration::from_millis(200), &|_| false);
    assert!(count() - before > 2, "{}", count() - before);
    drop(p);
    let _ = std::fs::remove_dir_all(dir);
}

/// A WAV file of silence: audio Media Foundation opens, small enough to serve from the fake.
fn wav(seconds: u32) -> Vec<u8> {
    let rate = 8000u32;
    let data = rate * 2 * seconds;
    let mut v = Vec::new();
    v.extend(b"RIFF");
    v.extend((36 + data).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(rate.to_le_bytes());
    v.extend((rate * 2).to_le_bytes());
    v.extend(2u16.to_le_bytes());
    v.extend(16u16.to_le_bytes());
    v.extend(b"data");
    v.extend(data.to_le_bytes());
    v.extend(std::iter::repeat_n(0u8, data as usize));
    v
}

#[test]
fn removing_the_download_of_the_book_playing_stops_it_first() {
    let abs = crate::fake_abs::FakeAbs::start();
    let dir = std::env::temp_dir().join(format!("prs-audiobooks-rm-{}", std::process::id()));
    let (mut p, pump, _) = signed_in_to_fake(&abs, &dir, 2000, worker::STALL_AFTER);
    let id = "li-00001";
    playable(&abs, id);
    press(&mut p, KeyCode::Char('D'));
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.downloads.done.contains(id)), "{:?}", p.notice);
    abs.http.clear();
    press(&mut p, KeyCode::Char('P'));
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.now.as_ref().is_some_and(|n| n.state == State::Playing)), "{:?} {:?}", p.notice, p.now);
    let asked: Vec<String> = abs.requests().iter().map(|r| r.path().to_owned()).collect();
    assert!(!asked.iter().any(|a| a.starts_with("/public/session/")), "it plays from disk: {asked:?}");
    press(&mut p, KeyCode::Char('D'));
    assert!(text(&p, 100, 20).contains("Remove this book's download from this PC?"));
    press(&mut p, KeyCode::Char('y'));
    assert!(pump(&mut p, Duration::from_secs(10), &|p| !p.downloads.done.contains(id) && p.now.is_none()), "{:?} {:?}", p.notice, p.now);
    assert!(!dir.join("books").join(id).exists(), "the files went: {:?}", p.notice);
    assert_eq!(abs.requests_to("/api/session/ses-1/close").len(), 1, "the session closed with its place");
    drop(p);
    let _ = std::fs::remove_dir_all(dir);
}

/// A book that streams (its session opened before its download finished) plays on when its
/// download is removed: none of its files are open.
#[test]
fn removing_the_download_of_a_book_that_streams_leaves_it_playing() {
    let abs = crate::fake_abs::FakeAbs::start();
    let dir = std::env::temp_dir().join(format!("prs-audiobooks-rm-stream-{}", std::process::id()));
    let (mut p, pump, _) = signed_in_to_fake(&abs, &dir, 2000, worker::STALL_AFTER);
    let id = "li-00001";
    playable(&abs, id);
    press(&mut p, KeyCode::Char('P'));
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.now.as_ref().is_some_and(|n| n.state == State::Playing)), "{:?} {:?}", p.notice, p.now);
    assert!(abs.requests().iter().any(|r| r.path().starts_with("/public/session/ses-1/track/")), "it streams");
    press(&mut p, KeyCode::Char('D'));
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.downloads.done.contains(id)), "{:?}", p.notice);
    press(&mut p, KeyCode::Char('D'));
    press(&mut p, KeyCode::Char('y'));
    assert!(pump(&mut p, Duration::from_secs(10), &|p| !p.downloads.done.contains(id)), "{:?}", p.notice);
    pump(&mut p, Duration::from_millis(300), &|_| false);
    assert!(!dir.join("books").join(id).exists(), "the files went: {:?}", p.notice);
    assert!(p.now.as_ref().is_some_and(|n| n.state == State::Playing), "it plays on: {:?} {:?}", p.notice, p.now);
    assert!(abs.requests_to("/api/session/ses-1/close").is_empty(), "its session stays open");
    p.release_audio();
    pump(&mut p, Duration::from_millis(300), &|_| false);
    drop(p);
    let _ = std::fs::remove_dir_all(dir);
}

/// The largest plausible book to play from disk: a CD rip of 500 files. Its tracks come from one
/// reading of its download, within budget.
#[test]
fn a_downloaded_book_of_five_hundred_files_opens_within_budget() {
    let _budget = crate::budget_lock();
    use prestissimo_audiobookshelf::{AudioFile, AudioTrack, PlaybackSession};
    let dir = std::env::temp_dir().join(format!("prs-audiobooks-tracks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let downloads = crate::downloads::Downloads::at(dir.join("books"));
    let files: Vec<AudioFile> =
        (1..=500).map(|i| AudioFile { index: i, ino: i.to_string(), filename: "t.mp3".into(), duration: 60.0, mime_type: None, codec: None, size: 16 }).collect();
    let write = |f: &AudioFile, dest: &std::path::Path, _: &mut dyn FnMut(u64) -> bool| -> anyhow::Result<bool> {
        std::fs::write(dest, vec![0u8; f.size as usize])?;
        Ok(true)
    };
    assert!(downloads.download_with("li-1", "Book", &files, |_, _| true, write).unwrap());
    let session = PlaybackSession {
        id: "ses".into(),
        item_id: "li-1".into(),
        current_time: 0.0,
        duration: 30_000.0,
        display_title: "Book".into(),
        display_author: "Author".into(),
        play_method: 0,
        audio_tracks: (1..=500)
            .map(|i| AudioTrack {
                index: i,
                start_offset: (i - 1) as f64 * 60.0,
                duration: 60.0,
                title: String::new(),
                content_url: format!("/api/items/li-1/file/{i}"),
                mime_type: None,
                codec: None,
            })
            .collect(),
        chapters: Vec::new(),
    };
    let t = Instant::now();
    let local = downloads.local_book("li-1");
    let (tracks, from_disk) = worker::tracks(&session, local.as_ref(), |i| format!("remote {i}"));
    let took = t.elapsed();
    eprintln!("a book of 500 downloaded files opened in {took:?}");
    assert!(from_disk && tracks.len() == 500 && tracks.iter().all(|t| !t.source.starts_with("remote")));
    assert!(took < Duration::from_millis(50), "{took:?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// The real worker against the client's fake server: D downloads the book's files to disk, a
/// downloaded book plays from them (nothing streams) while the session still opens on the server,
/// and removing the download streams again.
#[test]
fn a_downloaded_book_plays_from_this_pc_and_the_server_still_holds_the_session() {
    use crate::fake_abs::{expanded_book, list_item, session_answer, FakeAbs, PASSWORD, USER};
    let abs = FakeAbs::start();
    abs.with(|s| {
        s.libraries = serde_json::json!({ "libraries": [{ "id": "lib-books", "name": "Audiobooks", "mediaType": "book", "displayOrder": 1, "folders": [], "settings": {} }] });
        s.items = vec![list_item(1)];
        s.books.insert("li-00001".into(), expanded_book("li-00001"));
        s.session_answer = session_answer("ses-1");
        s.files.insert("111".into(), vec![1u8; 1000]);
        s.files.insert("222".into(), vec![2u8; 2000]);
    });
    let dir = std::env::temp_dir().join(format!("prs-audiobooks-dl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = worker::Config {
        store: None,
        settings_path: None,
        output: Arc::new(|| Box::new(NullOutput::unpaced()) as _),
        downloads: Some(crate::downloads::Downloads::at(dir.join("books"))),
        stall_after: worker::STALL_AFTER,
    };
    let (tx, rx) = mpsc::channel::<Box<dyn Any + Send>>();
    let tx = std::sync::Mutex::new(tx);
    let mut p = Audiobooks::with_config(config);
    p.attach(Mailbox::new(move |m| {
        let _ = tx.lock().unwrap().send(m);
    }));
    let pump = |p: &mut Audiobooks, limit: Duration, done: &dyn Fn(&Audiobooks) -> bool| -> bool {
        let end = Instant::now() + limit;
        while !done(p) {
            let Some(left) = end.checked_duration_since(Instant::now()) else { return false };
            if let Ok(m) = rx.recv_timeout(left) {
                p.message(m);
            }
        }
        true
    };
    p.open();
    assert!(pump(&mut p, Duration::from_secs(10), &|p| matches!(p.screen, Screen::SignIn)));
    p.ask(Request::SignIn { server: abs.url().into(), username: USER.into(), password: PASSWORD.into() });
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.shelf.loaded), "{:?}", p.notice);
    press(&mut p, KeyCode::Enter);
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.page.as_ref().is_some_and(|g| g.book.is_some())));
    press(&mut p, KeyCode::Char('D'));
    assert!(pump(&mut p, Duration::from_secs(10), &|p| p.downloads.done.contains("li-00001")), "{:?}", p.notice);
    let folder = dir.join("books").join("li-00001");
    assert_eq!(std::fs::read(folder.join("111.mp3")).unwrap(), vec![1u8; 1000]);
    assert_eq!(std::fs::read(folder.join("222.mp3")).unwrap(), vec![2u8; 2000]);
    assert!(folder.join("book.json").exists());
    assert!(text(&p, 100, 20).contains("Downloaded: plays from this PC."));

    // Playing opens a session on the server, and the audio comes from disk.
    abs.http.clear();
    press(&mut p, KeyCode::Char('P'));
    let tried = |p: &Audiobooks| p.notice.is_some() || p.now.as_ref().is_some_and(|n| n.state != State::Opening);
    pump(&mut p, Duration::from_secs(10), &tried);
    pump(&mut p, Duration::from_millis(300), &|_| false);
    let asked: Vec<String> = abs.requests().iter().map(|r| r.path().to_owned()).collect();
    assert!(asked.iter().any(|a| a == "/api/items/li-00001/play"), "{asked:?}");
    assert!(!asked.iter().any(|a| a.starts_with("/public/session/") || a.contains("/file/")), "nothing streamed: {asked:?}");
    p.release_audio();
    pump(&mut p, Duration::from_millis(500), &|_| false);

    // Removed (asked first): the files go and the book streams again.
    p.notice = None;
    press(&mut p, KeyCode::Char('D'));
    press(&mut p, KeyCode::Char('y'));
    assert!(pump(&mut p, Duration::from_secs(10), &|p| !p.downloads.done.contains("li-00001")), "{:?}", p.notice);
    assert!(!folder.exists());
    abs.http.clear();
    press(&mut p, KeyCode::Char('P'));
    pump(&mut p, Duration::from_secs(10), &tried);
    pump(&mut p, Duration::from_millis(300), &|_| false);
    let asked: Vec<String> = abs.requests().iter().map(|r| r.path().to_owned()).collect();
    assert!(asked.iter().any(|a| a.starts_with("/public/session/ses-1/track/")), "it streams: {asked:?}");
    drop(p);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_hints_name_the_mode_that_0_moves_to() {
    let (mut p, _rx) = plugin();
    library(&mut p);
    assert!(text(&p, 120, 20).contains("X sign out   0 Apple Music"));
    // A mode after this one: 0 goes there, and the hints say so.
    p.next_mode("Stand-in");
    let s = text(&p, 120, 20);
    assert!(s.contains("X sign out   0 Stand-in") && !s.contains("Apple Music"), "{s}");
    press(&mut p, KeyCode::Char('/'));
    assert!(text(&p, 120, 20).contains("Esc clear   Alt+0 Stand-in"));
}
