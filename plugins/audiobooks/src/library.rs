//! The library as the plugin keeps it once read: every book, and the orders and groups the tabs
//! show (title, author, series, recently added and length; series; authors). All of it is made
//! once, as the books arrive. Showing a tab, sorting it again or opening a page only reads what
//! is here: nothing sorts, groups or folds text for a key or a frame.
//!
//! "Time left" lives here too ([`left`]), so a book reads the same on every screen.

use crate::abs::{BookSummary, Progress, SeriesPosition};
use std::collections::HashMap;

/// Within this many seconds of its end, a book counts as finished: the server's own margin for
/// marking a book finished.
pub const FINISH_MARGIN: f64 = 10.0;

/// Where the user is in a book.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Left {
    /// Not started (or no place worth showing).
    Unstarted,
    /// Finished: marked so on the server, or within [`FINISH_MARGIN`] of the end (or past it).
    Finished,
    /// Seconds left, more than the margin.
    Left(f64),
}

/// Where the user is in `book`, from its `place`. The book's length is the longer of the place's
/// own (0 for a place saved without one) and the book's.
pub fn left(book: &BookSummary, place: Option<&Progress>) -> Left {
    let Some(p) = place else { return Left::Unstarted };
    let total = p.duration.max(book.duration);
    if p.is_finished {
        return Left::Finished;
    }
    if !(p.current_time > 0.0) {
        return Left::Unstarted;
    }
    if !(total > 0.0) {
        // A place in a book whose length nobody knows: there is no time left to say.
        return Left::Unstarted;
    }
    let seconds = total - p.current_time;
    if seconds <= FINISH_MARGIN {
        Left::Finished
    } else {
        Left::Left(seconds)
    }
}

/// How the Library tab is ordered. `s` goes to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    /// By title, ignoring a leading "The" or "A", and numbers as numbers.
    #[default]
    Title,
    Author,
    /// By series, then the number in it; books in no series last.
    Series,
    /// Newest first.
    Added,
    /// Longest first.
    Length,
}

impl Sort {
    pub const ALL: [Sort; 5] = [Sort::Title, Sort::Author, Sort::Series, Sort::Added, Sort::Length];

    pub fn next(self) -> Sort {
        Sort::ALL[(self.index() + 1) % Sort::ALL.len()]
    }

    fn index(self) -> usize {
        Sort::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    /// What the hint row says.
    pub fn label(self) -> &'static str {
        match self {
            Sort::Title => "title",
            Sort::Author => "author",
            Sort::Series => "series",
            Sort::Added => "recently added",
            Sort::Length => "length",
        }
    }
}

/// A book's words, made once.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// The authors, joined.
    pub author: String,
    /// The first series with its number ("Wanderers #1"), or nothing.
    pub series: String,
    /// The book's length ("57 h 27 min").
    pub length: String,
}

/// Every book of one series, in order.
#[derive(Clone, Debug)]
pub struct SeriesGroup {
    pub name: String,
    /// Indexes into [`Library::books`], by number in the series, then title.
    pub books: Vec<u32>,
}

/// Every book of one author, by title.
#[derive(Clone, Debug)]
pub struct AuthorGroup {
    pub name: String,
    pub books: Vec<u32>,
    /// The author's books in each series of theirs: the index into [`Library::series`], and the
    /// books (indexes into [`Library::books`]) in the series' order. By series name.
    pub shelves: Vec<(u32, Vec<u32>)>,
    /// The author's books in no series, by title.
    pub other: Vec<u32>,
}

/// The books, in the orders and groups the tabs need.
#[derive(Clone, Debug, Default)]
pub struct Library {
    pub books: Vec<BookSummary>,
    pub facts: Vec<Facts>,
    by_id: HashMap<String, u32>,
    /// Indexes into `books`, one order per [`Sort`].
    orders: [Vec<u32>; 5],
    pub series: Vec<SeriesGroup>,
    pub authors: Vec<AuthorGroup>,
    series_ix: HashMap<String, u32>,
    author_ix: HashMap<String, u32>,
    /// Folded text for a search, made once with the library: each book's title, and its title
    /// with its authors and series; each series' and each author's name.
    title_fold: Vec<String>,
    book_fold: Vec<String>,
    series_fold: Vec<String>,
    author_fold: Vec<String>,
}

