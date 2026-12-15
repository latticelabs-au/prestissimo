//! Building blocks: a list's keys and its local search, the cursor across screens, forms and
//! their secrets, actions, questions and notices, the smallest area, and 5,000 rows within a
//! frame.

use super::*;
use crate::app::blocks_ui::{draw, NowLine};
use prestissimo_plugin::{Action, Body, Event, Field, Form, Line, List, Page, Row, Screen, Search, Section, Span, Tone};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn key(view: &mut BlockView, code: KeyCode) -> KeyOutcome {
    view.key(press(code))
}

fn typed(view: &mut BlockView, text: &str) {
    for c in text.chars() {
        assert_eq!(key(view, KeyCode::Char(c)), KeyOutcome::Handled, "typing {c:?}");
    }
}

fn row(id: &str, text: &str) -> Row {
    Row { id: id.into(), text: text.into(), ..Row::default() }
}

fn rows(ids: &[&str]) -> Vec<Row> {
    ids.iter().map(|id| row(id, &format!("Row {id}"))).collect()
}

fn list(id: &str, sections: Vec<Section>, search: Search, cursor: Option<&str>) -> List {
    List { id: id.into(), sections, search, cursor: cursor.map(str::to_owned) }
}

fn list_screen(list: List) -> Screen {
    Screen { header: Some("me · audiobooks.example.com".into()), body: Body::List(list), actions: Vec::new(), back: None }
}

/// The rows the list shows, by id, headings left out.
fn shown(view: &BlockView) -> Vec<String> {
    let Some(list) = list_of(&view.screen) else { return Vec::new() };
    view.list.shown.iter().filter_map(|e| match *e {
        Entry::Row(s, r) => Some(list.sections[s].rows[r].id.clone()),
        Entry::Heading(_) => None,
    })
    .collect()
}

fn line(buf: &Buffer, y: u16) -> String {
    (buf.area.x..buf.area.right()).map(|x| buf[(x, y)].symbol()).collect()
}

fn text(buf: &Buffer) -> String {
    (buf.area.y..buf.area.bottom()).map(|y| line(buf, y)).collect::<Vec<_>>().join("\n")
}

fn drawn(view: &BlockView, w: u16, h: u16, now: Option<&NowLine>) -> Buffer {
    let area = Rect::new(0, 0, w, h);
    let mut buf = Buffer::empty(area);
    draw(&mut buf, area, view, now);
    buf
}

