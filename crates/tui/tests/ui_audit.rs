//! Whole-screen tests for the Apple Music UI audit fixes (issues #13 to #32): what each view
//! shows at several terminal sizes, and the wall-clock budgets of the paths they touch.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use prestissimo_tui::app::View;
use prestissimo_tui::{ui, App, FakeCatalog, RecordingEngine, Saved};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;

type TestApp = App<FakeCatalog, RecordingEngine>;

fn app_at(catalog: FakeCatalog, view: View, sidebar: bool, w: u16, h: u16) -> TestApp {
    let mut app = App::new(catalog, RecordingEngine::default(), Saved { volume: 0.5, view, sidebar, ..Saved::default() }).with_seed(5);
    app.resize(w, h);
    app
}

fn draw(app: &TestApp, w: u16, h: u16) -> Terminal<TestBackend> {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| ui::render(f, app)).unwrap();
    term
}

#[allow(dead_code)]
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

fn song(i: usize, ms: u64) -> prestissimo_apple::Song {
    prestissimo_apple::Song {
        catalog_id: Some(format!("{i}")),
        name: format!("Short {i}"),
        artist: "Marigold + The Lantern".into(),
        album: "Quiet Orchid (Deluxe Edition)".into(),
        duration_ms: ms as _,
        ..Default::default()
    }
}

// ---- #32 ----

#[test]
fn an_hour_long_time_keeps_a_space_from_the_album_at_80_columns() {
    let app = app_at(FakeCatalog::new(vec![song(1, 3_725_000)]), View::Songs, false, 80, 24);
    let term = draw(&app, 80, 24);
    let row = &screen(&term)[3];
    let at = row.find("1:02:05").expect("the time is shown");
    let before: Vec<char> = row.chars().collect();
    let col = row[..at].chars().count();
    assert_eq!(before[col - 1], ' ', "a space before the time: {row:?}");
}

// ---- #15 and #16 ----

fn type_query(app: &mut TestApp, text: &str) {
    press(app, KeyCode::Char('/'));
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

/// The first row below the tabs and the title row that holds `needle`.
fn row_of(lines: &[String], needle: &str) -> Option<usize> {
    lines.iter().skip(2).position(|l| l.contains(needle)).map(|i| i + 2)
}

#[test]
fn search_shows_each_kind_in_a_short_section_and_enter_shows_all() {
    let (w, h) = (120, 40);
    let mut app = app_at(FakeCatalog::demo(50_000), View::Search, false, w, h);
    type_query(&mut app, "midnight");
    let lines = screen(&draw(&app, w, h));
    let artists = row_of(&lines, "Artists").expect("artists section");
    let albums = row_of(&lines, "Albums").expect("albums section");
    let songs = row_of(&lines, "Songs  ").expect("songs section");
    assert!(artists < albums && albums < songs, "kinds that are few come before the songs: {lines:#?}");
    assert!(songs < 30, "the songs start on the first screen: row {songs}");
    let show = row_of(&lines, "Show ").expect("a show all row");
    assert!(lines[show].contains("more"), "{}", lines[show]);
    let shown_songs = lines[songs + 1..].iter().take_while(|l| !l.contains("Show ")).count();
    assert_eq!(shown_songs, 5, "a few rows, not hundreds");
    // Enter on the row lists the rest of that section.
    let rows_before = app.search_row_count();
    while !draw_selected_is_more(&app) {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.search_row_count() > rows_before, "the section lists more rows");
}

fn draw_selected_is_more(app: &TestApp) -> bool {
    matches!(app.search_row_at_cursor(), Some(prestissimo_tui::app::SearchRow::More(..)))
}

#[test]
fn search_rows_of_other_kinds_say_what_they_are_and_an_empty_result_has_no_headings() {
    let (w, h) = (120, 40);
    let mut app = app_at(FakeCatalog::demo(2_000), View::Search, false, w, h);
    type_query(&mut app, "midnight");
    let lines = screen(&draw(&app, w, h));
    assert!(row_of(&lines, "Time").is_none(), "no song headings over mixed rows: {lines:#?}");
    assert!(lines.iter().any(|l| l.contains("Album ·")), "an album row says it is an album");
    let mut app = app_at(FakeCatalog::demo(2_000), View::Search, false, w, h);
    type_query(&mut app, "zzzzqqq");
    let lines = screen(&draw(&app, w, h));
    assert!(row_of(&lines, "Title").is_none() && row_of(&lines, "Time").is_none(), "no headings over nothing: {lines:#?}");
}

// ---- #19, #26, #27, #18 ----

const SELECTED: ratatui::style::Color = ratatui::style::Color::Rgb(46, 46, 58);

fn playlists(n: usize) -> FakeCatalog {
    let mut cat = FakeCatalog::demo(300);
    for i in 0..n {
        cat = cat.with_playlist(prestissimo_apple::Playlist { library_id: Some(format!("p.{i}")), name: format!("Mix {i:02}"), ..Default::default() }, vec![0, 1]);
    }
    cat
}

fn left(lines: &[String], w: usize) -> Vec<String> {
    lines.iter().map(|l| l.chars().take(w).collect()).collect()
}

#[test]
fn the_sidebar_opens_over_a_narrow_terminal_and_reaches_every_view() {
    let (w, h) = (80, 24);
    let mut app = app_at(FakeCatalog::demo(300), View::Songs, true, w, h);
    let lines = screen(&draw(&app, w, h));
    assert!(!left(&lines, 24).iter().any(|l| l.contains("Made for You")), "no sidebar beside the list at 80 columns");
    press(&mut app, KeyCode::Char('b'));
    assert!(app.sidebar_overlay());
    let text = screen(&draw(&app, w, h));
    assert!(left(&text, 24).iter().any(|l| l.contains("Made for You")), "{text:#?}");
    assert!(text[h as usize - 1].contains("100 columns") || text.iter().any(|l| l.contains("100 columns")), "b says why: {text:#?}");
    // Up to the top, down to Recently Added, Enter: that view, and the overlay closes.
    press(&mut app, KeyCode::Char('g'));
    for _ in 0..4 {
        press(&mut app, KeyCode::Char('j'));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.view(), View::RecentlyAdded);
    assert!(!app.sidebar_overlay());
    // Made for You too.
    press(&mut app, KeyCode::Tab);
    assert!(app.sidebar_overlay());
    for _ in 0..4 {
        press(&mut app, KeyCode::Char('j'));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.view(), View::MadeForYou);
}

#[test]
fn the_sidebar_keeps_queue_and_settings_in_view_and_marks_the_scroll() {
    let (w, h) = (120, 24);
    let mut app = app_at(playlists(80), View::Songs, true, w, h);
    let lines = screen(&draw(&app, w, h));
    let side = left(&lines, 24);
    assert!(side.iter().any(|l| l.contains("Queue")) && side.iter().any(|l| l.contains("Settings")), "{side:#?}");
    let term = draw(&app, w, h);
    let buf = term.backend().buffer();
    let marks = (1..h - 4).filter(|&y| buf[(23, y)].symbol() == "┃").count();
    assert!(marks > 0, "a scroll mark on the sidebar's border: {side:#?}");
    // Scrolled to the bottom, Queue and Settings are still above the last playlist.
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char('G'));
    let side = left(&screen(&draw(&app, w, h)), 24);
    assert!(side.iter().any(|l| l.contains("Mix 79")) && !side[1..].iter().any(|l| l.contains("Home")), "{side:#?}");
}

