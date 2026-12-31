//! Everything that crosses between Prestissimo and a plugin. Each value crosses as JSON.
//!
//! Within one API version, fields may be added. An unknown field is ignored, and a field left out
//! takes its default, so older plugins keep working with a newer Prestissimo and the other way
//! round. Enums carry their variant in `kind`, and the variant's data, if any, in `value`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// What Prestissimo tells a plugin. Each arrives on the plugin's own thread, one at a time.
///
/// A submitted form or settings page may hold a password: the Debug form of [`Event::Form`] and
/// [`Event::Settings`] names the fields and never shows their values.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Event {
    /// The first event, once the plugin is running. It comes at every start of the player, with a
    /// window open or not: it never means play on by itself.
    Started,
    /// Right after [`Event::Started`], in a player that took over from a player of another build
    /// (an update) while this plugin was playing there. Play on from the place noted at
    /// [`Event::Quit`] there. It comes only then, never at an ordinary start.
    PlayOn,
    /// Its mode came on screen. Publish a screen with [`crate::Host::show`].
    ModeOpened,
    /// Another mode came on screen. What the plugin plays plays on.
    ModeClosed,
    /// Enter on a row of a list.
    Row { list: String, row: String },
    /// Enter on a card of a shelf: the ids of the [`Shelves`], the [`Shelf`] and the [`Card`].
    Card { shelves: String, shelf: String, card: String },
    /// An action key, with the row under the cursor when the action is `on_row`.
    Action {
        key: char,
        #[serde(default)]
        row: Option<String>,
    },
    /// A submitted form: each field's id and value.
    Form {
        form: String,
        #[serde(default)]
        values: BTreeMap<String, String>,
    },
    /// The query in a list that searches remotely, after each change. Publish the results in a
    /// list with the same id ([`List::id`]): the search box stays open only on that list.
    Search { list: String, query: String },
    /// The answer to [`crate::Host::ask`].
    Answer { id: String, yes: bool },
    /// Esc, or Backspace on a list, a page or text, on a screen with [`Screen::back`] set.
    Back,
    /// What the player service is doing for this plugin.
    Player(PlayerEvent),
    /// What the download service is doing for this plugin.
    Download(DownloadEvent),
    /// What plays changed, from any source, while the plugin watches.
    Watch(Playing),
    /// A media key or an AI client's transport, for a plugin that plays its own audio.
    Transport(TransportCommand),
    /// The plugin's settings page was submitted.
    Settings {
        #[serde(default)]
        values: BTreeMap<String, String>,
    },
    /// Prestissimo is quitting, or a player is handing over to a player of another build. Finish quickly: it
    /// waits at most a short while. Note your place: a plugin that was playing as a player handed
    /// over hears [`Event::PlayOn`] in the player that took over.
    Quit,
}

/// A form's values as Debug shows them: each field's id, and never its value.
struct Values<'a>(&'a BTreeMap<String, String>);

impl std::fmt::Debug for Values<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.0.keys().map(|k| (k, format_args!("..")))).finish()
    }
}

impl std::fmt::Debug for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Event::Started => f.write_str("Started"),
            Event::PlayOn => f.write_str("PlayOn"),
            Event::ModeOpened => f.write_str("ModeOpened"),
            Event::ModeClosed => f.write_str("ModeClosed"),
            Event::Row { list, row } => f.debug_struct("Row").field("list", list).field("row", row).finish(),
            Event::Card { shelves, shelf, card } => f.debug_struct("Card").field("shelves", shelves).field("shelf", shelf).field("card", card).finish(),
            Event::Action { key, row } => f.debug_struct("Action").field("key", key).field("row", row).finish(),
            Event::Form { form, values } => f.debug_struct("Form").field("form", form).field("values", &Values(values)).finish(),
            Event::Search { list, query } => f.debug_struct("Search").field("list", list).field("query", query).finish(),
            Event::Answer { id, yes } => f.debug_struct("Answer").field("id", id).field("yes", yes).finish(),
            Event::Back => f.write_str("Back"),
            Event::Player(e) => f.debug_tuple("Player").field(e).finish(),
            Event::Download(e) => f.debug_tuple("Download").field(e).finish(),
            Event::Watch(p) => f.debug_tuple("Watch").field(p).finish(),
            Event::Transport(c) => f.debug_tuple("Transport").field(c).finish(),
            Event::Settings { values } => f.debug_struct("Settings").field("values", &Values(values)).finish(),
            Event::Quit => f.write_str("Quit"),
        }
    }
}

