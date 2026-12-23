//! The plugin's screens, as Prestissimo's building blocks, each a plain function of what the
//! worker holds; the worker shows the result with `Host::show`. Nothing here reads the network,
//! sorts or groups: [`crate::library::Library`] made all of that once, as the books loaded.
//!
//! Tabs, on every screen once signed in: `1 Home`, `2 Library`, `3 Series`, `4 Authors`,
//! `5 Downloads`.
//!
//! - Home: shelves of cards from the server's personalized shelves (`home`, a card is the book's
//!   id).
//! - Library: one table of every book (`library`, rows are book ids) that Prestissimo searches
//!   as the user types, sorted as `s` says.
//! - Series (`series`, rows are series names) and Authors (`authors`, rows are names): a table
//!   each. A series' page is a table of its books in order (`series-page`), an author's page a
//!   shelf per series, then the other books (`author`).
//! - Downloads (`downloads`, rows are book ids): the books on this PC, or coming.
//! - A book's page lists its chapters (`book/<book id>`, rows by number), with the place marked.

use crate::abs::{Book, BookSummary, PersonalShelf, Progress};
use crate::library::{left, Left, Library, Sort};
use prestissimo_plugin::{Action, Align, Body, Card, Column, Field, Form, Line, List, Page, Row, Screen, Search, Section, Shelf, Shelves, Span, Tone, Width};
use std::borrow::Cow;
use std::collections::HashMap;

/// The sign-in form's id.
pub const SIGN_IN: &str = "sign-in";
/// The Home tab's shelves' id.
pub const HOME: &str = "home";
/// The Library tab's list's id.
pub const LIBRARY: &str = "library";
/// The Series tab's list's id.
pub const SERIES: &str = "series";
/// A series page's list's id.
pub const SERIES_PAGE: &str = "series-page";
/// The Authors tab's list's id.
pub const AUTHORS: &str = "authors";
/// An author's page's shelves' id.
pub const AUTHOR: &str = "author";
/// The Downloads tab's list's id.
pub const DOWNLOADS: &str = "downloads";
/// A book page's chapter list's id is this, then the book's id.
pub const BOOK_LIST: &str = "book/";

/// The five tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Home,
    Library,
    Series,
    Authors,
    Downloads,
}

impl Tab {
    pub const ALL: [Tab; 5] = [Tab::Home, Tab::Library, Tab::Series, Tab::Authors, Tab::Downloads];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Home => "Home",
            Tab::Library => "Library",
            Tab::Series => "Series",
            Tab::Authors => "Authors",
            Tab::Downloads => "Downloads",
        }
    }

    /// The key that opens it: its number.
    pub fn key(self) -> char {
        char::from(b'1' + Tab::ALL.iter().position(|t| *t == self).unwrap_or(0) as u8)
    }

    pub fn from_key(key: char) -> Option<Tab> {
        Tab::ALL.into_iter().find(|t| t.key() == key)
    }
}

/// The row of tabs, `selected` lit.
pub fn tab_bar(selected: Tab) -> Vec<prestissimo_plugin::Tab> {
    Tab::ALL.iter().map(|t| prestissimo_plugin::Tab { key: t.key(), label: t.title().into(), selected: *t == selected }).collect()
}

/// What the sign-in form holds: never the password.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SignIn {
    pub server: String,
    pub username: String,
    /// Why the last try failed.
    pub message: Option<String>,
    /// A sign-in is under way.
    pub busy: bool,
}

/// The cells the marks of a book's row take: "↓ stop" and "↓ wait" are the widest, so the titles
/// stay in one column whatever a book shows.
const MARKS: u16 = 6;

/// What of a book is on this PC, from the download service.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnThisPc {
    #[default]
    Nothing,
    /// Every file is here.
    Whole,
    /// Some is here, and nothing is downloading: this many bytes.
    Partial(u64),
    /// Downloading now: bytes so far of the total, and whether the server has sent nothing for a
    /// few seconds.
    Downloading { done: u64, total: u64, waiting: bool },
    /// Waiting behind another download.
    Waiting,
}

impl OnThisPc {
    /// The mark a table row carries for it (short: the mark column is narrow), before the
    /// book's own `▶`. A download under way shows its amount in steps of ten, so the library is
    /// sent again only when the step changes.
    pub fn mark(self) -> Option<String> {
        match self {
            OnThisPc::Nothing => None,
            OnThisPc::Whole => Some("↓".to_owned()),
            OnThisPc::Partial(_) => Some("↓ stop".to_owned()),
            OnThisPc::Downloading { done, total, .. } => Some(format!("↓ {}%", tens(done, total))),
            OnThisPc::Waiting => Some("↓ wait".to_owned()),
        }
    }
}

/// Whether the book held by the plugin's playback plays or is paused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    Playing,
    Paused,
}

impl Held {
    /// The mark of a row or card of the book held: `▶` while it plays, `‖` while it is paused,
    /// as Apple Music marks its current song.
    pub fn mark(self) -> &'static str {
        match self {
            Held::Playing => "▶",
            Held::Paused => "‖",
        }
    }
}

/// The book held by the plugin's playback, and where it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeldBook<'a> {
    pub id: &'a str,
    pub state: Held,
    /// The place in book seconds, as the player last said it.
    pub at: f64,
}