#[test]
fn tabs_and_the_sidebar_list_songs_albums_and_artists_in_one_order() {
    let (w, h) = (140, 30);
    let app = app_at(FakeCatalog::demo(300), View::Songs, true, w, h);
    let lines = screen(&draw(&app, w, h));
    let tabs = &lines[0];
    let at = |s: &str| tabs.find(s).unwrap();
    assert!(at("Songs") < at("Albums") && at("Albums") < at("Artists"), "{tabs}");
    let side = left(&lines, 24).join("\n");
    let at = |s: &str| side.find(s).unwrap();
    // The first "Songs" in the sidebar column is the library entry, not the tab.
    assert!(at("Songs") < at("Albums") && at("Albums") < at("Artists"), "{side}");
}

#[test]
fn settings_dims_its_selection_while_the_sidebar_has_the_focus() {
    for (w, h, sidebar) in [(120u16, 30u16, true), (80, 24, false)] {
        let mut app = app_at(FakeCatalog::demo(300), View::Songs, sidebar, w, h);
        press(&mut app, KeyCode::Char(','));
        assert!(app.settings_open());
        let bright = |app: &TestApp| {
            let term = draw(app, w, h);
            let buf = term.backend().buffer();
            (1..h - 3).filter(|&y| (0..w).any(|x| buf[(x, y)].bg == SELECTED)).count()
        };
        press(&mut app, KeyCode::Tab);
        // One bright row: the sidebar's. Settings' own is dimmed.
        assert_eq!(bright(&app), 1, "{w}x{h}: one bright row with the sidebar focused");
    }
}

