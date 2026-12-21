//! What the client returns. Times are in seconds (fractions allowed) unless a name ends in `_ms`,
//! which is milliseconds since 1970 (UTC), as the server sends them.
//!
//! These types serialize with serde, so a caller can cache them (a book list for offline browsing).

use serde::{Deserialize, Serialize};

/// A library that holds books (podcast libraries are left out).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Library {
    pub id: String,
    pub name: String,
    /// The order the server shows libraries in, lowest first.
    pub display_order: i64,
    /// When the server last changed anything in the library (`lastUpdate`, milliseconds since
    /// 1970), when it says: a read book list is as new as this.
    #[serde(default)]
    pub updated_ms: Option<i64>,
}

/// A book's place in a series.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesPosition {
    pub name: String,
    /// The book's number in the series as the server keeps it: text such as `1`, `2.5` or `1-3`.
    pub sequence: Option<String>,
}

/// One book as the library list shows it.
///
/// The list answer joins names with `", "`, so a name that itself holds `", "` comes back split in
/// two here; [`Book`] (from `Client::book`) has the exact lists.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BookSummary {
    /// The library item id: what every other call takes.
    pub id: String,
    pub library_id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub authors: Vec<String>,
    pub narrators: Vec<String>,
    pub series: Vec<SeriesPosition>,
    /// The whole book, in seconds (0 for a book with no audio).
    pub duration: f64,
    /// When the book was added to the library.
    pub added_at_ms: i64,
    /// When the server last changed the book (a new cover, new metadata).
    pub updated_at_ms: i64,
    /// Whether the book has a cover (see `Client::cover_url`).
    pub has_cover: bool,
    /// Audio files that play. 0 for an ebook with no audio, which cannot be listened to.
    pub num_tracks: u32,
    pub num_chapters: u32,
    /// The server cannot find the book's files (or they are unreadable), so it cannot play now.
    pub missing: bool,
}

impl BookSummary {
    /// Whether the book can be listened to: it has audio and its files are there.
    pub fn playable(&self) -> bool {
        self.num_tracks > 0 && !self.missing
    }
}

/// One of the server's personalized shelves of books ("Continue Listening", "Recently Added").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PersonalShelf {
    /// The server's id for it: `continue-listening`, `continue-series`, `recently-added`,
    /// `listen-again`, `discover` and the like.
    pub id: String,
    /// Its title as the server words it.
    pub label: String,
    pub books: Vec<BookSummary>,
}

/// One page of a library's books.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BooksPage {
    pub books: Vec<BookSummary>,
    /// How many books the library holds in all.
    pub total: usize,
}

/// What one cheap request says of a library's books: see `Client::books_probe`.
#[derive(Clone, Debug, PartialEq)]
pub struct BooksProbe {
    /// How many books the library holds in all.
    pub total: usize,
    /// The book changed most lately: its id and the time it changed.
    pub newest: Option<(String, i64)>,
}

/// A chapter, in book time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chapter {
    pub id: i64,
    pub start: f64,
    pub end: f64,
    pub title: String,
}

/// One audio file of a book, in play order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioFile {
    /// The file's place in the book, from 1.
    pub index: u32,
    /// The server's id for the file (part of its URL).
    pub ino: String,
    pub filename: String,
    pub duration: f64,
    pub mime_type: Option<String>,
    pub codec: Option<String>,
    pub size: u64,
}

/// The user's place in a book.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    /// The library item id of the book.
    pub item_id: String,
    /// Where the user is, in seconds from the start of the book.
    pub current_time: f64,
    /// The book's length as the server last heard it.
    pub duration: f64,
    /// How far through, from 0 to 1.
    pub progress: f64,
    pub is_finished: bool,
    pub finished_at_ms: Option<i64>,
    pub started_at_ms: Option<i64>,
    /// When the place last moved, from this device or any other.
    pub last_update_ms: i64,
    /// The user took the book off the Continue Listening shelf.
    pub hidden_from_continue_listening: bool,
}