#[test]
fn a_list_moves_searches_locally_and_sends_the_row_on_enter() {
    let kites = Row { search: Some("Kites Marlow".into()), ..row("kites", "The Way of Kites") };
    let sections = vec![
        Section { title: Some("Authors".into()), rows: vec![row("brandon", "Brändon"), row("brahms", "Brahms")] },
        Section { title: Some("More".into()), rows: vec![row("abe", "Abraham"), kites] },
    ];
    let mut view = BlockView::new();
    view.set(list_screen(list("books", sections, Search::Local, None)));
    assert_eq!(view.selected_row(), Some("brandon"), "the first row, past its heading");

    // Down and Up step over headings; Home, End and the page keys stay in the list.
    let moves = [
        (KeyCode::Down, "brahms"),
        (KeyCode::Down, "abe"),
        (KeyCode::Down, "kites"),
        (KeyCode::Down, "kites"),
        (KeyCode::Up, "abe"),
        (KeyCode::Home, "brandon"),
        (KeyCode::Up, "brandon"),
        (KeyCode::End, "kites"),
        (KeyCode::PageUp, "brandon"),
        (KeyCode::PageDown, "kites"),
    ];
    for (code, at) in moves {
        assert_eq!(key(&mut view, code), KeyOutcome::Handled, "{code:?}");
        assert_eq!(view.selected_row(), Some(at), "after {code:?}");
    }

    // `/` opens the box; the folded query matches the folded text, accents and case aside.
    assert_eq!(key(&mut view, KeyCode::Char('/')), KeyOutcome::Handled);
    typed(&mut view, "bran");
    assert_eq!(shown(&view), ["brandon"]);
    assert_eq!(view.selected_row(), Some("brandon"));
    let screen = text(&drawn(&view, 60, 12, None));
    assert!(screen.contains("/ bran") && screen.contains("1 found") && screen.contains("Brändon"), "{screen}");
    assert!(!screen.contains("Brahms") && !screen.contains("Abraham"), "{screen}");
    assert_eq!(key(&mut view, KeyCode::Enter), KeyOutcome::Send(Event::Row { list: "books".into(), row: "brandon".into() }));

    // A row's own search text counts, and every word must match.
    for _ in 0..4 {
        assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Handled);
    }
    typed(&mut view, "marlow kites");
    assert_eq!(shown(&view), ["kites"]);
    typed(&mut view, " x");
    assert!(shown(&view).is_empty());
    assert!(text(&drawn(&view, 60, 12, None)).contains("Nothing found"));
    // `q` and `0` are text in the box.
    typed(&mut view, "q0");

    // Esc clears the search; with no row found, the cursor is on the first row. A second Esc is
    // the player's.
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Handled);
    assert_eq!(shown(&view), ["brandon", "brahms", "abe", "kites"]);
    assert_eq!(view.selected_row(), Some("brandon"));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Ignored);

    // A row found stays under the cursor as the box closes, so an action on it acts on it.
    assert_eq!(key(&mut view, KeyCode::Char('/')), KeyOutcome::Handled);
    typed(&mut view, "ab");
    assert_eq!(shown(&view), ["abe"]);
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Handled);
    assert_eq!(shown(&view), ["brandon", "brahms", "abe", "kites"]);
    assert_eq!(view.selected_row(), Some("abe"));
    assert_eq!(key(&mut view, KeyCode::Enter), KeyOutcome::Send(Event::Row { list: "books".into(), row: "abe".into() }));
    // And one moved to among several found.
    assert_eq!(key(&mut view, KeyCode::Char('/')), KeyOutcome::Handled);
    typed(&mut view, "bra");
    assert_eq!(shown(&view), ["brandon", "brahms", "abe"]);
    assert_eq!(key(&mut view, KeyCode::Down), KeyOutcome::Handled);
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Handled);
    assert_eq!(view.selected_row(), Some("brahms"));
    // Typing starts from the first match again.
    assert_eq!(key(&mut view, KeyCode::Char('/')), KeyOutcome::Handled);
    typed(&mut view, "b");
    assert_eq!(view.selected_row(), Some("brandon"));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Handled);
    assert_eq!(key(&mut view, KeyCode::Char('q')), KeyOutcome::Ignored, "q quits the player");
    assert_eq!(key(&mut view, KeyCode::Char('0')), KeyOutcome::Ignored, "0 is the next mode");
}

#[test]
fn a_remote_search_sends_each_change_and_keeps_its_query_across_screens() {
    let mut view = BlockView::new();
    view.set(list_screen(list("results", vec![Section { title: None, rows: rows(&["a", "b"]) }], Search::Remote, None)));
    assert_eq!(key(&mut view, KeyCode::Char('/')), KeyOutcome::Handled);
    assert_eq!(key(&mut view, KeyCode::Char('m')), KeyOutcome::Send(Event::Search { list: "results".into(), query: "m".into() }));
    assert_eq!(key(&mut view, KeyCode::Char('i')), KeyOutcome::Send(Event::Search { list: "results".into(), query: "mi".into() }));
    // The plugin's answer: the rows are its own, and the box keeps its query.
    view.set(list_screen(list("results", vec![Section { title: None, rows: rows(&["c"]) }], Search::Remote, None)));
    assert_eq!(shown(&view), ["c"]);
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Send(Event::Search { list: "results".into(), query: "m".into() }));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Search { list: "results".into(), query: String::new() }));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Ignored);
}