#[test]
fn only_the_focused_place_shows_a_bright_selection() {
    let (w, h) = (120, 30);
    let mut app = app_at(FakeCatalog::demo(300), View::Songs, true, w, h);
    let bright = |app: &TestApp, x: u16| -> (usize, usize) {
        let term = draw(app, w, h);
        let buf = term.backend().buffer();
        let on = |x0: u16, x1: u16| (2..h - 4).filter(|&y| (x0..x1).any(|x| buf[(x, y)].bg == SELECTED)).count();
        (on(0, 23), on(x, w))
    };
    assert_eq!(bright(&app, 25), (0, 1), "the list has the focus");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bright(&app, 25), (1, 0), "the sidebar has it: the list's row is dimmed, not bright");
    press(&mut app, KeyCode::Tab);
    assert_eq!(bright(&app, 25), (0, 1));
    // The search box with the caret in it.
    let mut app = app_at(FakeCatalog::demo(300), View::Search, false, w, h);
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Char('m'));
    press(&mut app, KeyCode::Char('i'));
    let term = draw(&app, w, h);
    let buf = term.backend().buffer();
    let bright_rows = (2..h - 4).filter(|&y| (0..w).any(|x| buf[(x, y)].bg == SELECTED)).count();
    assert_eq!(bright_rows, 0, "the box has the focus");
    press(&mut app, KeyCode::Esc);
    let term = draw(&app, w, h);
    let buf = term.backend().buffer();
    assert_eq!((2..h - 4).filter(|&y| (0..w).any(|x| buf[(x, y)].bg == SELECTED)).count(), 1);
}

// ---- #13, #29, #30, #31 ----

use prestissimo_apple::browse::{Item, Page, Shelf};
use prestissimo_tui::pages::BrowseRequest;
use std::time::{Duration, Instant};

fn page_app(view: View, w: u16, h: u16) -> (TestApp, prestissimo_tui::Notifier) {
    let mut app = App::new(FakeCatalog::demo(50), RecordingEngine::default(), Saved { view, sidebar: false, ..Saved::default() });
    app.set_browse_source(|_r: BrowseRequest| {});
    let (n, inbox) = prestissimo_tui::inbox();
    app.set_inbox(inbox);
    app.resize(w, h);
    (app, n)
}

fn albums(n: usize) -> Vec<Item> {
    (0..n)
        .map(|i| Item::Album(prestissimo_apple::Album { library_id: Some(format!("l.{i}")), name: format!("Recent Album {i}"), artist: format!("Band {i}"), ..Default::default() }))
        .collect()
}

fn artists(n: usize) -> Vec<Item> {
    (0..n).map(|i| Item::Artist(prestissimo_apple::Artist { library_id: Some(format!("a.{i}")), name: format!("Artist {i:04}"), ..Default::default() })).collect()
}

fn answer_page(app: &mut TestApp, n: &prestissimo_tui::Notifier, key: &str, title: &str, items: Vec<Item>) {
    let page = Page { title: title.into(), shelves: vec![Shelf { title: title.into(), items }], ..Page::default() };
    n.send(prestissimo_tui::Update::Page { key: key.into(), page: Ok(page) });
    app.poll_inbox();
}

#[test]
fn recently_added_fills_the_view_as_a_list_you_move_through_with_up_down_and_page_keys() {
    let (w, h) = (120, 40);
    let (mut app, n) = page_app(View::RecentlyAdded, w, h);
    // Loading shows once: on the body, not on the title row too.
    let lines = screen(&draw(&app, w, h));
    assert_eq!(lines.iter().filter(|l| l.contains("Loading...")).count(), 1, "{lines:#?}");
    answer_page(&mut app, &n, "library:recently-added", "Recently Added", albums(100));
    let lines = screen(&draw(&app, w, h));
    // Many albums at once, one per row, not three cards on one row.
    let shown = lines.iter().filter(|l| l.contains("Recent Album")).count();
    assert!(shown >= 25, "{shown} albums on screen: {lines:#?}");
    assert!(lines[1].contains("Recently Added") && lines[1].contains("100 items"), "the count is on the title row: {}", lines[1]);
    // One heading: the title row says it, the list does not repeat it.
    assert_eq!(lines.iter().skip(1).filter(|l| l.contains("Recently Added")).count(), 1, "{lines:#?}");
    // Down and PageDown move through it.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::PageDown);
    let term = draw(&app, w, h);
    let buf = term.backend().buffer();
    let selected = (2..h - 4).find(|&y| buf[(5, y)].bg == SELECTED).expect("a selected row");
    assert!(line(buf, selected).contains("Recent Album"), "{}", line(buf, selected));
    assert!(!line(buf, selected).contains("Recent Album 1 "), "PageDown went a page");
}

