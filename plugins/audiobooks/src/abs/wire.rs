//! The server's answers as it sends them (Audiobookshelf 2.38), and their conversion into the
//! crate's own types. Parsing is lenient where servers differ: a missing field takes its default,
//! a number may come as text and the other way round, and unknown fields are skipped.

use super::error::AbsError;
use super::models::*;
use serde::de::{DeserializeOwned, Deserializer, Visitor};
use serde::Deserialize;
use std::fmt;

// ---------------------------------------------------------------------------------------------
// Lenient field readers
// ---------------------------------------------------------------------------------------------

/// A number that may come as a number, as numeric text, or as null.
fn num<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Option<f64>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a number")
        }
        fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
            Ok(Some(v).filter(|v| v.is_finite()))
        }
        fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
            Ok(Some(v as f64))
        }
        fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
            Ok(Some(v as f64))
        }
        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
            Ok(v.trim().parse::<f64>().ok().filter(|v| v.is_finite()))
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_any(V)
        }
    }
    d.deserialize_any(V)
}

/// Text that may come as text, as a number, or as null.
fn text<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Option<String>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("text")
        }
        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
            Ok(Some(v.to_string()))
        }
        fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
            Ok(Some(v))
        }
        fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
            Ok(Some(v.to_string()))
        }
        fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
            Ok(Some(v.to_string()))
        }
        fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
            Ok(Some(v.to_string()))
        }
        fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
            Ok(Some(v.to_string()))
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_any(V)
        }
    }
    d.deserialize_any(V)
}

/// A flag that may be null (false), a number (not 0) or text ("true", "1").
fn flag<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = bool;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a flag")
        }
        fn visit_bool<E>(self, v: bool) -> Result<bool, E> {
            Ok(v)
        }
        fn visit_i64<E>(self, v: i64) -> Result<bool, E> {
            Ok(v != 0)
        }
        fn visit_u64<E>(self, v: u64) -> Result<bool, E> {
            Ok(v != 0)
        }
        fn visit_f64<E>(self, v: f64) -> Result<bool, E> {
            Ok(v != 0.0)
        }
        fn visit_str<E>(self, v: &str) -> Result<bool, E> {
            Ok(matches!(v.trim(), "true" | "1"))
        }
        fn visit_none<E>(self) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_unit<E>(self) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
            d.deserialize_any(V)
        }
    }
    d.deserialize_any(V)
}

/// A list that may be null (empty).
fn list<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

/// A list of text that may hold nulls or numbers (kept as text) and may itself be null.
fn texts<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    struct T(#[serde(deserialize_with = "text")] Option<String>);
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default().into_iter().filter_map(|t| t.0).collect())
}

fn ms(v: Option<f64>) -> Option<i64> {
    v.map(|v| v as i64)
}

