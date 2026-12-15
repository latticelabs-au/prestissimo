//! The plugin's screens, as Prestissimo's building blocks: the sign-in form, the library, a book's
//! page, and a line of text while something loads. Each is a plain function of the worker's state;
//! the worker shows the result with `Host::show`.
//!
//! - The library is one list (`library`) that Prestissimo searches as the user types. "Continue
//!   Listening" rows are `c/<book id>` and search nothing, so a search finds each book once, in
//!   "All Books" (by title; its rows are the book ids, and search the title, authors, narrators
//!   and series).
//! - A book's page lists its chapters (`book/<book id>`, rows by number), with the place marked.

use crate::abs::{Book, BookSummary, Progress};
use prestissimo_plugin::{Action, Body, Field, Form, Line, List, Page, Row, Screen, Search, Section, Span, Tone};
use std::collections::HashMap;

/// The sign-in form's id.
pub const SIGN_IN: &str = "sign-in";
/// The library list's id.
pub const LIBRARY: &str = "library";
/// A book page's chapter list's id is this, then the book's id.
pub const BOOK_LIST: &str = "book/";
/// A Continue Listening row's id is this, then the book's id.
pub const CONTINUING: &str = "c/";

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
    /// The library's mark for it, before the book's status.
    pub fn mark(self) -> Option<&'static str> {
        match self {
            OnThisPc::Nothing => None,
            OnThisPc::Whole => Some("↓"),
            OnThisPc::Partial(_) => Some("↓ stopped"),
            OnThisPc::Downloading { .. } => Some("↓ downloading"),
            OnThisPc::Waiting => Some("↓ waiting"),
        }
    }
}

/// The library as read from the server, ready to show: each row's words are made once, as it
/// loads, so showing it again (a mark changed) only copies them.
#[derive(Clone, Debug, Default)]
pub struct Shelf {
    /// The Continue Listening shelf, most recent first.
    pub continuing: Vec<BookSummary>,
    /// Every book, by title.
    pub books: Vec<BookSummary>,
    /// The user's place in each book started, by book id.
    pub places: HashMap<String, Progress>,
    /// Each Continue Listening row's text and status.
    continuing_rows: Vec<(String, String)>,
    /// Each book's row text and status, and its title, authors, narrators and series for a local
    /// search.
    book_rows: Vec<(String, String, String)>,
}

impl Shelf {
    pub fn new(continuing: Vec<BookSummary>, mut books: Vec<BookSummary>, places: HashMap<String, Progress>) -> Shelf {
        books.sort_by_cached_key(|b| b.title.to_lowercase());
        let words = |b: &BookSummary| (row_text(b), status(b, places.get(&b.id)));
        let continuing_rows = continuing.iter().map(words).collect();
        let book_rows = books
            .iter()
            .map(|b| {
                let series: Vec<&str> = b.series.iter().map(|s| s.name.as_str()).collect();
                let (text, status) = words(b);
                (text, status, format!("{} {} {} {}", b.title, b.authors.join(" "), b.narrators.join(" "), series.join(" ")))
            })
            .collect();
        Shelf { continuing, books, places, continuing_rows, book_rows }
    }

    /// A book of the library, by id.
    pub fn book(&self, id: &str) -> Option<&BookSummary> {
        self.books.iter().chain(&self.continuing).find(|b| b.id == id)
    }
}

/// The header of every screen once signed in: whose library, on which server.
pub fn header(username: &str, server: &str) -> String {
    let host = server.split("://").nth(1).unwrap_or(server);
    format!("{username} · {host}")
}

fn line(text: &str, tone: Tone) -> Line {
    Line { spans: vec![Span { text: text.into(), tone }] }
}

fn action(key: char, label: &str, on_row: bool) -> Action {
    Action { key, label: label.into(), on_row }
}

/// One line of text, while something loads.
pub fn text(header: Option<String>, text: &str, actions: Vec<Action>, back: Option<&str>) -> Screen {
    Screen { header, body: Body::Text(vec![line(text, Tone::Muted)]), actions, back: back.map(str::to_owned) }
}

/// The library's own actions.
fn library_actions() -> Vec<Action> {
    vec![action('P', "play", true), action('r', "refresh", false), action('X', "sign out", false)]
}

/// The library while it loads.
pub fn library_loading(header: Option<String>) -> Screen {
    let mut actions = library_actions();
    actions.remove(0);
    text(header, "Loading your books...", actions, None)
}

/// The sign-in form. The password field is always empty: Prestissimo keeps what is typed there
/// until it is sent.
pub fn sign_in(form: &SignIn) -> Screen {
    let field = |id: &str, label: &str, value: &str, secret: bool| Field { id: id.into(), label: label.into(), value: value.into(), secret };
    let message = form.message.clone().or_else(|| (!form.busy).then(|| "Prestissimo keeps you signed in; your password is never stored.".to_owned()));
    Screen {
        header: None,
        body: Body::Form(Form {
            id: SIGN_IN.into(),
            title: "Sign in to Audiobookshelf".into(),
            fields: vec![field("server", "Server", &form.server, false), field("username", "Username", &form.username, false), field("password", "Password", "", true)],
            submit: "Sign in".into(),
            message,
            busy: form.busy,
        }),
        actions: Vec::new(),
        back: None,
    }
}

/// A book's status in the library: finished, the time left, or its length.
fn status(book: &BookSummary, place: Option<&Progress>) -> String {
    match place {
        Some(p) if p.is_finished => "finished".to_owned(),
        Some(p) if p.current_time > 0.0 => format!("{} left", hours((p.duration.max(book.duration) - p.current_time).max(0.0))),
        _ => hours(book.duration),
    }
}