/// What the screens read, besides the books: the header, the book held, the user's places and
/// what is on this PC.
pub struct Ctx<'a> {
    pub header: &'a str,
    pub held: Option<HeldBook<'a>>,
    pub places: &'a HashMap<String, Progress>,
    pub here: &'a dyn Fn(&str) -> OnThisPc,
    /// What lasts of a failed read, said in every title row until a read works: "server not
    /// reached" or "address wrong".
    pub note: Option<&'a str>,
    /// Why each download that failed did, in a few words, by job.
    pub failed: &'a HashMap<String, String>,
    /// The name of the library shown, when the server has two or more book libraries: the first
    /// page of every tab then has `L`, which moves to the next one.
    pub library: Option<&'a str>,
}

/// The user's place in book `id` now: the server's `place`, unless the book is held here, when it
/// is where the player is (never finished). The one rule every screen uses, so a row, a card and
/// the book's page say the same time left.
pub fn place_now<'p>(id: &str, place: Option<&'p Progress>, playing_at: Option<f64>) -> Option<Cow<'p, Progress>> {
    match playing_at {
        Some(at) => Some(Cow::Owned(Progress { current_time: at, is_finished: false, ..place.cloned().unwrap_or_else(|| blank(id)) })),
        None => place.map(Cow::Borrowed),
    }
}

/// A title row, as Apple Music's: the view, then its count or state, two spaces apart, and the
/// account and route at the right after a tab. The player draws the title bold, the count muted
/// and the account dim.
pub fn title_row(title: &str, count: &str, account: &str) -> String {
    let mut row = title.to_owned();
    if !count.is_empty() {
        row.push_str("  ");
        row.push_str(count);
    }
    if !account.is_empty() {
        row.push('\t');
        row.push_str(account);
    }
    row
}

/// "5,000 books", "1 book".
pub fn counted(n: usize, one: &str, many: &str) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + many.len() + 1);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out.push(' ');
    out.push_str(if n == 1 { one } else { many });
    out
}

impl Ctx<'_> {
    /// `actions` of a tab's first page, with `L library: <name>` before the last one (sign out)
    /// when there is more than one library.
    fn with_library(&self, mut actions: Vec<Action>) -> Vec<Action> {
        if let Some(name) = self.library {
            actions.insert(actions.len().saturating_sub(1), action('L', &format!("library: {name}"), false));
        }
        actions
    }

    /// The title row of a view with its count.
    fn title(&self, title: &str, count: &str) -> Option<String> {
        Some(match self.note {
            None => title_row(title, count, self.header),
            Some(note) if count.is_empty() => title_row(title, note, self.header),
            Some(note) => title_row(title, &format!("{count} · {note}"), self.header),
        })
    }

    /// `▶` or `‖` for the book held, else what of it is on this PC.
    #[inline]
    fn mark(&self, id: &str) -> Option<String> {
        if let Some(held) = &self.held {
            if held.id == id {
                return Some(held.state.mark().to_owned());
            }
        }
        (self.here)(id).mark()
    }

    /// The user's place in book `id` now (see [`place_now`]).
    #[inline]
    fn place(&self, id: &str) -> Option<Cow<'_, Progress>> {
        match &self.held {
            Some(held) if held.id == id => place_now(id, self.places.get(id), Some(held.at)),
            _ => self.places.get(id).map(Cow::Borrowed),
        }
    }
}

/// The header of every screen once signed in: whose library, on which server, and "local
/// network" while requests go to the server found there.
pub fn header(username: &str, server: &str, local: bool, plain: bool) -> String {
    let host = server.split("://").nth(1).unwrap_or(server);
    if local && plain {
        format!("{username} · {host} · local network, http")
    } else if local {
        format!("{username} · {host} · local network")
    } else {
        format!("{username} · {host}")
    }
}

fn line(text: &str, tone: Tone) -> Line {
    Line { spans: vec![Span { text: text.into(), tone }] }
}

fn action(key: char, label: &str, on_row: bool) -> Action {
    Action { key, label: label.into(), on_row }
}

/// One line of text, while something loads.
pub fn text(header: Option<String>, text: &str, actions: Vec<Action>, back: Option<&str>) -> Screen {
    Screen { header, body: Body::Text(vec![line(text, Tone::Muted)]), actions, back: back.map(str::to_owned), ..Screen::default() }
}

/// A tab's screen with its tabs, while its books load.
/// `account` is the header's account and route. The body says "Loading..." once, centred, drawn
/// by the player as it draws Apple Music's.
pub fn loading(account: &str, tab: Tab) -> Screen {
    Screen {
        tabs: tab_bar(tab),
        header: Some(title_row(tab.title(), "", account)),
        body: Body::Text(Vec::new()),
        loading: true,
        actions: vec![action('r', "refresh", false), action('X', "sign out", false)],
        ..Screen::default()
    }
}