/// What a search of the library found: the books whose title matches, in the order asked for,
/// and the series and authors whose name matches (indexes into [`Library::series`] and
/// [`Library::authors`], in their own order).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub books: Vec<u32>,
    pub series: Vec<u32>,
    pub authors: Vec<u32>,
}

impl Library {
    /// Reads the books once: their words, five orders, the series and the authors. Costs
    /// `O(n log n)` and happens as the books load, never again for a key or a frame.
    pub fn new(books: Vec<BookSummary>) -> Library {
        let facts: Vec<Facts> = books.iter().map(facts).collect();
        let by_id = books.iter().enumerate().map(|(i, b)| (b.id.clone(), i as u32)).collect();
        let title_keys: Vec<String> = books.iter().map(|b| natural_key(&b.title)).collect();
        let order = |keys: Vec<String>| -> Vec<u32> {
            let mut order: Vec<u32> = (0..books.len() as u32).collect();
            order.sort_by(|a, b| keys[*a as usize].cmp(&keys[*b as usize]));
            order
        };
        let by_title = order(title_keys.clone());
        let by_author = order(books.iter().zip(&title_keys).map(|(b, t)| format!("{}\0{}\0{t}", natural_key(b.authors.first().map_or("", String::as_str)), series_key(b))).collect());
        let by_series = order(books.iter().zip(&title_keys).map(|(b, t)| format!("{}\0{t}", series_key(b))).collect());
        let mut by_added: Vec<u32> = (0..books.len() as u32).collect();
        by_added.sort_by(|a, b| books[*b as usize].added_at_ms.cmp(&books[*a as usize].added_at_ms).then_with(|| title_keys[*a as usize].cmp(&title_keys[*b as usize])));
        let mut by_length: Vec<u32> = (0..books.len() as u32).collect();
        by_length.sort_by(|a, b| books[*b as usize].duration.total_cmp(&books[*a as usize].duration).then_with(|| title_keys[*a as usize].cmp(&title_keys[*b as usize])));

        // Series and authors: groups of the books by title order, series then numbered.
        let mut in_series: HashMap<&str, Vec<u32>> = HashMap::new();
        let mut by_author_name: HashMap<&str, Vec<u32>> = HashMap::new();
        for &i in &by_title {
            let book = &books[i as usize];
            let mut seen: Vec<&str> = Vec::new();
            for s in &book.series {
                if !seen.contains(&s.name.as_str()) {
                    seen.push(&s.name);
                    in_series.entry(&s.name).or_default().push(i);
                }
            }
            let mut names: Vec<&str> = Vec::new();
            for a in &book.authors {
                if !names.contains(&a.as_str()) {
                    names.push(a);
                    by_author_name.entry(a).or_default().push(i);
                }
            }
        }
        let mut series: Vec<SeriesGroup> = in_series
            .into_iter()
            .map(|(name, mut members)| {
                // The number in this series, then the title (the order they already are in).
                members.sort_by(|a, b| {
                    let n = |i: &u32| books[*i as usize].series.iter().find(|s| s.name == name).and_then(sequence).unwrap_or(f64::MAX);
                    n(a).total_cmp(&n(b))
                });
                SeriesGroup { name: name.to_owned(), books: members }
            })
            .collect();
        series.sort_by_cached_key(|s| natural_key(&s.name));
        let mut authors: Vec<AuthorGroup> = by_author_name
            .into_iter()
            .map(|(name, members)| {
                let other = members.iter().copied().filter(|&i| books[i as usize].series.is_empty()).collect();
                AuthorGroup { name: name.to_owned(), books: members, shelves: Vec::new(), other }
            })
            .collect();
        authors.sort_by_cached_key(|a| natural_key(&a.name));
        let author_ix: HashMap<String, u32> = authors.iter().enumerate().map(|(i, a)| (a.name.clone(), i as u32)).collect();
        let series_ix: HashMap<String, u32> = series.iter().enumerate().map(|(i, s)| (s.name.clone(), i as u32)).collect();
        // Each author's books by series, once: walk the series in order, and each member goes to
        // each of its authors' shelf for this series. Costs the sum of the series' sizes.
        for (si, group) in series.iter().enumerate() {
            for &i in &group.books {
                let book = &books[i as usize];
                for (n, name) in book.authors.iter().enumerate() {
                    if book.authors[..n].contains(name) {
                        continue;
                    }
                    let Some(&ai) = author_ix.get(name) else { continue };
                    let shelves = &mut authors[ai as usize].shelves;
                    match shelves.last_mut() {
                        Some((last, members)) if *last == si as u32 => members.push(i),
                        _ => shelves.push((si as u32, vec![i])),
                    }
                }
            }
        }
        let title_fold: Vec<String> = books.iter().map(|b| fold_text(&b.title)).collect();
        let book_fold = books
            .iter()
            .zip(&title_fold)
            .map(|(b, t)| {
                let mut key = t.clone();
                for text in b.authors.iter().chain(b.series.iter().map(|s| &s.name)) {
                    key.push(' ');
                    key.push_str(&fold_text(text));
                }
                key
            })
            .collect();
        let series_fold = series.iter().map(|s| fold_text(&s.name)).collect();
        let author_fold = authors.iter().map(|a| fold_text(&a.name)).collect();
        Library { books, facts, by_id, orders: [by_title, by_author, by_series, by_added, by_length], series, authors, series_ix, author_ix, title_fold, book_fold, series_fold, author_fold }
    }