/// A whole screen, drawn by Prestissimo in its own look.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Screen {
    /// A row of tabs under the player's top row, like Apple Music's `1 Home  2 New`. The key of
    /// a tab sends [`Event::Action`] with no row, wherever the cursor is (but in a form, or while
    /// a search box is open).
    #[serde(default)]
    pub tabs: Vec<Tab>,
    /// The title row, as Apple Music's ("Songs  2,000 songs"): the view's title up to the first two
    /// spaces (bold), then its count or state (muted). A tab character puts the rest at the right
    /// edge, dim (the account or route).
    #[serde(default)]
    pub header: Option<String>,
    pub body: Body,
    /// Single keys shown in the status line's hints.
    #[serde(default)]
    pub actions: Vec<Action>,
    /// Where going back leads, named in the status line's hints as `Esc <back>` ("library"). With it set,
    /// Esc sends [`Event::Back`] when no search box is open, and so does Backspace on a list, a
    /// page or text. Without it, neither goes back.
    #[serde(default)]
    pub back: Option<String>,
    /// The books or rows are not in yet: Prestissimo draws "Loading..." once, centred in the
    /// body, as it does for its own views, and `body` is not drawn. The title row keeps its
    /// notes (an account, "Updating...").
    #[serde(default)]
    pub loading: bool,
}

/// One tab of a screen's row of tabs. The selected one is drawn in the accent colour, underlined.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Tab {
    /// Drawn before the label (`1`), and sent as [`Event::Action`] when pressed.
    pub key: char,
    pub label: String,
    #[serde(default)]
    pub selected: bool,
}

/// The building block a screen is made of.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Body {
    List(List),
    /// Shelves of cards, drawn as Apple Music draws its pages.
    Shelves(Shelves),
    Page(Page),
    Form(Form),
    Text(Vec<Line>),
}

impl Default for Body {
    fn default() -> Self {
        Body::Text(Vec::new())
    }
}

/// A single key with a label in the status line's hints (`D download`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Action {
    pub key: char,
    pub label: String,
    /// Sent with the id of the row under the cursor.
    #[serde(default)]
    pub on_row: bool,
}

/// Rows in sections, with the cursor, scrolling and search handled by Prestissimo.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct List {
    /// Names the list in events. While each new screen has a list with the same id, the cursor
    /// stays on its row and a search box stays open. A list with another id starts afresh: the
    /// cursor on its first row (or [`List::cursor`]) and the search box closed.
    pub id: String,
    #[serde(default)]
    pub sections: Vec<Section>,
    #[serde(default)]
    pub search: Search,
    /// The row the cursor starts on, by id, when the list first shows.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Makes the list a table: a header row is drawn, and each [`Row::cells`] is aligned under
    /// its column, as Apple Music's song lists are. Without columns, a row is its text and detail.
    #[serde(default)]
    pub columns: Vec<Column>,
    /// What to do when the list has no rows, in short parts that are kept whole and shared over
    /// as many lines as the width needs ("D on a book's page", "downloads it"). Drawn under
    /// "Nothing here yet", as Apple Music's own empty lists do. Empty for no next step.
    #[serde(default)]
    pub empty: Vec<String>,
    /// The cells the marks of the rows take (at most 8), when a mark is wider than one cell
    /// ("↓ now"). The rows' text then starts in the same column whatever marks the rows carry. A
    /// list that does not say keeps the widest mark it has shown, for as long as the screen keeps
    /// its id. A one-cell mark ("▶") needs no width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_width: Option<u16>,
    /// What an empty result of a search says, in place of "Nothing found" ("No books match").
    /// Optional (API 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub none_found: Option<String>,
}