/// What a tab or a book's page says when it could not be read: the reason (as the worker's
/// `plain` makes it), then how to try again. The tabs, the title row and the hints stay. One
/// look for every failure. `note` is what lasts of it, in the title row.
pub fn failed(account: &str, tab: Option<Tab>, note: Option<&str>, message: &str, back: Option<&str>) -> Screen {
    Screen {
        tabs: tab.map(tab_bar).unwrap_or_default(),
        header: Some(match tab {
            Some(tab) => title_row(tab.title(), note.unwrap_or(""), account),
            None => account.to_owned(),
        }),
        body: Body::Text(vec![line(message, Tone::Warn), line("r tries again", Tone::Muted)]),
        actions: vec![action('r', "refresh", false), action('X', "sign out", false)],
        back: back.map(str::to_owned),
        ..Screen::default()
    }
}

fn column(title: &str, width: Width, align: Align) -> Column {
    Column { title: title.into(), width, align }
}

fn fill(title: &str) -> Column {
    column(title, Width::Fill, Align::Left)
}

fn right(title: &str, cells: u16) -> Column {
    column(title, Width::Fixed(cells), Align::Right)
}

/// "finished", "9 h 30 min left", or nothing.
fn left_text(book: &BookSummary, place: Option<&Progress>) -> String {
    match left(book, place) {
        Left::Finished => "finished".to_owned(),
        Left::Left(seconds) => format!("{} left", left_words(seconds)),
        Left::Unstarted => String::new(),
    }
}

/// The time left, changing at most once a minute: the last minute is one word, so a screen that
/// says it is not sent again for each second of it (a 5,000-row table sent every second would
/// be work for nothing).
fn left_words(seconds: f64) -> String {
    if seconds.is_finite() && seconds < 60.0 { "under 1 min".to_owned() } else { hours(seconds) }
}

/// The sign-in form. The password field is always empty: Prestissimo keeps what is typed there
/// until it is sent.
pub fn sign_in(form: &SignIn) -> Screen {
    let field = |id: &str, label: &str, value: &str, secret: bool| Field { id: id.into(), label: label.into(), value: value.into(), secret, hint: None };
    let server = Field { hint: Some("https://abs.example.com".into()), ..field("server", "Server", &form.server, false) };
    // While it runs, the message says where: the host from the server field.
    let message = form.message.clone().or_else(|| {
        if form.busy {
            let host = form.server.trim().trim_start_matches("https://").trim_start_matches("http://").split('/').next().unwrap_or("");
            Some(if host.is_empty() { "Signing in...".to_owned() } else { format!("Signing in to {host}...") })
        } else {
            Some("Prestissimo keeps you signed in; your password is never stored.".to_owned())
        }
    });
    Screen {
        body: Body::Form(Form {
            id: SIGN_IN.into(),
            title: "Sign in to Audiobookshelf".into(),
            fields: vec![server, field("username", "Username", &form.username, false), field("password", "Password", "", true)],
            submit: "Sign in".into(),
            message,
            busy: form.busy,
        }),
        ..Screen::default()
    }
}

// ---- the tabs ----

fn home_actions() -> Vec<Action> {
    vec![action('P', "play", true), action('r', "refresh", false), action('X', "sign out", false)]
}

/// The Home tab: a shelf for each of the server's shelves that has books.
pub fn home(ctx: &Ctx, shelves: &[PersonalShelf]) -> Screen {
    let shelves = shelves
        .iter()
        .map(|s| Shelf {
            id: s.id.clone(),
            title: shelf_title(s),
            cards: s
                .books
                .iter()
                .map(|b| {
                    let place = ctx.place(&b.id);
                    let place = place.as_deref();
                    let words = match left(b, place) {
                        Left::Unstarted => hours(b.duration),
                        _ => left_text(b, place),
                    };
                    let progress = place.filter(|_| left(b, place) != Left::Unstarted).map(|p| match left(b, place) {
                        Left::Finished => 1.0,
                        _ => (p.current_time / p.duration.max(b.duration).max(1.0)).clamp(0.0, 1.0) as f32,
                    });
                    Card { id: b.id.clone(), title: b.title.clone(), subtitle: b.authors.join(", "), detail: Some(words), progress, mark: ctx.mark(&b.id) }
                })
                .collect(),
        })
        .collect();
    Screen { tabs: tab_bar(Tab::Home), header: ctx.title("Home", ""), body: Body::Shelves(Shelves { id: HOME.into(), shelves }), actions: ctx.with_library(home_actions()), back: None, loading: false }
}

/// The shelf's title: ours for the server's own shelves, else the server's words.
fn shelf_title(s: &PersonalShelf) -> String {
    match s.id.as_str() {
        "continue-listening" => "Continue Listening".into(),
        "continue-series" => "Continue Series".into(),
        "recently-added" => "Recently Added".into(),
        "listen-again" => "Listen Again".into(),
        "discover" => "Discover".into(),
        _ => s.label.clone(),
    }
}

/// The shelves Home shows, in order: the server's five, then any other it sent.
pub fn home_order(mut shelves: Vec<PersonalShelf>) -> Vec<PersonalShelf> {
    const ORDER: [&str; 5] = ["continue-listening", "continue-series", "recently-added", "listen-again", "discover"];
    let rank = |s: &PersonalShelf| ORDER.iter().position(|id| *id == s.id).unwrap_or(ORDER.len());
    shelves.sort_by_key(rank);
    shelves
}

fn library_actions(sort: Sort) -> Vec<Action> {
    vec![action('P', "play", true), action('s', &format!("sort: {}", sort.label()), false), action('r', "refresh", false), action('X', "sign out", false)]
}