    /// The books, series and authors that match `query`: every word of it appears, case and
    /// accents aside. Books match by title, in `sort` order; a query that matches no title, series
    /// or author on its own (an author and a title together) matches the books whose title,
    /// authors and series together hold it. One pass over the folded text made with the library:
    /// nothing is sorted or folded here but the query.
    pub fn search(&self, sort: Sort, query: &str) -> Found {
        let folded = fold_text(query);
        let words: Vec<&str> = folded.split_whitespace().collect();
        if words.is_empty() {
            return Found::default();
        }
        let has = |key: &str| words.iter().all(|w| key.contains(w));
        let order = self.order(sort);
        let mut found = Found {
            books: order.iter().copied().filter(|&i| has(&self.title_fold[i as usize])).collect(),
            series: (0..self.series.len() as u32).filter(|&s| has(&self.series_fold[s as usize])).collect(),
            authors: (0..self.authors.len() as u32).filter(|&a| has(&self.author_fold[a as usize])).collect(),
        };
        if found == Found::default() {
            found.books = order.iter().copied().filter(|&i| has(&self.book_fold[i as usize])).collect();
        }
        found
    }

    /// A book, by its id.
    pub fn book(&self, id: &str) -> Option<&BookSummary> {
        self.by_id.get(id).map(|&i| &self.books[i as usize])
    }

    /// The indexes of the books in `sort` order.
    pub fn order(&self, sort: Sort) -> &[u32] {
        &self.orders[sort.index()]
    }

    /// The series called `name`.
    pub fn series_named(&self, name: &str) -> Option<&SeriesGroup> {
        self.series_ix.get(name).map(|&i| &self.series[i as usize])
    }

    /// The author called `name`.
    pub fn author_named(&self, name: &str) -> Option<&AuthorGroup> {
        self.author_ix.get(name).map(|&i| &self.authors[i as usize])
    }

