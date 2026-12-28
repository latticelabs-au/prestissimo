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

// ---- #72: the play bar ----

fn playing_app(song: prestissimo_apple::Song, w: u16, h: u16) -> TestApp {
    let mut app = app_at(FakeCatalog::new(vec![song]), View::Songs, false, w, h);
    press(&mut app, KeyCode::Enter);
    let id = app.queue().current().and_then(|s| s.catalog_id.clone()).unwrap();
    app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id, position: 10.0, duration: 200.0, first_audio_ms: None });
    app
}

#[test]
fn a_long_title_leaves_the_artist_room_and_the_album_goes_first() {
    let (w, h) = (120, 30);
    let mut long = song(1, 200_000);
    long.name = "A Remarkably Long Title That Goes On And On Past Any Sensible Limit For A Song Name In A Terminal Window, Extended Mix".into();
    let app = playing_app(long.clone(), w, h);
    let bar = screen(&draw(&app, w, h))[(h - 3) as usize].clone();
    assert!(bar.contains("Marigold + The Lantern"), "the artist shows whole: {bar}");
    assert!(bar.contains('…'), "the title is cut: {bar}");
    assert!(!bar.contains("Quiet Orchid"), "the album goes first: {bar}");
    // A short title shows all three.
    let app = playing_app(song(2, 200_000), w, h);
    let bar = screen(&draw(&app, w, h))[(h - 3) as usize].clone();
    assert!(bar.contains("Short 2") && bar.contains("Marigold") && bar.contains("Quiet Orchid"), "{bar}");
    // A narrow bar still keeps the first cells of the artist (a third of the room).
    let app = playing_app(long, 60, h);
    let bar = screen(&draw(&app, 60, h))[(h - 3) as usize].clone();
    assert!(bar.contains("Marigold"), "the artist keeps its first 8 cells at 60 columns: {bar}");
}

#[test]
fn the_bar_names_only_the_marks_that_apply_and_idle_has_no_times() {
    let (w, h) = (120, 30);
    let mut app = playing_app(song(1, 200_000), w, h);
    let bar = |app: &TestApp| screen(&draw(app, w, h))[(h - 3) as usize].clone();
    assert!(bar(&app).contains("autoplay"), "{}", bar(&app));
    press(&mut app, KeyCode::Char('r'));
    assert!(bar(&app).contains("repeat all") && !bar(&app).contains("autoplay"), "{}", bar(&app));
    // Nothing playing: the words and the volume, and a rule with no times.
    let idle = app_at(FakeCatalog::new(vec![song(1, 200_000)]), View::Songs, false, w, h);
    let rows = screen(&draw(&idle, w, h));
    assert!(rows[(h - 3) as usize].contains("Nothing playing") && rows[(h - 3) as usize].contains("vol 50%"), "{}", rows[(h - 3) as usize]);
    assert!(!rows[(h - 3) as usize].contains("autoplay"), "{}", rows[(h - 3) as usize]);
    let progress = &rows[(h - 2) as usize];
    assert!(!progress.contains("0:00") && progress.contains('─'), "{progress}");
}

// ---- #14, #17: the status line's hints ----