#[test]
fn a_library_list_of_thousands_of_artists_scrolls_within_the_frame_budget() {
    let (w, h) = (120, 40);
    let (mut app, n) = page_app(View::Artists, w, h);
    answer_page(&mut app, &n, "library:artists", "Artists", artists(50_000));
    let lines = screen(&draw(&app, w, h));
    assert!(lines[1].contains("Artists") && lines[1].contains("50,000 artists"), "{}", lines[1]);
    assert_eq!(lines.iter().skip(1).filter(|l| l.contains("Artists")).count(), 1, "{lines:#?}");
    let mut times = Vec::new();
    for i in 0..200 {
        let t = Instant::now();
        press(&mut app, if i % 7 == 0 { KeyCode::PageDown } else { KeyCode::Down });
        draw(&app, w, h);
        times.push(t.elapsed());
    }
    times.sort_unstable();
    let p95 = times[times.len() * 95 / 100];
    eprintln!("50,000 artists, key plus frame: p95 {p95:?}, worst {:?}", times.last().unwrap());
    assert!(p95 < Duration::from_millis(16), "p95 {p95:?}");
}

#[test]
fn every_empty_library_view_says_the_same_and_what_to_do() {
    let (w, h) = (120, 40);
    for view in [View::Songs, View::Albums, View::Playlists] {
        let app = app_at(FakeCatalog::empty(), view, false, w, h);
        let lines = screen(&draw(&app, w, h));
        assert!(lines.iter().any(|l| l.contains("Nothing here yet")), "{view:?}: {lines:#?}");
        assert!(lines.iter().any(|l| l.contains("Settings › Library › Sync now")), "{view:?}: {lines:#?}");
        assert!(!lines.iter().skip(2).any(|l| l.contains("Title") || l.contains("Album  ") || l.contains("Playlist  ")), "no headings over nothing: {lines:#?}");
    }
}

#[test]
fn an_empty_queue_says_so_with_no_headings_over_it() {
    let (w, h) = (120, 40);
    let app = app_at(FakeCatalog::empty(), View::Queue, false, w, h);
    let lines = screen(&draw(&app, w, h));
    assert!(lines.iter().any(|l| l.contains("The queue is empty")), "{lines:#?}");
    assert!(lines.iter().any(|l| l.contains("Enter plays a list, a adds a song")), "the next step is under the line: {lines:#?}");
    assert!(!lines.iter().skip(2).any(|l| l.contains("Title") && l.contains("Artist")), "no headings over nothing: {lines:#?}");
}

// ---- #11 ----

/// Every view's title row is the one shared row: the breadcrumb's last part bold and the parts
/// before it muted, the count muted.
#[test]
fn every_title_row_is_the_shared_one_with_the_prefix_muted() {
    use ratatui::style::Modifier;
    let (w, h) = (120, 40);
    let bold_at = |term: &Terminal<TestBackend>, text: &str| -> (bool, bool) {
        let buf = term.backend().buffer();
        let row = line(buf, 1);
        let at = row.find(text).unwrap_or_else(|| panic!("{text} in {row}"));
        let x = row[..at].chars().count() as u16;
        let cell = &buf[(x, 1)];
        (cell.modifier.contains(Modifier::BOLD), cell.fg == ratatui::style::Color::Reset)
    };
    let mut app = app_at(FakeCatalog::demo(300), View::Albums, false, w, h);
    press(&mut app, KeyCode::Enter);
    let term = draw(&app, w, h);
    let lines = screen(&term);
    let name = lines[1].split(" › ").nth(1).unwrap().split("  ").next().unwrap().to_string();
    assert_eq!(bold_at(&term, "Albums"), (false, false), "the prefix is muted: {}", lines[1]);
    assert_eq!(bold_at(&term, &name).0, true, "the last part is bold: {}", lines[1]);
    // A list's title and its count.
    let app = app_at(FakeCatalog::demo(300), View::Songs, false, w, h);
    let term = draw(&app, w, h);
    assert!(bold_at(&term, "Songs").0, "{}", screen(&term)[1]);
    assert_eq!(bold_at(&term, "300 songs").0, false, "the count is muted: {}", screen(&term)[1]);
}

// ---- #28 ----

#[test]
fn an_album_lists_numbered_tracks_without_repeating_its_artist_and_a_playlist_keeps_its_columns() {
    let (w, h) = (120, 40);
    let mut app = app_at(FakeCatalog::demo(300), View::Albums, false, w, h);
    press(&mut app, KeyCode::Enter);
    let lines = screen(&draw(&app, w, h));
    // The title row is the shared one: "Albums › Name", then the artist as its count, two spaces
    // apart; the artist is not repeated on any track.
    let rest = lines[1].split(" › ").nth(1).unwrap().trim_end();
    let (name, artist) = rest.split_once("  ").expect("the artist after the name");
    let (name, artist) = (name.to_string(), artist.trim().to_string());
    assert!(!artist.is_empty(), "{}", lines[1]);
    assert_eq!(lines.iter().filter(|l| l.contains(&artist)).count(), 1, "the artist is on the title row only: {lines:#?}");
    assert_eq!(lines.iter().filter(|l| l.contains(&name)).count(), 1, "so is the album: {lines:#?}");
    assert!(lines[3].contains('#') && lines[3].contains("Title") && lines[3].contains("Time") && !lines[3].contains("Album"), "{}", lines[3]);
    // Track numbers lead the rows, in order.
    for (i, row) in lines[4..4 + 8].iter().enumerate() {
        let first = row.trim_start();
        if first.is_empty() {
            break;
        }
        assert!(first.starts_with(&format!("{} ", i + 1)), "track {} leads its row: {row:?}", i + 1);
    }
    // A playlist keeps Title, Artist and Album.
    let mut app = app_at(FakeCatalog::demo(300), View::Playlists, false, w, h);
    press(&mut app, KeyCode::Enter);
    let lines = screen(&draw(&app, w, h));
    assert!(lines[3].contains("Title") && lines[3].contains("Artist") && lines[3].contains("Album"), "{}", lines[3]);
}