fn nonempty(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

// ---------------------------------------------------------------------------------------------
// Wire shapes
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct LibrariesAnswer {
    #[serde(default, deserialize_with = "list")]
    libraries: Vec<WireLibrary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireLibrary {
    id: String,
    #[serde(default, deserialize_with = "text")]
    name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    media_type: Option<String>,
    #[serde(default, deserialize_with = "num")]
    display_order: Option<f64>,
    #[serde(default, deserialize_with = "num")]
    last_update: Option<f64>,
}

#[derive(Deserialize)]
struct ItemsAnswer {
    #[serde(default, deserialize_with = "list")]
    results: Vec<WireItem>,
    #[serde(default, deserialize_with = "num")]
    total: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireItem {
    id: String,
    #[serde(default, deserialize_with = "text")]
    library_id: Option<String>,
    #[serde(default, deserialize_with = "text")]
    media_type: Option<String>,
    #[serde(default, deserialize_with = "num")]
    added_at: Option<f64>,
    #[serde(default, deserialize_with = "num")]
    updated_at: Option<f64>,
    #[serde(default, deserialize_with = "flag")]
    is_missing: bool,
    #[serde(default, deserialize_with = "flag")]
    is_invalid: bool,
    #[serde(default)]
    media: Option<WireMedia>,
    /// Only with `?include=progress`.
    #[serde(default)]
    user_media_progress: Option<WireProgress>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireMedia {
    #[serde(default)]
    metadata: Option<WireMetadata>,
    #[serde(default, deserialize_with = "text")]
    cover_path: Option<String>,
    #[serde(default, deserialize_with = "num")]
    num_tracks: Option<f64>,
    #[serde(default, deserialize_with = "num")]
    num_chapters: Option<f64>,
    #[serde(default, deserialize_with = "num")]
    duration: Option<f64>,
    /// Expanded only.
    #[serde(default)]
    chapters: Option<Vec<WireChapter>>,
    /// Expanded only.
    #[serde(default)]
    audio_files: Option<Vec<WireAudioFile>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireMetadata {
    #[serde(default, deserialize_with = "text")]
    title: Option<String>,
    #[serde(default, deserialize_with = "text")]
    subtitle: Option<String>,
    /// Minified: names joined with ", ".
    #[serde(default, deserialize_with = "text")]
    author_name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    narrator_name: Option<String>,
    /// Minified: "Name #1, Other #2".
    #[serde(default, deserialize_with = "text")]
    series_name: Option<String>,
    /// Expanded: [{id, name}].
    #[serde(default)]
    authors: Option<Vec<WireNamed>>,
    /// Expanded: names.
    #[serde(default)]
    narrators: Option<Vec<Option<String>>>,
    /// Expanded: [{id, name, sequence}]; one object when the list was filtered by a series.
    #[serde(default)]
    series: Option<SeriesField>,
    #[serde(default, deserialize_with = "texts")]
    genres: Vec<String>,
    #[serde(default, deserialize_with = "text")]
    published_year: Option<String>,
    #[serde(default, deserialize_with = "text")]
    publisher: Option<String>,
    #[serde(default, deserialize_with = "text")]
    description: Option<String>,
    /// Expanded: the description without HTML.
    #[serde(default, deserialize_with = "text")]
    description_plain: Option<String>,
    #[serde(default, deserialize_with = "text")]
    language: Option<String>,
}

#[derive(Deserialize)]
struct WireNamed {
    #[serde(default, deserialize_with = "text")]
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SeriesField {
    Many(Vec<WireSeries>),
    One(WireSeries),
}

#[derive(Deserialize)]
struct WireSeries {
    #[serde(default, deserialize_with = "text")]
    name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    sequence: Option<String>,
}

#[derive(Deserialize)]
struct WireChapter {
    #[serde(default, deserialize_with = "num")]
    id: Option<f64>,
    #[serde(default, deserialize_with = "num")]
    start: Option<f64>,
    #[serde(default, deserialize_with = "num")]
    end: Option<f64>,
    #[serde(default, deserialize_with = "text")]
    title: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAudioFile {
    #[serde(default, deserialize_with = "num")]
    index: Option<f64>,
    #[serde(default, deserialize_with = "text")]
    ino: Option<String>,
    #[serde(default)]
    metadata: Option<WireFileMetadata>,
    #[serde(default, deserialize_with = "num")]
    duration: Option<f64>,
    #[serde(default, deserialize_with = "text")]
    mime_type: Option<String>,
    #[serde(default, deserialize_with = "text")]
    codec: Option<String>,
    #[serde(default, deserialize_with = "flag")]
    exclude: bool,
}

#[derive(Deserialize)]
struct WireFileMetadata {
    #[serde(default, deserialize_with = "text")]
    filename: Option<String>,
    #[serde(default, deserialize_with = "num")]
    size: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireProgress {
    #[serde(default, deserialize_with = "text")]
    library_item_id: Option<String>,
    #[serde(default, deserialize_with = "text")]
    episode_id: Option<String>,
    #[serde(default, deserialize_with = "num")]
    current_time: Option<f64>,
    #[serde(default, deserialize_with = "num")]
    duration: Option<f64>,
    #[serde(default, deserialize_with = "num")]
    progress: Option<f64>,
    #[serde(default, deserialize_with = "flag")]
    is_finished: bool,
    #[serde(default, deserialize_with = "num")]
    finished_at: Option<f64>,
    #[serde(default, deserialize_with = "num")]
    started_at: Option<f64>,
    #[serde(default, deserialize_with = "num")]
    last_update: Option<f64>,
    #[serde(default, deserialize_with = "flag")]
    hide_from_continue_listening: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeAnswer {
    #[serde(default, deserialize_with = "text")]
    username: Option<String>,
    #[serde(default, deserialize_with = "list")]
    media_progress: Vec<WireProgress>,
}

#[derive(Deserialize)]
struct LoginAnswer {
    user: WireUser,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireUser {
    #[serde(default, deserialize_with = "text")]
    username: Option<String>,
    /// The non-expiring token of servers before 2.26 (still sent by later ones).
    #[serde(default, deserialize_with = "text")]
    token: Option<String>,
    #[serde(default, deserialize_with = "text")]
    access_token: Option<String>,
    #[serde(default, deserialize_with = "text")]
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct WireShelf {
    #[serde(default, deserialize_with = "text")]
    id: Option<String>,
    #[serde(default, deserialize_with = "text")]
    label: Option<String>,
    #[serde(default, rename = "type", deserialize_with = "text")]
    kind: Option<String>,
    #[serde(default)]
    entities: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSession {
    id: String,
    #[serde(default, deserialize_with = "text")]
    library_item_id: Option<String>,
    #[serde(default, deserialize_with = "num")]
    current_time: Option<f64>,
    #[serde(default, deserialize_with = "num")]
    duration: Option<f64>,
    #[serde(default, deserialize_with = "text")]
    display_title: Option<String>,
    #[serde(default, deserialize_with = "text")]
    display_author: Option<String>,
    #[serde(default, deserialize_with = "num")]
    play_method: Option<f64>,
    #[serde(default, deserialize_with = "list")]
    audio_tracks: Vec<WireTrack>,
    #[serde(default, deserialize_with = "list")]
    chapters: Vec<WireChapter>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireTrack {
    #[serde(default, deserialize_with = "num")]
    index: Option<f64>,
    #[serde(default, deserialize_with = "num")]
    start_offset: Option<f64>,
    #[serde(default, deserialize_with = "num")]
    duration: Option<f64>,
    #[serde(default, deserialize_with = "text")]
    title: Option<String>,
    #[serde(default, deserialize_with = "text")]
    content_url: Option<String>,
    #[serde(default, deserialize_with = "text")]
    mime_type: Option<String>,
    #[serde(default, deserialize_with = "text")]
    codec: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Conversion
// ---------------------------------------------------------------------------------------------

/// Names joined with ", " (the list answer's `authorName` and `narratorName`).
pub(crate) fn split_names(joined: &str) -> Vec<String> {
    joined.split(", ").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// "Name #1, Other #2.5, Third" (the list answer's `seriesName`).
pub(crate) fn split_series(joined: &str) -> Vec<SeriesPosition> {
    joined
        .split(", ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|part| match part.rsplit_once(" #") {
            Some((name, seq)) if !name.trim().is_empty() && !seq.trim().is_empty() => {
                SeriesPosition { name: name.trim().to_string(), sequence: Some(seq.trim().to_string()) }
            }
            _ => SeriesPosition { name: part.to_string(), sequence: None },
        })
        .collect()
}

fn chapter(c: WireChapter) -> Chapter {
    Chapter {
        id: c.id.unwrap_or(0.0) as i64,
        start: c.start.unwrap_or(0.0),
        end: c.end.unwrap_or(0.0),
        title: c.title.unwrap_or_default(),
    }
}

fn chapters(list: Vec<WireChapter>) -> Vec<Chapter> {
    let mut out: Vec<Chapter> = list.into_iter().map(chapter).collect();
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    // Named once, here, so the page, the play request and the bar all say the same: a title that
    // is only digits is "Chapter 15" (no leading zeros), an empty one "Chapter <its position>".
    for (i, c) in out.iter_mut().enumerate() {
        c.title = chapter_title(&c.title, i + 1);
    }
    out
}

/// A chapter's name as shown: see [`chapters`]. Every other title is kept as the server sent it.
pub(crate) fn chapter_title(title: &str, position: usize) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        format!("Chapter {position}")
    } else if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let number = trimmed.trim_start_matches('0');
        format!("Chapter {}", if number.is_empty() { "0" } else { number })
    } else {
        title.to_owned()
    }
}

fn progress(p: WireProgress, item_id: Option<&str>) -> Option<Progress> {
    let item_id = p.library_item_id.or_else(|| item_id.map(str::to_string))?;
    Some(Progress {
        item_id,
        current_time: p.current_time.unwrap_or(0.0),
        duration: p.duration.unwrap_or(0.0),
        progress: p.progress.unwrap_or(0.0),
        is_finished: p.is_finished,
        finished_at_ms: ms(p.finished_at),
        started_at_ms: ms(p.started_at),
        last_update_ms: ms(p.last_update).unwrap_or(0),
        hidden_from_continue_listening: p.hide_from_continue_listening,
    })
}

/// A library item as a book, or `None` when it is not a book (a podcast).
fn summary(item: &WireItem) -> Option<BookSummary> {
    if item.media_type.as_deref().is_some_and(|t| t != "book") {
        return None;
    }
    let media = item.media.as_ref();
    let meta = media.and_then(|m| m.metadata.as_ref());
    let authors = match meta.and_then(|m| m.authors.as_ref()) {
        Some(list) => list.iter().filter_map(|a| nonempty(a.name.clone())).collect(),
        None => meta.and_then(|m| m.author_name.as_deref()).map(split_names).unwrap_or_default(),
    };
    let narrators = match meta.and_then(|m| m.narrators.as_ref()) {
        Some(list) => list.iter().filter_map(|n| nonempty(n.clone())).collect(),
        None => meta.and_then(|m| m.narrator_name.as_deref()).map(split_names).unwrap_or_default(),
    };
    let series = match meta.and_then(|m| m.series.as_ref()) {
        Some(field) => {
            let list: &[WireSeries] = match field {
                SeriesField::Many(v) => v,
                SeriesField::One(s) => std::slice::from_ref(s),
            };
            list.iter()
                .filter_map(|s| Some(SeriesPosition { name: nonempty(s.name.clone())?, sequence: nonempty(s.sequence.clone()) }))
                .collect()
        }
        None => meta.and_then(|m| m.series_name.as_deref()).map(split_series).unwrap_or_default(),
    };
    Some(BookSummary {
        id: item.id.clone(),
        library_id: item.library_id.clone().unwrap_or_default(),
        title: meta.and_then(|m| m.title.clone()).unwrap_or_default(),
        subtitle: nonempty(meta.and_then(|m| m.subtitle.clone())),
        authors,
        narrators,
        series,
        duration: media.and_then(|m| m.duration).unwrap_or(0.0),
        added_at_ms: ms(item.added_at).unwrap_or(0),
        updated_at_ms: ms(item.updated_at).unwrap_or(0),
        has_cover: media.is_some_and(|m| m.cover_path.as_deref().is_some_and(|p| !p.is_empty())),
        num_tracks: media.and_then(|m| m.num_tracks).unwrap_or(0.0).max(0.0) as u32,
        num_chapters: media.and_then(|m| m.num_chapters).unwrap_or(0.0).max(0.0) as u32,
        missing: item.is_missing || item.is_invalid,
    })
}

fn parse<T: DeserializeOwned>(body: &str, what: &str) -> Result<T, AbsError> {
    serde_json::from_str(body).map_err(|e| AbsError::BadAnswer(format!("{what}: {e}")))
}

/// For answers that carry tokens: the error names the place, never the text around it.
fn parse_quietly<T: DeserializeOwned>(body: &str, what: &str) -> Result<T, AbsError> {
    serde_json::from_str(body).map_err(|e| AbsError::BadAnswer(format!("{what} (line {}, column {})", e.line(), e.column())))
}

// ---------------------------------------------------------------------------------------------
// Answers
// ---------------------------------------------------------------------------------------------

/// `GET /api/libraries`: the book libraries, in the server's order.
pub(crate) fn libraries(body: &str) -> Result<Vec<Library>, AbsError> {
    let answer: LibrariesAnswer = parse(body, "the library list")?;
    let mut out: Vec<Library> = answer
        .libraries
        .into_iter()
        .filter(|l| l.media_type.as_deref().is_none_or(|t| t == "book"))
        .map(|l| Library { id: l.id, name: l.name.unwrap_or_default(), display_order: l.display_order.unwrap_or(0.0) as i64, updated_ms: l.last_update.map(|t| t as i64) })
        .collect();
    out.sort_by_key(|l| l.display_order);
    Ok(out)
}

/// `GET /api/libraries/{id}/items`: one page of books.
pub(crate) fn books_page(body: &str) -> Result<BooksPage, AbsError> {
    let answer: ItemsAnswer = parse(body, "the book list")?;
    let books: Vec<BookSummary> = answer.results.iter().filter_map(summary).collect();
    let total = answer.total.map(|t| t.max(0.0) as usize).unwrap_or(books.len());
    Ok(BooksPage { books, total })
}

/// `GET /api/libraries/{id}/personalized`: the books on the Continue Listening shelf (empty when
/// the shelf is not there: nothing is in progress).
pub(crate) fn continue_listening(body: &str) -> Result<Vec<BookSummary>, AbsError> {
    let shelves: Vec<WireShelf> = parse(body, "the shelves")?;
    let Some(shelf) = shelves.into_iter().find(|s| s.id.as_deref() == Some("continue-listening")) else { return Ok(Vec::new()) };
    if shelf.entities.is_null() {
        return Ok(Vec::new());
    }
    let items: Vec<WireItem> =
        serde_json::from_value(shelf.entities).map_err(|e| AbsError::BadAnswer(format!("the Continue Listening shelf: {e}")))?;
    Ok(items.iter().filter_map(summary).collect())
}

/// `GET /api/libraries/{id}/personalized`: the shelves of books, in the server's order. A shelf
/// of anything but books (series, authors) is left out, and so is one with no books.
pub(crate) fn personalized(body: &str) -> Result<Vec<PersonalShelf>, AbsError> {
    let shelves: Vec<WireShelf> = parse(body, "the shelves")?;
    let mut out = Vec::new();
    for shelf in shelves {
        let (Some(id), true) = (shelf.id, shelf.kind.as_deref().is_none_or(|k| k == "book")) else { continue };
        if shelf.entities.is_null() {
            continue;
        }
        let items: Vec<WireItem> = serde_json::from_value(shelf.entities).map_err(|e| AbsError::BadAnswer(format!("the {id} shelf: {e}")))?;
        let books: Vec<BookSummary> = items.iter().filter_map(summary).collect();
        if !books.is_empty() {
            out.push(PersonalShelf { label: shelf.label.unwrap_or_else(|| id.clone()), id, books });
        }
    }
    Ok(out)
}

/// `GET /api/items/{id}?expanded=1&include=progress`: one book in full.
pub(crate) fn book(body: &str) -> Result<Book, AbsError> {
    let mut item: WireItem = parse(body, "the book")?;
    let summary = summary(&item).ok_or_else(|| AbsError::BadAnswer("the item is not a book".into()))?;
    let progress = item.user_media_progress.take().and_then(|p| progress(p, Some(&summary.id)));
    let media = item.media.take();
    let (meta, chapter_list, files) = match media {
        Some(m) => (m.metadata, m.chapters.unwrap_or_default(), m.audio_files.unwrap_or_default()),
        None => (None, Vec::new(), Vec::new()),
    };
    let mut audio_files: Vec<AudioFile> = files
        .into_iter()
        .filter(|f| !f.exclude)
        .map(|f| AudioFile {
            index: f.index.unwrap_or(0.0) as u32,
            ino: f.ino.unwrap_or_default(),
            filename: f.metadata.as_ref().and_then(|m| m.filename.clone()).unwrap_or_default(),
            duration: f.duration.unwrap_or(0.0),
            mime_type: nonempty(f.mime_type),
            codec: nonempty(f.codec),
            size: f.metadata.as_ref().and_then(|m| m.size).unwrap_or(0.0) as u64,
        })
        .collect();
    audio_files.sort_by_key(|f| f.index);
    let (description, publisher, published_year, genres, language) = match meta {
        Some(m) => (
            nonempty(m.description_plain).or_else(|| nonempty(m.description).map(|d| strip_tags(&d))),
            nonempty(m.publisher),
            nonempty(m.published_year),
            m.genres,
            nonempty(m.language),
        ),
        None => (None, None, None, Vec::new(), None),
    };
    Ok(Book { summary, description, publisher, published_year, genres, language, chapters: chapters(chapter_list), audio_files, progress })
}

/// `GET /api/me`: the username and the user's places in books (podcast episodes left out).
pub(crate) fn me(body: &str) -> Result<(Option<String>, Vec<Progress>), AbsError> {
    let answer: MeAnswer = parse_quietly(body, "the user's details")?;
    let places = answer.media_progress.into_iter().filter(|p| p.episode_id.is_none()).filter_map(|p| progress(p, None)).collect();
    Ok((answer.username, places))
}

/// `GET /api/me/progress/{id}`: the user's place in one book.
pub(crate) fn one_progress(body: &str, item_id: &str) -> Result<Progress, AbsError> {
    let p: WireProgress = parse(body, "the user's place")?;
    progress(p, Some(item_id)).ok_or_else(|| AbsError::BadAnswer("the place names no book".into()))
}

/// `POST /api/items/{id}/play`: the listening session.
pub(crate) fn session(body: &str) -> Result<PlaybackSession, AbsError> {
    let s: WireSession = parse(body, "the listening session")?;
    let mut audio_tracks: Vec<AudioTrack> = s
        .audio_tracks
        .into_iter()
        .map(|t| AudioTrack {
            index: t.index.unwrap_or(0.0) as u32,
            start_offset: t.start_offset.unwrap_or(0.0),
            duration: t.duration.unwrap_or(0.0),
            title: t.title.unwrap_or_default(),
            content_url: t.content_url.unwrap_or_default(),
            mime_type: nonempty(t.mime_type),
            codec: nonempty(t.codec),
        })
        .collect();
    audio_tracks.sort_by(|a, b| a.start_offset.total_cmp(&b.start_offset));
    Ok(PlaybackSession {
        id: s.id,
        item_id: s.library_item_id.unwrap_or_default(),
        current_time: s.current_time.unwrap_or(0.0),
        duration: s.duration.unwrap_or(0.0),
        display_title: s.display_title.unwrap_or_default(),
        display_author: s.display_author.unwrap_or_default(),
        play_method: s.play_method.unwrap_or(0.0) as u32,
        audio_tracks,
        chapters: chapters(s.chapters),
    })
}

/// The tokens in a sign-in or renewal answer.
pub(crate) struct Tokens {
    pub username: Option<String>,
    pub access: Option<String>,
    pub refresh: Option<String>,
    /// The non-expiring token servers before 2.26 hand out.
    pub legacy: Option<String>,
}

/// `POST /login` and `POST /auth/refresh`: `{"user": {"accessToken", "refreshToken", "token", ...}}`.
pub(crate) fn tokens(body: &str) -> Result<Tokens, AbsError> {
    let answer: LoginAnswer = parse_quietly(body, "the sign-in answer")?;
    let u = answer.user;
    Ok(Tokens { username: nonempty(u.username), access: nonempty(u.access_token), refresh: nonempty(u.refresh_token), legacy: nonempty(u.token) })
}

/// The server's error text: the `error` or `message` of a JSON answer, or the text itself.
pub(crate) fn error_message(body: &str) -> Option<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
            let field = v.get("error").or_else(|| v.get("message")).and_then(|m| m.as_str());
            return field.map(|m| super::util::clip(m, 200));
        }
    }
    if trimmed.starts_with('<') {
        return None; // an HTML page says nothing useful in one line
    }
    Some(super::util::clip(trimmed, 200))
}

/// HTML to plain text, roughly: tags dropped, line breaks kept, the common entities decoded.
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut tag = String::new();
    for c in html.chars() {
        match (in_tag, c) {
            (false, '<') => {
                in_tag = true;
                tag.clear();
            }
            (true, '>') => {
                in_tag = false;
                let name = tag.trim_start_matches('/').split([' ', '/']).next().unwrap_or("").to_ascii_lowercase();
                if matches!(name.as_str(), "br" | "p" | "div" | "li") && !out.ends_with('\n') && !out.is_empty() {
                    out.push('\n');
                }
            }
            (true, c) => tag.push(c),
            (false, c) => out.push(c),
        }
    }
    let out = out.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&nbsp;", " ");
    out.trim().to_string()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A list answer of `n` books shaped like Audiobookshelf 2.38's minified items, with a
    /// description of realistic length in each (the list carries it, so parsing pays for it).
    pub fn items_answer(n: usize, page: usize, limit: usize) -> String {
        let description = "A long description of the book, as publishers write them, with <b>some markup</b> and several sentences. ".repeat(8);
        let mut results = Vec::with_capacity(n);
        for i in 0..n {
            let g = page * limit + i;
            results.push(serde_json::json!({
                "id": format!("li-{g:06}"),
                "ino": format!("{}", 1_000_000 + g),
                "oldLibraryItemId": null,
                "libraryId": "lib-books",
                "folderId": "fol-1",
                "path": format!("/audiobooks/Author {}/Book {g}", g % 700),
                "relPath": format!("Author {}/Book {g}", g % 700),
                "isFile": false,
                "mtimeMs": 1_700_000_000_000i64 + g as i64,
                "ctimeMs": 1_700_000_000_000i64 + g as i64,
                "birthtimeMs": 0,
                "addedAt": 1_700_000_000_000i64 + g as i64 * 1000,
                "updatedAt": 1_700_000_100_000i64 + g as i64,
                "isMissing": g % 97 == 0,
                "isInvalid": false,
                "mediaType": "book",
                "media": {
                    "id": format!("bk-{g:06}"),
                    "metadata": {
                        "title": format!("Book number {g}"),
                        "titleIgnorePrefix": format!("Book number {g}"),
                        "subtitle": if g % 3 == 0 { serde_json::Value::from(format!("Subtitle {g}")) } else { serde_json::Value::Null },
                        "authorName": format!("Author {}, Co Author {}", g % 700, g % 13),
                        "authorNameLF": format!("{}, Author, {}, Co Author", g % 700, g % 13),
                        "narratorName": format!("Narrator {}", g % 300),
                        "seriesName": if g % 2 == 0 { format!("Saga {} #{}", g % 40, g % 9 + 1) } else { String::new() },
                        "genres": ["Fantasy", "Adventure"],
                        "publishedYear": "2019",
                        "publishedDate": null,
                        "publisher": "A Publisher",
                        "description": description,
                        "isbn": null,
                        "asin": "B000000000",
                        "language": "English",
                        "explicit": false,
                        "abridged": false
                    },
                    "coverPath": if g % 5 == 0 { serde_json::Value::Null } else { serde_json::Value::from(format!("/metadata/items/li-{g}/cover.jpg")) },
                    "tags": ["tag"],
                    "numTracks": if g % 211 == 0 { 0 } else { 1 + g % 30 },
                    "numAudioFiles": 1 + g % 30,
                    "numChapters": 10 + g % 40,
                    "duration": 3600.5 + g as f64,
                    "size": 400_000_000u64 + g as u64,
                    "ebookFormat": null
                },
                "numFiles": 3,
                "size": 400_000_000u64 + g as u64
            }));
        }
        serde_json::json!({
            "results": results,
            "total": 5_000,
            "limit": limit.to_string(),
            "page": page.to_string(),
            "sortBy": "addedAt",
            "sortDesc": false,
            "mediaType": "book",
            "minified": true,
            "collapseseries": false,
            "include": "",
            "offset": page * limit
        })
        .to_string()
    }

    #[test]
    fn a_minified_list_item_becomes_a_book_summary() {
        let page = books_page(&items_answer(3, 0, 3)).unwrap();
        assert_eq!(page.total, 5_000);
        let b = &page.books[0];
        assert_eq!(b.id, "li-000000");
        assert_eq!(b.library_id, "lib-books");
        assert_eq!(b.title, "Book number 0");
        assert_eq!(b.subtitle.as_deref(), Some("Subtitle 0"));
        assert_eq!(b.authors, ["Author 0", "Co Author 0"]);
        assert_eq!(b.narrators, ["Narrator 0"]);
        assert_eq!(b.series, [SeriesPosition { name: "Saga 0".into(), sequence: Some("1".into()) }]);
        assert_eq!(b.duration, 3600.5);
        assert_eq!(b.added_at_ms, 1_700_000_000_000);
        assert!(!b.has_cover, "coverPath null");
        assert!(b.missing, "isMissing");
        assert!(!b.playable());
        let b1 = &page.books[1];
        assert!(b1.series.is_empty() && b1.subtitle.is_none() && b1.has_cover && !b1.missing && b1.playable());
    }

    #[test]
    fn series_and_names_are_split_the_way_the_server_joins_them() {
        assert_eq!(
            split_series("The Reaches #1, Space Opera #2.5, Loose Ends"),
            [
                SeriesPosition { name: "The Reaches".into(), sequence: Some("1".into()) },
                SeriesPosition { name: "Space Opera".into(), sequence: Some("2.5".into()) },
                SeriesPosition { name: "Loose Ends".into(), sequence: None },
            ]
        );
        assert_eq!(split_series("Book #Two #3"), [SeriesPosition { name: "Book #Two".into(), sequence: Some("3".into()) }]);
        assert!(split_series("").is_empty());
        assert_eq!(split_names("A, B ,  , C"), ["A", "B", "C"]);
    }

    #[test]
    fn lenient_fields_take_numbers_as_text_and_nulls_as_defaults() {
        let body = r#"{"results":[{"id":"x","addedAt":"1700000000000","isMissing":null,"media":{"duration":"12.5","numTracks":null,
            "metadata":{"title":42,"authors":[{"id":"a","name":"Exact, Name"}],"narrators":["N1",null],"series":{"id":"s","name":"One","sequence":3}}}}],"total":"1"}"#;
        let page = books_page(body).unwrap();
        let b = &page.books[0];
        assert_eq!((b.title.as_str(), b.duration, b.added_at_ms, b.num_tracks, b.missing), ("42", 12.5, 1_700_000_000_000, 0, false));
        assert_eq!(b.authors, ["Exact, Name"], "an expanded author list is kept whole");
        assert_eq!(b.narrators, ["N1"]);
        assert_eq!(b.series, [SeriesPosition { name: "One".into(), sequence: Some("3".into()) }]);
        assert_eq!(page.total, 1);
    }

    #[test]
    fn podcasts_are_left_out_of_libraries_and_lists() {
        let libs = libraries(
            r#"{"libraries":[{"id":"p","name":"Pods","mediaType":"podcast","displayOrder":1},
            {"id":"b2","name":"More","mediaType":"book","displayOrder":3},{"id":"b1","name":"Books","mediaType":"book","displayOrder":2}]}"#,
        )
        .unwrap();
        assert_eq!(libs.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(), ["b1", "b2"]);
        let page = books_page(r#"{"results":[{"id":"e","mediaType":"podcast"},{"id":"b","mediaType":"book"}],"total":2}"#).unwrap();
        assert_eq!(page.books.len(), 1);
    }

    #[test]
    fn error_text_comes_from_json_or_plain_text_but_not_html() {
        assert_eq!(error_message(r#"{"error":"Invalid refresh token"}"#).as_deref(), Some("Invalid refresh token"));
        assert_eq!(error_message("Not Found").as_deref(), Some("Not Found"));
        assert_eq!(error_message("<html><body>502</body></html>"), None);
        assert_eq!(error_message("  "), None);
    }

    #[test]
    fn html_descriptions_become_plain_text() {
        assert_eq!(strip_tags("<p>One &amp; two</p><p>Three<br/>four</p>"), "One & two\nThree\nfour");
    }

    /// The largest plausible library: 5,000 books in one answer, parsed and turned into the book
    /// list within 200 ms.
    #[test]
    fn budget_parsing_a_5000_book_answer() {
        let body = items_answer(5_000, 0, 5_000);
        let mb = body.len() as f64 / 1e6;
        // Warm the allocator once, then take the best of three, so a busy machine's one stall
        // does not decide the result; each run must still finish inside the budget.
        let _ = books_page(&body).unwrap();
        let mut best = Duration::MAX;
        for _ in 0..3 {
            let t = Instant::now();
            let page = books_page(&body).unwrap();
            let elapsed = t.elapsed();
            assert_eq!(page.books.len(), 5_000);
            assert!(elapsed < Duration::from_millis(200), "parsing {mb:.1} MB of 5,000 books took {elapsed:?}, over the 200 ms budget");
            best = best.min(elapsed);
        }
        println!("parsing 5,000 books ({mb:.1} MB): {best:?} (budget 200 ms)");
    }
}