/// The status row, split into its hints (two spaces apart).
fn hints_of(app: &TestApp, w: u16, h: u16) -> Vec<String> {
    let row = screen(&draw(app, w, h))[(h - 1) as usize].clone();
    row.trim().split("  ").filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

/// One style: a named key in lower case or a letter as typed, then a lower-case verb. The ways to
/// other modes name the mode, so their word is a title.
fn well_formed(hint: &str) -> bool {
    if hint == "type to search" {
        return true;
    }
    let (key, verb) = match hint.split_once(' ') {
        Some(parts) => parts,
        None => return false,
    };
    let key_ok = matches!(key, "enter" | "esc" | "tab" | "space" | "↑/↓" | "←/→")
        || key.starts_with("alt+")
        || key.starts_with("shift+")
        || key.starts_with("ctrl+")
        || key.chars().count() <= 3;
    let mode_name = key == "0" || key == "alt+0";
    key_ok && !hint.contains(" · ") && (mode_name || verb.chars().next().is_some_and(|c| c.is_ascii_lowercase()))
}

#[test]
fn every_hint_is_in_one_style_and_keys_and_settings_stay_while_the_width_allows() {
    for (w, h) in [(200u16, 30u16), (80, 24)] {
        let mut app = app_at(FakeCatalog::demo(200), View::Songs, true, w, h);
        press(&mut app, KeyCode::Esc);
        let mut screens: Vec<(&str, Vec<String>)> = vec![("songs", hints_of(&app, w, h))];
        press(&mut app, KeyCode::Tab);
        screens.push(("sidebar focus", hints_of(&app, w, h)));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('9'));
        screens.push(("queue", hints_of(&app, w, h)));
        press(&mut app, KeyCode::Char('5'));
        press(&mut app, KeyCode::Char('.'));
        screens.push(("actions menu", hints_of(&app, w, h)));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('?'));
        screens.push(("keys list", hints_of(&app, w, h)));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char(','));
        screens.push(("settings", hints_of(&app, w, h)));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('/'));
        screens.push(("search box", hints_of(&app, w, h)));
        for (name, hints) in &screens {
            assert!(!hints.is_empty(), "{name} at {w}");
            for hint in hints {
                assert!(well_formed(hint), "{name} at {w}: {hint:?} in {hints:?}");
            }
        }
    }
    // The way to settings and the keys list shows in every width the line can hold them.
    for w in [200u16, 120, 80, 60] {
        let mut app = app_at(FakeCatalog::demo(200), View::Songs, false, w, 24);
        press(&mut app, KeyCode::Esc);
        let hints = hints_of(&app, w, 24);
        assert!(hints.contains(&"? keys".to_owned()) && hints.contains(&", settings".to_owned()), "{w}: {hints:?}");
    }
    let mut app = app_at(FakeCatalog::demo(200), View::Songs, false, 40, 24);
    press(&mut app, KeyCode::Esc);
    assert!(hints_of(&app, 40, 24).contains(&"? keys".to_owned()));
    // At 80 columns the line is the one the owner asked for, with `. actions` on it since #94
    // (`q quit` goes for the room: `? keys` lists every key).
    let mut app = app_at(FakeCatalog::demo(200), View::Songs, false, 80, 24);
    press(&mut app, KeyCode::Esc);
    assert_eq!(hints_of(&app, 80, 24).join("  "), "/ search  enter play  . actions  space play  n/p next/prev  , settings  ? keys");
}

#[test]
fn the_hints_follow_the_context_in_apple_musics_mode() {
    let (w, h) = (200u16, 30u16);
    let joined = |app: &TestApp| hints_of(app, w, h).join("  ");
    // The search box: typing takes the transport keys.
    let mut app = app_at(FakeCatalog::demo(200), View::Songs, true, w, h);
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Char('a'));
    press(&mut app, KeyCode::Char('b'));
    let typing = joined(&app);
    assert!(typing.contains("type to search") && typing.contains("esc leave") && !typing.contains("space") && !typing.contains("q quit"), "{typing}");
    // The sidebar with the focus has its own keys.
    let mut app = app_at(FakeCatalog::demo(200), View::Songs, true, w, h);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Tab);
    let side = joined(&app);
    assert!(side.starts_with("↑/↓ choose  enter open  tab focus list  b hide sidebar"), "{side}");
    // The words for tab and b say what they do now.
    let w = 260u16;
    let joined = |app: &TestApp| hints_of(app, w, h).join("  ");
    let mut on = app_at(FakeCatalog::demo(200), View::Songs, true, w, h);
    press(&mut on, KeyCode::Esc);
    assert!(joined(&on).contains("tab focus sidebar") && joined(&on).contains("b hide sidebar"), "{}", joined(&on));
    let mut off = app_at(FakeCatalog::demo(200), View::Songs, false, w, h);
    press(&mut off, KeyCode::Esc);
    assert!(joined(&off).contains("b show sidebar"), "{}", joined(&off));
    // Space says what it does for what is heard.
    let mut app = app_at(FakeCatalog::new(vec![song(1, 200_000)]), View::Songs, false, w, h);
    press(&mut app, KeyCode::Esc);
    assert!(joined(&app).contains("space play"), "{}", joined(&app));
    press(&mut app, KeyCode::Enter);
    let id = app.queue().current().and_then(|s| s.catalog_id.clone()).unwrap();
    app.on_engine_event(prestissimo_protocol::Event::Playing { catalog_id: id, position: 5.0, duration: 200.0, first_audio_ms: None });
    assert!(joined(&app).contains("space pause"), "{}", joined(&app));
    press(&mut app, KeyCode::Char(' '));
    assert!(joined(&app).contains("space play") && !joined(&app).contains("space pause"), "{}", joined(&app));
    // An open menu shows only its keys, and the selected choice's verb.
    press(&mut app, KeyCode::Char('.'));
    let menu = joined(&app);
    assert!(menu.starts_with("↑/↓ choose  enter ") && menu.ends_with("esc close") && !menu.contains("/ search"), "{menu}");
}