/// One column of a table.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Column {
    pub title: String,
    #[serde(default)]
    pub width: Width,
    #[serde(default)]
    pub align: Align,
}

/// How wide a column is.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Width {
    /// A share of what the fixed columns leave. Fill columns share it equally.
    #[default]
    Fill,
    /// This many cells.
    Fixed(u16),
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Align {
    #[default]
    Left,
    Right,
}

/// Rows of cards, one row of cards per shelf, with the cursor and scrolling handled by
/// Prestissimo. Up and Down move between shelves, Left and Right within one, and Enter sends
/// [`Event::Card`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Shelves {
    /// Names the shelves in events. While each new screen has shelves with the same id, the
    /// cursor stays on its card.
    pub id: String,
    #[serde(default)]
    pub shelves: Vec<Shelf>,
}

/// A titled row of cards.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Shelf {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub cards: Vec<Card>,
}

/// One card of a shelf: a title, a line under it, and a third line that is a progress bar when
/// the card has a progress.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Card {
    /// Sent back in [`Event::Card`].
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subtitle: String,
    /// A line of words under the subtitle ("2 h 10 min left"), drawn after the progress bar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// From 0 to 1: a progress line on the card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f32>,
    /// A short mark before the title (▶, ↓).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
}

/// How `/` searches a list.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Search {
    /// No search box.
    #[default]
    Off,
    /// Prestissimo filters the rows as the user types, case and accents aside.
    Local,
    /// Prestissimo sends each query as [`Event::Search`], and the plugin publishes the results
    /// in a list with the same id. The search box stays open on them, and the user types on. A
    /// screen whose list has another id closes the box, as opening a row's page should.
    Remote,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Section {
    /// A heading ("Continue Listening"), or none.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub rows: Vec<Row>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Row {
    /// Sent back in [`Event::Row`] and [`Event::Action`].
    pub id: String,
    /// The row's text. A table's row may leave it empty and fill [`Row::cells`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// Shown on the right.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// A short mark before the text (↓, ▶). The mark `▶` lights the row, as Apple Music lights
    /// its playing song.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dim: bool,
    /// What a local search matches, when it differs from `text` (for a table row with none, its
    /// cells).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// The cells of a row in a table ([`List::columns`]), one per column. A table's row with
    /// none shows its `text` in the first column and its `detail` in the last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cells: Vec<String>,
}

/// A title, a byline, a few info lines and a status line, then a list (a book's chapters).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Page {
    pub title: String,
    #[serde(default)]
    pub byline: Option<String>,
    #[serde(default)]
    pub info: Vec<String>,
    /// The page's actions, drawn as Apple Music draws an album's "▶ Play (P)   ⤮ Shuffle (S)",
    /// in the accent colour under the info. Optional (API 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    pub list: List,
}

/// Labelled fields, typed into in Prestissimo, sent back as [`Event::Form`] on submit.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Form {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub fields: Vec<Field>,
    /// The submit label ("Sign in").
    pub submit: String,
    /// A line under the fields, for example why a sign-in failed.
    #[serde(default)]
    pub message: Option<String>,
    /// Shown as working, with submit off.
    #[serde(default)]
    pub busy: bool,
}