    /// A book's number in the series `name`, as the server writes it ("1", "2.5").
    pub fn number_in<'a>(&'a self, book: u32, name: &str) -> Option<&'a str> {
        self.books[book as usize].series.iter().find(|s| s.name == name).and_then(|s| s.sequence.as_deref())
    }
}

fn facts(b: &BookSummary) -> Facts {
    let series = b.series.first().map(|s| series_text(s)).unwrap_or_default();
    Facts {
        author: b.authors.join(", "),
        series,
        length: crate::screens::hours(b.duration),
    }
}

/// "Wanderers #1", or "Wanderers".
pub fn series_text(s: &SeriesPosition) -> String {
    match s.sequence.as_deref() {
        Some(n) => format!("{} #{n}", s.name),
        None => s.name.clone(),
    }
}

/// The number in a series as a number: "2.5" is 2.5, "1-3" is 1, text is none.
pub fn sequence(s: &SeriesPosition) -> Option<f64> {
    let text = s.sequence.as_deref()?;
    let end = text.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(text.len());
    text[..end].parse().ok()
}

/// A series' place in an order: its name, then the number in it, books in no series last.
fn series_key(b: &BookSummary) -> String {
    match b.series.first() {
        Some(s) => format!("0{}\0{:012.3}", natural_key(&s.name), sequence(s).unwrap_or(999_999_999.0)),
        None => "1".to_owned(),
    }
}

/// Text for matching: lower case, accents off, as [`natural_key`] folds, with nothing dropped.
pub fn fold_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        fold_char(c, &mut out);
    }
    out
}

/// A title for sorting, the way Audiobookshelf's `titleIgnorePrefix` reads it: leading
/// punctuation ignored, a leading "the" or "a" dropped, accents folded (as the player's library
/// folds them), lower case, and each run of digits padded so that 2 sorts before 10.
pub fn natural_key(title: &str) -> String {
    let mut folded = String::with_capacity(title.len());
    for c in title.trim().chars() {
        if folded.is_empty() && !c.is_alphanumeric() {
            // Leading punctuation does not count.
            continue;
        }
        fold_char(c, &mut folded);
    }
    let rest = ["the ", "a "].iter().find_map(|article| folded.strip_prefix(article)).unwrap_or(&folded);
    let mut key = String::with_capacity(rest.len() + 8);
    let mut digits = String::new();
    for c in rest.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        pad(&mut key, &mut digits);
        key.push(c);
    }
    pad(&mut key, &mut digits);
    key
}

/// Appends `c` lower case, with an accent on a Latin letter removed. The tables are those the
/// player's library folds with (`prestissimo_library::fold`) for Latin-1 and Latin Extended-A;
/// this crate is MIT and cannot depend on that one.
fn fold_char(c: char, out: &mut String) {
    // U+00C0 to U+00FF. `_` is not a letter; an uppercase code stands for several letters.
    const LATIN1: &[u8; 64] = b"aaaaaaAceeeeiiiidnooooo_ouuuuyTSaaaaaaAceeeeiiiidnooooo_ouuuuyTy";
    // U+0100 to U+017F.
    const EXT_A: &[u8; 128] = b"aaaaaaccccccccddddeeeeeeeeeegggggggghhhhiiiiiiiiiiJJjjkkkllllllllllnnnnnnnnnooooooOOrrrrrrssssssssttttttuuuuuuuuuuuuwwyyyzzzzzzs";
    let code = match c as u32 {
        u @ 0xC0..=0xFF => LATIN1[(u - 0xC0) as usize],
        u @ 0x100..=0x17F => EXT_A[(u - 0x100) as usize],
        _ => {
            out.extend(c.to_lowercase());
            return;
        }
    };
    match code {
        b'a'..=b'z' => out.push(code as char),
        b'A' => out.push_str("ae"),
        b'T' => out.push_str("th"),
        b'S' => out.push_str("ss"),
        b'J' => out.push_str("ij"),
        b'O' => out.push_str("oe"),
        _ => out.extend(c.to_lowercase()),
    }
}