// ---- #35, #24: the panel ----

/// The box the screen draws: (left, top, right, bottom) of the first "┌" to its "┘".
fn box_of(rows: &[String], title: &str) -> Option<(usize, usize, usize, usize)> {
    let top = rows.iter().position(|r| r.contains('┌') && r.contains(title))?;
    let chars: Vec<char> = rows[top].chars().collect();
    let left = chars.iter().position(|&c| c == '┌')?;
    let right = chars.iter().rposition(|&c| c == '┐')?;
    let bottom = (top..rows.len()).find(|&y| rows[y].chars().nth(left) == Some('└'))?;
    Some((left, top, right, bottom))
}

/// The 2 cells outside each border and the rows above and below are blank.
fn assert_clear_margin(rows: &[String], b: (usize, usize, usize, usize), what: &str) {
    let (left, top, right, bottom) = b;
    let cell = |y: usize, x: usize| rows[y].chars().nth(x).unwrap_or(' ');
    for y in top..=bottom {
        for x in [left.wrapping_sub(2), left.wrapping_sub(1), right + 1, right + 2] {
            if x < rows[y].chars().count() {
                assert_eq!(cell(y, x), ' ', "{what}: row {y} column {x}: {}", rows[y]);
            }
        }
    }
    for y in [top.wrapping_sub(1), bottom + 1] {
        if y < rows.len() {
            for x in left.saturating_sub(2)..=(right + 2).min(rows[y].chars().count().saturating_sub(1)) {
                assert_eq!(cell(y, x), ' ', "{what}: margin row {y} column {x}: {}", rows[y]);
            }
        }
    }
}

#[test]
fn every_overlay_has_a_cleared_margin_and_leaves_the_bar_whole() {
    for (w, h) in [(120u16, 30u16), (200, 30)] {
        let mut app = app_at(FakeCatalog::demo(200), View::Songs, false, w, h);
        press(&mut app, KeyCode::Char('.'));
        let rows = screen(&draw(&app, w, h));
        let b = box_of(&rows, "Song").expect("the menu");
        assert_clear_margin(&rows, b, "menu");
        assert!(b.1 >= 1 && b.3 <= (h - 5) as usize, "the box sits between the top row and the play bar: {b:?}");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('?'));
        let rows = screen(&draw(&app, w, h));
        let b = box_of(&rows, "Keys").expect("the keys list");
        assert_clear_margin(&rows, b, "keys");
        assert!(rows[(h - 4) as usize].chars().all(|c| c == '─'), "the play bar's rule is whole: {}", rows[(h - 4) as usize]);
    }
}

#[test]
fn the_keys_list_is_as_wide_as_its_longest_line_needs_and_wraps_instead_of_cutting() {
    let (w, h) = (200u16, 40u16);
    let mut app = app_at(FakeCatalog::demo(200), View::Songs, false, w, h);
    press(&mut app, KeyCode::Char('?'));
    let rows = screen(&draw(&app, w, h));
    let (left, top, right, bottom) = box_of(&rows, "Keys").expect("the keys list");
    for y in top + 1..bottom {
        let chars: Vec<char> = rows[y].chars().collect();
        assert!(!chars[left..=right].contains(&'…'), "nothing is cut: {}", rows[y]);
        // One right border: the cell left of it is neither a border nor a scroll thumb.
        assert!(!matches!(chars[right - 1], '│' | '┃'), "{}", rows[y]);
    }
    assert!(rows[(h - 4) as usize].chars().all(|c| c == '─'), "the rule stays whole: {}", rows[(h - 4) as usize]);
    // Narrow: lines wrap, and the end of the list is reachable.
    let (w, h) = (80u16, 24u16);
    let mut app = app_at(FakeCatalog::demo(200), View::Songs, false, w, h);
    press(&mut app, KeyCode::Char('?'));
    press(&mut app, KeyCode::End);
    let text = screen(&draw(&app, w, h)).join("\n");
    assert!(text.contains("Play/Pause  Next  Previous  Stop"), "{text}");
    assert!(text.contains("work too"), "{text}");
}

#[test]
fn a_thousand_scroll_keys_in_the_keys_list_stay_within_a_frame_each() {
    let (w, h) = (200u16, 60u16);
    let mut app = app_at(FakeCatalog::demo(50_000), View::Songs, false, w, h);
    press(&mut app, KeyCode::Char('?'));
    let mut worst = std::time::Duration::ZERO;
    for n in 0..1000 {
        let code = if (n / 20) % 2 == 0 { KeyCode::Down } else { KeyCode::Up };
        let t = std::time::Instant::now();
        press(&mut app, code);
        let _ = draw(&app, w, h);
        worst = worst.max(t.elapsed());
    }
    eprintln!("worst keys-list scroll key plus frame at 200x60: {worst:?}");
    assert!(worst < std::time::Duration::from_millis(16), "{worst:?}");
}