/// A book's row text: its title and authors.
fn row_text(book: &BookSummary) -> String {
    if book.authors.is_empty() {
        book.title.clone()
    } else {
        format!("{} · {}", book.title, book.authors.join(", "))
    }
}

/// A book's row: its text, its download mark and status on the right, and `▶` on the book
/// playing.
fn row(id: String, book: &BookSummary, (text, status): (&str, &str), playing: Option<&str>, mark: &impl Fn(&str) -> Option<&'static str>, search: String) -> Row {
    let detail = match mark(&book.id) {
        Some(mark) => format!("{mark}  {status}"),
        None => status.to_owned(),
    };
    let mark = (playing == Some(book.id.as_str())).then(|| "▶".to_owned());
    Row { id, text: text.to_owned(), detail: Some(detail), mark, dim: false, search: Some(search) }
}

/// The library: Continue Listening, then every book. `playing` is the book playing; `mark` gives
/// a book's download mark.
pub fn library(header: &str, shelf: &Shelf, playing: Option<&str>, mark: impl Fn(&str) -> Option<&'static str>) -> Screen {
    let mut sections = Vec::with_capacity(2);
    if !shelf.continuing.is_empty() {
        let rows = shelf.continuing.iter().zip(&shelf.continuing_rows).map(|(b, (text, status))| row(format!("{CONTINUING}{}", b.id), b, (text, status), playing, &mark, String::new())).collect();
        sections.push(Section { title: Some("Continue Listening".into()), rows });
    }
    let rows = shelf.books.iter().zip(&shelf.book_rows).map(|(b, (text, status, search))| row(b.id.clone(), b, (text, status), playing, &mark, search.clone())).collect();
    sections.push(Section { title: Some("All Books".into()), rows });
    Screen {
        header: Some(header.to_owned()),
        body: Body::List(List { id: LIBRARY.into(), sections, search: Search::Local, cursor: None }),
        actions: library_actions(),
        back: None,
    }
}

/// The number of the chapter that holds `position`: the one it falls within, or the last one
/// after its end.
pub(crate) fn chapter_index(book: &Book, position: f64) -> Option<usize> {
    let chapters = &book.chapters;
    chapters.iter().position(|c| c.start <= position && position < c.end).or_else(|| chapters.len().checked_sub(1).filter(|&last| position >= chapters[last].end))
}

/// What a book's page says of the place: the chapter it marks, its status line, and whether `P`
/// resumes. The page of the book playing is shown again when this changes (another chapter,
/// another minute left), never for each place heard.
#[derive(Clone, Debug, PartialEq)]
pub struct PagePlace {
    pub chapter: Option<usize>,
    pub status: String,
    pub resume: bool,
}

/// What the page of `book` says of the place. `playing_at` is the place while it plays here.
pub fn page_place(book: &Book, playing_at: Option<f64>) -> PagePlace {
    let s = &book.summary;
    let place = playing_at.or(book.progress.as_ref().map(|p| p.current_time)).unwrap_or(0.0);
    let finished = book.progress.as_ref().is_some_and(|p| p.is_finished) && playing_at.is_none();
    let chapter = chapter_index(book, place);
    let status = if finished {
        "Finished.".to_owned()
    } else if place > 0.0 {
        let at = chapter.map(|i| format!("Chapter {} of {}, ", i + 1, book.chapters.len())).unwrap_or_default();
        format!("{at}{} left of {}", hours((s.duration - place).max(0.0)), hours(s.duration))
    } else {
        format!("{} · {} chapters", hours(s.duration), book.chapters.len())
    };
    PagePlace { chapter, status, resume: place > 0.0 && !finished }
}

/// A book's page: its byline, where the user is, what of it is on this PC, and its chapters with
/// the place marked. `playing_at` is the place while it plays here.
pub fn book_page(header: Option<String>, book: &Book, playing_at: Option<f64>, here: OnThisPc) -> Screen {
    let s = &book.summary;
    let mut byline = s.authors.join(", ");
    if !s.narrators.is_empty() {
        byline.push_str(&format!(" · read by {}", s.narrators.join(", ")));
    }
    if let Some(series) = s.series.first() {
        byline.push_str(&format!(" · {}{}", series.name, series.sequence.as_deref().map(|q| format!(" #{q}")).unwrap_or_default()));
    }
    let PagePlace { chapter: current, status: state, resume } = page_place(book, playing_at);
    let size: u64 = book.audio_files.iter().map(|f| f.size).sum();
    let download = match here {
        OnThisPc::Whole => "Downloaded: plays from this PC. D removes the download.".to_owned(),
        OnThisPc::Downloading { done, total } => format!("Downloading {}% ({} of {}). D stops.", percent(done, total), megabytes(done), megabytes(total.max(size))),
        OnThisPc::Waiting => "Waiting to download. D cancels.".to_owned(),
        OnThisPc::Partial(bytes) => format!("Download stopped with {} of {} here. D carries on, x removes it.", megabytes(bytes), megabytes(size.max(bytes))),
        OnThisPc::Nothing => format!("D downloads it ({}) to play from this PC.", megabytes(size)),
    };
    let rows = book
        .chapters
        .iter()
        .enumerate()
        .map(|(i, c)| Row { id: i.to_string(), text: c.title.clone(), detail: Some(clock(c.end - c.start)), mark: (Some(i) == current).then(|| "▶".to_owned()), dim: false, search: None })
        .collect();
    let list = List { id: format!("{BOOK_LIST}{}", s.id), sections: vec![Section { title: None, rows }], search: Search::Off, cursor: current.map(|i| i.to_string()) };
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
        header,
        body: Body::Page(Page { title: s.title.clone(), byline: Some(byline), info: vec![download], status: Some(state), list }),
        actions,
        back: Some("library".into()),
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
        assert_eq!(header("alice", "https://books.example/abs"), "alice · books.example/abs");
    }
}
