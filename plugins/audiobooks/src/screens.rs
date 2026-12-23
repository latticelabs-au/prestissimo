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
    /// Downloading now: bytes so far of the total.
    Downloading { done: u64, total: u64 },
    /// Waiting behind another download.
    Waiting,
}

impl OnThisPc {
    /// The mark a table row carries for it (short: the mark column is narrow), before the
    /// book's own `▶`.
    pub fn mark(self) -> Option<&'static str> {
        match self {
            OnThisPc::Nothing => None,
            OnThisPc::Whole => Some("↓"),
            OnThisPc::Partial(_) => Some("↓ stop"),
            OnThisPc::Downloading { .. } => Some("↓ now"),
            OnThisPc::Waiting => Some("↓ wait"),
        }
    }
}

/// What the screens read, besides the books: the header, the book playing, the user's places and
/// what is on this PC.
pub struct Ctx<'a> {
    pub header: &'a str,
    pub playing: Option<&'a str>,
    pub places: &'a HashMap<String, Progress>,
    pub here: &'a dyn Fn(&str) -> OnThisPc,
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
    /// The title row of a view with its count.
    fn title(&self, title: &str, count: &str) -> Option<String> {
        Some(title_row(title, count, self.header))
    }

    fn mark(&self, id: &str) -> Option<String> {
        if self.playing == Some(id) {
            return Some("▶".to_owned());
        }
        (self.here)(id).mark().map(str::to_owned)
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
        Left::Left(seconds) => format!("{} left", hours(seconds)),
        Left::Unstarted => String::new(),
    }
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
                    let place = ctx.places.get(&b.id);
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
    Screen { tabs: tab_bar(Tab::Home), header: ctx.title("Home", ""), body: Body::Shelves(Shelves { id: HOME.into(), shelves }), actions: home_actions(), back: None, loading: false }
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
pub fn library_table(ctx: &Ctx, lib: &Library, sort: Sort) -> Screen {
    let rows = lib
        .order(sort)
        .iter()
        .map(|&i| {
            let (b, f) = (&lib.books[i as usize], &lib.facts[i as usize]);
            Row {
                id: b.id.clone(),
                mark: ctx.mark(&b.id),
                cells: vec![b.title.clone(), f.author.clone(), f.series.clone(), f.length.clone(), left_text(b, ctx.places.get(&b.id))],
                ..Row::default()
            }
        })
        .collect();
    let columns = vec![fill("Title"), fill("Author"), fill("Series"), right("Length", 11), right("Left", 15)];
    Screen {
        tabs: tab_bar(Tab::Library),
        header: ctx.title("Library", &counted(lib.books.len(), "book", "books")),
        body: Body::List(List { id: LIBRARY.into(), sections: vec![Section { title: None, rows }], search: Search::Local, cursor: None, columns, empty: Vec::new(), mark_width: Some(MARKS) }),
        actions: library_actions(sort),
        back: None,
        loading: false,
    }
}