/// The rule the SDK states on `Search::Remote` and `List::id`: results stay in the search box
/// only under the id the query was sent with. Another list is another screen (a row's page), so
/// the box closes and the next letter is the screen's own key again.
#[test]
fn a_remote_search_closes_when_a_list_of_another_id_arrives() {
    let actions = vec![Action { key: 'u', label: "update".into(), on_row: true }];
    let screen = |id: &str, ids: &[&str]| Screen { actions: actions.clone(), ..list_screen(list(id, vec![Section { title: None, rows: rows(ids) }], Search::Remote, None)) };
    let mut view = BlockView::new();
    view.set(screen("books", &["a", "b"]));
    assert_eq!(key(&mut view, KeyCode::Char('/')), KeyOutcome::Handled);
    assert_eq!(key(&mut view, KeyCode::Char('d')), KeyOutcome::Send(Event::Search { list: "books".into(), query: "d".into() }));
    // Under the same id: the box stays, and `u` is typed.
    view.set(screen("books", &["dusk"]));
    assert_eq!(view.query(), Some("d"));
    assert_eq!(key(&mut view, KeyCode::Char('u')), KeyOutcome::Send(Event::Search { list: "books".into(), query: "du".into() }));
    // Under another id: the box closes, and `u` is the action on the row again.
    view.set(screen("chapters", &["c1", "c2"]));
    assert_eq!(view.query(), None);
    assert_eq!(key(&mut view, KeyCode::Char('u')), KeyOutcome::Send(Event::Action { key: 'u', row: Some("c1".into()) }));
}

#[test]
fn the_cursor_stays_on_its_row_when_a_new_screen_arrives() {
    let section = |ids: &[&str]| vec![Section { title: Some("Books".into()), rows: rows(ids) }];
    let mut view = BlockView::new();
    view.set(list_screen(list("books", section(&["a", "b", "c", "d"]), Search::Off, None)));
    assert_eq!(view.selected_row(), Some("a"));
    key(&mut view, KeyCode::Down);
    key(&mut view, KeyCode::Down);
    assert_eq!(view.selected_row(), Some("c"));

    // Rows come and go around it: the cursor stays on c.
    view.set(list_screen(list("books", section(&["z", "a", "b", "c", "d"]), Search::Off, Some("a"))));
    assert_eq!(view.selected_row(), Some("c"));
    // c went: the list's own cursor.
    view.set(list_screen(list("books", section(&["a", "b", "d", "e"]), Search::Off, Some("e"))));
    assert_eq!(view.selected_row(), Some("e"));
    // e went too, and the list names none: the first row.
    view.set(list_screen(list("books", section(&["a", "b"]), Search::Off, None)));
    assert_eq!(view.selected_row(), Some("a"));
    // Another list with rows of the same ids starts on its own cursor, not on the old row.
    key(&mut view, KeyCode::Down);
    assert_eq!(view.selected_row(), Some("b"));
    view.set(list_screen(list("chapters", section(&["a", "b", "c"]), Search::Off, None)));
    assert_eq!(view.selected_row(), Some("a"));

    // A page's list keeps its cursor the same way.
    let page = |ids: &[&str]| Screen {
        header: None,
        body: Body::Page(Page { title: "The Way of Kites".into(), byline: Some("Brandon Marlow".into()), info: vec!["45 h".into()], status: None, list: list("chapters", section(ids), Search::Off, None) }),
        actions: Vec::new(),
        back: None,
    };
    view.set(page(&["c1", "c2", "c3"]));
    key(&mut view, KeyCode::End);
    assert_eq!(view.selected_row(), Some("c3"));
    view.set(page(&["c0", "c1", "c2", "c3"]));
    assert_eq!(view.selected_row(), Some("c3"));
    assert_eq!(key(&mut view, KeyCode::Enter), KeyOutcome::Send(Event::Row { list: "chapters".into(), row: "c3".into() }));
}

fn sign_in(busy: bool, message: Option<&str>) -> Screen {
    let field = |id: &str, label: &str, secret: bool| Field { id: id.into(), label: label.into(), value: String::new(), secret };
    Screen {
        header: None,
        body: Body::Form(Form {
            id: "signin".into(),
            title: "Sign in to Audiobookshelf".into(),
            fields: vec![field("server", "Server", false), field("username", "Username", false), field("password", "Password", true)],
            submit: "Sign in".into(),
            message: message.map(str::to_owned),
            busy,
        }),
        actions: Vec::new(),
        back: None,
    }
}

