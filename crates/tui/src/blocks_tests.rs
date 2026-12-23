//! Building blocks: a list's keys and its local search, the cursor across screens, forms and
//! their secrets, actions, questions and notices, the smallest area, and 5,000 rows within a
//! frame.

use super::*;
use crate::app::blocks_ui::{draw, hints as screen_hints};
use prestissimo_plugin::{Action, Align, Body, Card, Column, Event, Field, Form, Line, List, Page, Row, Screen, Search, Section, Shelf, Shelves, Span, Tab, Tone, Width};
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
    List { id: id.into(), sections, search, cursor: cursor.map(str::to_owned), columns: Vec::new(), empty: Vec::new(), mark_width: None, none_found: None }
}

fn list_screen(list: List) -> Screen {
    Screen { header: Some("me · audiobooks.example.com".into()), body: Body::List(list), actions: Vec::new(), back: None, tabs: Vec::new(), loading: false }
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

fn drawn(view: &BlockView, w: u16, h: u16) -> Buffer {
    let area = Rect::new(0, 0, w, h);
    let mut buf = Buffer::empty(area);
    draw(&mut buf, area, view);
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
    let screen = text(&drawn(&view, 60, 12));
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
    assert!(text(&drawn(&view, 60, 12)).contains("Nothing found"));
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
        body: Body::Page(Page { title: "The Way of Kites".into(), byline: Some("Brandon Marlow".into()), info: vec!["45 h".into()], status: None, list: list("chapters", section(ids), Search::Off, None), ..Page::default() }),
        actions: Vec::new(),
        back: None,
        tabs: Vec::new(),
        loading: false,
    };
    view.set(page(&["c1", "c2", "c3"]));
    key(&mut view, KeyCode::End);
    assert_eq!(view.selected_row(), Some("c3"));
    view.set(page(&["c0", "c1", "c2", "c3"]));
    assert_eq!(view.selected_row(), Some("c3"));
    assert_eq!(key(&mut view, KeyCode::Enter), KeyOutcome::Send(Event::Row { list: "chapters".into(), row: "c3".into() }));
}

fn sign_in(busy: bool, message: Option<&str>) -> Screen {
    let field = |id: &str, label: &str, secret: bool| Field { id: id.into(), label: label.into(), value: String::new(), secret, hint: None };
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
        tabs: Vec::new(),
        loading: false,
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

    let screen = text(&drawn(&view, 70, 12));
    assert!(screen.contains("Sign in to Audiobookshelf"), "{screen}");
    assert!(screen.contains("https://abs.example.com") && screen.contains("me@home"), "{screen}");
    assert!(screen.contains(&"•".repeat("s3cret-pass".len())), "{screen}");
    assert!(!screen.contains("s3cret") && !screen.contains("pass"), "the secret shows: {screen}");
    assert!(screen_hints(&view).contains("enter sign in"), "{}", screen_hints(&view));
    // Even in a field too narrow for it, only dots show.
    let narrow = text(&drawn(&view, 24, 7));
    assert!(!narrow.contains("s3cret") && !narrow.contains("pass"), "{narrow}");

    let values: BTreeMap<String, String> =
        [("server", "https://abs.example.com"), ("username", "me@home"), ("password", "s3cret-pass")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    assert_eq!(key(&mut view, KeyCode::Enter), KeyOutcome::Send(Event::Form { form: "signin".into(), values }));
    // Once sent, the secret is not kept on screen.
    assert!(!text(&drawn(&view, 70, 12)).contains('•'));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Ignored, "Esc is the player's");

    // The plugin's answer: busy, then a message. What was typed stays; a busy form sends nothing.
    view.set(sign_in(true, None));
    assert_eq!(key(&mut view, KeyCode::Enter), KeyOutcome::Handled);
    view.set(sign_in(false, Some("Wrong password.")));
    let screen = text(&drawn(&view, 70, 12));
    assert!(screen.contains("Wrong password.") && screen.contains("me@home"), "{screen}");
}

/// A settings form whose secret the plugin filled in, busy or not.
fn saved_settings(busy: bool) -> Screen {
    let fields = vec![
        Field { id: "server".into(), label: "Server".into(), value: "https://abs.example.com".into(), secret: false, hint: None },
        Field { id: "token".into(), label: "Token".into(), value: "pre-filled".into(), secret: true, hint: None },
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
    assert!(!text(&drawn(&view, 70, 12)).contains('•'), "once sent, the secret is not on screen");

    // The plugin publishes the same form again: its secret is back, as dots, and sent again.
    view.set(saved_settings(false));
    let screen = text(&drawn(&view, 70, 12));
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

    let buf = drawn(&view, 120, 10);
    let hints = screen_hints(&view);
    assert!(hints.contains("D download  r refresh  X sign out  / search  0 Apple Music"), "{hints}");
    assert!(line(&buf, 0).contains("me · audiobooks.example.com"), "{}", line(&buf, 0));
    assert!(line(&buf, 1).starts_with("──"), "{}", line(&buf, 1));
}

#[test]
fn a_question_takes_the_next_key() {
    let mut view = BlockView::new();
    view.set(list_screen(list("books", vec![Section { title: None, rows: rows(&["b1"]) }], Search::Local, None)));
    view.ask("remove".into(), "Remove this book's download?".into());
    // The question is the status line's, and the screen's own hints give way to it.
    assert_eq!(view.question(), Some("Remove this book's download?"));
    assert_eq!(screen_hints(&view), "");
    // Any key but y says no, even the player's q.
    assert_eq!(key(&mut view, KeyCode::Char('q')), KeyOutcome::Send(Event::Answer { id: "remove".into(), yes: false }));
    assert!(screen_hints(&view).contains("0 Apple Music"), "the question is gone");

    view.ask("remove".into(), "Remove this book's download?".into());
    // A key held down from before says nothing.
    assert_eq!(view.key(KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat)), KeyOutcome::Handled);
    assert_eq!(key(&mut view, KeyCode::Char('y')), KeyOutcome::Send(Event::Answer { id: "remove".into(), yes: true }));
}