/// How many of `books` are finished.
fn finished(lib: &Library, books: &[u32], ctx: &Ctx) -> usize {
    books.iter().filter(|&&i| left(&lib.books[i as usize], ctx.places.get(&lib.books[i as usize].id)) == Left::Finished).count()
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
        body: Body::List(List { id: SERIES.into(), sections: vec![Section { title: None, rows }], search: Search::Local, cursor: None, columns, empty: Vec::new(), mark_width: None }),
        actions: vec![action('r', "refresh", false), action('X', "sign out", false)],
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
            Row { id: b.id.clone(), mark: ctx.mark(&b.id), cells: vec![number, b.title.clone(), f.author.clone(), f.length.clone(), left_text(b, ctx.places.get(&b.id))], ..Row::default() }
        })
        .collect();
    let columns = vec![right("#", 6), fill("Title"), fill("Author"), right("Length", 11), right("Left", 15)];
    let done = finished(lib, &group.books, ctx);
    let list = List { id: SERIES_PAGE.into(), sections: vec![Section { title: None, rows }], search: Search::Off, cursor: None, columns, empty: Vec::new(), mark_width: Some(MARKS) };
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
        body: Body::List(List { id: AUTHORS.into(), sections: vec![Section { title: None, rows }], search: Search::Local, cursor: None, columns, empty: Vec::new(), mark_width: None }),
        actions: vec![action('r', "refresh", false), action('X', "sign out", false)],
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
        let place = ctx.places.get(&b.id);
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
            let state = match j.state {
                DownloadState::Whole => "downloaded".to_owned(),
                DownloadState::Active => format!("{}%", percent(j.done, j.total)),
                DownloadState::Waiting => "waiting".to_owned(),
                DownloadState::Partial => format!("stopped {}%", percent(j.done, j.total)),
            };
            Row { id: j.job.clone(), mark: ctx.mark(&j.job), cells: vec![title, author, megabytes(j.total.max(j.done)), state], ..Row::default() }
        })
        .collect();
    let columns = vec![fill("Book"), fill("Author"), right("Size", 9), right("State", 13)];
    let count = rows.len();
    let next_step = vec!["D on a book's page".to_owned(), "downloads it".to_owned()];
    let list = List { id: DOWNLOADS.into(), sections: vec![Section { title: None, rows }], search: Search::Local, cursor: None, columns, empty: next_step, mark_width: Some(MARKS) };
    Screen {
        tabs: tab_bar(Tab::Downloads),
        header: ctx.title("Downloads", &counted(count, "book", "books")),
        body: Body::List(list),
        actions: vec![action('D', "download or stop", true), action('x', "remove", true), action('X', "sign out", false)],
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

/// What a book's page says of the place: the chapter it marks, its status lines, and whether `P`
/// resumes. The page of the book playing is shown again when this changes (another chapter,
/// another minute left), never for each place heard.
#[derive(Clone, Debug, PartialEq)]
pub struct PagePlace {
    pub chapter: Option<usize>,
    /// "Chapter 2 of 3", "Finished." or nothing.
    pub status: Option<String>,
    /// "30 min left", "finished" or nothing.
    pub left: String,
    pub resume: bool,
}

/// What the page of `summary` says of the place. `playing_at` is the place while it plays here;
/// `book` is the book in full, once read.
pub fn page_place(summary: &BookSummary, book: Option<&Book>, place: Option<&Progress>, playing_at: Option<f64>) -> PagePlace {
    // Playing here: the place is where the player is, never finished.
    let shown = match playing_at {
        Some(at) => Some(Progress { current_time: at, is_finished: false, ..place.cloned().unwrap_or_else(|| blank(&summary.id)) }),
        None => place.cloned(),
    };
    let state = left(summary, shown.as_ref());
    let at = shown.as_ref().map_or(0.0, |p| p.current_time);
    let chapter = book.and_then(|b| chapter_index(b, at)).filter(|_| state != Left::Unstarted || playing_at.is_some());
    let status = match (state, chapter, book) {
        (Left::Finished, _, _) => Some("Finished.".to_owned()),
        (_, Some(i), Some(b)) => Some(format!("Chapter {} of {}", i + 1, b.chapters.len())),
        _ => None,
    };
    let left = match state {
        Left::Finished => "finished".to_owned(),
        Left::Left(seconds) => format!("{} left", hours(seconds)),
        Left::Unstarted => String::new(),
    };
    PagePlace { chapter, status, left, resume: matches!(state, Left::Left(_)) }
}

fn blank(id: &str) -> Progress {
    Progress { item_id: id.into(), current_time: 0.0, duration: 0.0, progress: 0.0, is_finished: false, finished_at_ms: None, started_at_ms: None, last_update_ms: 0, hidden_from_continue_listening: false }
}

/// A book's page: its byline, its facts, what of it is on this PC, and its chapters with the
/// place marked. Shown at once from what the library knows of the book (`book` is `None`), and
/// again with its chapters when they are read. `playing_at` is the place while it plays here.
pub fn book_page(account: &str, summary: &BookSummary, book: Option<&Book>, place: Option<&Progress>, playing_at: Option<f64>, here: OnThisPc, back: &str, tab: Tab) -> Screen {
    let s = summary;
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
    let PagePlace { chapter: current, status, left: left_words, resume } = page_place(s, book, place, playing_at);
    // Until the chapters are read, the page says so where the place would be.
    let status = status.or_else(|| book.is_none().then(|| "Reading the chapters...".to_owned()));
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
        OnThisPc::Downloading { done, total } => facts.push(format!("downloading {}% ({} of {})", percent(done, total), megabytes(done), megabytes(total.max(size)))),
        OnThisPc::Waiting => facts.push("waiting to download".to_owned()),
        OnThisPc::Partial(bytes) => facts.push(format!("download stopped at {} of {}", megabytes(bytes), megabytes(size.max(bytes)))),
        OnThisPc::Nothing => {}
    }
    let download = match here {
        OnThisPc::Whole => "↓ Remove download (D)",
        OnThisPc::Downloading { .. } => "↓ Stop download (D)",
        OnThisPc::Waiting => "↓ Cancel download (D)",
        OnThisPc::Partial(_) => "↓ Carry on (D)   ✕ Remove (x)",
        OnThisPc::Nothing => "↓ Download (D)",
    };
    let action_line = format!("▶ {} (P)   {download}", if resume { "Resume" } else { "Play" });
    let rows = book
        .map(|b| {
            b.chapters
                .iter()
                .enumerate()
                .map(|(i, c)| Row { id: i.to_string(), cells: vec![(i + 1).to_string(), c.title.clone(), clock(c.end - c.start)], mark: (Some(i) == current).then(|| "▶".to_owned()), ..Row::default() })
                .collect()
        })
        .unwrap_or_default();
    let columns = vec![right("#", 5), fill("Chapter"), right("Length", 9)];
    let list = List { id: format!("{BOOK_LIST}{}", s.id), sections: vec![Section { title: None, rows }], search: Search::Off, cursor: current.map(|i| i.to_string()), columns, empty: Vec::new(), mark_width: Some(MARKS) };
    let mut actions = vec![action('P', if resume { "resume" } else { "play" }, false)];
    actions.push(action(
        'D',
        match here {
            OnThisPc::Whole => "remove",
            OnThisPc::Downloading { .. } | OnThisPc::Waiting => "stop",
            OnThisPc::Nothing | OnThisPc::Partial(_) => "download",
        },
        false,
    ));
    if here != OnThisPc::Nothing {
        actions.push(action('x', "remove", false));
    }
    Screen {
        tabs: tab_bar(tab),
        header: Some(title_row(&format!("{} › {}", tab.title(), s.title), "", account)),
        body: Body::Page(Page { title: s.title.clone(), byline: Some(byline), info: vec![facts.join(" · ")], actions: Some(action_line), status, list }),
        actions,
        back: Some(back.to_owned()),
        loading: false,
    }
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
