//! The mark beside explicit songs and albums, drawn on ratatui's TestBackend: where it goes in
//! each list, that no column moves for it, and that it costs a library of nothing but explicit
//! songs no frame time.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use prestissimo_apple::browse::{Item, Page, Shelf};
use prestissimo_apple::{Album, ContentRating, Song};
use prestissimo_tui::app::View;
use prestissimo_tui::online::Found;
use prestissimo_tui::{ui, App, FakeCatalog, RecordingEngine, Saved, Update};
use ratatui::backend::TestBackend;
use ratatui::buffer::{Buffer, Cell};
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;
use std::time::{Duration, Instant};

const W: u16 = 200;
const H: u16 = 60;

type TestApp = App<FakeCatalog, RecordingEngine>;

fn new_app(catalog: FakeCatalog, view: View) -> TestApp {
    // No sidebar: these screens are about the lists, at fixed columns.
    let mut app = App::new(catalog, RecordingEngine::default(), Saved { volume: 0.5, view, sidebar: false, ..Saved::default() }).with_seed(5);
    app.resize(W, H);
    app
}

fn terminal() -> Terminal<TestBackend> {
    Terminal::new(TestBackend::new(W, H)).unwrap()
}

fn draw(term: &mut Terminal<TestBackend>, app: &TestApp) {
    term.draw(|f| ui::render(f, app)).unwrap();
}

fn press(app: &mut TestApp, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    app.prepare();
}

fn line(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

fn screen(term: &Terminal<TestBackend>) -> Vec<String> {
    let buf = term.backend().buffer();
    (0..buf.area.height).map(|y| line(buf, y)).collect()
}

/// Row and cell column of the first occurrence (every cell here holds a one-char symbol).
fn find(term: &Terminal<TestBackend>, needle: &str) -> Option<(u16, usize)> {
    screen(term).iter().enumerate().find_map(|(y, l)| l.find(needle).map(|b| (y as u16, l[..b].chars().count())))
}

/// The cell two after the end of `name` on the first row that has it: the one right after the
/// space that follows a name, where the mark goes.
fn after<'a>(term: &'a Terminal<TestBackend>, name: &str) -> &'a Cell {
    let (y, x) = find(term, name).unwrap_or_else(|| panic!("{name} is on screen:\n{}", screen(term).join("\n")));
    &term.backend().buffer()[(x as u16 + name.chars().count() as u16 + 1, y)]
}

/// Whether `cell` is the explicit mark: an E, bold, in the muted colour on the dim one.
fn is_mark(cell: &Cell) -> bool {
    cell.symbol() == "E" && cell.fg == Color::Gray && cell.bg == Color::DarkGray && cell.modifier.contains(Modifier::BOLD)
}

fn rated(i: usize, rating: ContentRating) -> Song {
    Song {
        catalog_id: Some(format!("{i}")),
        name: format!("Track {i:02}"),
        artist: "Someone".into(),
        album: "Something".into(),
        duration_ms: 180_000,
        rating,
        ..Default::default()
    }
}

/// Eight songs: 1, 4 and 6 are explicit, 2 and 5 are clean edits, the rest have no rating.
fn eight_songs() -> Vec<Song> {
    (0..8)
        .map(|i| rated(i, match i {
            1 | 4 | 6 => ContentRating::Explicit,
            2 | 5 => ContentRating::Clean,
            _ => ContentRating::None,
        }))
        .collect()
}

/// Where the Artist column starts on each of the eight rows.
fn artist_columns(term: &Terminal<TestBackend>) -> Vec<usize> {
    let s = screen(term);
    (0..8).map(|i| s.iter().find(|l| l.contains(&format!("Track {i:02}"))).and_then(|l| l.find("Someone")).expect("the row")).collect()
}