#[test]
fn every_body_draws_in_the_smallest_area() {
    let sections = vec![
        Section { title: Some("Continue Listening".into()), rows: vec![Row { detail: Some("3 h 20 min left".into()), mark: Some("▶".into()), ..row("b1", "The Way of Kites") }] },
        Section { title: Some("All Books".into()), rows: vec![Row { dim: true, mark: Some("↓".into()), ..row("b2", "Mistfall") }, row("b3", "Evenfall")] },
    ];
    let books = list("books", sections, Search::Local, None);
    let page = Page { title: "The Way of Kites".into(), byline: Some("Brandon Marlow".into()), info: vec!["45 h 37 min".into(), "Read by Michael Carver".into()], status: Some("Chapter 3 of 80".into()), list: books.clone(), ..Page::default() };
    let lines = vec![Line { spans: vec![Span { text: "Signed in as ".into(), tone: Tone::Muted }, Span { text: "me".into(), tone: Tone::Bold }] }; 12];
    let bodies = [Body::List(books), Body::Page(page), sign_in(false, Some("Wrong password.")).body, Body::Text(lines)];
    let (w, h) = crate::inproc::MIN_AREA;
    for body in bodies {
        {
            for extra in 0..3 {
                let mut view = BlockView::new();
                view.set(Screen { header: Some("A header much longer than the area".into()), body: body.clone(), actions: vec![Action { key: 'D', label: "download".into(), on_row: true }], back: Some("library".into()), tabs: Vec::new(), loading: false });
                match extra {
                    1 => view.ask("q".into(), "A question longer than the area is wide?".into()),
                    2 => {
                        key(&mut view, KeyCode::Char('/'));
                        key(&mut view, KeyCode::Char('m'));
                    }
                    _ => {}
                }
                // Under the player's top row, as in a plugin's mode.
                let mut buf = Buffer::empty(Rect::new(0, 0, w, h + 1));
                draw(&mut buf, Rect::new(0, 1, w, h), &view);
                let what = format!("{body:?} {extra}");
                assert_eq!(line(&buf, 0).trim(), "", "drawn above its area: {what}");
                assert!(line(&buf, 1).contains("A header"), "{what}\n{}", text(&buf));
                assert!(line(&buf, 2).starts_with("─"), "{what}\n{}", text(&buf));
                assert!(!text(&buf).lines().skip(3).all(|l| l.trim().is_empty()), "no body: {what}\n{}", text(&buf));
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
    let _budget = crate::budget_lock();
    let mut frame = |view: &mut BlockView, code: KeyCode| {
        let started = Instant::now();
        let outcome = view.key(press(code));
        buf.reset();
        draw(&mut buf, area, view);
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
    let hints = screen_hints(&view);
    assert!(hints.contains("enter sign in  esc back"), "{hints}");
    // A busy form goes back too: the plugin decides what that stops.
    view.set(back(sign_in(true, None), "servers"));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Back));

    // A book's page: Esc and Backspace go back to the library.
    let chapters = list("chapters", vec![Section { title: None, rows: rows(&["c1", "c2"]) }], Search::Off, None);
    let page = Screen { header: None, body: Body::Page(Page { title: "Dusk".into(), byline: None, info: Vec::new(), status: None, list: chapters, ..Page::default() }), actions: Vec::new(), back: None, tabs: Vec::new(), loading: false };
    view.set(back(page, "library"));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Back));
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Send(Event::Back));
    assert_eq!(view.key(held(KeyCode::Backspace)), KeyOutcome::Handled);
    let hints = screen_hints(&view);
    assert!(hints.contains("esc back  0 Apple Music"), "{hints}");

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
    let hints = screen_hints(&view);
    assert!(hints.contains("/ search  esc back  0 Apple Music"), "{hints}");

    // Text goes back the same way.
    view.set(Screen { header: None, body: Body::Text(vec![Line::default(); 3]), actions: Vec::new(), back: Some("library".into()), tabs: Vec::new(), loading: false });
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Send(Event::Back));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Back));

    // A question still takes the next key first, Esc included.
    view.ask("remove".into(), "Remove it?".into());
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Answer { id: "remove".into(), yes: false }));

    // Without a place to go back to, both are the player's, and the hints name none.
    view.set(Screen { header: None, body: Body::Text(vec![Line::default(); 3]), actions: Vec::new(), back: None, tabs: Vec::new(), loading: false });
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Ignored);
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Ignored);
    assert!(!screen_hints(&view).contains("Esc"));
}

#[test]
fn the_hints_name_the_mode_that_0_moves_to() {
    let mut view = BlockView::new();
    view.set(list_screen(list("books", vec![Section { title: None, rows: rows(&["b1"]) }], Search::Local, None)));
    let hints = screen_hints;
    assert!(hints(&view).contains("/ search  0 Apple Music"), "{}", hints(&view));

    view.set_next_mode("Stand-in b");
    assert!(hints(&view).contains("/ search  0 Stand-in b"), "{}", hints(&view));
    assert!(!hints(&view).contains("Apple Music"), "{}", hints(&view));
    // In the search box and in a form, typing takes 0: the status line adds Alt+0 itself
    // (`source::typing_hints`), so the view's own hints do not say it.
    key(&mut view, KeyCode::Char('/'));
    assert!(hints(&view).contains("esc clear") && !hints(&view).contains("0 Stand-in b"), "{}", hints(&view));
    view.set(sign_in(false, None));
    assert!(hints(&view).contains("enter sign in") && !hints(&view).contains("0 Stand-in b"), "{}", hints(&view));
}

// ---- tabs, shelves and tables ----

fn tabs(selected: usize) -> Vec<Tab> {
    ["Home", "Library", "Series"].iter().enumerate().map(|(i, label)| Tab { key: char::from(b'1' + i as u8), label: (*label).into(), selected: i == selected }).collect()
}

fn card(id: &str, title: &str) -> Card {
    Card { id: id.into(), title: title.into(), subtitle: format!("by {title}"), ..Card::default() }
}

fn shelf(id: &str, cards: Vec<Card>) -> Shelf {
    Shelf { id: id.into(), title: format!("Shelf {id}"), cards }
}

fn shelves_screen(shelves: Vec<Shelf>) -> Screen {
    Screen {
        header: Some("me".into()),
        body: Body::Shelves(Shelves { id: "home".into(), shelves }),
        actions: vec![Action { key: 'P', label: "play".into(), on_row: true }],
        tabs: tabs(0),
        ..Screen::default()
    }
}

fn sample_shelves() -> Screen {
    shelves_screen(vec![
        shelf("a", vec![card("a1", "One"), card("a2", "Two"), card("a3", "Three")]),
        shelf("empty", Vec::new()),
        shelf("b", vec![card("b1", "Four"), card("b2", "Five")]),
        shelf("c", vec![card("c1", "Six")]),
    ])
}

#[test]
fn a_tabs_key_sends_an_action_with_no_row_except_in_a_form_or_a_search() {
    let mut view = BlockView::new();
    view.set(Screen { tabs: tabs(0), ..list_screen(list("books", section(&["a", "b"]), Search::Local, None)) });
    assert_eq!(key(&mut view, KeyCode::Char('2')), KeyOutcome::Send(Event::Action { key: '2', row: None }));
    assert_eq!(key(&mut view, KeyCode::Char('1')), KeyOutcome::Send(Event::Action { key: '1', row: None }), "the selected tab's key too: it goes back to the tab's first page");
    assert_eq!(key(&mut view, KeyCode::Char('9')), KeyOutcome::Ignored, "a key that is no tab's is the player's");
    // A held key sends nothing again.
    assert_eq!(view.key(KeyEvent::new_with_kind(KeyCode::Char('3'), KeyModifiers::NONE, KeyEventKind::Repeat)), KeyOutcome::Handled);
    // While a search box is open the digits are typed.
    key(&mut view, KeyCode::Char('/'));
    assert_eq!(key(&mut view, KeyCode::Char('2')), KeyOutcome::Handled);
    assert_eq!(view.query(), Some("2"));
    // The tabs are drawn on the first row, the header under them, the selected tab lit.
    let mut view = BlockView::new();
    view.set(Screen { tabs: tabs(1), ..list_screen(list("books", section(&["a"]), Search::Off, None)) });
    let buf = drawn(&view, 80, 12);
    assert!(line(&buf, 0).contains("1 Home") && line(&buf, 0).contains("2 Library") && line(&buf, 0).contains("3 Series"), "{}", line(&buf, 0));
    assert!(line(&buf, 1).contains("me · audiobooks"), "{}", line(&buf, 1));
    let at = line(&buf, 0).find("2 Library").unwrap();
    assert!(buf[(at as u16, 0)].modifier.contains(ratatui::style::Modifier::UNDERLINED), "the selected tab is underlined");
    let home = line(&buf, 0).find("1 Home").unwrap();
    assert!(!buf[(home as u16, 0)].modifier.contains(ratatui::style::Modifier::UNDERLINED));
    // A form's fields take digits.
    let mut view = BlockView::new();
    view.set(Screen { tabs: tabs(0), ..sign_in(false, None) });
    assert_eq!(key(&mut view, KeyCode::Char('2')), KeyOutcome::Handled);
}