#[test]
fn a_form_types_hides_secrets_and_sends_its_values() {
    let mut view = BlockView::new();
    view.set(sign_in(false, None));
    typed(&mut view, "https://abs.example.com");
    assert_eq!(key(&mut view, KeyCode::Tab), KeyOutcome::Handled);
    typed(&mut view, "me");
    // AltGr (Ctrl and Alt together) types its character.
    assert_eq!(view.key(KeyEvent::new(KeyCode::Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT)), KeyOutcome::Handled);
    typed(&mut view, "home");
    assert_eq!(key(&mut view, KeyCode::Tab), KeyOutcome::Handled);
    typed(&mut view, "s3cret-pasx");
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Handled);
    typed(&mut view, "s");
    // Shift+Tab goes back a field; q and 0 are text there.
    assert_eq!(key(&mut view, KeyCode::BackTab), KeyOutcome::Handled);
    typed(&mut view, "q0");
    key(&mut view, KeyCode::Backspace);
    key(&mut view, KeyCode::Backspace);
    // Ctrl or Alt alone are the player's.
    assert_eq!(view.key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::ALT)), KeyOutcome::Ignored);

    let screen = text(&drawn(&view, 70, 12, None));
    assert!(screen.contains("Sign in to Audiobookshelf"), "{screen}");
    assert!(screen.contains("https://abs.example.com") && screen.contains("me@home"), "{screen}");
    assert!(screen.contains(&"•".repeat("s3cret-pass".len())), "{screen}");
    assert!(!screen.contains("s3cret") && !screen.contains("pass"), "the secret shows: {screen}");
    assert!(screen.contains("Enter Sign in"), "{screen}");
    // Even in a field too narrow for it, only dots show.
    let narrow = text(&drawn(&view, 24, 7, None));
    assert!(!narrow.contains("s3cret") && !narrow.contains("pass"), "{narrow}");

    let values: BTreeMap<String, String> =
        [("server", "https://abs.example.com"), ("username", "me@home"), ("password", "s3cret-pass")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    assert_eq!(key(&mut view, KeyCode::Enter), KeyOutcome::Send(Event::Form { form: "signin".into(), values }));
    // Once sent, the secret is not kept on screen.
    assert!(!text(&drawn(&view, 70, 12, None)).contains('•'));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Ignored, "Esc is the player's");

    // The plugin's answer: busy, then a message. What was typed stays; a busy form sends nothing.
    view.set(sign_in(true, None));
    assert_eq!(key(&mut view, KeyCode::Enter), KeyOutcome::Handled);
    view.set(sign_in(false, Some("Wrong password.")));
    let screen = text(&drawn(&view, 70, 12, None));
    assert!(screen.contains("Wrong password.") && screen.contains("me@home"), "{screen}");
}

/// A settings form whose secret the plugin filled in, busy or not.
fn saved_settings(busy: bool) -> Screen {
    let fields = vec![
        Field { id: "server".into(), label: "Server".into(), value: "https://abs.example.com".into(), secret: false },
        Field { id: "token".into(), label: "Token".into(), value: "pre-filled".into(), secret: true },
    ];
    Screen { body: Body::Form(Form { id: "settings".into(), title: "Settings".into(), fields, submit: "Save".into(), message: None, busy }), ..Screen::default() }
}

#[test]
fn a_secret_the_plugin_filled_in_is_sent_again_when_its_form_comes_back() {
    let sent = |token: &str| {
        let values = [("server", "https://abs.example.com"), ("token", token)].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        KeyOutcome::Send(Event::Form { form: "settings".into(), values })
    };
    let mut view = BlockView::new();
    view.set(saved_settings(false));
    assert_eq!(key(&mut view, KeyCode::Enter), sent("pre-filled"));
    assert!(!text(&drawn(&view, 70, 12, None)).contains('•'), "once sent, the secret is not on screen");

    // The plugin publishes the same form again: its secret is back, as dots, and sent again.
    view.set(saved_settings(false));
    let screen = text(&drawn(&view, 70, 12, None));
    assert!(screen.contains(&"•".repeat("pre-filled".len())) && !screen.contains("pre-filled"), "{screen}");
    assert_eq!(key(&mut view, KeyCode::Enter), sent("pre-filled"), "the plugin gets its value, not an empty one");

    // Busy, then done, as a plugin answers a submit.
    view.set(saved_settings(true));
    view.set(saved_settings(false));
    assert_eq!(key(&mut view, KeyCode::Enter), sent("pre-filled"));

    // A new secret typed before the form comes back stays.
    key(&mut view, KeyCode::Tab);
    typed(&mut view, "typed-anew");
    view.set(saved_settings(false));
    assert_eq!(key(&mut view, KeyCode::Enter), sent("typed-anew"));
}