// ---- #21: a lasting problem ----

#[test]
fn a_fatal_problem_shows_bold_in_the_warning_colour_and_ordinary_keys_never_clear_it() {
    let (w, h) = (120u16, 30u16);
    let mut app = app_at(FakeCatalog::demo(50), View::Songs, false, w, h);
    app.on_engine_event(prestissimo_protocol::Event::Error { catalog_id: None, message: prestissimo_protocol::SIGN_IN_REFUSED.into(), fatal: true });
    let status = |app: &TestApp| {
        let term = draw(app, w, h);
        let buf = term.backend().buffer().clone();
        let row = (h - 1) as usize;
        (line(&buf, h - 1), buf[(2, row as u16)].fg, buf[(2, row as u16)].modifier.contains(ratatui::style::Modifier::BOLD))
    };
    let (text, fg, bold) = status(&app);
    assert!(text.contains("sign-in") || text.contains("sign in"), "{text}");
    assert_eq!(fg, ratatui::style::Color::Yellow);
    assert!(bold);
    for c in ['j', '1', 'a'] {
        press(&mut app, KeyCode::Char(c));
        assert_eq!(status(&app).0, text, "after {c}");
    }
    // A passing message shows over it until the next key, then the problem is back.
    app.set_status("Something passing");
    assert!(status(&app).0.contains("Something passing"));
    press(&mut app, KeyCode::Char('j'));
    assert_eq!(status(&app).0, text);
    // No audio output does not hide it, and is added when it fits.
    app.on_engine_event(prestissimo_protocol::Event::NoOutputDevice);
    let both = status(&app).0;
    assert!(both.contains("sign") && both.contains("no audio output"), "{both}");
}

#[test]
fn an_open_overlay_keeps_its_keys_on_the_line_under_a_lasting_problem() {
    let (w, h) = (120u16, 30u16);
    let mut app = app_at(FakeCatalog::demo(50), View::Songs, false, w, h);
    app.on_engine_event(prestissimo_protocol::Event::Error { catalog_id: None, message: prestissimo_protocol::SIGN_IN_REFUSED.into(), fatal: true });
    press(&mut app, KeyCode::Char('.'));
    let menu = hints_of(&app, w, h).join("  ");
    assert!(menu.starts_with("↑/↓ choose  enter ") && menu.ends_with("esc close"), "{menu}");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('?'));
    assert_eq!(hints_of(&app, w, h).join("  "), "↑/↓ scroll  esc close");
    press(&mut app, KeyCode::Esc);
    let after = hints_of(&app, w, h).join("  ");
    assert!(after.contains("sign"), "the problem is back once the overlay closes: {after}");
}

// ---- #14: the settings and keys hints while typing ----

#[test]
fn settings_and_keys_stay_on_the_line_while_typing_in_apples_search_box() {
    for w in [200u16, 120, 80, 60] {
        let mut app = app_at(FakeCatalog::demo(200), View::Songs, false, w, 24);
        press(&mut app, KeyCode::Char('/'));
        let hints = hints_of(&app, w, 24);
        assert!(hints.contains(&"alt+? keys".to_owned()), "{w}: {hints:?}");
        assert!(hints.contains(&"alt+, settings".to_owned()), "{w}: {hints:?}");
    }
}

// ---- #68: shelf cards fill the row ----

fn home_with_long_albums(w: u16, h: u16) -> TestApp {
    let (mut app, n) = {
        let mut app = App::new(FakeCatalog::demo(50), RecordingEngine::default(), Saved { view: View::Home, sidebar: true, ..Saved::default() });
        app.set_browse_source(|_r: BrowseRequest| {});
        let (n, inbox) = prestissimo_tui::inbox();
        app.set_inbox(inbox);
        app.resize(w, h);
        (app, n)
    };
    let items: Vec<Item> = (0..10)
        .map(|i| Item::Album(prestissimo_apple::Album { catalog_id: Some(format!("a{i}")), name: format!("An Album Title Number {i} Long"), artist: format!("Band {i}"), ..Default::default() }))
        .collect();
    let page = Page { title: "Home".into(), shelves: vec![Shelf { title: "Albums".into(), items }], ..Page::default() };
    n.send(prestissimo_tui::Update::Page { key: "home".into(), page: Ok(page) });
    app.poll_inbox();
    app
}