fn section(ids: &[&str]) -> Vec<Section> {
    vec![Section { title: None, rows: rows(ids) }]
}

#[test]
fn shelves_move_as_apple_musics_pages_do_and_enter_sends_the_card() {
    let mut view = BlockView::new();
    view.set(sample_shelves());
    assert_eq!(view.selected_row(), Some("a1"));
    assert_eq!(key(&mut view, KeyCode::Right), KeyOutcome::Handled);
    assert_eq!(key(&mut view, KeyCode::Right), KeyOutcome::Handled);
    key(&mut view, KeyCode::Right);
    assert_eq!(view.selected_row(), Some("a3"), "Right stops at the last card");
    key(&mut view, KeyCode::Left);
    assert_eq!(view.selected_row(), Some("a2"));
    assert_eq!(key(&mut view, KeyCode::Enter), KeyOutcome::Send(Event::Card { shelves: "home".into(), shelf: "a".into(), card: "a2".into() }));
    // Down skips the empty shelf; each shelf keeps its own card.
    key(&mut view, KeyCode::Down);
    assert_eq!(view.selected_row(), Some("b1"));
    key(&mut view, KeyCode::Right);
    key(&mut view, KeyCode::Down);
    assert_eq!(view.selected_row(), Some("c1"));
    key(&mut view, KeyCode::Down);
    assert_eq!(view.selected_row(), Some("c1"), "Down stops at the last shelf");
    key(&mut view, KeyCode::Up);
    assert_eq!(view.selected_row(), Some("b2"), "the shelf's own card");
    key(&mut view, KeyCode::Home);
    assert_eq!(view.selected_row(), Some("a2"));
    key(&mut view, KeyCode::End);
    assert_eq!(view.selected_row(), Some("c1"));
    // An action on a row is the card under the cursor.
    assert_eq!(key(&mut view, KeyCode::Char('P')), KeyOutcome::Send(Event::Action { key: 'P', row: Some("c1".into()) }));
    // The tabs work here too.
    assert_eq!(key(&mut view, KeyCode::Char('2')), KeyOutcome::Send(Event::Action { key: '2', row: None }));
    assert_eq!(key(&mut view, KeyCode::Char('x')), KeyOutcome::Ignored);
    // A new screen with the same shelves keeps the cursor on its shelf and card.
    key(&mut view, KeyCode::Up);
    key(&mut view, KeyCode::Left);
    assert_eq!(view.selected_row(), Some("b1"));
    view.set(sample_shelves());
    assert_eq!(view.selected_row(), Some("b1"));
    // A card that went leaves the shelf's first one.
    let mut next = sample_shelves();
    if let Body::Shelves(s) = &mut next.body {
        s.shelves[2].cards.remove(0);
    }
    view.set(next);
    assert_eq!(view.selected_row(), Some("b2"), "the shelf is the same, the card went: the first of what is left");
    // Shelves of another id start afresh.
    let mut other = sample_shelves();
    if let Body::Shelves(s) = &mut other.body {
        s.id = "series".into();
    }
    view.set(other);
    assert_eq!(view.selected_row(), Some("a1"));
}

#[test]
fn shelves_draw_as_apple_musics_do_with_a_progress_line_and_scroll_marks() {
    let mut cards: Vec<Card> = (0..9).map(|i| card(&format!("c{i}"), &format!("Book {i}"))).collect();
    cards[0].progress = Some(0.5);
    cards[0].detail = Some("2 h left".into());
    cards[0].mark = Some("▶".into());
    let mut view = BlockView::new();
    view.set(shelves_screen(vec![shelf("a", cards), shelf("b", vec![card("b1", "Other")])]));
    let buf = drawn(&view, 80, 16);
    let all = text(&buf);
    assert!(all.contains("Shelf a") && all.contains("1 of 9"), "{all}");
    assert!(all.lines().any(|l| l.contains("Shelf b") && l.trim_end().ends_with(" 1")), "the shelf not selected says how many cards: {all}");
    assert!(all.contains("▶ Book 0") && all.contains("by Book 0"), "{all}");
    assert!(all.contains("━━━") && all.contains("2 h left"), "a progress line, then the words: {all}");
    assert!(all.contains('›') && !all.contains('‹'), "more to the right only: {all}");
    // Right past the cards that fit scrolls them, with a mark on the left.
    for _ in 0..8 {
        key(&mut view, KeyCode::Right);
    }
    let buf = drawn(&view, 80, 16);
    assert!(text(&buf).contains("9 of 9") && text(&buf).contains("Book 8") && text(&buf).contains('‹'), "{}", text(&buf));
    // The shelves scroll in a short area: the one under the cursor is always drawn.
    key(&mut view, KeyCode::Down);
    let buf = drawn(&view, 80, 8);
    assert!(text(&buf).contains("Shelf b") && text(&buf).contains("Other"), "{}", text(&buf));
}

#[test]
fn a_table_has_a_header_row_and_cells_aligned_in_their_columns() {
    let columns = vec![
        Column { title: "Title".into(), width: Width::Fill, align: Align::Left },
        Column { title: "Author".into(), width: Width::Fill, align: Align::Left },
        Column { title: "Length".into(), width: Width::Fixed(11), align: Align::Right },
    ];
    let cells = |a: &str, b: &str, c: &str| vec![a.to_owned(), b.to_owned(), c.to_owned()];
    let rows = vec![
        Row { cells: cells("Dusk", "Frank Hammond", "21 h 2 min"), search: Some("Dusk Frank Hammond".into()), ..row("b1", "Dusk") },
        Row { cells: cells("Emma", "Jane Austen", "9 h"), ..row("b2", "Emma") },
        Row { detail: Some("1 h".into()), ..row("b3", "No cells") },
    ];
    let mut view = BlockView::new();
    view.set(list_screen(List { columns, ..list("library", vec![Section { title: None, rows }], Search::Local, None) }));
    let buf = drawn(&view, 80, 12);
    let out = text(&buf);
    let header = out.lines().nth(2).unwrap();
    assert!(header.contains("Title") && header.contains("Author") && header.trim_end().ends_with("Length"), "{header:?}");
    assert!(buf[(header.find("Title").unwrap() as u16, 2)].modifier.contains(ratatui::style::Modifier::BOLD), "headings are drawn as Apple Music's song lists");
    let dusk = out.lines().nth(3).unwrap();
    let at = |line: &str, word: &str| line.chars().take_while(|_| true).collect::<Vec<_>>().windows(word.len()).position(|w| w.iter().collect::<String>() == word).unwrap();
    assert_eq!(at(dusk, "Frank"), at(header, "Author"), "{out}");
    assert_eq!(dusk.trim_end().chars().count(), header.trim_end().chars().count(), "a right aligned cell ends where its heading does: {out}");
    assert!(dusk.trim_end().ends_with("21 h 2 min"));
    assert!(out.lines().nth(5).unwrap().contains("No cells") && out.lines().nth(5).unwrap().trim_end().ends_with("1 h"), "a row with no cells says its text first and its detail last: {out}");
    // The cursor and a local search work on a table as on a list.
    key(&mut view, KeyCode::Down);
    assert_eq!(view.selected_row(), Some("b2"));
    key(&mut view, KeyCode::Char('/'));
    typed(&mut view, "frank");
    assert_eq!(shown(&view), ["b1"]);
}