#[test]
fn explicit_songs_are_marked_after_their_title_in_the_songs_view_and_the_queue() {
    let mut app = new_app(FakeCatalog::new(eight_songs()), View::Songs);
    let mut term = terminal();
    draw(&mut term, &app);
    for i in 0..8 {
        let name = format!("Track {i:02}");
        let explicit = matches!(i, 1 | 4 | 6);
        assert_eq!(is_mark(after(&term, &name)), explicit, "{name} in Songs: {}", after(&term, &name).symbol());
    }
    // A clean edit and a song with no rating look alike: neither has a mark.
    assert_eq!(after(&term, "Track 02").symbol(), " ");
    assert_eq!(after(&term, "Track 03").symbol(), " ");

    // The same library with no ratings: every column starts where it did.
    let plain = new_app(FakeCatalog::new((0..8).map(|i| rated(i, ContentRating::None)).collect()), View::Songs);
    let mut plain_term = terminal();
    draw(&mut plain_term, &plain);
    assert_eq!(artist_columns(&term), artist_columns(&plain_term), "the mark moves no column");

    // The queue draws the same rows: Enter plays the first and queues the list, 9 shows it.
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('9'));
    draw(&mut term, &app);
    assert!(screen(&term)[1].contains("Queue"), "{}", screen(&term)[1]);
    for i in 0..8 {
        let name = format!("Track {i:02}");
        assert_eq!(is_mark(after(&term, &name)), matches!(i, 1 | 4 | 6), "{name} in the queue");
    }
}

#[test]
fn a_long_explicit_title_is_cut_before_its_mark_and_no_column_moves() {
    let long = Song { name: "A title that goes on and on and on past the end of the title column, far past it, and then some more".into(), ..rated(3, ContentRating::Explicit) };
    let songs = vec![rated(1, ContentRating::None), long, rated(5, ContentRating::None)];
    let app = new_app(FakeCatalog::new(songs), View::Songs);
    let mut term = terminal();
    draw(&mut term, &app);
    let s = screen(&term);
    let row = s.iter().find(|l| l.contains("A title that")).expect("the long row");
    assert!(row.contains("… E"), "cut with an ellipsis, then the mark: {row}");
    // In cells, not bytes: the ellipsis is more than one byte.
    let artist_x = |l: &str| l[..l.find("Someone").unwrap()].chars().count();
    let plain = s.iter().find(|l| l.contains("Track 01")).unwrap();
    assert_eq!(artist_x(row), artist_x(plain), "the artist column is where it is on the other rows");
    let (y, x) = find(&term, "… E").unwrap();
    assert!(is_mark(&term.backend().buffer()[(x as u16 + 2, y)]));
}

#[test]
fn the_search_view_marks_explicit_songs_and_albums_from_apple_music() {
    let library = vec![Song {
        catalog_id: Some("lib-1".into()),
        name: "Speak to Nobody".into(),
        artist: "Pine Lowry".into(),
        album: "The Dim Side".into(),
        duration_ms: 240_000,
        rating: ContentRating::Explicit,
        ..Default::default()
    }];
    let mut app = new_app(FakeCatalog::new(library), View::Search);
    let (notifier, inbox) = prestissimo_tui::inbox();
    app.set_catalog_search(|_| {});
    app.set_inbox(inbox);
    let mut term = terminal();
    press(&mut app, KeyCode::Char('/'));
    for c in "pine".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let album = |name: &str, rating: ContentRating| Album { catalog_id: Some(format!("am-{name}")), name: name.into(), artist: "Pine Lowry".into(), year: Some(1977), track_count: Some(5), rating, ..Default::default() };
    let song = |i: usize, rating: ContentRating| Song { catalog_id: Some(format!("apple-{i}")), name: format!("Catalogue Find {i:02}"), artist: "Somebody Elsewhere".into(), album: "Not In Your Library".into(), duration_ms: 201_000, rating, ..Default::default() };
    let found = Found {
        songs: vec![song(1, ContentRating::Explicit), song(2, ContentRating::Clean), song(3, ContentRating::None)],
        albums: vec![album("Rough Edition", ContentRating::Explicit), album("Edited Edition", ContentRating::Clean), album("Plain Edition", ContentRating::None)],
        ..Default::default()
    };
    notifier.send(Update::CatalogResults { query: "pine".into(), found });
    app.poll_inbox();
    draw(&mut term, &app);
    // The library's own song, Apple Music's songs and Apple Music's albums.
    assert!(is_mark(after(&term, "Speak to Nobody")), "a library song");
    assert!(is_mark(after(&term, "Catalogue Find 01")), "an explicit Apple Music song");
    assert!(!is_mark(after(&term, "Catalogue Find 02")), "a clean edit has none");
    assert!(!is_mark(after(&term, "Catalogue Find 03")), "nor has a song with no rating");
    assert!(is_mark(after(&term, "Rough Edition")), "an explicit album");
    assert!(!is_mark(after(&term, "Edited Edition")));
    assert!(!is_mark(after(&term, "Plain Edition")));
    // Beside the mark, an album's row keeps its artist and kind columns where they were.
    let s = screen(&term);
    let col = |name: &str| s.iter().find(|l| l.contains(name)).and_then(|l| l.find("Pine Lowry").map(|b| l[..b].chars().count())).expect("the row");
    assert_eq!(col("Rough Edition"), col("Plain Edition"));
    assert_eq!(col("Rough Edition"), col("Edited Edition"));
}