#[test]
fn actions_send_their_key_and_row_and_appear_in_the_hints() {
    let mut view = BlockView::new();
    let mut screen = list_screen(list("books", vec![Section { title: None, rows: rows(&["b1", "b2"]) }], Search::Local, None));
    screen.actions = vec![
        Action { key: 'D', label: "download".into(), on_row: true },
        Action { key: 'r', label: "refresh".into(), on_row: false },
        Action { key: 'X', label: "sign out".into(), on_row: false },
    ];
    view.set(screen);
    key(&mut view, KeyCode::Down);
    assert_eq!(key(&mut view, KeyCode::Char('D')), KeyOutcome::Send(Event::Action { key: 'D', row: Some("b2".into()) }));
    assert_eq!(key(&mut view, KeyCode::Char('r')), KeyOutcome::Send(Event::Action { key: 'r', row: None }));
    // A held key sends its action once.
    assert_eq!(view.key(KeyEvent::new_with_kind(KeyCode::Char('D'), KeyModifiers::NONE, KeyEventKind::Repeat)), KeyOutcome::Handled);
    assert_eq!(key(&mut view, KeyCode::Char('z')), KeyOutcome::Ignored);
    assert_eq!(key(&mut view, KeyCode::Enter), KeyOutcome::Send(Event::Row { list: "books".into(), row: "b2".into() }));

    let buf = drawn(&view, 120, 10, None);
    let hints = line(&buf, 9);
    assert!(hints.contains("D download   r refresh   X sign out   / search   0 Apple Music"), "{hints}");
    assert!(line(&buf, 0).contains("me · audiobooks.example.com"), "{}", line(&buf, 0));
    assert!(line(&buf, 1).starts_with("──"), "{}", line(&buf, 1));
}

#[test]
fn a_question_takes_the_next_key() {
    let mut view = BlockView::new();
    view.set(list_screen(list("books", vec![Section { title: None, rows: rows(&["b1"]) }], Search::Local, None)));
    view.ask("remove".into(), "Remove this book's download?".into());
    let hints = line(&drawn(&view, 100, 8, None), 7);
    assert!(hints.contains("Remove this book's download?") && hints.contains("y "), "{hints}");
    // Any key but y says no, even the player's q.
    assert_eq!(key(&mut view, KeyCode::Char('q')), KeyOutcome::Send(Event::Answer { id: "remove".into(), yes: false }));
    assert!(line(&drawn(&view, 100, 8, None), 7).contains("0 Apple Music"), "the question is gone");

    view.ask("remove".into(), "Remove this book's download?".into());
    // A key held down from before says nothing.
    assert_eq!(view.key(KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat)), KeyOutcome::Handled);
    assert_eq!(key(&mut view, KeyCode::Char('y')), KeyOutcome::Send(Event::Answer { id: "remove".into(), yes: true }));

    // A notice shows in place of the hints until the next key.
    view.notice("Downloaded.".into());
    assert!(line(&drawn(&view, 100, 8, None), 7).contains("Downloaded."));
    assert_eq!(key(&mut view, KeyCode::Down), KeyOutcome::Handled);
    assert!(!line(&drawn(&view, 100, 8, None), 7).contains("Downloaded."));
}