/// An empty table draws no column headings: its message takes their row, with the plugin's next
/// step under it, as Apple Music's empty lists do. A search that finds nothing says so, with no
/// headings and no next step.
#[test]
fn an_empty_table_has_no_headings_and_shows_the_next_step_under_the_message() {
    let columns = vec![
        Column { title: "Book".into(), width: Width::Fill, align: Align::Left },
        Column { title: "Size".into(), width: Width::Fixed(9), align: Align::Right },
    ];
    let empty = vec!["D on a book's page".to_owned(), "downloads it".to_owned()];
    let mut view = BlockView::new();
    view.set(list_screen(List { columns, empty, ..list("downloads", vec![Section { title: None, rows: Vec::new() }], Search::Local, None) }));
    let out = text(&drawn(&view, 80, 12));
    assert!(out.contains("Nothing here yet"), "{out}");
    assert!(out.contains("D on a book's page downloads it"), "{out}");
    assert!(!out.contains("Book") && !out.contains("Size"), "no headings over nothing: {out}");
    // A box open over rows that match nothing.
    let rows = vec![Row { cells: vec!["Dusk".into(), "1 MB".into()], ..row("b1", "Dusk") }];
    let columns = vec![
        Column { title: "Book".into(), width: Width::Fill, align: Align::Left },
        Column { title: "Size".into(), width: Width::Fixed(9), align: Align::Right },
    ];
    view.set(list_screen(List { columns, empty: vec!["a next step".into()], ..list("downloads", vec![Section { title: None, rows }], Search::Local, None) }));
    assert_eq!(key(&mut view, KeyCode::Char('/')), KeyOutcome::Handled);
    typed(&mut view, "zzz");
    let out = text(&drawn(&view, 80, 12));
    assert!(out.contains("Nothing found") && !out.contains("a next step") && !out.contains("Size"), "{out}");
}

/// Audiobooks' Library is the one 5,000-row table, and its rows carry cells only (no `text`, no
/// `search`): a search joins and folds each row's cells. Typing within a frame, the frame drawn,
/// and the list drawn as Apple Music's lists are: a scrollbar at the right edge, the selection
/// band across the row, no extra cursor mark, and the playing row lit.
#[test]
fn a_table_of_cells_only_searches_within_a_frame_and_is_drawn_as_the_players_lists() {
    let columns = vec![
        Column { title: "Title".into(), width: Width::Fill, align: Align::Left },
        Column { title: "Author".into(), width: Width::Fill, align: Align::Left },
        Column { title: "Length".into(), width: Width::Fixed(11), align: Align::Right },
    ];
    let rows: Vec<Row> = (0..5_000)
        .map(|n| Row { id: format!("b{n}"), mark: (n == 1).then(|| "▶".to_owned()), cells: vec![format!("Book {n:04}"), format!("Author {}", n % 400), "10 h 3 min".into()], ..Row::default() })
        .collect();
    let mut view = BlockView::new();
    view.set(list_screen(List { columns, ..list("library", vec![Section { title: None, rows }], Search::Local, None) }));
    let area = Rect::new(0, 0, 200, 60);
    let mut buf = Buffer::empty(area);
    let _budget = crate::budget_lock();
    let mut frame = |view: &mut BlockView, code: KeyCode| {
        let started = Instant::now();
        view.key(press(code));
        buf.reset();
        draw(&mut buf, area, view);
        started.elapsed()
    };
    // The look first, before a search narrows the list.
    key(&mut view, KeyCode::Down);
    let first = drawn(&view, 200, 60);
    let on_screen = text(&first);
    assert!(!on_screen.contains('›'), "no cursor mark of the plugins' own");
    assert!(on_screen.contains('┃') && on_screen.contains('│'), "a scrollbar, as in Apple Music's lists");
    let right = (0..60u16).map(|y| first[(198, y)].symbol().to_owned()).collect::<Vec<_>>();
    assert!(right.iter().any(|s| s == "┃"), "the thumb is at the right edge: {right:?}");
    let cursor_row = (3..60u16).find(|&y| first[(10, y)].bg == crate::look::SELECTED_BG).expect("a selected row");
    assert!((1..199u16).all(|x| first[(x, cursor_row)].bg == crate::look::SELECTED_BG), "the band spans the row, as Apple Music's");
    let playing = (3..60u16).find(|&y| line(&first, y).contains("Book 0001")).expect("the playing book is on screen");
    let at = line(&first, playing).find("Book 0001").unwrap() as u16;
    let lit = &first[(at, playing)];
    assert_eq!((lit.fg, lit.modifier.contains(ratatui::style::Modifier::BOLD)), (crate::look::ACCENT, true), "the playing row is lit");
    key(&mut view, KeyCode::Up);

    let mut worst = frame(&mut view, KeyCode::Char('/'));
    for c in "author 12".chars() {
        worst = worst.max(frame(&mut view, KeyCode::Char(c)));
    }
    let found = shown(&view).len();
    assert!(found > 0 && found < 5_000, "{found}");
    for _ in 0.."author 12".len() {
        worst = worst.max(frame(&mut view, KeyCode::Backspace));
    }
    assert_eq!(shown(&view).len(), 5_000);
    println!("worst search keystroke over 5,000 rows of cells only, with a frame: {:.3} ms", worst.as_secs_f64() * 1000.0);
    assert!(worst < Duration::from_millis(16), "{worst:?}");
}

/// A prolific author's page is one shelf per series, thousands of them: setting it again keeps the
/// cursor on its shelf and card, and costs a number of steps in proportion to the shelves.
#[test]
fn republishing_thousands_of_shelves_keeps_the_cursor_within_a_frame() {
    let page = |n: usize| shelves_screen((0..n).map(|s| shelf(&format!("series/{s}"), (0..3).map(|i| card(&format!("c{s}-{i}"), &format!("Book {i}"))).collect())).collect());
    let mut view = BlockView::new();
    view.set(page(5_000));
    for _ in 0..3 {
        key(&mut view, KeyCode::Down);
    }
    key(&mut view, KeyCode::Right);
    let before = (view.shelves.sel, view.shelves.item[view.shelves.sel]);
    let _budget = crate::budget_lock();
    let next = page(5_000);
    let started = Instant::now();
    view.set(next);
    let took = started.elapsed();
    println!("5,000 shelves set again: {:.3} ms", took.as_secs_f64() * 1000.0);
    assert_eq!((view.shelves.sel, view.shelves.item[view.shelves.sel]), before, "the cursor stays on its shelf and card");
    assert!(took < Duration::from_millis(16), "{took:?}");
}

/// The title row is Apple Music's (one function): the title bold, its count muted, the account
/// muted at the right.
#[test]
fn the_header_is_a_title_row_with_a_count_and_the_account_at_the_right() {
    let mut view = BlockView::new();
    let mut screen = list_screen(list("books", vec![Section { title: None, rows: rows(&["b1"]) }], Search::Local, None));
    screen.header = Some("Library  5,000 books\talice · host".into());
    view.set(screen);
    let buf = drawn(&view, 80, 8);
    let row = line(&buf, 0);
    assert!(row.contains("Library  5,000 books") && row.trim_end().ends_with("alice · host"), "{row:?}");
    let at = |needle: &str| row.find(needle).map(|b| row[..b].chars().count() as u16).unwrap();
    assert!(buf[(at("Library"), 0)].modifier.contains(ratatui::style::Modifier::BOLD), "the title is bold");
    assert_eq!(buf[(at("5,000"), 0)].fg, crate::look::MUTED);
    assert_eq!(buf[(at("alice"), 0)].fg, crate::look::MUTED);
}