/// One field of a form. The Debug form of a secret field never shows its value.
#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
pub struct Field {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub value: String,
    /// Drawn as dots.
    #[serde(default)]
    pub secret: bool,
    /// An example shown dim in the field while it is empty ("https://abs.example.com"). It is not
    /// a value: it is never sent, and it goes at the first character typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl std::fmt::Debug for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("Field");
        s.field("id", &self.id).field("label", &self.label);
        if self.secret {
            s.field("value", &format_args!(".."));
        } else {
            s.field("value", &self.value);
        }
        s.field("secret", &self.secret).field("hint", &self.hint).finish()
    }
}

/// One line of styled text.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Line {
    #[serde(default)]
    pub spans: Vec<Span>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Span {
    pub text: String,
    #[serde(default)]
    pub tone: Tone,
}

/// Prestissimo's colours, by role.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Tone {
    #[default]
    Normal,
    Muted,
    Dim,
    Accent,
    Warn,
    Bold,
}

/// Tracks for the player service, played as one timeline from `at`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PlayRequest {
    pub tracks: Vec<TrackSpec>,
    /// Where to start, in seconds into the whole timeline.
    #[serde(default)]
    pub at: f64,
    #[serde(default = "one")]
    pub speed: f64,
    /// Ignored: the volume is the player's, one for every source (the field stays so that a
    /// request that sets it still reads). 0 to 100.
    #[serde(default = "full_volume")]
    pub volume: u8,
    #[serde(default)]
    pub chapters: Vec<ChapterSpec>,
    /// What Back skips, in seconds.
    #[serde(default = "ten")]
    pub back_secs: f64,
    /// What Forward skips, in seconds.
    #[serde(default = "thirty")]
    pub forward_secs: f64,
    /// For the play bar, the media overlay and watchers.
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub author: String,
}

impl Default for PlayRequest {
    fn default() -> Self {
        PlayRequest { tracks: Vec::new(), at: 0.0, speed: one(), volume: full_volume(), chapters: Vec::new(), back_secs: ten(), forward_secs: thirty(), title: String::new(), author: String::new() }
    }
}

fn one() -> f64 {
    1.0
}

fn full_volume() -> u8 {
    100
}

fn ten() -> f64 {
    10.0
}

fn thirty() -> f64 {
    30.0
}

/// One file or URL, placed at `start` seconds on the timeline.
#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
pub struct TrackSpec {
    /// A path, or an http or https URL. An address may carry a token: the Debug form shows only
    /// its scheme and host, or a path's file name.
    pub source: String,
    #[serde(default)]
    pub start: f64,
    /// Its length in seconds. Needed to start partway, to seek or skip, and for each track of a
    /// request of more than one: without it, the track plays from its start, and a seek anywhere
    /// but the start does nothing. A request that starts partway, or has several tracks, without
    /// it is refused.
    #[serde(default)]
    pub length: f64,
}

impl std::fmt::Debug for TrackSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackSpec").field("source", &Shown(&self.source)).field("start", &self.start).field("length", &self.length).finish()
    }
}

/// An address or a path as Debug shows it: an address's scheme and host only (no user, path or
/// query, which may hold a token), or a path's file name.
pub(crate) struct Shown<'a>(pub(crate) &'a str);

impl std::fmt::Debug for Shown<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0.split_once("://") {
            Some((scheme, rest)) => {
                let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
                let host = authority.rsplit('@').next().unwrap_or("");
                write!(f, "\"{scheme}://{host}/...\"")
            }
            None => {
                let name = self.0.rsplit(['\\', '/']).next().unwrap_or("");
                write!(f, "\"{name}\"")
            }
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct ChapterSpec {
    pub title: String,
    pub start: f64,
    pub end: f64,
}

/// A command to the player service, for what this plugin plays.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum PlayerCommand {
    Pause,
    Resume,
    /// To this many seconds into the timeline.
    Seek(f64),
    Speed(f64),
    /// Accepted and ignored: the volume is the player's, one for every source.
    Volume(u8),
    Stop,
}