#[test]
fn every_body_draws_in_the_smallest_area() {
    let sections = vec![
        Section { title: Some("Continue Listening".into()), rows: vec![Row { detail: Some("3 h 20 min left".into()), mark: Some("▶".into()), ..row("b1", "The Way of Kites") }] },
        Section { title: Some("All Books".into()), rows: vec![Row { dim: true, mark: Some("↓".into()), ..row("b2", "Mistfall") }, row("b3", "Evenfall")] },
    ];
    let books = list("books", sections, Search::Local, None);
    let page = Page { title: "The Way of Kites".into(), byline: Some("Brandon Marlow".into()), info: vec!["45 h 37 min".into(), "Read by Michael Carver".into()], status: Some("Chapter 3 of 80".into()), list: books.clone() };
    let lines = vec![Line { spans: vec![Span { text: "Signed in as ".into(), tone: Tone::Muted }, Span { text: "me".into(), tone: Tone::Bold }] }; 12];
    let bodies = [Body::List(books), Body::Page(page), sign_in(false, Some("Wrong password.")).body, Body::Text(lines)];
    let now = NowLine { title: "Chapter 3".into(), detail: "The Way of Kites".into(), playing: true, position: 61.0, length: 1800.0, chapters: true };
    let (w, h) = crate::inproc::MIN_AREA;
    for body in bodies {
        for now in [None, Some(&now)] {
            for extra in 0..4 {
                let mut view = BlockView::new();
                view.set(Screen { header: Some("A header much longer than the area".into()), body: body.clone(), actions: vec![Action { key: 'D', label: "download".into(), on_row: true }], back: Some("library".into()) });
                match extra {
                    1 => view.notice("A notice longer than the area is wide".into()),
                    2 => view.ask("q".into(), "A question longer than the area is wide?".into()),
                    3 => {
                        key(&mut view, KeyCode::Char('/'));
                        key(&mut view, KeyCode::Char('m'));
                    }
                    _ => {}
                }
                // Under the player's top row, as in a plugin's mode.
                let mut buf = Buffer::empty(Rect::new(0, 0, w, h + 1));
                draw(&mut buf, Rect::new(0, 1, w, h), &view, now);
                let what = format!("{body:?} {now:?} {extra}");
                assert_eq!(line(&buf, 0).trim(), "", "drawn above its area: {what}");
                assert!(line(&buf, 1).contains("A header"), "{what}\n{}", text(&buf));
                assert!(line(&buf, 2).starts_with("─"), "{what}\n{}", text(&buf));
                assert!(!line(&buf, h).trim().is_empty(), "no hints: {what}\n{}", text(&buf));
                if now.is_some() {
                    assert!(text(&buf).contains("Chapter 3"), "no now-playing line: {what}\n{}", text(&buf));
                }
            }
        }
    }
}

#[test]
fn five_thousand_rows_scroll_and_search_within_a_frame() {
    let row_n = |i: usize| Row { detail: Some(format!("{} h", i % 40)), mark: (i % 7 == 0).then(|| "↓".to_string()), ..row(&format!("b{i}"), &format!("Book {i:04} · Author {}", i % 97)) };
    let sections = vec![
        Section { title: Some("Continue Listening".into()), rows: (0..1_000).map(row_n).collect() },
        Section { title: Some("All Books".into()), rows: (1_000..5_000).map(row_n).collect() },
    ];
    let mut view = BlockView::new();
    view.set(list_screen(list("books", sections, Search::Local, None)));
    let area = Rect::new(0, 0, 200, 60);
    let mut buf = Buffer::empty(area);
    let now = NowLine { title: "Book 0001".into(), detail: "Author 1".into(), playing: true, position: 10.0, length: 100.0, chapters: true };
    let _budget = crate::budget_lock();
    let mut frame = |view: &mut BlockView, code: KeyCode| {
        let started = Instant::now();
        let outcome = view.key(press(code));
        buf.reset();
        draw(&mut buf, area, view, Some(&now));
        assert_eq!(outcome, KeyOutcome::Handled, "{code:?}");
        started.elapsed()
    };

    let mut worst = Duration::ZERO;
    for i in 0..1_000 {
        worst = worst.max(frame(&mut view, if i < 700 { KeyCode::Down } else { KeyCode::Up }));
    }
    assert_eq!(view.selected_row(), Some("b400"));
    println!("worst of 1,000 Down and Up keys with a frame over 5,000 rows: {:.3} ms", worst.as_secs_f64() * 1000.0);
    assert!(worst < Duration::from_millis(16), "{worst:?}");

    // Every word of the query is looked for anywhere in the row's folded text.
    let matching = (0..5_000).filter(|&i| ["author", "1"].iter().all(|w| prestissimo_library::fold(&row_n(i).text).contains(w))).count();
    assert!(matching > 1_000 && matching < 5_000, "{matching}");
    let mut worst = frame(&mut view, KeyCode::Char('/'));
    let mut keys = 0;
    while keys < 200 {
        for c in "author 1".chars() {
            worst = worst.max(frame(&mut view, KeyCode::Char(c)));
            keys += 1;
        }
        assert_eq!(shown(&view).len(), matching);
        for _ in 0.."author 1".len() {
            worst = worst.max(frame(&mut view, KeyCode::Backspace));
            keys += 1;
        }
        assert_eq!(shown(&view).len(), 5_000);
    }
    println!("worst of {keys} search keystrokes with a frame over 5,000 rows: {:.3} ms", worst.as_secs_f64() * 1000.0);
    assert!(worst < Duration::from_millis(16), "{worst:?}");
}