/// A breadcrumb in a plugin's title row is drawn as Apple Music's: the parts before the last
/// muted, the last bold, and a state at the right edge.
#[test]
fn a_breadcrumb_in_the_header_mutes_its_prefix_and_a_state_sits_at_the_right() {
    let mut view = BlockView::new();
    let mut screen = list_screen(list("books", vec![Section { title: None, rows: rows(&["b1"]) }], Search::Local, None));
    screen.header = Some("Series › Dusk  3 books\tLoading... · alice".into());
    view.set(screen);
    let buf = drawn(&view, 80, 8);
    let row = line(&buf, 0);
    let at = |needle: &str| row.find(needle).map(|b| row[..b].chars().count() as u16).unwrap();
    let bold = |x: u16| buf[(x, 0)].modifier.contains(ratatui::style::Modifier::BOLD);
    assert!(!bold(at("Series")) && buf[(at("Series"), 0)].fg == crate::look::MUTED, "the prefix is muted: {row:?}");
    assert!(bold(at("Dusk")), "the last part is bold: {row:?}");
    assert_eq!(buf[(at("3 books"), 0)].fg, crate::look::MUTED);
    assert!(row.trim_end().ends_with("Loading... · alice"), "the state is at the right: {row:?}");
}

/// The largest plausible library, as tabs, shelves and tables carry it: every key within a
/// frame, with the frame drawn, at 5,000 books.
#[test]
fn tabs_shelves_and_tables_hold_a_frame_at_5000_books() {
    let columns = vec![
        Column { title: "Title".into(), width: Width::Fill, align: Align::Left },
        Column { title: "Author".into(), width: Width::Fill, align: Align::Left },
        Column { title: "Series".into(), width: Width::Fill, align: Align::Left },
        Column { title: "Length".into(), width: Width::Fixed(11), align: Align::Right },
        Column { title: "Left".into(), width: Width::Fixed(13), align: Align::Right },
    ];
    let table = |sort: usize| {
        let rows: Vec<Row> = (0..5_000)
            .map(|i| {
                let n = (i * 7 + sort) % 5_000;
                Row { cells: vec![format!("Book {n:04}"), format!("Author {}", n % 400), format!("Series {} #{}", n % 90, n % 9), "10 h 3 min".into(), "4 h 10 min left".into()], search: Some(format!("Book {n:04} Author {}", n % 400)), mark: (n % 50 == 0).then(|| "↓".to_owned()), ..row(&format!("b{n}"), &format!("Book {n:04}")) }
            })
            .collect();
        Screen { tabs: tabs(1), ..list_screen(List { columns: columns.clone(), ..list("library", vec![Section { title: None, rows }], Search::Local, None) }) }
    };
    let home = || {
        shelves_screen((0..5).map(|s| shelf(&format!("s{s}"), (0..30).map(|i| Card { progress: Some(0.3), detail: Some("3 h left".into()), ..card(&format!("c{s}-{i}"), &format!("Book {i}")) }).collect())).collect())
    };
    let (home_a, library_a, library_b) = (home(), table(0), table(1));
    let area = Rect::new(0, 0, 200, 60);
    let mut buf = Buffer::empty(area);
    let mut view = BlockView::new();
    let _budget = crate::budget_lock();
    // A tab key, and the screen it brings (5,000 rows made once by the plugin) set and drawn.
    let mut tab_switch = |view: &mut BlockView, tab: char, screen: &Screen| {
        let started = Instant::now();
        assert_eq!(view.key(press(KeyCode::Char(tab))), KeyOutcome::Send(Event::Action { key: tab, row: None }));
        // The clone stands for the screen's arrival, and is timed with it.
        view.set(screen.clone());
        buf.reset();
        draw(&mut buf, area, view);
        started.elapsed()
    };
    view.set(home_a.clone());
    let mut worst = Duration::ZERO;
    for i in 0..40 {
        let (tab, screen) = match i % 4 {
            0 => ('2', &library_a),
            1 => ('1', &home_a),
            2 => ('2', &library_b),
            _ => ('1', &home_a),
        };
        let took = tab_switch(&mut view, tab, screen);
        println!("tab {i}: {:.3} ms", took.as_secs_f64() * 1000.0);
        worst = worst.max(took);
    }
    println!("worst of 40 tab switches (key, 5,000-row screen set, frame) at 5,000 books: {:.3} ms", worst.as_secs_f64() * 1000.0);
    assert!(worst < Duration::from_millis(16), "{worst:?}");

    // Moves through shelves, then through the table.
    let mut moves = |view: &mut BlockView, codes: &[KeyCode], n: usize| {
        let mut worst = Duration::ZERO;
        for i in 0..n {
            let started = Instant::now();
            view.key(press(codes[i % codes.len()]));
            buf.reset();
            draw(&mut buf, area, view);
            worst = worst.max(started.elapsed());
        }
        worst
    };
    view.set(home_a);
    let worst = moves(&mut view, &[KeyCode::Right, KeyCode::Right, KeyCode::Down, KeyCode::Left, KeyCode::Up, KeyCode::PageDown, KeyCode::PageUp], 700);
    println!("worst of 700 shelf moves with a frame: {:.3} ms", worst.as_secs_f64() * 1000.0);
    assert!(worst < Duration::from_millis(16), "{worst:?}");
    view.set(library_a);
    let worst = moves(&mut view, &[KeyCode::Down, KeyCode::Down, KeyCode::PageDown, KeyCode::Up, KeyCode::PageUp, KeyCode::End, KeyCode::Home], 700);
    println!("worst of 700 table moves with a frame over 5,000 rows: {:.3} ms", worst.as_secs_f64() * 1000.0);
    assert!(worst < Duration::from_millis(16), "{worst:?}");
}

// ---- #54: a form that is working, its focus, its example and its place ----

fn form_with(busy: bool, message: Option<&str>, values: [&str; 3], hint: bool) -> Screen {
    let field = |id: &str, label: &str, value: &str, secret: bool, hint: Option<&str>| Field { id: id.into(), label: label.into(), value: value.into(), secret, hint: hint.map(str::to_owned) };
    Screen {
        body: Body::Form(Form {
            id: "signin".into(),
            title: "Sign in to Audiobookshelf".into(),
            fields: vec![field("server", "Server", values[0], false, hint.then_some("https://abs.example.com")), field("username", "Username", values[1], false, None), field("password", "Password", values[2], true, None)],
            submit: "Sign in".into(),
            message: message.map(str::to_owned),
            busy,
        }),
        back: Some("back".into()),
        ..Screen::default()
    }
}

fn values_of(view: &BlockView) -> Vec<String> {
    view.form.values.clone()
}

#[test]
fn a_form_that_is_working_takes_no_typing_and_says_what_it_is_doing() {
    let mut view = BlockView::new();
    view.set(form_with(false, None, ["https://abs.example.com", "me", ""], false));
    typed(&mut view, "pw");
    view.set(form_with(true, Some("Signing in to abs.example.com..."), ["https://abs.example.com", "me", ""], false));
    let before = values_of(&view);
    let focus = view.form.focus;
    assert_eq!(key(&mut view, KeyCode::Char('x')), KeyOutcome::Handled);
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Handled);
    assert_eq!(key(&mut view, KeyCode::Tab), KeyOutcome::Handled);
    assert_eq!(key(&mut view, KeyCode::Enter), KeyOutcome::Handled, "nothing sent while it works");
    assert_eq!((values_of(&view), view.form.focus), (before, focus), "values and focus are as they were");
    // Only Esc and the player's keys are offered.
    let hints = screen_hints(&view);
    assert!(!hints.contains("enter") && !hints.contains("tab") && hints.contains("esc back"), "{hints}");
    let screen = text(&drawn(&view, 80, 20));
    assert!(screen.contains("Signing in to abs.example.com..."), "{screen}");
    assert!(!screen.contains("Working..."), "the plugin's message wins: {screen}");
    // With no message from the plugin, a bare Working...
    view.set(form_with(true, None, ["https://abs.example.com", "me", ""], false));
    assert!(text(&drawn(&view, 80, 20)).contains("Working..."));
    // Esc still goes back.
    assert!(matches!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Back)));
}