fn pad(key: &mut String, digits: &mut String) {
    if digits.is_empty() {
        return;
    }
    for _ in digits.len()..12 {
        key.push('0');
    }
    key.push_str(digits);
    digits.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(id: &str, title: &str, author: &str, series: Option<(&str, &str)>, duration: f64, added: i64) -> BookSummary {
        BookSummary {
            id: id.into(),
            library_id: "l".into(),
            title: title.into(),
            subtitle: None,
            authors: vec![author.into()],
            narrators: vec![],
            series: series.map(|(n, q)| SeriesPosition { name: n.into(), sequence: Some(q.into()) }).into_iter().collect(),
            duration,
            added_at_ms: added,
            updated_at_ms: 0,
            has_cover: false,
            num_tracks: 1,
            num_chapters: 1,
            missing: false,
        }
    }

    fn ids(lib: &Library, sort: Sort) -> Vec<&str> {
        lib.order(sort).iter().map(|&i| lib.books[i as usize].id.as_str()).collect()
    }

    #[test]
    fn titles_sort_without_a_leading_article_and_with_numbers_as_numbers() {
        let lib = Library::new(vec![
            book("a", "The Zebra", "X", None, 1.0, 1),
            book("b", "A Apple", "X", None, 1.0, 2),
            book("c", "Book 10", "X", None, 1.0, 3),
            book("d", "Book 2", "X", None, 1.0, 4),
            book("e", "Mango", "X", None, 1.0, 5),
            book("f", "Theodore", "X", None, 1.0, 6),
        ]);
        assert_eq!(ids(&lib, Sort::Title), ["b", "d", "c", "e", "f", "a"], "A Apple, Book 2, Book 10, Mango, Theodore, (The) Zebra");
        assert_eq!(ids(&lib, Sort::Added), ["f", "e", "d", "c", "b", "a"], "newest first");
    }

    #[test]
    fn titles_ignore_leading_punctuation_and_fold_accents() {
        let lib = Library::new(vec![
            book("a", "- 01/01", "X", None, 1.0, 1),
            book("b", "[Dramatized Adaptation] Sandworld", "X", None, 1.0, 2),
            book("c", "A Broken Choir", "X", None, 1.0, 3),
            book("d", "\u{c9}clair", "X", None, 1.0, 4),
            book("e", "Zebra", "X", None, 1.0, 5),
            book("f", "Caf\u{e9}", "X", None, 1.0, 6),
            book("g", "Cafe Two", "X", None, 1.0, 7),
        ]);
        // Digits first, then the words: the punctuation and the accents do not count.
        assert_eq!(ids(&lib, Sort::Title), ["a", "c", "f", "g", "b", "d", "e"]);
    }

    #[test]
    fn an_authors_series_are_grouped_once_with_the_library() {
        let lib = Library::new(vec![
            book("1", "Third", "Zed", Some(("Saga", "3")), 300.0, 1),
            book("2", "First", "Zed", Some(("Saga", "1")), 100.0, 2),
            book("3", "Alone", "Zed", None, 200.0, 3),
            book("4", "Other", "Bob", Some(("Saga", "2")), 50.0, 4),
            book("5", "Beta One", "Zed", Some(("Beta", "1")), 50.0, 5),
        ]);
        let zed = lib.author_named("Zed").unwrap();
        let shelves: Vec<(&str, Vec<&str>)> = zed.shelves.iter().map(|(si, m)| (lib.series[*si as usize].name.as_str(), m.iter().map(|&i| lib.books[i as usize].id.as_str()).collect())).collect();
        assert_eq!(shelves, [("Beta", vec!["5"]), ("Saga", vec!["2", "1"])], "only Zed's books, in the series' order");
        assert_eq!(zed.other.iter().map(|&i| lib.books[i as usize].id.as_str()).collect::<Vec<_>>(), ["3"]);
    }

    #[test]
    fn the_other_orders_and_the_groups_are_made_once() {
        let lib = Library::new(vec![
            book("1", "Third", "Zed", Some(("Saga", "3")), 300.0, 1),
            book("2", "First", "Amy", Some(("Saga", "1")), 100.0, 2),
            book("3", "Alone", "Amy", None, 200.0, 3),
            book("4", "Second", "Zed", Some(("Saga", "2")), 50.0, 4),
            book("5", "Other", "Bob", Some(("Beta", "10")), 10.0, 5),
            book("6", "Other Two", "Bob", Some(("Beta", "9")), 10.0, 6),
        ]);
        assert_eq!(ids(&lib, Sort::Series), ["6", "5", "2", "4", "1", "3"], "by series, then the number in it, no series last");
        assert_eq!(ids(&lib, Sort::Author), ["2", "3", "6", "5", "4", "1"].map(|s| s), "Amy (Saga #1, then no series), Bob (Beta 9, 10), Zed (Saga 2, 3)");
        assert_eq!(ids(&lib, Sort::Length), ["1", "3", "2", "4", "5", "6"], "longest first");
        assert_eq!(lib.series.iter().map(|s| (s.name.as_str(), s.books.len())).collect::<Vec<_>>(), [("Beta", 2), ("Saga", 3)]);
        let saga: Vec<&str> = lib.series_named("Saga").unwrap().books.iter().map(|&i| lib.books[i as usize].id.as_str()).collect();
        assert_eq!(saga, ["2", "4", "1"], "in order");
        assert_eq!(lib.authors.iter().map(|a| (a.name.as_str(), a.books.len())).collect::<Vec<_>>(), [("Amy", 2), ("Bob", 2), ("Zed", 2)]);
        assert_eq!(lib.number_in(1, "Saga"), Some("1"));
        assert_eq!(lib.book("3").map(|b| b.title.as_str()), Some("Alone"));
        assert_eq!(lib.facts[0].series, "Saga #3");
    }

    #[test]
    fn time_left_uses_the_longer_length_and_a_book_near_its_end_is_finished() {
        let b = book("a", "A", "X", None, 3600.0, 1);
        let place = |current: f64, duration: f64, finished: bool| Progress {
            item_id: "a".into(),
            current_time: current,
            duration,
            progress: 0.0,
            is_finished: finished,
            finished_at_ms: None,
            started_at_ms: None,
            last_update_ms: 0,
            hidden_from_continue_listening: false,
        };
        // A place saved without its own length: the book's.
        assert_eq!(left(&b, Some(&place(1800.0, 0.0, false))), Left::Left(1800.0));
        // The longer of the two.
        assert_eq!(left(&b, Some(&place(1800.0, 4000.0, false))), Left::Left(2200.0));
        assert_eq!(left(&b, Some(&place(1800.0, 100.0, false))), Left::Left(1800.0));
        // Within the margin, and past the end: finished.
        assert_eq!(left(&b, Some(&place(3595.0, 0.0, false))), Left::Finished);
        assert_eq!(left(&b, Some(&place(3590.0, 0.0, false))), Left::Finished, "at the margin");
        assert_eq!(left(&b, Some(&place(3589.0, 0.0, false))), Left::Left(11.0));
        assert_eq!(left(&b, Some(&place(9999.0, 0.0, false))), Left::Finished, "past the end");
        assert_eq!(left(&b, Some(&place(10.0, 3600.0, true))), Left::Finished, "marked so");
        assert_eq!(left(&b, Some(&place(0.0, 3600.0, false))), Left::Unstarted);
        assert_eq!(left(&b, None), Left::Unstarted);
        // A book whose length nobody knows has no time left to say, never "0 s left".
        let unknown = book("u", "U", "X", None, 0.0, 1);
        assert_eq!(left(&unknown, Some(&place(500.0, 0.0, false))), Left::Unstarted);
    }
}