#[test]
fn a_screen_that_says_where_back_leads_goes_back_on_esc_and_backspace() {
    let back = |mut screen: Screen, to: &str| {
        screen.back = Some(to.into());
        screen
    };
    let held = |code: KeyCode| KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Repeat);

    // A form: Esc goes back, and Backspace stays typing.
    let mut view = BlockView::new();
    view.set(back(sign_in(false, None), "servers"));
    typed(&mut view, "ab");
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Handled);
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Back));
    assert_eq!(view.key(held(KeyCode::Esc)), KeyOutcome::Handled, "a held Esc goes back once");
    let hints = line(&drawn(&view, 100, 12, None), 11);
    assert!(hints.contains("Enter Sign in   Esc servers   Alt+0 Apple Music"), "{hints}");
    // A busy form goes back too: the plugin decides what that stops.
    view.set(back(sign_in(true, None), "servers"));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Back));

    // A book's page: Esc and Backspace go back to the library.
    let chapters = list("chapters", vec![Section { title: None, rows: rows(&["c1", "c2"]) }], Search::Off, None);
    let page = Screen { header: None, body: Body::Page(Page { title: "Dusk".into(), byline: None, info: Vec::new(), status: None, list: chapters }), actions: Vec::new(), back: None };
    view.set(back(page, "library"));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Back));
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Send(Event::Back));
    assert_eq!(view.key(held(KeyCode::Backspace)), KeyOutcome::Handled);
    let hints = line(&drawn(&view, 100, 12, None), 11);
    assert!(hints.contains("Esc library   0 Apple Music"), "{hints}");

    // A list that searches: in the box, Esc closes it and Backspace deletes; then both go back.
    view.set(back(list_screen(list("books", vec![Section { title: None, rows: rows(&["b1", "b2"]) }], Search::Local, None)), "servers"));
    assert_eq!(key(&mut view, KeyCode::Char('/')), KeyOutcome::Handled);
    typed(&mut view, "b");
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Handled);
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Handled, "Backspace in an empty box stays in it");
    assert_eq!(view.query(), Some(""));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Handled);
    assert_eq!(view.query(), None);
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Back));
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Send(Event::Back));
    let hints = line(&drawn(&view, 100, 12, None), 11);
    assert!(hints.contains("/ search   Esc servers   0 Apple Music"), "{hints}");

    // Text goes back the same way.
    view.set(Screen { header: None, body: Body::Text(vec![Line::default(); 3]), actions: Vec::new(), back: Some("library".into()) });
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Send(Event::Back));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Back));

    // A question still takes the next key first, Esc included.
    view.ask("remove".into(), "Remove it?".into());
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Answer { id: "remove".into(), yes: false }));

    // Without a place to go back to, both are the player's, and the hints name none.
    view.set(Screen { header: None, body: Body::Text(vec![Line::default(); 3]), actions: Vec::new(), back: None });
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Ignored);
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Ignored);
    assert!(!line(&drawn(&view, 100, 12, None), 11).contains("Esc"));
}