#[test]
fn a_new_form_focuses_its_first_empty_field_and_the_same_form_keeps_its_focus() {
    let mut view = BlockView::new();
    // Server and username filled in, as after "Sign in again": the password has the focus.
    view.set(form_with(false, None, ["https://abs.example.com", "me", ""], false));
    assert_eq!(view.form.focus, 2);
    // Another screen, then a form with nothing filled in: the first field.
    view.set(Screen { body: Body::Text(Vec::new()), ..Screen::default() });
    view.set(form_with(false, None, ["", "", ""], false));
    assert_eq!(view.form.focus, 0);
    // The same form sent again keeps where the user is.
    key(&mut view, KeyCode::Tab);
    view.set(form_with(false, Some("That was refused."), ["", "", ""], false));
    assert_eq!(view.form.focus, 1);
    // A form that is full starts on its first field.
    view.set(Screen { body: Body::Text(Vec::new()), ..Screen::default() });
    view.set(form_with(false, None, ["a", "b", "c"], false));
    assert_eq!(view.form.focus, 0);
}

#[test]
fn an_empty_field_shows_its_example_dim_and_it_is_never_a_value() {
    let mut view = BlockView::new();
    view.set(form_with(false, None, ["", "", ""], true));
    let buf = drawn(&view, 80, 20);
    let screen = text(&buf);
    assert!(screen.contains("https://abs.example.com"), "{screen}");
    // Dim, in the field.
    let (y, x) = (0..20u16).find_map(|y| line(&buf, y).find("https://abs.example.com").map(|x| (y, line(&buf, y)[..x].chars().count() as u16))).unwrap();
    assert_eq!(buf[(x, y)].fg, crate::look::DIM);
    // The first character typed replaces it, and what is sent holds only what was typed.
    typed(&mut view, "h");
    assert!(!text(&drawn(&view, 80, 20)).contains("https://abs.example.com"));
    key(&mut view, KeyCode::Backspace);
    assert!(text(&drawn(&view, 80, 20)).contains("https://abs.example.com"), "back when it is empty again");
    typed(&mut view, "srv");
    key(&mut view, KeyCode::Tab);
    typed(&mut view, "me");
    key(&mut view, KeyCode::Tab);
    typed(&mut view, "pw");
    let KeyOutcome::Send(Event::Form { values, .. }) = key(&mut view, KeyCode::Enter) else { panic!("sends") };
    assert_eq!(values["server"], "srv");
    assert!(values.values().all(|v| !v.contains("abs.example.com")), "{values:?}");
}

#[test]
fn a_form_is_centred_a_third_of_the_way_down_in_a_block_of_at_most_64_cells() {
    let mut view = BlockView::new();
    view.set(form_with(false, None, ["", "", ""], false));
    let buf = drawn(&view, 120, 40);
    let (title_y, title_x) = (0..40u16).find_map(|y| line(&buf, y).find("Sign in to Audiobookshelf").map(|x| (y, line(&buf, y)[..x].chars().count()))).unwrap();
    // The body starts under the header rows (2), and the form a third of the way down it.
    assert_eq!(title_y as usize, 2 + 38 / 3, "a third of the way down");
    // The block is 64 wide, in the middle: the title is at its left edge, plus a cell.
    assert_eq!(title_x, (120 - 64) / 2 + 1, "centred");
    // Every field shows a box, the empty password too.
    let password_y = (0..40u16).find(|&y| line(&buf, y).contains("Password")).unwrap();
    let value_x = (0..120u16).rev().find(|&x| buf[(x, password_y)].bg != ratatui::style::Color::Reset).expect("a box") ;
    assert!(value_x > title_x as u16 + 20, "the box runs over the value column");
    assert_ne!(buf[(value_x, password_y)].bg, ratatui::style::Color::Reset);
    // A short window keeps the whole form in view.
    let short = drawn(&view, 80, 9);
    for label in ["Server", "Username", "Password"] {
        assert!(text(&short).contains(label), "{label}: {}", text(&short));
    }
}

// ---- #58: the rows' text never moves with their marks ----

fn marked_list(marks: &[Option<&str>], mark_width: Option<u16>) -> Screen {
    let rows = marks.iter().enumerate().map(|(i, m)| Row { mark: m.map(str::to_owned), ..row(&format!("b{i}"), &format!("Book {i}")) }).collect();
    let mut l = list("books", vec![Section { title: None, rows }], Search::Off, None);
    l.mark_width = mark_width;
    list_screen(l)
}

/// The column the first row's title starts in.
fn title_column(view: &BlockView) -> usize {
    let buf = drawn(view, 60, 10);
    (0..10u16).find_map(|y| line(&buf, y).find("Book 0").map(|x| line(&buf, y)[..x].chars().count())).expect("the first row")
}

#[test]
fn row_text_starts_in_one_column_whatever_marks_the_rows_carry() {
    let mut view = BlockView::new();
    view.set(marked_list(&[None, None], None));
    let plain = title_column(&view);
    // A one-cell mark takes Apple Music's mark slot, with no width of its own.
    view.set(marked_list(&[Some("▶"), None], None));
    assert_eq!(title_column(&view), plain, "the first ▶ moves nothing");
    let buf = drawn(&view, 60, 10);
    assert!(text(&buf).contains('▶'));
    // A wide mark with the width the list declares: the same column in every state.
    view.set(marked_list(&[None, None], Some(6)));
    let declared = title_column(&view);
    view.set(marked_list(&[Some("↓ now"), None], Some(6)));
    assert_eq!(title_column(&view), declared);
    view.set(marked_list(&[Some("▶"), None], Some(6)));
    assert_eq!(title_column(&view), declared);
    // A list that does not declare it keeps the widest mark it has shown, as long as it keeps its id.
    let mut view = BlockView::new();
    view.set(marked_list(&[None, None], None));
    view.set(marked_list(&[Some("↓ wait"), None], None));
    let widest = title_column(&view);
    assert!(widest > plain);
    view.set(marked_list(&[None, None], None));
    assert_eq!(title_column(&view), widest, "the column never shrinks");
    view.set(marked_list(&[Some("▶"), None], None));
    assert_eq!(title_column(&view), widest);
    // Another list starts afresh.
    let mut other = marked_list(&[None, None], None);
    if let Body::List(l) = &mut other.body {
        l.id = "other".into();
    }
    view.set(other);
    assert_eq!(title_column(&view), plain);
}

#[test]
fn the_mark_column_is_worked_out_once_per_screen_and_a_5000_row_list_keeps_its_budget() {
    let _budget = crate::budget_lock();
    let marks: Vec<Option<&str>> = (0..5000).map(|i| if i % 3 == 0 { Some("↓ now") } else { None }).collect();
    let mut view = BlockView::new();
    view.set(marked_list(&marks, Some(6)));
    let mut worst = Duration::ZERO;
    for _ in 0..200 {
        let started = Instant::now();
        key(&mut view, KeyCode::Down);
        drawn(&view, 120, 40);
        worst = worst.max(started.elapsed());
    }
    eprintln!("5,000 marked rows, key plus frame: worst {worst:?}");
    assert!(worst < Duration::from_millis(16), "{worst:?}");
}