/// What the player service did. Positions are seconds into the timeline.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum PlayerEvent {
    Playing { at: f64 },
    Paused { at: f64 },
    Position { at: f64 },
    /// It moved on to this track of the request.
    Track { index: usize },
    Ended,
    Error {
        message: String,
        #[serde(default)]
        fatal: bool,
    },
    /// Another source took the speakers, or the plugin stopped.
    Stopped { at: f64 },
    /// The speed changed, to this (0.5 to 3.0): by the plugin's own command, or by the user (a key
    /// in its mode). Told once per change.
    Speed { speed: f64 },
    /// The player's volume changed, to this (0 to 100, 0 while muted): by the user (a key in any
    /// mode, a media key) or an AI client. Told once per change. A plugin sets nothing with its
    /// own volume.
    Volume { volume: u8 },
}

/// A media key or an AI client's transport command.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum TransportCommand {
    Play,
    Pause,
    PlayPause,
    Next,
    Previous,
    /// Back by the skip interval.
    Back,
    /// Forward by the skip interval.
    Forward,
    Seek(f64),
    /// Never sent now: the volume is the player's, not a plugin's.
    Volume(u8),
}

/// Files to fetch into the plugin's download folder, as one job.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct DownloadJob {
    pub id: String,
    #[serde(default)]
    pub files: Vec<DownloadFile>,
}

/// One file of a download. Its address and headers may carry a token: the Debug form shows only
/// the address's scheme and host, and the headers' names.
#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
pub struct DownloadFile {
    pub id: String,
    pub url: String,
    /// Sent with each request, for example a bearer token.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// The expected size in bytes, when known.
    #[serde(default)]
    pub size: Option<u64>,
    /// The file name on disk, made safe by Prestissimo.
    pub name: String,
}