/// One book in full: everything in the list, plus chapters, files, the description and the
/// user's place.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Book {
    pub summary: BookSummary,
    /// The description as plain text (no HTML).
    pub description: Option<String>,
    pub publisher: Option<String>,
    pub published_year: Option<String>,
    pub genres: Vec<String>,
    pub language: Option<String>,
    pub chapters: Vec<Chapter>,
    /// The audio files that play, in order (files the server was told to skip are left out).
    pub audio_files: Vec<AudioFile>,
    /// The user's place, or `None` when the book has not been started.
    pub progress: Option<Progress>,
}

/// One audio track of a listening session. Tracks follow one another: a track covers book time
/// `start_offset .. start_offset + duration`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioTrack {
    /// The track's index, from 1.
    pub index: u32,
    /// Where the track starts, in book seconds.
    pub start_offset: f64,
    pub duration: f64,
    pub title: String,
    /// The track's path on the server, such as `/api/items/<id>/file/<ino>`. Turn it into a URL a
    /// media framework can open with `Client::track_url` or `Client::session_track_url`.
    pub content_url: String,
    pub mime_type: Option<String>,
    pub codec: Option<String>,
}

/// A listening session: what the server answers to "start listening". Report listening against
/// its `id` (`Client::sync`) and close it when done (`Client::close`). Its Debug output hides the
/// id: while the session is open, the id alone opens its tracks (`Client::session_track_url`).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackSession {
    pub id: String,
    pub item_id: String,
    /// Where to start: the user's place, in book seconds (0 for a finished book, which starts over).
    pub current_time: f64,
    pub duration: f64,
    pub display_title: String,
    pub display_author: String,
    /// How the server plays it: 0 direct play (the files themselves), 2 transcode (HLS).
    pub play_method: u32,
    pub audio_tracks: Vec<AudioTrack>,
    pub chapters: Vec<Chapter>,
}

impl std::fmt::Debug for PlaybackSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaybackSession")
            .field("id", &"<hidden>")
            .field("item_id", &self.item_id)
            .field("current_time", &self.current_time)
            .field("duration", &self.duration)
            .field("audio_tracks", &self.audio_tracks.len())
            .field("chapters", &self.chapters.len())
            .finish_non_exhaustive()
    }
}

impl PlaybackSession {
    /// The track that plays at `book_time` (seconds) and the position inside it. Past the end:
    /// the end of the last track. `None` when the session has no tracks.
    pub fn track_at(&self, book_time: f64) -> Option<(&AudioTrack, f64)> {
        let t = if book_time.is_finite() { book_time.max(0.0) } else { 0.0 };
        let track = self.audio_tracks.iter().rev().find(|tr| tr.start_offset <= t).or_else(|| self.audio_tracks.first())?;
        Some((track, (t - track.start_offset).clamp(0.0, track.duration.max(0.0))))
    }

    /// The chapter that holds `book_time`, if any.
    pub fn chapter_at(&self, book_time: f64) -> Option<&Chapter> {
        self.chapters.iter().find(|c| c.start <= book_time && book_time < c.end)
    }
}

/// What to tell the server about listening, for `Client::sync` and `Client::close`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListeningReport {
    /// Where the user is now, in book seconds. This moves the user's place on every device.
    pub current_time: f64,
    /// Seconds actually listened since the last report (not seeking, not paused). The server adds
    /// it to the listening stats.
    pub time_listened: f64,
    /// The whole book, in seconds.
    pub duration: f64,
}

/// A URL a media framework can open with no headers, because it carries the access token.
/// Never log it or show it.
#[derive(Clone, PartialEq, Eq)]
pub struct StreamUrl {
    pub url: String,
    /// When the token inside stops working, in seconds since 1970 by this PC's clock (worked out
    /// from the token's lifetime, so a PC clock that is off does not matter). After that the
    /// server refuses the URL (a seek opens a new request): get a fresh one and reopen at the
    /// same place. `None` for an API key with no expiry.
    pub expires_at: Option<u64>,
}

impl std::fmt::Debug for StreamUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let path = self.url.split('?').next().unwrap_or("");
        f.debug_struct("StreamUrl").field("url", &format_args!("{path}?token=..")).field("expires_at", &self.expires_at).finish()
    }
}