/// An action on a row has nothing to act on while no row or card is under the cursor: an empty
/// list, a search that found nothing, shelves with no cards. It is not hinted and not sent.
#[test]
fn an_action_on_a_row_is_neither_hinted_nor_sent_without_a_row() {
    let actions = || {
        vec![
            Action { key: 'P', label: "play".into(), on_row: true },
            Action { key: 's', label: "sort".into(), on_row: false },
        ]
    };
    // An empty list.
    let mut view = BlockView::new();
    let mut screen = list_screen(list("books", vec![Section { title: None, rows: Vec::new() }], Search::Local, None));
    screen.actions = actions();
    view.set(screen);
    let hints = screen_hints(&view);
    assert!(hints.contains("s sort") && !hints.contains("P play"), "{hints}");
    assert_eq!(key(&mut view, KeyCode::Char('P')), KeyOutcome::Handled, "nothing is sent");
    assert_eq!(key(&mut view, KeyCode::Char('s')), KeyOutcome::Send(Event::Action { key: 's', row: None }));

    // A local search that matches nothing, then a match again.
    let mut screen = list_screen(list("books", vec![Section { title: None, rows: rows(&["b1", "b2"]) }], Search::Local, None));
    screen.actions = actions();
    view.set(screen);
    assert!(screen_hints(&view).contains("P play"));
    assert_eq!(key(&mut view, KeyCode::Char('P')), KeyOutcome::Send(Event::Action { key: 'P', row: Some("b1".into()) }));
    key(&mut view, KeyCode::Char('/'));
    typed(&mut view, "zzz");
    assert!(!screen_hints(&view).contains("P play"));
    key(&mut view, KeyCode::Esc);
    // The box closed: every row is back, with the cursor on one.
    assert!(screen_hints(&view).contains("P play"));

    // Shelves with no cards.
    let mut screen = shelves_screen(vec![shelf("home", Vec::new())]);
    screen.actions = actions();
    view.set(screen);
    let hints = screen_hints(&view);
    assert!(hints.contains("s sort") && !hints.contains("P play"), "{hints}");
    assert_eq!(key(&mut view, KeyCode::Char('P')), KeyOutcome::Handled);
}

/// The search box shows a count only once something is typed: "N found", or "no matches" for
/// none, as Apple Music's search box does. The count is made as the query changes, so a frame
/// never walks the rows; five thousand rows still hold a frame per key.
#[test]
fn the_search_count_comes_with_the_first_character_and_says_no_matches_for_none() {
    let rows: Vec<Row> = (0..5_000).map(|n| Row { id: format!("b{n}"), cells: vec![format!("Book {n:04}"), format!("Author {}", n % 400)], ..Row::default() }).collect();
    let mut view = BlockView::new();
    view.set(list_screen(list("library", vec![Section { title: None, rows }], Search::Local, None)));
    let _budget = crate::budget_lock();
    key(&mut view, KeyCode::Char('/'));
    let out = text(&drawn(&view, 80, 12));
    assert!(!out.contains("found") && !out.contains("no matches"), "no count before a character: {out}");
    typed(&mut view, " ");
    let out = text(&drawn(&view, 80, 12));
    assert!(!out.contains("found"), "a blank query is no query: {out}");
    key(&mut view, KeyCode::Backspace);
    // Each key and its frame is timed on its own: the budget is 16 ms a key, not for the lot.
    let mut worst = Duration::ZERO;
    let mut step = |view: &mut BlockView, code: KeyCode| {
        let started = Instant::now();
        key(view, code);
        let out = text(&drawn(view, 80, 12));
        worst = worst.max(started.elapsed());
        out
    };
    let out = step(&mut view, KeyCode::Char('x'));
    assert!(out.contains("no matches"), "{out}");
    step(&mut view, KeyCode::Backspace);
    for c in "000".chars() {
        step(&mut view, KeyCode::Char(c));
    }
    let out = step(&mut view, KeyCode::Char('1'));
    assert!(out.contains("1 found"), "{out}");
    println!("the worst of six search keys with their frames over 5,000 rows: {:.3} ms", worst.as_secs_f64() * 1000.0);
    assert!(worst < Duration::from_millis(16), "{worst:?}");
    // Closed and opened again: no count until a character.
    key(&mut view, KeyCode::Esc);
    key(&mut view, KeyCode::Char('/'));
    assert!(!text(&drawn(&view, 80, 12)).contains("found"));
}

/// A page whose list has no sections draws no list (its rows are still being read): no "Nothing
/// here yet" under its status line. A section with no rows still draws it.
#[test]
fn a_page_with_no_sections_draws_no_list_and_a_section_with_no_rows_says_so() {
    let page = |sections: Vec<Section>| {
        let page = Page { title: "A Book".into(), status: Some("Reading the chapters...".into()), list: list("book/b1", sections, Search::Off, None), ..Page::default() };
        Screen { body: Body::Page(page), ..list_screen(list("x", Vec::new(), Search::Off, None)) }
    };
    let mut view = BlockView::new();
    view.set(page(Vec::new()));
    let out = text(&drawn(&view, 80, 14));
    assert!(out.contains("A Book") && out.contains("Reading the chapters..."), "{out}");
    assert!(!out.contains("Nothing here yet"), "{out}");
    view.set(page(vec![Section { title: None, rows: Vec::new() }]));
    let out = text(&drawn(&view, 80, 14));
    assert!(out.contains("Nothing here yet"), "{out}");
}

/// A row held and paused is marked ‖ and lit as the playing one is.
#[test]
fn a_row_marked_paused_is_lit_like_the_playing_one() {
    let mark = |m: &str| {
        let rows = vec![Row { mark: Some(m.into()), cells: vec!["Held Book".into()], ..row("b1", "Held Book") }, Row { cells: vec!["Other Book".into()], ..row("b2", "Other Book") }];
        let columns = vec![Column { title: "Title".into(), width: Width::Fill, align: Align::Left }];
        let mut view = BlockView::new();
        view.set(list_screen(List { columns, ..list("library", vec![Section { title: None, rows }], Search::Off, None) }));
        key(&mut view, KeyCode::Down);
        let buf = drawn(&view, 60, 12);
        let y = (3..12u16).find(|&y| line(&buf, y).contains("Held Book")).expect("the row is drawn");
        let x = line(&buf, y).chars().collect::<Vec<_>>().windows(9).position(|w| w.iter().collect::<String>() == "Held Book").unwrap() as u16;
        (buf[(x, y)].fg, buf[(x, y)].modifier.contains(ratatui::style::Modifier::BOLD))
    };
    assert_eq!(mark(crate::look::PAUSED_MARK), (crate::look::ACCENT, true));
    assert_eq!(mark(crate::look::PLAYING_MARK), (crate::look::ACCENT, true));
    assert_ne!(mark("↓"), (crate::look::ACCENT, true), "a download mark does not light a row");
}

/// A book's page, whose back leads to the library.
fn page_screen(id: &str, back: &str) -> Screen {
    let chapters = list(id, vec![Section { title: None, rows: rows(&["c1", "c2"]) }], Search::Off, None);
    Screen { body: Body::Page(Page { title: "Dusk".into(), list: chapters, ..Page::default() }), back: Some(back.into()), ..Screen::default() }
}