#[test]
fn a_shelf_marks_its_explicit_song_and_album_cards() {
    let song = |i: usize, rating: ContentRating| Song { catalog_id: Some(format!("s{i}")), name: format!("Made Up Song {i}"), artist: "Made Up Singer".into(), duration_ms: 180_000, rating, ..Default::default() };
    let album = |i: usize, rating: ContentRating| Album { catalog_id: Some(format!("a{i}")), name: format!("Made Up Album {i}"), artist: "Made Up Band".into(), rating, ..Default::default() };
    let page = Page {
        title: "Home".into(),
        shelves: vec![
            Shelf { title: "Top Picks".into(), items: vec![Item::Song(song(0, ContentRating::Explicit)), Item::Song(song(1, ContentRating::Clean)), Item::Song(song(2, ContentRating::None))] },
            Shelf { title: "Recently Played".into(), items: vec![Item::Album(album(0, ContentRating::Explicit)), Item::Album(album(1, ContentRating::Clean))] },
        ],
        ..Page::default()
    };
    let mut app = App::new(FakeCatalog::demo(50), RecordingEngine::default(), Saved { volume: 0.5, view: View::Home, sidebar: false, ..Saved::default() }).with_seed(5);
    app.set_browse_source(|_| {});
    let (notifier, inbox) = prestissimo_tui::inbox();
    app.set_inbox(inbox);
    app.resize(W, H);
    notifier.send(Update::Page { key: "home".into(), page: Ok(page) });
    app.poll_inbox();
    let mut term = terminal();
    draw(&mut term, &app);
    assert!(is_mark(after(&term, "Made Up Song 0")), "an explicit song's card");
    assert!(!is_mark(after(&term, "Made Up Song 1")));
    assert!(!is_mark(after(&term, "Made Up Song 2")));
    assert!(is_mark(after(&term, "Made Up Album 0")), "an explicit album's card");
    assert!(!is_mark(after(&term, "Made Up Album 1")));
    // The second line of the card is where it was.
    let (y, x) = find(&term, "Made Up Song 0").unwrap();
    let s = screen(&term);
    assert_eq!(s[y as usize + 1].chars().skip(x).take(14).collect::<String>(), "Made Up Singer");
}

#[test]
fn a_library_of_nothing_but_explicit_songs_pages_as_fast_as_any_other() {
    const SONGS: usize = 50_000;
    let songs: Vec<Song> = (0..SONGS)
        .map(|i| Song {
            catalog_id: Some(format!("{i}")),
            name: format!("Track {i:06}"),
            artist: format!("Artist {}", i / 20),
            album: format!("Album {}", i / 12),
            duration_ms: 180_000,
            rating: ContentRating::Explicit,
            ..Default::default()
        })
        .collect();
    let mut app = new_app(FakeCatalog::new(songs), View::Songs);
    let mut term = terminal();
    draw(&mut term, &app);
    assert!(is_mark(after(&term, "Track 000000")));
    let mut times = Vec::with_capacity(100);
    for _ in 0..100 {
        let t = Instant::now();
        press(&mut app, KeyCode::PageDown);
        draw(&mut term, &app);
        times.push(t.elapsed());
    }
    times.sort_unstable();
    let p95 = times[(times.len() * 95).div_ceil(100) - 1];
    eprintln!("PgDn x100 over {SONGS} explicit songs: p95 {p95:?}, worst {:?}", times.last().unwrap());
    assert!(p95 < Duration::from_millis(8), "PgDn p95 {p95:?}");
    // Every row on the page ahead has its mark.
    let rows = ui::list_rows(H);
    let marked = screen(&term).iter().filter(|l| l.contains("Track ")).count();
    assert!(marked >= rows.min(10), "{marked} rows");
    let buf = term.backend().buffer();
    let marks = (0..H).filter(|&y| line(buf, y).contains("Track ") && (0..W).any(|x| is_mark(&buf[(x, y)]))).count();
    assert_eq!(marks, marked, "each song row has one");
}