/// The column (in cells) of the last character of `s` that is not a space.
fn last_column(s: &str) -> usize {
    s.chars().count() - s.chars().rev().take_while(|c| *c == ' ').count() - 1
}

#[test]
fn shelf_cards_fill_the_row_and_the_arrow_ends_where_the_header_does() {
    for (w, h) in [(120u16, 40u16), (200, 40)] {
        let app = home_with_long_albums(w, h);
        assert!(app.sidebar_shown(), "{w} columns");
        let lines = screen(&draw(&app, w, h));
        let header = lines.iter().position(|l| l.contains("1 of 10")).unwrap_or_else(|| panic!("{lines:#?}"));
        let cards = &lines[header + 1];
        let header_end = last_column(&lines[header]);
        let arrow = cards.chars().position(|c| c == '›').unwrap_or_else(|| panic!("no › on {cards:?}"));
        assert_eq!(arrow, header_end, "{w}: the arrow is in the header count's last column");
        // The cards fill the row, up to the arrow: the layout's count, each its width, the first
        // few one cell wider when the room does not divide.
        let chars: Vec<char> = cards.chars().collect();
        let starts: Vec<usize> = (0..chars.len()).filter(|&i| chars[i..].starts_with(&['A', 'n', ' ', 'A', 'l', 'b', 'u', 'm'])).collect();
        let first = starts[0];
        let page_w = arrow - first + 4;
        let (n, card_w) = prestissimo_tui::pages::card_layout(page_w);
        assert_eq!(starts.len(), n, "{w}: {n} cards of {card_w} in {page_w}: {cards:?}");
        let extra = (page_w - 4) % n;
        for (k, at) in starts.iter().enumerate() {
            assert_eq!(*at, first + k * card_w + k.min(extra), "{w}: card {k}");
        }
        // The names are cut only as far as the room needs: at 200 the whole name shows.
        if w == 200 {
            assert!(cards.contains("An Album Title Number 1 Long"), "{cards:?}");
        }
        assert!(cards.contains("An Album Title Number 0"), "{cards:?}");
    }
}

#[test]
fn the_arrow_keys_still_move_one_card_and_keep_it_in_view_at_every_width() {
    for w in [100u16, 120, 160, 200, 240] {
        let mut app = home_with_long_albums(w, 40);
        for i in 1..10 {
            press(&mut app, KeyCode::Right);
            let term = draw(&app, w, 40);
            let lines = screen(&term);
            let header = lines.iter().position(|l| l.contains(&format!("{} of 10", i + 1))).unwrap_or_else(|| panic!("{w}: {i}: {lines:#?}"));
            // The selected card is lit on the row under the header: it is in view.
            let buf = term.backend().buffer();
            assert!((0..w).any(|x| buf[(x, header as u16 + 1)].bg == ratatui::style::Color::Rgb(46, 46, 58)), "{w}: card {i} is in view: {:?}", lines[header + 1]);
        }
    }
}

#[test]
fn a_shelf_of_fifty_thousand_cards_draws_and_moves_within_the_frame_budget() {
    let (w, h) = (200u16, 40u16);
    let mut app = App::new(FakeCatalog::demo(50), RecordingEngine::default(), Saved { view: View::Home, sidebar: true, ..Saved::default() });
    app.set_browse_source(|_r: BrowseRequest| {});
    let (n, inbox) = prestissimo_tui::inbox();
    app.set_inbox(inbox);
    app.resize(w, h);
    let items: Vec<Item> = (0..50_000).map(|i| Item::Album(prestissimo_apple::Album { catalog_id: Some(format!("a{i}")), name: format!("An Album Title Number {i} Long"), artist: "Band".into(), ..Default::default() })).collect();
    n.send(prestissimo_tui::Update::Page { key: "home".into(), page: Ok(Page { title: "Home".into(), shelves: vec![Shelf { title: "Albums".into(), items }], ..Page::default() }) });
    app.poll_inbox();
    let mut times = Vec::new();
    for _ in 0..300 {
        let t = Instant::now();
        press(&mut app, KeyCode::Right);
        draw(&app, w, h);
        times.push(t.elapsed());
    }
    times.sort_unstable();
    let p95 = times[times.len() * 95 / 100];
    eprintln!("a shelf of 50,000 cards, key plus frame: p95 {p95:?}, worst {:?}", times.last().unwrap());
    assert!(p95 < Duration::from_millis(16), "p95 {p95:?}");
}