#[test]
fn the_hints_name_the_mode_that_0_moves_to() {
    let mut view = BlockView::new();
    view.set(list_screen(list("books", vec![Section { title: None, rows: rows(&["b1"]) }], Search::Local, None)));
    let hints = |view: &BlockView| line(&drawn(view, 120, 10, None), 9);
    assert!(hints(&view).contains("/ search   0 Apple Music"), "{}", hints(&view));

    view.set_next_mode("Stand-in b");
    assert!(hints(&view).contains("/ search   0 Stand-in b"), "{}", hints(&view));
    assert!(!hints(&view).contains("Apple Music"), "{}", hints(&view));
    // In the search box and in a form, typing takes 0, so it is Alt+0 there.
    key(&mut view, KeyCode::Char('/'));
    assert!(hints(&view).contains("Esc clear   Alt+0 Stand-in b"), "{}", hints(&view));
    view.set(sign_in(false, None));
    assert!(hints(&view).contains("Enter Sign in   Alt+0 Stand-in b"), "{}", hints(&view));
}

/// While the player service plays for the plugin (there is a now line), the hints name the
/// player's keys in its mode: Space, the skips, the chapters when the book has them, the speed
/// and the volume, but none the screen has an action on. Where keys are typed (a form, the
/// search box), none is named.
#[test]
fn the_hints_name_the_player_keys_while_the_service_plays_for_the_plugin() {
    let mut view = BlockView::new();
    let mut screen = list_screen(list("books", vec![Section { title: None, rows: rows(&["b1"]) }], Search::Local, None));
    screen.actions = vec![Action { key: 'P', label: "play".into(), on_row: true }];
    view.set(screen);
    let hints = |view: &BlockView, now: Option<&NowLine>| line(&drawn(view, 160, 12, now), 11);
    let quiet = hints(&view, None);
    assert!(quiet.contains("P play   / search   0 Apple Music"), "{quiet}");
    assert!(!quiet.contains("Space") && !quiet.contains("speed"), "nothing plays: {quiet}");

    let mut now = NowLine { title: "Chapter 3".into(), detail: "Dusk".into(), playing: true, position: 61.0, length: 1800.0, chapters: true };
    let playing = hints(&view, Some(&now));
    assert!(playing.contains("P play   Space pause   ←/→ skip   n/p chapter   [ ] speed   +/- volume   / search   0 Apple Music"), "{playing}");
    now.playing = false;
    now.chapters = false;
    let paused = hints(&view, Some(&now));
    assert!(paused.contains("P play   Space play   ←/→ skip   [ ] speed   +/- volume   / search"), "{paused}");
    assert!(!paused.contains("chapter"), "no chapters, no chapter keys: {paused}");

    // A player key with an action on it stays the plugin's, so the hints never name it for the
    // player: `p` plays here, and `n/p chapter` goes; Space, `]` and `-` likewise.
    now.chapters = true;
    let with_actions = |keys: &[char]| {
        let mut screen = view.screen.clone();
        screen.actions = keys.iter().map(|&key| Action { key, label: format!("act{key}"), on_row: false }).collect();
        let mut v = BlockView::new();
        v.set(screen);
        hints(&v, Some(&now))
    };
    let p = with_actions(&['p']);
    assert!(p.contains("p actp   Space play   ←/→ skip   [ ] speed   +/- volume   / search"), "{p}");
    assert!(!p.contains("chapter"), "{p}");
    let n = with_actions(&['n']);
    assert!(!n.contains("chapter"), "{n}");
    let all = with_actions(&[' ', ']', '-']);
    assert!(all.contains("- act-   ←/→ skip   n/p chapter   / search"), "{all}");
    assert!(!all.contains("Space") && !all.contains("speed") && !all.contains("volume"), "{all}");

    // Typing takes the keys in the search box and in a form.
    key(&mut view, KeyCode::Char('/'));
    assert!(!hints(&view, Some(&now)).contains("Space"), "{}", hints(&view, Some(&now)));
    view.set(sign_in(false, None));
    assert!(!hints(&view, Some(&now)).contains("Space"), "{}", hints(&view, Some(&now)));
}