/// The Library tab: every book, in the order of `sort`. A row is the book's id, searched by its
/// cells (title, author and series): a row carries no search text of its own, so 5,000 of them
/// are no larger on the wire than they must be.
///
/// The search is the plugin's (`Search::Remote`): with a query, [`library_search`] answers it.
pub fn library_table(ctx: &Ctx, lib: &Library, sort: Sort) -> Screen {
    let rows = lib.order(sort).iter().map(|&i| book_row(ctx, lib, i)).collect();
    Screen {
        tabs: tab_bar(Tab::Library),
        header: ctx.title("Library", &counted(lib.books.len(), "book", "books")),
        body: Body::List(List { id: LIBRARY.into(), sections: vec![Section { title: None, rows }], search: Search::Remote, cursor: None, columns: library_columns(), mark_width: Some(MARKS), none_found: None, empty: vec!["Books added on the server".into(), "show here after r".into()] }),
        actions: ctx.with_library(library_actions(sort)),
        back: None,
        loading: false,
    }
}

fn library_columns() -> Vec<Column> {
    vec![fill("Title"), fill("Author"), fill("Series"), right("Length", 11), right("Left", 15)]
}

/// A book's row in the Library's table.
fn book_row(ctx: &Ctx, lib: &Library, i: u32) -> Row {
    let (b, f) = (&lib.books[i as usize], &lib.facts[i as usize]);
    Row {
        id: b.id.clone(),
        mark: ctx.mark(&b.id),
        cells: vec![b.title.clone(), f.author.clone(), f.series.clone(), f.length.clone(), left_text(b, ctx.place(&b.id).as_deref())],
        ..Row::default()
    }
}

/// The most rows a section of a search shows: a one-letter query matches nearly every book, and
/// three sections of 5,000 rows are never sent for a key.
pub const SEARCH_ROWS: usize = 500;

/// The Library tab while its search box holds `query`: "Books" (title matches, in the sort's
/// order), "Series" (each matching series' books in reading order, as "#n Title") and "Authors"
/// (each matching author's books, by series and then title), each of at most [`SEARCH_ROWS`]
/// rows. The title row counts them ("3 books · 1 series · 1 author", or "no matches").
pub fn library_search(ctx: &Ctx, lib: &Library, sort: Sort, query: &str) -> Screen {
    let found = lib.search(sort, query);
    let books: Vec<Row> = found.books.iter().take(SEARCH_ROWS).map(|&i| book_row(ctx, lib, i)).collect();
    let mut in_series = Vec::new();
    'series: for &s in &found.series {
        let group = &lib.series[s as usize];
        for &i in &group.books {
            if in_series.len() >= SEARCH_ROWS {
                break 'series;
            }
            let mut row = book_row(ctx, lib, i);
            let title = std::mem::take(&mut row.cells[0]);
            row.cells[0] = match lib.number_in(i, &group.name) {
                Some(n) => format!("#{n} {title}"),
                None => title,
            };
            if let Some(position) = lib.books[i as usize].series.iter().find(|p| p.name == group.name) {
                row.cells[2] = crate::library::series_text(position);
            }
            in_series.push(row);
        }
    }
    let mut by_author = Vec::new();
    // A book is listed once under an author, whatever number of that author's series it is in.
    let mut stamp = vec![0u32; lib.books.len()];
    'authors: for (n, &a) in found.authors.iter().enumerate() {
        let group = &lib.authors[a as usize];
        for &i in group.shelves.iter().flat_map(|(_, books)| books).chain(&group.other) {
            if by_author.len() >= SEARCH_ROWS {
                break 'authors;
            }
            if std::mem::replace(&mut stamp[i as usize], n as u32 + 1) == n as u32 + 1 {
                continue;
            }
            by_author.push(book_row(ctx, lib, i));
        }
    }
    let mut parts = Vec::new();
    for (n, one, many) in [(found.books.len(), "book", "books"), (found.series.len(), "series", "series"), (found.authors.len(), "author", "authors")] {
        if n > 0 {
            parts.push(counted(n, one, many));
        }
    }
    let count = if parts.is_empty() { "no matches".to_owned() } else { parts.join(" · ") };
    let sections: Vec<Section> = [("Books", books), ("Series", in_series), ("Authors", by_author)]
        .into_iter()
        .filter(|(_, rows)| !rows.is_empty())
        .map(|(title, rows)| Section { title: Some(title.into()), rows })
        .collect();
    Screen {
        tabs: tab_bar(Tab::Library),
        header: ctx.title("Library", &count),
        body: Body::List(List { id: LIBRARY.into(), sections, search: Search::Remote, cursor: None, columns: library_columns(), mark_width: Some(MARKS), none_found: Some("No books match".into()), empty: Vec::new() }),
        actions: ctx.with_library(library_actions(sort)),
        back: None,
        loading: false,
    }
}

/// How many of `books` are finished.
fn finished(lib: &Library, books: &[u32], ctx: &Ctx) -> usize {
    books.iter().filter(|&&i| left(&lib.books[i as usize], ctx.place(&lib.books[i as usize].id).as_deref()) == Left::Finished).count()
}