// ---- #23 ----

fn with_lyrics(app: &mut TestApp, lines: Vec<prestissimo_apple::LyricLine>, position: f64, duration: f64) {
    use prestissimo_protocol::Event;
    press(app, KeyCode::Enter);
    press(app, KeyCode::Char('l'));
    let id = app.lyrics_wanted().expect("lyrics asked for").to_string();
    app.set_lyrics(id.clone(), lines);
    app.on_engine_event(Event::Playing { catalog_id: id, position, duration, first_audio_ms: None });
}

fn unsynced(n: usize) -> Vec<prestissimo_apple::LyricLine> {
    (0..n)
        .map(|i| prestissimo_apple::LyricLine { start_ms: None, end_ms: None, text: format!("An unsynced lyric line number {i} that goes on and on for quite a while") })
        .collect()
}

#[test]
fn lyrics_wrap_unsynced_ones_follow_the_song_and_one_border_divides_the_pane() {
    for (w, h) in [(80u16, 24u16), (120, 40)] {
        let mut app = app_at(FakeCatalog::demo(50_000), View::Songs, false, w, h);
        with_lyrics(&mut app, unsynced(60), 0.0, 200.0);
        let term = draw(&app, w, h);
        let lines = screen(&term);
        assert!(lines[3].contains("An unsynced lyric line"), "{w}: starts at the first line: {lines:#?}");
        assert!(lines.iter().any(|l| l.contains("a while")), "{w}: the end of a long line is wrapped on, not cut: {lines:#?}");
        assert!(!lines.iter().any(|l| l.contains("…") && l.contains("lyric")), "{w}: no line is cut with an ellipsis: {lines:#?}");
        assert!(!lines.iter().any(|l| l.contains("┃│") || l.contains("││")), "{w}: one border, not two: {lines:#?}");
        // Later in the song, later in the text.
        app.on_engine_event(prestissimo_protocol::Event::Playing {
            catalog_id: app.queue().current().and_then(|s| s.catalog_id.clone()).unwrap(),
            position: 150.0,
            duration: 200.0,
            first_audio_ms: None,
        });
        let later = screen(&draw(&app, w, h));
        let pane = |l: &String| l.chars().skip(w as usize * 3 / 5).collect::<String>();
        let text = |l: &[String]| l[3..7].iter().map(pane).collect::<String>();
        assert_ne!(text(&lines), text(&later), "{w}: the text moved on: {later:#?}");
        assert!(!text(&later).contains("number 0 "), "{w}: {later:#?}");
    }
}

#[test]
fn a_list_scroll_bar_and_the_lyrics_border_are_one_rule() {
    let (w, h) = (120u16, 40u16);
    let mut app = app_at(FakeCatalog::demo(50_000), View::Songs, false, w, h);
    with_lyrics(&mut app, unsynced(60), 0.0, 200.0);
    let term = draw(&app, w, h);
    let buf = term.backend().buffer();
    let border = w - w * 2 / 5;
    let rule = |x: u16, y: u16| matches!(buf[(x, y)].symbol(), "│" | "┃");
    for y in 3..h - 5 {
        let near = (border - 3..border + 2).filter(|&x| rule(x, y)).count();
        assert!(near <= 1, "row {y}: two rules side by side: {}", line(buf, y));
    }
    assert!((3..h - 5).any(|y| buf[(border, y)].symbol() == "┃"), "the scroll bar's thumb stands on the border column");
}

#[test]
fn text_that_fills_the_list_never_breaks_the_lyrics_border() {
    let (w, h) = (70u16, 24u16);
    let mut app = app_at(FakeCatalog::new(vec![]), View::Songs, false, w, h);
    press(&mut app, KeyCode::Char('l'));
    let term = draw(&app, w, h);
    let buf = term.backend().buffer();
    let border = w - w * 2 / 5;
    let rows = screen(&term);
    assert!(rows.iter().any(|l| l.contains("Sign in, then")), "the hint is shown: {rows:#?}");
    for y in 3..h - 5 {
        assert!(matches!(buf[(border, y)].symbol(), "│" | "┃"), "row {y}: the border is whole: {}", rows[y as usize]);
    }
}