/// Esc or Backspace from a page returns to the row, the scroll and the local search it left, as
/// Apple Music's Albums view does.
#[test]
fn back_returns_to_the_row_and_the_search_it_left() {
    let book = |i: usize| Row { cells: vec![format!("Book {i:04}")], ..row(&format!("b{i}"), &format!("Book {i:04}")) };
    let library = || list_screen(list("library", vec![Section { title: None, rows: (0..5_000).map(book).collect() }], Search::Local, None));
    let mut view = BlockView::new();
    view.set(library());
    assert_eq!(key(&mut view, KeyCode::Char('/')), KeyOutcome::Handled);
    typed(&mut view, "Book 3");
    for _ in 0..30 {
        key(&mut view, KeyCode::Down);
    }
    let row = view.selected_row().map(str::to_owned).unwrap();
    assert_eq!(key(&mut view, KeyCode::Enter), KeyOutcome::Send(Event::Row { list: "library".into(), row: row.clone() }));
    view.list.top.set(7);
    view.set(page_screen("book/x", "library"));
    assert_eq!(view.query(), None, "a page has no search box open");
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Back));

    // The plugin's back screen has no cursor: the view restores the row, the query and the scroll.
    let _budget = crate::budget_lock();
    let started = Instant::now();
    view.set(library());
    assert_eq!(view.list.top.get(), 7, "the scroll is as it was");
    let area = Rect::new(0, 0, 200, 60);
    let mut buf = Buffer::empty(area);
    draw(&mut buf, area, &view);
    let took = started.elapsed();
    println!("the restoring set and its frame at 5,000 rows: {:.3} ms", took.as_secs_f64() * 1000.0);
    assert_eq!(view.selected_row(), Some(row.as_str()));
    assert_eq!(view.query(), Some("Book 3"));
    let framed = text(&buf);
    assert!(framed.contains(&format!("Book {:04}", row[1..].parse::<usize>().unwrap())), "the selected row is drawn: {framed}");
    assert!(took < Duration::from_millis(16), "{took:?}");
    assert_eq!(shown(&view).len(), (0..5_000).filter(|i| format!("{i:04}").contains('3')).count(), "the rows the search found");

    // Backspace goes back the same way, and a page published again meanwhile does not lose the way.
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Handled, "closes the box");
    key(&mut view, KeyCode::Down);
    let row = view.selected_row().map(str::to_owned);
    view.set(page_screen("book/y", "library"));
    assert_eq!(key(&mut view, KeyCode::Backspace), KeyOutcome::Send(Event::Back));
    view.set(page_screen("book/y", "library"));
    view.set(library());
    assert_eq!(view.selected_row().map(str::to_owned), row, "a refreshed page between does not lose the way back");
}

#[test]
fn a_tab_or_enter_is_no_going_back_and_the_plugins_cursor_wins() {
    let library = |cursor: Option<&str>| list_screen(list("library", vec![Section { title: None, rows: rows(&["a", "b", "c", "d"]) }], Search::Local, cursor));
    let mut view = BlockView::new();
    view.set(library(None));
    key(&mut view, KeyCode::Down);
    key(&mut view, KeyCode::Down);
    assert_eq!(view.selected_row(), Some("c"));
    // A tab leaves for another list and comes back by the plugin's own cursor.
    view.set(list_screen(list("series", vec![Section { title: None, rows: rows(&["s1"]) }], Search::Off, None)));
    view.set(library(Some("b")));
    assert_eq!(view.selected_row(), Some("b"));
    view.set(page_screen("book/x", "library"));
    view.set(library(None));
    assert_eq!(view.selected_row(), Some("a"), "no back was pressed: the first row");
    // A remote search's query is kept too: see the test below.
    let remote = |query: bool| {
        let mut l = list("found", vec![Section { title: None, rows: rows(&["r1", "r2"]) }], Search::Remote, None);
        if query {
            l.cursor = None;
        }
        list_screen(l)
    };
    view.set(remote(true));
    key(&mut view, KeyCode::Char('/'));
    key(&mut view, KeyCode::Char('x'));
    view.set(Screen { back: Some("found".into()), ..page_screen("book/z", "found") });
    key(&mut view, KeyCode::Esc);
    view.set(remote(false));
    assert_eq!(view.query(), Some("x"), "the query is back in the box");
    assert_eq!(view.take_resend(), Some(Event::Search { list: "found".into(), query: "x".into() }), "and the plugin hears it once");
    assert_eq!(view.take_resend(), None);
}

/// A book opened from a remote search comes back with the search open and the query sent again,
/// whether the plugin kept its results or not. A going back with no search open sends nothing.
#[test]
fn back_from_a_remote_search_puts_the_query_back_and_sends_it_again() {
    let remote = || list_screen(list("library", vec![Section { title: None, rows: rows(&["a", "b", "c"]) }], Search::Remote, None));
    let mut view = BlockView::new();
    view.set(remote());
    key(&mut view, KeyCode::Char('/'));
    assert!(matches!(key(&mut view, KeyCode::Char('s')), KeyOutcome::Send(Event::Search { .. })));
    key(&mut view, KeyCode::Char('e'));
    key(&mut view, KeyCode::Down);
    let row = view.selected_row().map(str::to_owned).unwrap();
    view.set(page_screen("book/x", "library"));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Back));
    view.set(remote());
    assert_eq!(view.query(), Some("se"));
    assert_eq!(view.selected_row(), Some(row.as_str()));
    assert_eq!(view.take_resend(), Some(Event::Search { list: "library".into(), query: "se".into() }));
    // With no search open there is nothing to send.
    key(&mut view, KeyCode::Esc);
    view.set(remote());
    view.set(page_screen("book/y", "library"));
    key(&mut view, KeyCode::Esc);
    view.set(remote());
    assert_eq!(view.query(), None);
    assert_eq!(view.take_resend(), None);
}

#[test]
fn back_to_shelves_returns_to_the_shelf_and_card() {
    let mut view = BlockView::new();
    view.set(sample_shelves());
    key(&mut view, KeyCode::Down);
    key(&mut view, KeyCode::Right);
    let at = |view: &BlockView| match &view.screen.body {
        Body::Shelves(s) => view.selected_card(s).map(|(a, b)| (a.to_owned(), b.to_owned())),
        _ => None,
    };
    assert_eq!(at(&view), Some(("b".into(), "b2".into())));
    assert_eq!(key(&mut view, KeyCode::Enter), KeyOutcome::Send(Event::Card { shelves: "home".into(), shelf: "b".into(), card: "b2".into() }));
    view.set(page_screen("book/x", "home"));
    assert_eq!(key(&mut view, KeyCode::Esc), KeyOutcome::Send(Event::Back));
    view.set(sample_shelves());
    assert_eq!(at(&view), Some(("b".into(), "b2".into())));

    // Without a back, the first card.
    view.set(page_screen("book/x", "home"));
    view.set(sample_shelves());
    assert_eq!(at(&view), Some(("a".into(), "a1".into())));
}

#[test]
fn only_the_last_sixteen_places_are_kept_and_one_per_id() {
    let mut view = BlockView::new();
    for i in 0..40 {
        view.set(page_screen(&format!("book/{i}"), "library"));
        view.set(page_screen(&format!("book/{i}"), "library"));
    }
    assert_eq!(view.left.len(), 16);
    view.set(page_screen("book/0", "library"));
    view.set(page_screen("book/39", "library"));
    view.set(page_screen("book/0", "library"));
    assert_eq!(view.left.iter().filter(|k| k.is(false, "book/0")).count(), 1, "one place per id");
}