/// The Series tab: every series, with its books and how many are finished.
pub fn series_table(ctx: &Ctx, lib: &Library) -> Screen {
    let rows = lib
        .series
        .iter()
        .map(|s| Row { id: s.name.clone(), cells: vec![s.name.clone(), s.books.len().to_string(), finished(lib, &s.books, ctx).to_string()], ..Row::default() })
        .collect();
    let columns = vec![fill("Series"), right("Books", 7), right("Finished", 10)];
    Screen {
        tabs: tab_bar(Tab::Series),
        header: ctx.title("Series", &counted(lib.series.len(), "series", "series")),
        body: Body::List(List { id: SERIES.into(), sections: vec![Section { title: None, rows }], search: Search::Local, cursor: None, columns, mark_width: None, none_found: None, empty: vec!["Books in a series on the server".into(), "show here after r".into()] }),
        actions: ctx.with_library(vec![action('r', "refresh", false), action('X', "sign out", false)]),
        back: None,
        loading: false,
    }
}

/// A series' page: its books in order, numbered, with the time left in each.
pub fn series_page(ctx: &Ctx, lib: &Library, name: &str, back: &str) -> Screen {
    let Some(group) = lib.series_named(name) else {
        return Screen { tabs: tab_bar(Tab::Series), ..text(Some(ctx.header.to_owned()), "This series is not in the library.", Vec::new(), Some(back)) };
    };
    let rows = group
        .books
        .iter()
        .enumerate()
        .map(|(n, &i)| {
            let (b, f) = (&lib.books[i as usize], &lib.facts[i as usize]);
            let number = lib.number_in(i, name).map_or_else(|| (n + 1).to_string(), str::to_owned);
            Row { id: b.id.clone(), mark: ctx.mark(&b.id), cells: vec![number, b.title.clone(), f.author.clone(), f.length.clone(), left_text(b, ctx.place(&b.id).as_deref())], ..Row::default() }
        })
        .collect();
    let columns = vec![right("#", 6), fill("Title"), fill("Author"), right("Length", 11), right("Left", 15)];
    let done = finished(lib, &group.books, ctx);
    let list = List { id: SERIES_PAGE.into(), sections: vec![Section { title: None, rows }], search: Search::Off, cursor: None, columns, mark_width: Some(MARKS), none_found: None, empty: Vec::new() };
    Screen {
        tabs: tab_bar(Tab::Series),
        header: ctx.title(&format!("Series › {name}"), &counted(group.books.len(), "book", "books")),
        body: Body::Page(Page { title: name.to_owned(), byline: Some(format!("{} books · {done} finished", group.books.len())), list, ..Page::default() }),
        actions: vec![action('P', "play", true), action('X', "sign out", false)],
        back: Some(back.to_owned()),
        loading: false,
    }
}

/// The Authors tab: every author, with the number of books.
pub fn authors_table(ctx: &Ctx, lib: &Library) -> Screen {
    let rows = lib.authors.iter().map(|a| Row { id: a.name.clone(), cells: vec![a.name.clone(), a.books.len().to_string()], ..Row::default() }).collect();
    let columns = vec![fill("Author"), right("Books", 7)];
    Screen {
        tabs: tab_bar(Tab::Authors),
        header: ctx.title("Authors", &counted(lib.authors.len(), "author", "authors")),
        body: Body::List(List { id: AUTHORS.into(), sections: vec![Section { title: None, rows }], search: Search::Local, cursor: None, columns, mark_width: None, none_found: None, empty: vec!["Books added on the server".into(), "show their authors here after r".into()] }),
        actions: ctx.with_library(vec![action('r', "refresh", false), action('X', "sign out", false)]),
        back: None,
        loading: false,
    }
}

/// An author's page: a shelf for each series of theirs, then the other books.
pub fn author_page(ctx: &Ctx, lib: &Library, name: &str, back: &str) -> Screen {
    let Some(group) = lib.author_named(name) else {
        return Screen { tabs: tab_bar(Tab::Authors), ..text(Some(ctx.header.to_owned()), "This author is not in the library.", Vec::new(), Some(back)) };
    };
    let card = |i: u32, number: Option<&str>| {
        let b = &lib.books[i as usize];
        let place = ctx.place(&b.id);
        let place = place.as_deref();
        let words = match left(b, place) {
            Left::Unstarted => hours(b.duration),
            _ => left_text(b, place),
        };
        let title = number.map_or_else(|| b.title.clone(), |n| format!("{n}. {}", b.title));
        Card { id: b.id.clone(), title, subtitle: lib.facts[i as usize].series.clone(), detail: Some(words), progress: None, mark: ctx.mark(&b.id) }
    };
    let mut shelves: Vec<Shelf> = Vec::new();
    // A shelf for each series of theirs, in the series' order. Grouped once, with the library.
    for (si, members) in &group.shelves {
        let series = &lib.series[*si as usize].name;
        let cards = members.iter().map(|&i| card(i, lib.number_in(i, series))).collect();
        shelves.push(Shelf { id: format!("series/{series}"), title: series.clone(), cards });
    }
    let other: Vec<Card> = group.other.iter().map(|&i| card(i, None)).collect();
    if !other.is_empty() {
        shelves.push(Shelf { id: "other".into(), title: if shelves.is_empty() { "Books".into() } else { "Other books".into() }, cards: other });
    }
    Screen {
        tabs: tab_bar(Tab::Authors),
        header: ctx.title(&format!("Authors › {name}"), &counted(group.books.len(), "book", "books")),
        body: Body::Shelves(Shelves { id: AUTHOR.into(), shelves }),
        actions: vec![action('P', "play", true), action('X', "sign out", false)],
        back: Some(back.to_owned()),
        loading: false,
    }
}