#[test]
fn one_very_long_lyric_line_is_drawn_within_the_frame_budget() {
    let (w, h) = (100u16, 30u16);
    let text = "word and more words ".repeat(1000);
    assert_eq!(text.len(), 20_000);
    for synced in [false, true] {
        let mut app = app_at(FakeCatalog::demo(300), View::Songs, false, w, h);
        let start_ms = synced.then_some(0);
        let lines = vec![prestissimo_apple::LyricLine { start_ms, end_ms: None, text: text.clone() }];
        with_lyrics(&mut app, lines, 100.0, 200.0);
        let _ = draw(&app, w, h);
        let began = Instant::now();
        let term = draw(&app, w, h);
        let took = began.elapsed();
        assert!(screen(&term)[3].contains("word and more words"), "synced {synced}: the line shows: {:#?}", screen(&term));
        assert!(took < Duration::from_millis(16), "synced {synced}: a frame took {took:?}");
    }
}

#[test]
fn synced_lyrics_show_their_first_line_through_the_intro() {
    for (w, h) in [(80u16, 24u16), (120, 40)] {
        let mut app = app_at(FakeCatalog::demo(300), View::Songs, false, w, h);
        let lines: Vec<_> = (0..60u32)
            .map(|i| prestissimo_apple::LyricLine {
                start_ms: Some(150_000 + i * 1000),
                end_ms: None,
                text: format!("Synced lyric line number {i}"),
            })
            .collect();
        with_lyrics(&mut app, lines, 100.0, 300.0);
        let rows = screen(&draw(&app, w, h));
        assert!(rows[3].contains("Synced lyric line number 0"), "{w}: line 0 on the first lyrics row: {rows:#?}");
    }
}

fn shift(app: &mut TestApp, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::SHIFT));
    app.prepare();
}

/// The first lyric line number on screen in the pane ("number 12" gives 12): its rows joined, so a
/// line that wrapped between "number" and its digits still reads.
fn first_lyric(lines: &[String]) -> Option<usize> {
    let w = lines.first().map_or(0, |l| l.chars().count());
    let pane: Vec<String> = lines[3..lines.len() - 5].iter().map(|l| l.chars().skip(w * 3 / 5 + 1).collect::<String>().trim().to_owned()).collect();
    let text = pane.join(" ");
    let at = text.find("number ")? + "number ".len();
    text[at..].split(' ').next()?.parse().ok()
}

/// The number of the last lyric line with its number on show.
fn last_lyric(lines: &[String]) -> Option<usize> {
    let w = lines.first().map_or(0, |l| l.chars().count());
    let pane: Vec<String> = lines[3..lines.len() - 5].iter().map(|l| l.chars().skip(w * 3 / 5 + 1).collect::<String>().trim().to_owned()).collect();
    let text = pane.join(" ");
    text.match_indices("number ").filter_map(|(at, m)| text[at + m.len()..].split(' ').next()?.parse().ok()).last()
}

/// Shift+Up, Shift+Down, Shift+PageUp and Shift+PageDown scroll unsynced lyrics (#23): a line or a
/// page at a time, kept while the song plays on, and the pane follows the next song again. They
/// are the plain arrows when the pane is closed or its lyrics are synced.
#[test]
fn shift_with_the_arrows_scrolls_unsynced_lyrics_until_the_next_song() {
    for (w, h) in [(80u16, 24u16), (120, 40)] {
        let mut app = app_at(FakeCatalog::demo(300), View::Songs, false, w, h);
        with_lyrics(&mut app, unsynced(60), 0.0, 200.0);
        assert_eq!(first_lyric(&screen(&draw(&app, w, h))), Some(0), "{w}: the pane starts at the first line");
        for _ in 0..5 {
            shift(&mut app, KeyCode::Down);
        }
        assert_eq!(first_lyric(&screen(&draw(&app, w, h))), Some(5), "{w}: five lines down");
        shift(&mut app, KeyCode::Up);
        assert_eq!(first_lyric(&screen(&draw(&app, w, h))), Some(4), "{w}");
        let shown = screen(&draw(&app, w, h));
        let before = first_lyric(&shown).unwrap();
        let last = last_lyric(&shown).unwrap();
        shift(&mut app, KeyCode::PageDown);
        let paged = first_lyric(&screen(&draw(&app, w, h))).unwrap();
        // A page goes by what was drawn, wrapped lines and all: no line goes by unseen.
        assert!(paged > before && paged <= last + 1, "{w}: a page down: {before} to {paged}, the last shown was {last}");
        assert!(paged >= last, "{w}: and it is a whole page: {before} to {paged}, the last shown was {last}");
        shift(&mut app, KeyCode::PageUp);
        let up = first_lyric(&screen(&draw(&app, w, h))).unwrap();
        assert!(up <= before && before - up <= 1, "{w}: and back: {up} for {before}");
        // Never past either end.
        for _ in 0..80 {
            shift(&mut app, KeyCode::Up);
        }
        assert_eq!(first_lyric(&screen(&draw(&app, w, h))), Some(0), "{w}");
        for _ in 0..80 {
            shift(&mut app, KeyCode::Down);
        }
        let last = screen(&draw(&app, w, h));
        assert_eq!(first_lyric(&last), Some(59), "{w}: the last line stays in view: {last:#?}");
        shift(&mut app, KeyCode::Up);
        shift(&mut app, KeyCode::Up);
        // The song plays on: the pane stays where it was left.
        let id = app.queue().current().and_then(|s| s.catalog_id.clone()).unwrap();
        app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id, position: 20.0, duration: 200.0, first_audio_ms: None });
        assert_eq!(first_lyric(&screen(&draw(&app, w, h))), Some(57), "{w}: kept while the song plays");
        // The next song's lyrics follow it again, from the top.
        press(&mut app, KeyCode::Char('n'));
        let next = app.lyrics_wanted().expect("the next song's lyrics are asked for").to_string();
        app.set_lyrics(next.clone(), unsynced(60));
        app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: next, position: 0.0, duration: 200.0, first_audio_ms: None });
        assert_eq!(first_lyric(&screen(&draw(&app, w, h))), Some(0), "{w}: the next song starts at its first line");
    }
}