impl std::fmt::Debug for DownloadFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let headers: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("DownloadFile").field("id", &self.id).field("url", &Shown(&self.url)).field("headers", &headers).field("size", &self.size).field("name", &self.name).finish()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum DownloadEvent {
    /// Bytes so far of the whole job, and its total as far as it is known: a file without a size
    /// given counts at the size its server gives, once it answers. At most four a second, and
    /// one at the end of each file. `waiting` is true once nothing has arrived for a few seconds
    /// (the server is slow); the next progress that moves clears it. It is also sent after a
    /// pause in the bytes, so the last value always arrives.
    Progress {
        job: String,
        done: u64,
        total: u64,
        #[serde(default)]
        waiting: bool,
    },
    Done { job: String },
    Stopped { job: String },
    Failed { job: String, message: String },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DownloadStatus {
    pub job: String,
    pub state: DownloadState,
    pub done: u64,
    pub total: u64,
    /// An active job that has had nothing from its server for a few seconds.
    #[serde(default)]
    pub waiting: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum DownloadState {
    /// Every file is on disk.
    Whole,
    /// Some files or bytes are on disk, and nothing is fetching.
    Partial,
    /// Fetching now.
    Active,
    /// Queued behind another job of this plugin.
    Waiting,
}

/// What plays, from any source. Never the Apple user token or lyrics.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Playing {
    /// `apple-music` or a plugin's id.
    pub source: String,
    pub title: String,
    /// The artist or author.
    #[serde(default)]
    pub artist: String,
    /// The album or book.
    #[serde(default)]
    pub album: String,
    /// Seconds.
    #[serde(default)]
    pub length: f64,
    /// Seconds, at `at_ms`.
    #[serde(default)]
    pub position: f64,
    pub state: PlaybackState,
    /// Milliseconds since the Unix epoch when this was true, so watchers can measure listening
    /// time without position ticks.
    #[serde(default)]
    pub at_ms: u64,
    /// How fast the place moves while it plays: 1.0 is normal speed, 2.0 twice as fast (an
    /// audiobook at 2x). Missing, it is 1.0. While playing, the place at a later time is
    /// `position` plus the seconds since `at_ms` times this.
    #[serde(default = "one")]
    pub speed: f64,
}

impl Playing {
    /// [`Playing::speed`] as a number to count with: 1.0 when it is not a speed above zero.
    pub fn pace(&self) -> f64 {
        if self.speed.is_finite() && self.speed > 0.0 {
            self.speed
        } else {
            1.0
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum PlaybackState {
    Playing,
    Paused,
    Stopped,
}

/// Apple's content rating of a song, when it has one: the queue marks an explicit song with an E.
/// A song with no rating has none at all (see [`SongRef::rating`]).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum SongRating {
    Explicit,
    /// An edited version of something that has an explicit one.
    Clean,
}

/// A song, as acting on the player sees it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct SongRef {
    /// The Apple Music catalogue id; songs without one cannot be played.
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    /// Seconds.
    #[serde(default)]
    pub length: f64,
    /// Apple's content rating, when the song has one: the songs Prestissimo gives a plugin carry
    /// it, and a song a plugin queues keeps it (the queue marks an explicit one). Left out of what
    /// is written when there is none, so a song with no rating is the same bytes as before the
    /// field existed, and read as no rating when missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<SongRating>,
}

/// Acting on Prestissimo's own player: the operations AI clients have.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ControlOp {
    NowPlaying,
    /// Replace the queue with `songs` and play `songs[start]`.
    Play { songs: Vec<SongRef>, start: usize },
    /// Add songs after the current one (`next`) or at the end of the queue.
    Enqueue { songs: Vec<SongRef>, next: bool },
    Pause,
    Resume,
    TogglePause,
    Next,
    Previous,
    /// Seconds into the song.
    Seek(f64),
    /// 0 to 100: the player's one volume, for every source.
    Volume(u8),
    /// The queue from the current song on.
    Queue { limit: usize },
    /// The local mirror of the user's library.
    SearchLibrary { query: String, limit: usize },
    /// The Apple Music catalogue.
    SearchCatalog { query: String, limit: usize },
    /// The library's playlists, by name.
    Playlists,
    PlayPlaylist { name: String },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ControlAnswer {
    Ok,
    NowPlaying(Option<Playing>),
    /// `current` indexes `songs`, when one of them is the current song.
    Songs {
        #[serde(default)]
        current: Option<usize>,
        songs: Vec<SongRef>,
    },
    Playlists(Vec<String>),
    /// One short sentence for the user.
    Error(String),
}

/// A secret's text. It crosses as a plain string, and its `Debug` form never shows it.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(transparent)]
pub struct Hidden(pub String);

impl std::fmt::Debug for Hidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hidden(..)")
    }
}

/// A call from a plugin to Prestissimo: one per [`crate::Host`] method.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum HostCall {
    Show(Screen),
    Notice { text: String },
    Ask { id: String, question: String },
    SettingsForm(Form),
    Play(PlayRequest),
    Player(PlayerCommand),
    Position,
    ReportPlaying(Option<Playing>),
    Download(DownloadJob),
    StopDownload { job: String },
    RemoveDownload { job: String },
    Downloads,
    /// A job's id, and the [`DownloadFile`] id (not the name) of one of its files.
    LocalFile { job: String, file: String },
    Watch { on: bool },
    Act(ControlOp),
    DataDir,
    Setting { key: String },
    SetSetting { key: String, value: serde_json::Value },
    Secret { key: String },
    SetSecret {
        key: String,
        #[serde(default)]
        value: Option<Hidden>,
    },
    Log { line: String },
}

/// Prestissimo's answer to a [`HostCall`]: one variant per shape of answer.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum HostAnswer {
    Ok,
    /// The call was not carried out; one short sentence says why.
    Refused(String),
    Position(Option<f64>),
    Downloads(Vec<DownloadStatus>),
    LocalFile(Option<PathBuf>),
    Control(ControlAnswer),
    DataDir(PathBuf),
    Setting(Option<serde_json::Value>),
    Secret(Option<Hidden>),
}