/// The Downloads tab: the books on this PC, downloading or stopped, with sizes and progress.
/// The library, once loaded, gives a book's title and authors. `jobs` come in title order (see
/// `DownloadsView::statuses`): nothing sorts here.
pub fn downloads_table(ctx: &Ctx, jobs: &[prestissimo_plugin::DownloadStatus], lib: Option<&Library>) -> Screen {
    use prestissimo_plugin::DownloadState;
    let rows: Vec<Row> = jobs
        .iter()
        .map(|j| {
            let (title, author) = match lib.and_then(|l| l.book(&j.job)) {
                Some(b) => (b.title.clone(), b.authors.join(", ")),
                None => (j.job.clone(), String::new()),
            };
            let state = match (j.state, ctx.failed.get(&j.job)) {
                (DownloadState::Partial, Some(why)) => format!("failed: {why}"),
                (DownloadState::Whole, _) => "downloaded".to_owned(),
                (DownloadState::Active, _) if j.waiting => format!("{}% waiting", percent(j.done, j.total)),
                (DownloadState::Active, _) => format!("{}%", percent(j.done, j.total)),
                (DownloadState::Waiting, _) => "waiting".to_owned(),
                (DownloadState::Partial, None) => format!("stopped {}%", percent(j.done, j.total)),
            };
            Row { id: j.job.clone(), mark: ctx.mark(&j.job), cells: vec![title, author, megabytes(j.total.max(j.done)), state], ..Row::default() }
        })
        .collect();
    // A failed download says why in the State column, which then needs the room.
    let state_width = if ctx.failed.is_empty() { 13 } else { 31 };
    let columns = vec![fill("Book"), fill("Author"), right("Size", 9), right("State", state_width)];
    let count = rows.len();
    let next_step = vec!["D on a book's page".to_owned(), "downloads it".to_owned()];
    let list = List { id: DOWNLOADS.into(), sections: vec![Section { title: None, rows }], search: Search::Local, cursor: None, columns, mark_width: Some(MARKS), none_found: None, empty: next_step };
    Screen {
        tabs: tab_bar(Tab::Downloads),
        header: ctx.title("Downloads", &counted(count, "book", "books")),
        body: Body::List(list),
        actions: ctx.with_library(vec![action('D', "carry on or stop", true), action('x', "remove download", true), action('X', "sign out", false)]),
        back: None,
        loading: false,
    }
}

// ---- a book's page ----

/// The number of the chapter that holds `position`: the one it falls within, or the last one
/// after its end.
pub(crate) fn chapter_index(book: &Book, position: f64) -> Option<usize> {
    let chapters = &book.chapters;
    chapters.iter().position(|c| c.start <= position && position < c.end).or_else(|| chapters.len().checked_sub(1).filter(|&last| position >= chapters[last].end))
}

/// What `P` does on a book's page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayKey {
    /// Plays the book (from the start, when it is finished).
    Play,
    /// Plays on from the place.
    Resume,
}

/// What a book's page says of the place: where the cursor starts, the chapter marked as heard,
/// its status lines, and what `P` does. The page of the book held is shown again when this
/// changes (another chapter, another minute left, play or pause), never for each place heard.
#[derive(Clone, Debug, PartialEq)]
pub struct PagePlace {
    /// The chapter of the place, where the cursor starts: none for a finished book, and for one
    /// not started and not held.
    pub cursor: Option<usize>,
    /// The chapter heard now, with the book's state: `▶` while it plays, `‖` while it is paused.
    /// Only the book held has one.
    pub mark: Option<(usize, Held)>,
    /// "Chapter 2 of 3", "Finished." or nothing.
    pub status: Option<String>,
    /// "30 min left", "finished" or nothing.
    pub left: String,
    /// What `P` does: nothing while the book plays here (Space, the player's own, pauses it).
    pub play: Option<PlayKey>,
}

/// What the page of `summary` says of the place. `held` is the book held, if any (its place is
/// where the player is); `book` is the book in full, once read.
pub fn page_place(summary: &BookSummary, book: Option<&Book>, place: Option<&Progress>, held: Option<HeldBook<'_>>) -> PagePlace {
    let held = held.filter(|h| h.id == summary.id);
    let shown = place_now(&summary.id, place, held.map(|h| h.at));
    let state = left(summary, shown.as_deref());
    let at = shown.as_deref().map_or(0.0, |p| p.current_time);
    let here = book.and_then(|b| chapter_index(b, at));
    let cursor = here.filter(|_| held.is_some() || matches!(state, Left::Left(_)));
    let mark = held.zip(here).map(|(h, i)| (i, h.state));
    let status = match (state, cursor, book) {
        (Left::Finished, _, _) => Some("Finished.".to_owned()),
        (_, Some(i), Some(b)) => Some(format!("Chapter {} of {}", i + 1, b.chapters.len())),
        _ => None,
    };
    let left = match state {
        Left::Finished => "finished".to_owned(),
        Left::Left(seconds) => format!("{} left", left_words(seconds)),
        Left::Unstarted => String::new(),
    };
    let play = match held.map(|h| h.state) {
        Some(Held::Playing) => None,
        Some(Held::Paused) if state == Left::Finished => Some(PlayKey::Play),
        Some(Held::Paused) => Some(PlayKey::Resume),
        None if matches!(state, Left::Left(_)) => Some(PlayKey::Resume),
        None => Some(PlayKey::Play),
    };
    PagePlace { cursor, mark, status, left, play }
}