#[test]
fn shift_with_the_arrows_is_a_plain_arrow_without_unsynced_lyrics_on_screen() {
    let (w, h) = (120u16, 40u16);
    let mut app = app_at(FakeCatalog::demo(300), View::Songs, false, w, h);
    press(&mut app, KeyCode::Enter);
    let before = selected_lines(&draw(&app, w, h));
    shift(&mut app, KeyCode::Down);
    assert_ne!(selected_lines(&draw(&app, w, h)), before, "the pane is closed: the list moves");
    // Synced lyrics follow the song and take no scrolling.
    let synced: Vec<_> = (0..40).map(|i| prestissimo_apple::LyricLine { start_ms: Some(i * 1000), end_ms: None, text: format!("A synced lyric line number {i}") }).collect();
    with_lyrics(&mut app, synced, 0.0, 100.0);
    let before = selected_lines(&draw(&app, w, h));
    shift(&mut app, KeyCode::Down);
    assert_ne!(selected_lines(&draw(&app, w, h)), before, "synced lyrics: the list moves");
}

#[test]
fn at_the_end_of_the_song_unsynced_lyrics_show_their_last_line_even_when_lines_wrap() {
    for (w, h) in [(80u16, 24u16), (120, 40)] {
        let mut app = app_at(FakeCatalog::demo(300), View::Songs, false, w, h);
        with_lyrics(&mut app, unsynced(60), 200.0, 200.0);
        let lines = screen(&draw(&app, w, h));
        assert!(lines.iter().any(|l| l.contains("59 that")), "{w}: the last line shows: {lines:#?}");
    }
}

#[test]
fn a_search_on_a_short_screen_opens_on_its_first_sections_and_keeps_the_query_in_view() {
    let (w, h) = (80, 24);
    let mut app = app_at(FakeCatalog::demo(50_000), View::Search, false, w, h);
    type_query(&mut app, "midnight");
    let lines = screen(&draw(&app, w, h));
    assert!(lines[1].contains("midnight"), "the query stays on the title row: {}", lines[1]);
    assert!(row_of(&lines, "Artists").is_some(), "the first section shows: {lines:#?}");
}

// ---- #67, #69 review fixes ----

/// The lines of the list, top to bottom, that hold the selection bar.
fn selected_lines(term: &Terminal<TestBackend>) -> Vec<u16> {
    let buf = term.backend().buffer();
    let (w, h) = (buf.area.width, buf.area.height);
    (0..h).filter(|&y| (0..w).any(|x| buf[(x, y)].bg == SELECTED)).collect()
}

#[test]
fn the_search_list_moves_and_scrolls_over_every_line_it_draws() {
    let (w, h) = (80, 24);
    let mut app = app_at(FakeCatalog::demo(50_000), View::Search, false, w, h);
    type_query(&mut app, "midnight");
    press(&mut app, KeyCode::Esc);
    let first = screen(&draw(&app, w, h));
    let top = row_of(&first, "Artists").expect("the first section shows");
    let bottom = top + app.rows();
    // Down moves the bar to the last drawn line before the list scrolls.
    let mut deepest = 0;
    for _ in 0..60 {
        press(&mut app, KeyCode::Down);
        let term = draw(&app, w, h);
        if screen(&term)[top] != first[top] {
            break;
        }
        deepest = deepest.max(*selected_lines(&term).first().expect("a selected row") as usize);
    }
    assert_eq!(deepest, bottom, "the bar reaches the bottom line before scrolling");
    // G ends on a full window: the bar on the bottom line and no blank line above it.
    press(&mut app, KeyCode::Char('G'));
    let term = draw(&app, w, h);
    let lines = screen(&term);
    assert_eq!(selected_lines(&term), vec![bottom as u16], "{lines:#?}");
    assert!(lines[top..=bottom].iter().all(|l| !l.trim().is_empty()), "a full window: {lines:#?}");
}