/// The time left in the book as the plugin's screens say it: "30 min left", "finished" or
/// nothing. `held` is the book held, if any.
pub fn left_now(summary: &BookSummary, place: Option<&Progress>, held: Option<HeldBook<'_>>) -> String {
    let held = held.filter(|h| h.id == summary.id);
    left_text(summary, place_now(&summary.id, place, held.map(|h| h.at)).as_deref())
}

fn blank(id: &str) -> Progress {
    Progress { item_id: id.into(), current_time: 0.0, duration: 0.0, progress: 0.0, is_finished: false, finished_at_ms: None, started_at_ms: None, last_update_ms: 0, hidden_from_continue_listening: false }
}

/// The row of a book with no chapters: the whole book as one, played from the place by Enter.
pub const WHOLE: &str = "whole";

/// The keys of a book's page, once: each key, its word in the hint row and its words in the
/// action line, so the two cannot disagree. `D` starts, carries on, stops or cancels a download
/// and never removes; `x` removes it, whenever something of the book is on this PC.
fn page_keys(play: Option<PlayKey>, here: OnThisPc) -> Vec<(char, &'static str, &'static str)> {
    let mut keys = Vec::new();
    match play {
        Some(PlayKey::Resume) => keys.push(('P', "resume", "▶ Resume (P)")),
        Some(PlayKey::Play) => keys.push(('P', "play", "▶ Play (P)")),
        None => {}
    }
    match here {
        OnThisPc::Nothing => keys.push(('D', "download", "↓ Download (D)")),
        OnThisPc::Partial(_) => keys.push(('D', "carry on", "↓ Carry on (D)")),
        OnThisPc::Downloading { .. } => keys.push(('D', "stop download", "↓ Stop download (D)")),
        OnThisPc::Waiting => keys.push(('D', "cancel download", "↓ Cancel download (D)")),
        OnThisPc::Whole => {}
    }
    if here != OnThisPc::Nothing {
        keys.push(('x', "remove download", "✕ Remove download (x)"));
    }
    keys
}

/// What a book's page is built from.
pub struct BookPage<'a> {
    pub account: &'a str,
    pub summary: &'a BookSummary,
    /// The book in full, once read.
    pub book: Option<&'a Book>,
    pub place: Option<&'a Progress>,
    /// The book held, if any (this page's or another's).
    pub held: Option<HeldBook<'a>>,
    pub here: OnThisPc,
    pub back: &'a str,
    pub tab: Tab,
    /// Why the chapters could not be read, when they could not.
    pub failure: Option<&'a str>,
}

/// A book's page: its byline, its facts, what of it is on this PC, and its chapters with the
/// place marked. Shown at once from what the library knows of the book (`book` is `None`; no list
/// is drawn then), and again with its chapters when they are read.
pub fn book_page(page: &BookPage) -> Screen {
    let BookPage { account, summary: s, book, place, held, here, back, tab, failure } = *page;
    let mut byline = s.authors.join(", ");
    if !s.narrators.is_empty() {
        byline.push_str(&format!(" · read by {}", s.narrators.join(", ")));
    }
    if let Some(series) = s.series.first() {
        byline.push_str(&format!(" · {}", crate::library::series_text(series)));
    }
    if let Some(year) = book.and_then(|b| b.published_year.as_deref()) {
        byline.push_str(&format!(" · {year}"));
    }
    let held = held.filter(|h| h.id == s.id);
    let PagePlace { cursor, mark, status, left: left_words, play } = page_place(s, book, place, held);
    // A read that failed says so where the place would be; until the chapters are read, the page
    // says that.
    let status = match failure {
        Some(why) => Some(format!("The chapters could not be read: {}.", why.trim_end_matches('.'))),
        None => status.or_else(|| book.is_none().then(|| "Reading the chapters...".to_owned())),
    };
    let mut facts = vec![hours(s.duration)];
    let chapters = book.map_or(s.num_chapters as usize, |b| b.chapters.len());
    if chapters > 0 {
        facts.push(format!("{chapters} chapters"));
    }
    if !left_words.is_empty() {
        facts.push(left_words);
    }
    let size: u64 = book.map_or(0, |b| b.audio_files.iter().map(|f| f.size).sum());
    // What is on this PC, as a fact; the keys are in the action line and the hint row.
    match here {
        OnThisPc::Whole => facts.push("downloaded".to_owned()),
        OnThisPc::Downloading { done, total, waiting } => {
            let tail = if waiting { ", waiting for the server" } else { "" };
            facts.push(format!("downloading {}% ({} of {}){tail}", percent(done, total), megabytes(done), megabytes(total.max(size))))
        }
        OnThisPc::Waiting => facts.push("waiting to download".to_owned()),
        OnThisPc::Partial(bytes) => facts.push(format!("download stopped at {} of {}", megabytes(bytes), megabytes(size.max(bytes)))),
        OnThisPc::Nothing => {}
    }
    let keys = page_keys(play, here);
    let action_line = (!keys.is_empty()).then(|| keys.iter().map(|k| k.2).collect::<Vec<_>>().join("   "));
    // No rows to show until the chapters are read: the list has no sections at all then. A book
    // with no chapters is one row, the whole book.
    let sections = match book {
        None => Vec::new(),
        Some(b) if b.chapters.is_empty() => {
            let row = Row { id: WHOLE.into(), cells: vec!["1".into(), s.title.clone(), clock(s.duration)], mark: held.map(|h| h.state.mark().to_owned()), ..Row::default() };
            vec![Section { title: None, rows: vec![row] }]
        }
        Some(b) => {
            let rows = b
                .chapters
                .iter()
                .enumerate()
                .map(|(i, c)| Row { id: i.to_string(), cells: vec![(i + 1).to_string(), c.title.clone(), clock(c.end - c.start)], mark: mark.filter(|m| m.0 == i).map(|m| m.1.mark().to_owned()), ..Row::default() })
                .collect();
            vec![Section { title: None, rows }]
        }
    };
    let list_cursor = book.map(|b| if b.chapters.is_empty() { WHOLE.to_owned() } else { cursor.unwrap_or(0).to_string() });
    let columns = vec![right("#", 5), fill("Chapter"), right("Length", 9)];
    let list = List { id: format!("{BOOK_LIST}{}", s.id), sections, search: Search::Off, cursor: list_cursor, columns, mark_width: Some(MARKS), none_found: None, empty: Vec::new() };
    let mut actions: Vec<Action> = keys.iter().map(|k| action(k.0, k.1, false)).collect();
    if failure.is_some() {
        actions.push(action('r', "try again", false));
    }
    Screen {
        tabs: tab_bar(tab),
        header: Some(title_row(&format!("{} › {}", tab.title(), s.title), "", account)),
        body: Body::Page(Page { title: s.title.clone(), byline: Some(byline), info: vec![facts.join(" · ")], actions: action_line, status, list }),
        actions,
        back: Some(back.to_owned()),
        loading: false,
    }
}

/// The percentage in steps of ten: what a library mark shows.
pub fn tens(done: u64, total: u64) -> u64 {
    percent(done, total) / 10 * 10
}

fn percent(done: u64, total: u64) -> u64 {
    if total == 0 {
        0
    } else {
        (done.saturating_mul(100) / total).min(100)
    }
}

/// A size as "713 MB" or "1.4 GB".
pub fn megabytes(bytes: u64) -> String {
    let mb = bytes as f64 / 1_000_000.0;
    if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1000.0)
    } else {
        format!("{mb:.0} MB")
    }
}

/// A length as "57 h 27 min", "45 min" or "30 s".
pub fn hours(seconds: f64) -> String {
    let s = if seconds.is_finite() { seconds.max(0.0) as u64 } else { 0 };
    match (s / 3600, s / 60 % 60) {
        (0, 0) => format!("{s} s"),
        (0, m) => format!("{m} min"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// Seconds as `m:ss`, or `h:mm:ss` from an hour on.
pub fn clock(seconds: f64) -> String {
    let t = if seconds.is_finite() && seconds > 0.0 { seconds as u64 } else { 0 };
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_and_sizes_read_as_before() {
        assert_eq!(hours(206_820.0), "57 h 27 min");
        assert_eq!(hours(2_700.0), "45 min");
        assert_eq!(hours(30.0), "30 s");
        assert_eq!(left_words(59.9), "under 1 min", "the last minute is one word, so it is sent once");
        assert_eq!(left_words(60.0), "1 min");
        assert_eq!(left_words(5_400.0), "1 h 30 min");
        assert_eq!(hours(f64::NAN), "0 s");
        assert_eq!(megabytes(713_000_000), "713 MB");
        assert_eq!(megabytes(1_400_000_000), "1.4 GB");
        assert_eq!(clock(1000.5), "16:40");
        assert_eq!(clock(3_725.0), "1:02:05");
        assert_eq!(header("alice", "https://books.example/abs", false, false), "alice · books.example/abs");
        assert_eq!(header("alice", "https://books.example", true, true), "alice · books.example · local network, http");
        assert_eq!(header("alice", "https://books.example", true, false), "alice · books.example · local network");
    }

    #[test]
    fn tabs_have_their_numbers() {
        assert_eq!(Tab::ALL.map(Tab::key), ['1', '2', '3', '4', '5']);
        assert_eq!(Tab::from_key('3'), Some(Tab::Series));
        assert_eq!(Tab::from_key('9'), None);
        let bar = tab_bar(Tab::Authors);
        assert_eq!(bar.iter().filter(|t| t.selected).map(|t| t.label.as_str()).collect::<Vec<_>>(), ["Authors"]);
        assert_eq!(bar.iter().map(|t| t.key).collect::<String>(), "12345");
    }
}