#[test]
fn search_rows_say_what_they_are_when_the_album_column_is_gone() {
    let (w, h) = (100, 30);
    let mut app = app_at(FakeCatalog::demo(2_000), View::Search, true, w, h);
    type_query(&mut app, "midnight");
    let lines = screen(&draw(&app, w, h));
    assert!(lines.iter().any(|l| l.contains("Album · ")), "an album row says it is an album: {lines:#?}");
    assert!(lines.iter().any(|l| l.contains("Artist") && !l.contains("Artists")), "an artist row says it is an artist: {lines:#?}");
}

fn track(n: u32, artist: &str) -> prestissimo_apple::Song {
    prestissimo_apple::Song {
        catalog_id: Some(format!("t{n}")),
        library_id: Some(format!("i.{n}")),
        name: format!("Lantern Walk {n}"),
        artist: artist.into(),
        album: "Paper Harbour".into(),
        album_artist: Some("Wren Alder".into()),
        track_number: Some(n),
        duration_ms: 200_000,
        ..Default::default()
    }
}

#[test]
fn an_album_has_an_artist_heading_only_when_a_visible_track_has_another_artist() {
    let (w, h) = (120, 40);
    let open = |songs: Vec<prestissimo_apple::Song>| {
        let mut app = app_at(FakeCatalog::new(songs), View::Albums, false, w, h);
        press(&mut app, KeyCode::Enter);
        screen(&draw(&app, w, h))
    };
    let single = open((1..=4).map(|n| track(n, "Wren Alder")).collect());
    let heading = single.iter().position(|l| l.contains("Title") && l.contains("Time")).expect("the headings");
    assert!(!single[heading].contains("Artist"), "no Artist heading over an empty column: {}", single[heading]);
    let guest = open(vec![track(1, "Wren Alder"), track(2, "Moss Quillon")]);
    let heading = guest.iter().position(|l| l.contains("Title") && l.contains("Time")).expect("the headings");
    assert!(guest[heading].contains("Artist"), "{}", guest[heading]);
    assert!(guest.iter().any(|l| l.contains("Moss Quillon")), "{guest:#?}");
}

#[test]
fn search_rows_keep_their_kind_when_only_the_title_column_is_left() {
    // 80x24 with the lyrics pane open leaves 49 list columns: no artist or album column.
    let (w, h) = (80, 24);
    let mut app = app_at(FakeCatalog::demo(2_000), View::Songs, false, w, h);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('l'));
    type_query(&mut app, "midnight");
    let lines = screen(&draw(&app, w, h));
    let pane = |l: &String| l.chars().take(w as usize * 3 / 5 - 1).collect::<String>();
    let list: Vec<String> = lines.iter().map(pane).collect();
    assert!(list.iter().any(|l| l.contains(" · Album")), "an album row says it is an album: {list:#?}");
    assert!(list.iter().any(|l| l.contains(" · Artist")), "an artist row says it is an artist: {list:#?}");
}

#[test]
fn b_on_a_narrow_terminal_says_the_sidebar_is_off_when_it_is_off() {
    let (w, h) = (80, 24);
    let mut app = app_at(FakeCatalog::demo(300), View::Songs, false, w, h);
    press(&mut app, KeyCode::Char('b'));
    let text = screen(&draw(&app, w, h)).join("\n");
    assert!(text.contains("Sidebar is off"), "{text}");
    assert!(!text.contains("needs 100 columns"), "{text}");
}

#[test]
fn the_empty_library_hint_wraps_whole_beside_the_lyrics() {
    for (w, h) in [(70u16, 24u16), (80, 24)] {
        let mut app = app_at(FakeCatalog::empty(), View::Songs, false, w, h);
        press(&mut app, KeyCode::Char('l'));
        let lines = screen(&draw(&app, w, h));
        let list: Vec<String> = lines.iter().map(|l| l.chars().take_while(|c| !matches!(c, '│' | '┃')).collect()).collect();
        assert!(list.iter().any(|l| l.contains("Nothing here yet")), "{w}: {list:#?}");
        let joined = list.join(" ");
        assert!(joined.contains("Settings › Library › Sync now"), "{w}: the step is whole: {list:#?}");
    }
}
