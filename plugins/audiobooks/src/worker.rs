//! The plugin's worker thread. It owns all of the plugin's state and does all of its work, one
//! piece at a time, in the order the events came: `Plugin::event` only hands each event over and
//! returns.
//!
//! Signing in and reading the library and a book run on short threads of their own, so a slow
//! server never holds up the worker; what they bring back comes here as [`Work`], tagged with the
//! sign-in it was read with, and is dropped when that sign-in has gone since.
//!
//! Opening the mode never waits. It shows what is known at once and reads only the places and the
//! shelves again, which are small. The book list is read again in the background only on `r`, on
//! a sign-in, or on a mode opening when the last complete read finished more than ten minutes ago
//! ([`crate::Config::books_stale_after`]) and none is in flight. So an edit made elsewhere (in
//! the server's web page, say) shows within ten minutes of a mode opening, or at once with `r`.
//! The server has no cheap sign that a book was edited, so nothing asks for one. A re-read that
//! finds the same list (by [`books_signature`], which covers every field shown) builds nothing and
//! sends no screen, `r` included. A read counts as complete when every book
//! was read, whatever became of the shelves and the places. Only the
//! thread that reads the books owns the in-flight marker (a token set when it starts and cleared
//! by its own `ReadDone`).
//!
//! Playing a book, opening its listening session, reporting its place and closing it happen here
//! (see [`crate::playback`]): the worker may wait on the server, but `Plugin::event` never does.
//!
//! The worker sleeps on its channel. Nothing wakes it but an event or a short thread's answer:
//! no timer, so an idle plugin costs no CPU. While a book plays, the player service's position
//! events drive the reports.

use crate::abs::{Library as BookLibrary, AbsError, Book, BookSummary, Client, Credentials, PersonalShelf, Progress};
use crate::carry_over::{carry_over, CREDENTIALS};
use crate::downloads::DownloadsView;
use crate::lane::Lane;
use crate::library::{Library, Sort};
use crate::local::Found;
use crate::playback::Playback;
use crate::screens::{self, BookPage, Ctx, PagePlace, SignIn, Tab};
use crate::settings::{Settings, DEFAULT_SPEED};
use crate::{Config, Shared};
use prestissimo_plugin::{DownloadJob, Event, Host, Screen};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::hash::{Hash, Hasher};
use std::time::Instant;

/// What reaches the worker.
pub(crate) enum Work {
    /// An event, with the plugin's play epoch as it stood when the event was handed over, and
    /// when that was (milliseconds since 1970).
    Event { event: Event, epoch: u64, at_ms: u64 },
    /// Quit, then say so.
    Quit(Sender<()>),
    /// A sign-in that worked, for the sign-in state it started in. `fresh` when it was made just
    /// now (rather than from the kept secret), so it is to be kept.
    Adopt { gen: u64, client: Client, fresh: bool },
    /// A sign-in that failed, with what was typed (never the password) and why.
    SignInFailed { gen: u64, server: String, username: String, message: String },
    /// The server's book libraries, and the one a read is of, with the sign-in `gen`. Sent before
    /// the read's other answers.
    Libraries { gen: u64, list: Vec<BookLibrary>, chosen: String },
    /// Home's shelves and the user's places, read with the sign-in `gen` from library `library`.
    Home { gen: u64, library: String, shelves: Vec<PersonalShelf>, places: HashMap<String, Progress> },
    /// Every book, read with the sign-in `gen`, with its orders and groups already made, and the
    /// signature of the list (see [`books_signature`]). Sent only when the list is not the one
    /// held.
    Books { gen: u64, library_id: String, library: Box<Library>, sig: u64 },
    /// The thread that reads the books for the sign-in `gen` is done: `token` is the one it was
    /// started with, and the only thing that clears the in-flight marker. `complete` when it read
    /// every book, whatever became of the shelves and the places.
    ReadDone { gen: u64, token: u64, complete: bool },
    /// A book, read for its page.
    BookLoaded { gen: u64, book: Box<Book> },
    /// The read of a book's page failed.
    BookFailed { gen: u64, id: String, error: anyhow::Error },
    /// The read of Home's shelves (`home`) or of the books (`books`) failed, or both: the
    /// library list itself could not be read. The tab that needed it says why.
    LoadFailed { gen: u64, library: String, home: bool, books: bool, error: anyhow::Error },
    /// A short thread's failure, to decide whether to sign in again.
    Failed { gen: u64, error: anyhow::Error },
    /// A listening session opened (or not) on the net lane, for the play asked for under `token`.
    SessionOpened { token: u64, result: Result<crate::abs::PlaybackSession, anyhow::Error>, at: Option<f64>, epoch: u64, asked_ms: u64, client: Arc<Client> },
    /// A report to the server came to this, for the playback `generation`: the place sent and the
    /// seconds listened it carried; `server_ms` is the server's clock for it, when asked.
    Synced { generation: u64, place: f64, listened: f64, result: Result<(), anyhow::Error>, server_ms: Option<i64> },
    /// The server's place read before a paused book plays on after a long pause.
    ResumeChecked { generation: u64, elsewhere: Option<f64>, epoch: u64, asked_ms: u64 },
    /// The server's place and clock as a session opened, for the playback `generation`.
    Baseline { generation: u64, place: Option<Progress> },
    /// The server's place read after a long pause: where another app moved the book on to, if it
    /// did.
    Rechecked { generation: u64, elsewhere: Option<f64> },
    /// A download ready to hand to the service, with each file's length (ino, seconds).
    DownloadReady { gen: u64, job: DownloadJob, lengths: Vec<(String, f64)> },
    /// A renewed token for a download refused as not signed in.
    DownloadRenewed { gen: u64, job: String, token: String },
    /// What a check of the kept route, or a look for the local route, came to.
    Route { gen: u64, found: Found },
    /// A request over the local route failed and went over the public address.
    RouteLost { gen: u64 },
}

/// A signature of a book list: every field of each book that the plugin shows, sorts or groups
/// by, in order. Two reads of an unchanged library have the same one, so a background read builds
/// the orders and the groups again (and sends a screen) only when it differs. The server keeps
/// author and series names in tables of their own, so a rename may leave a book's `updatedAt`
/// alone: the names are part of the signature.
pub(crate) fn books_signature(books: &[BookSummary]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    books.len().hash(&mut hasher);
    for book in books {
        let BookSummary { id, library_id, title, subtitle, authors, narrators, series, duration, added_at_ms, updated_at_ms, has_cover, num_tracks, num_chapters, missing } = book;
        id.hash(&mut hasher);
        library_id.hash(&mut hasher);
        title.hash(&mut hasher);
        subtitle.hash(&mut hasher);
        authors.hash(&mut hasher);
        narrators.hash(&mut hasher);
        series.len().hash(&mut hasher);
        for position in series {
            position.name.hash(&mut hasher);
            position.sequence.hash(&mut hasher);
        }
        duration.to_bits().hash(&mut hasher);
        added_at_ms.hash(&mut hasher);
        updated_at_ms.hash(&mut hasher);
        has_cover.hash(&mut hasher);
        num_tracks.hash(&mut hasher);
        num_chapters.hash(&mut hasher);
        missing.hash(&mut hasher);
    }
    hasher.finish()
}

/// The screen the mode shows.
#[derive(Clone, Debug, PartialEq)]
enum View {
    /// Before the first time the mode opened, and while the kept sign-in is tried.
    Starting,
    SignIn,
    /// Signed in: the tab, and the pages opened from it.
    Signed,
}

/// A page opened from a tab: each pushes onto the stack, and Back pops.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Page {
    /// A book's page, by the book's id.
    Book(String),
    /// A series' page, by its name.
    Series(String),
    /// An author's page, by their name.
    Author(String),
}

/// A question the plugin asked and is waiting on.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Question {
    SignOut,
    /// Removing a book's download, by the book's id.
    Remove(String),
}

pub(crate) struct Worker {
    pub(crate) host: Host,
    pub(crate) config: Config,
    pub(crate) shared: Arc<Shared>,
    pub(crate) me: Sender<Work>,
    pub(crate) settings: Settings,
    /// The server's book libraries, as the last read found them.
    libraries: Vec<BookLibrary>,
    pub(crate) client: Option<Arc<Client>>,
    /// Raised on every sign-in adopted, sign out and sign-in lost: what a thread brings back for
    /// an older one is dropped.
    pub(crate) client_gen: u64,
    view: View,
    form: SignIn,
    /// The tab on screen, and the pages opened from it.
    tab: Tab,
    stack: Vec<Page>,
    /// How the Library tab is sorted.
    sort: Sort,
    /// Home's shelves, once read.
    pub(crate) home: Option<Vec<PersonalShelf>>,
    /// Every book, once read, with its orders and groups.
    pub(crate) library: Option<Library>,
    /// The signature of the list the library was built from.
    books_sig: Option<u64>,
    /// The read of the books in flight, if one is: the sign-in it reads with and its token. Only
    /// that read's own `ReadDone` clears it; the short refresh threads never touch it.
    books_reading: Option<(u64, u64)>,
    /// Raised for each read of the books started.
    read_token: u64,
    /// When the last complete read of the books finished.
    books_read_at: Option<Instant>,
    /// What changed since the last screen was shown, while the mode was closed: the mode opening
    /// shows a screen then. Otherwise the player's last screen stands (nothing is sent again).
    stale: std::cell::Cell<bool>,
    /// The user's place in each book started, by book id.
    pub(crate) places: HashMap<String, Progress>,
    /// The book of the page open, once read.
    book: Option<Box<Book>>,
    /// What the page last shown says of the place, when a book's page was shown last.
    page_place: RefCell<Option<PagePlace>>,
    /// The book held and the time left in it, as the last screen shown said them: a screen of
    /// books is shown again when this moves on (once a minute of play).
    held_left: RefCell<Option<(String, String)>>,
    /// Why Home's shelves could not be read, while Home has nothing to show.
    home_failed: Option<String>,
    /// Why the books could not be read, while the Library, Series and Authors have nothing to show.
    books_failed: Option<String>,
    /// Why the chapters of the book (by id) on the page open could not be read.
    book_failed: Option<(String, String)>,
    /// What lasts of a failed read, in the title row, until a read works again.
    server_note: Option<&'static str>,
    /// What the Library's search box holds, as the player last sent it. The Library is shown as
    /// its search says until it is empty, or the Library is left.
    library_query: String,
    /// Why each download that failed did, in a few words, until it starts again or goes.
    pub(crate) download_failed: HashMap<String, String>,
    /// For each download handed to the service: the bytes done at its first progress, and whether
    /// more came since. A failure before any bytes is one that never started.
    pub(crate) bytes_from: HashMap<String, (u64, bool)>,
    pub(crate) question: Option<Question>,
    /// The plugin's mode is on screen: only then is a screen shown.
    mode_open: bool,
    /// The kept sign-in has been tried (the mode opened, or a book played on).
    restored: bool,
    /// The book that holds the player service.
    pub(crate) playback: Option<Playback>,
    /// Raised for each playback, and as one ends.
    pub(crate) generation: u64,
    /// Stops the player service took whose `Stopped` has not come yet.
    pub(crate) pending_stops: usize,
    /// What of each book is on this PC.
    pub(crate) downloads: DownloadsView,
    /// The jobs handed to the download service, by book id, to start again with a renewed token.
    pub(crate) jobs: HashMap<String, DownloadJob>,
    /// The jobs started again with a renewed token after a 401, until bytes come with it: with
    /// where the job started again (the first progress heard after the renewal), once heard.
    pub(crate) renewed: HashMap<String, Option<u64>>,
    /// When each job was last handed to the service, with the token it carries.
    pub(crate) handed: HashMap<String, Instant>,
    /// Where everything that talks to the server about a book playing runs, in order, so the
    /// worker never waits on it.
    pub(crate) lane: Lane,
    /// Raised for each play asked of the server: only the last one's session is played.
    pub(crate) opening: u64,
    /// A check or a look for the local route is under way.
    pub(crate) looking: bool,
    /// When the last one started.
    pub(crate) last_look: Option<Instant>,
    /// The https look found nothing: the plain http port is looked for once a cover is known.
    pub(crate) plain_pending: bool,
}

/// Runs `work` on a short thread of its own.
pub(crate) fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).spawn(work);
}

/// What a failed request was for, which decides what a 404 means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// Nothing in particular.
    Anything,
    /// One book: a 404 says the server has no such book any more.
    Book,
    /// The libraries and their books: a 404 says the address is not an Audiobookshelf server.
    Libraries,
}

/// The widest a notice or a note is: one sentence that fits 80 columns.
const SENTENCE: usize = 80;

/// A failure as one plain sentence for the screen. Never a token: the client's errors carry none.
pub(crate) fn plain(e: &anyhow::Error) -> String {
    plain_for(e, Asked::Anything)
}

/// The one mapping from the client's errors to words: a capital, a full stop, within 80 columns,
/// and no status code, path or address of this PC.
pub(crate) fn plain_for(e: &anyhow::Error, asked: Asked) -> String {
    let sentence = match AbsError::of(e) {
        Some(AbsError::LoginRefused) => "That username and password were not accepted.".to_owned(),
        Some(AbsError::SignInNeeded) => "Sign in again.".to_owned(),
        Some(AbsError::Offline(why)) => {
            // What happened, without the detail in brackets, and never an address.
            let why = why.split(" (").next().unwrap_or(why).trim();
            let text = format!("The server could not be reached: {why}.");
            if names_an_address(why) || text.chars().count() > SENTENCE { "The server could not be reached.".to_owned() } else { text }
        }
        Some(AbsError::BadAnswer(_)) => "That address does not answer like an Audiobookshelf server.".to_owned(),
        Some(AbsError::BadAddress(_)) => "That is not an address Audiobookshelf can be reached at.".to_owned(),
        Some(AbsError::Untrusted(_)) => "Windows does not trust the server's certificate.".to_owned(),
        Some(err @ AbsError::Server { status, .. }) => match (*status, asked) {
            (300..=399, _) => match err.moved_to().map(|host| format!("Audiobookshelf moved to {host}: change it in Audiobooks' settings.")) {
                Some(text) if text.chars().count() <= SENTENCE => text,
                _ => "Audiobookshelf moved to a new address: change it in Audiobooks' settings.".to_owned(),
            },
            (404, Asked::Book) => "The server has no such book any more.".to_owned(),
            (404, Asked::Libraries) => "That address does not answer like an Audiobookshelf server.".to_owned(),
            (404, Asked::Anything) => "The server does not have that.".to_owned(),
            (429, _) => "The server is busy; try again in a moment.".to_owned(),
            (500..=599, _) => "The server had a problem; try again later.".to_owned(),
            (403, _) => "This account may not do that.".to_owned(),
            _ => "The server would not do that.".to_owned(),
        },
        // The plugin's own sentences (a book with no audio) pass, when they are one.
        _ => {
            let text = e.to_string();
            if text.ends_with('.') && text.chars().count() <= SENTENCE && text.starts_with(char::is_uppercase) && !names_an_address(&text) {
                text
            } else {
                "Something went wrong talking to the server.".to_owned()
            }
        }
    };
    sentence
}

/// What a lasting failure says in the title row, until a read works again.
pub(crate) fn note_for(e: &anyhow::Error, asked: Asked) -> Option<&'static str> {
    match AbsError::of(e)? {
        AbsError::Offline(_) => Some("server not reached"),
        AbsError::BadAnswer(_) | AbsError::BadAddress(_) => Some("address wrong"),
        AbsError::Server { status: 300..=399, .. } => Some("address wrong"),
        AbsError::Server { status: 404, .. } if asked == Asked::Libraries => Some("address wrong"),
        _ => None,
    }
}

/// Whether text holds a web address or a numbered one, which a sentence for the screen never shows.
fn names_an_address(text: &str) -> bool {
    text.contains("://") || text.contains("localhost") || text.as_bytes().windows(3).any(|w| w[0].is_ascii_digit() && w[1] == b'.' && w[2].is_ascii_digit())
}

impl Worker {
    pub(crate) fn new(host: Host, config: Config, shared: Arc<Shared>, me: Sender<Work>) -> Worker {
        Worker {
            host,
            config,
            shared,
            me,
            // Loaded at Started, after the carry-over.
            libraries: Vec::new(),
            settings: Settings { speed: DEFAULT_SPEED, device_id: String::new(), library: None },
            client: None,
            client_gen: 0,
            view: View::Starting,
            form: SignIn::default(),
            tab: Tab::Home,
            stack: Vec::new(),
            sort: Sort::Title,
            home: None,
            library: None,
            books_sig: None,
            books_reading: None,
            read_token: 0,
            books_read_at: None,
            stale: std::cell::Cell::new(true),
            places: HashMap::new(),
            book: None,
            page_place: RefCell::new(None),
            held_left: RefCell::new(None),
            home_failed: None,
            books_failed: None,
            book_failed: None,
            server_note: None,
            library_query: String::new(),
            download_failed: HashMap::new(),
            bytes_from: HashMap::new(),
            question: None,
            mode_open: false,
            restored: false,
            playback: None,
            generation: 0,
            pending_stops: 0,
            downloads: DownloadsView::default(),
            jobs: HashMap::new(),
            renewed: HashMap::new(),
            handed: HashMap::new(),
            lane: Lane::start(),
            opening: 0,
            looking: false,
            last_look: None,
            plain_pending: false,
        }
    }

    pub(crate) fn run(mut self, rx: Receiver<Work>) {
        while let Ok(work) = rx.recv() {
            match work {
                Work::Quit(done) => {
                    self.quit();
                    let _ = done.send(());
                    break;
                }
                Work::Event { event, epoch, at_ms } => self.event(event, epoch, at_ms),
                Work::Adopt { gen, client, fresh } if gen == self.client_gen => self.adopt(client, fresh),
                Work::SignInFailed { gen, server, username, message } if gen == self.client_gen => self.sign_in_failed(server, username, message),
                Work::Libraries { gen, list, chosen } if gen == self.client_gen => self.libraries_read(list, chosen),
                Work::Home { gen, library, shelves, places } if gen == self.client_gen && self.is_chosen(&library) => self.home_loaded(shelves, places),
                Work::Books { gen, library_id, library, sig } if gen == self.client_gen && self.is_chosen(&library_id) => self.books_loaded(*library, sig),
                Work::BookLoaded { gen, book } if gen == self.client_gen => self.book_loaded(book),
                Work::BookFailed { gen, id, error } if gen == self.client_gen => self.book_failed(id, &error),
                Work::LoadFailed { gen, library, home, books, error } if gen == self.client_gen && (library.is_empty() || self.is_chosen(&library)) => self.load_failed(home, books, &error),
                Work::Failed { gen, error } if gen == self.client_gen => self.failed(&error),
                Work::ReadDone { gen, token, complete } if gen == self.client_gen => self.read_done(token, complete),
                Work::Adopt { .. } | Work::SignInFailed { .. } | Work::Libraries { .. } | Work::Home { .. } | Work::Books { .. } | Work::BookLoaded { .. } | Work::BookFailed { .. } | Work::LoadFailed { .. } | Work::Failed { .. } | Work::ReadDone { .. } => {}
                Work::SessionOpened { token, result, at, epoch, asked_ms, client } => self.session_opened(token, result, at, epoch, asked_ms, client),
                Work::Synced { generation, place, listened, result, server_ms } => self.synced(generation, place, listened, result, server_ms),
                Work::ResumeChecked { generation, elsewhere, epoch, asked_ms } => self.resume_checked(generation, elsewhere, epoch, asked_ms),
                Work::Baseline { generation, place } => self.baseline(generation, place),
                Work::Rechecked { generation, elsewhere } => self.rechecked(generation, elsewhere),
                Work::DownloadReady { gen, job, lengths } if gen == self.client_gen => self.download_ready(job, lengths),
                Work::DownloadRenewed { gen, job, token } if gen == self.client_gen => self.download_renewed(&job, &token),
                Work::DownloadReady { .. } | Work::DownloadRenewed { .. } => {}
                Work::Route { gen, found } if gen == self.client_gen => self.route_found(found),
                Work::RouteLost { gen } if gen == self.client_gen => self.route_lost(),
                Work::Route { .. } | Work::RouteLost { .. } => {}
            }
        }
    }

    fn event(&mut self, event: Event, epoch: u64, at_ms: u64) {
        match event {
            Event::Started => self.started(),
            Event::PlayOn => self.play_on(epoch, at_ms),
            Event::ModeOpened => self.mode_opened(),
            Event::ModeClosed => self.mode_open = false,
            Event::Form { form, values } if form == screens::SIGN_IN => self.sign_in(values),
            // A tab's key: its first page.
            Event::Action { key, row: None } if self.view == View::Signed && Tab::from_key(key).is_some() => self.go_tab(Tab::from_key(key).unwrap_or_default()),
            // Enter on a row: a book's page, or a series' or an author's.
            Event::Row { list, row } if list == screens::SERIES => self.open(Page::Series(row)),
            Event::Row { list, row } if list == screens::AUTHORS => self.open(Page::Author(row)),
            // Enter on a download that failed tries it again.
            Event::Row { list, row } if list == screens::DOWNLOADS && self.download_failed.contains_key(&row) => self.download_key(&row),
            Event::Row { list, row } if list == screens::LIBRARY || list == screens::DOWNLOADS || list == screens::SERIES_PAGE => self.open(Page::Book(row)),
            // Enter on a card: the book's page.
            Event::Card { card, .. } => self.open(Page::Book(card)),
            // Enter on a chapter: the book from the chapter's start.
            Event::Row { list, row } if list.starts_with(screens::BOOK_LIST) && row == screens::WHOLE => {
                // A book with no chapters is one row: Enter plays it from the place, as P does.
                self.play_intent(&list[screens::BOOK_LIST.len()..], None, epoch, at_ms);
            }
            Event::Row { list, row } if list.starts_with(screens::BOOK_LIST) => {
                let book = &list[screens::BOOK_LIST.len()..];
                let chapter = self.book.as_ref().filter(|b| b.summary.id == book).and_then(|b| b.chapters.get(row.parse::<usize>().ok()?));
                if let Some(start) = chapter.map(|c| c.start) {
                    self.play_intent(book, Some(start), epoch, at_ms);
                }
            }
            // P on a row of a table or a card, or on a book's page.
            Event::Action { key: 'P', row } => {
                let book = row.or_else(|| self.page_book().map(str::to_owned));
                if let Some(book) = book {
                    self.play_intent(&book, None, epoch, at_ms);
                }
            }
            // s on the Library tab: the next sort.
            Event::Action { key: 'L', .. } => self.next_library(),
            // The Library's search box: the sections for the query, or the plain table for none.
            Event::Search { list, query } if list == screens::LIBRARY => {
                let query = query.trim().to_owned();
                if query != self.library_query {
                    self.library_query = query;
                    self.show();
                }
            }
            Event::Action { key: 's', .. } if self.tab == Tab::Library && self.stack.is_empty() => {
                self.sort = self.sort.next();
                self.show();
            }
            Event::Player(event) => self.player_event(event, at_ms),
            // D and x on a book's page, or on a row of Downloads.
            Event::Action { key: 'D', row } => {
                if let Some(id) = row.or_else(|| self.page_book().map(str::to_owned)) {
                    self.download_key(&id);
                }
            }
            Event::Action { key: 'x', row } => {
                if let Some(id) = row.or_else(|| self.page_book().map(str::to_owned)) {
                    self.ask_remove(&id);
                }
            }
            Event::Download(event) => self.download_event(event),
            Event::Action { key: 'r', .. } => self.reload(),
            Event::Action { key: 'X', .. } => self.ask_sign_out(),
            Event::Answer { id, yes } => self.answer(&id, yes),
            Event::Back => self.back(),
            _ => {}
        }
    }

    // ---- starting ----

    /// The plugin runs: the old sign-in and settings carried over (once), the settings read, what
    /// plays watched, and what is on this PC listed. Nothing reaches the network until the mode
    /// opens.
    fn started(&mut self) {
        carry_over(&self.host);
        self.settings = Settings::load(&self.host);
        self.host.watch(true);
        self.refresh_downloads();
    }

    /// The first time, the kept sign-in, then the library; later, what is known is shown at once
    /// and only the places and the shelves are read again (they may have moved on in another app
    /// meanwhile). The books are read again in the background only when the last complete read
    /// finished more than [`Config::books_stale_after`] ago and none is under way. A screen is
    /// shown only when something changed since the last one: the player draws the last screen it
    /// has.
    fn mode_opened(&mut self) {
        self.mode_open = true;
        if !self.restored {
            self.restore();
        } else if self.client.is_some() {
            self.look_again();
            let books = self.books_due();
            self.load_library(books);
        }
        if self.stale.get() {
            self.show();
        }
    }

    /// The kept sign-in, once: as the mode first opens, or as a book plays on after a hand-over.
    /// No network: the library loads once the mode is open.
    pub(crate) fn restore(&mut self) {
        if std::mem::replace(&mut self.restored, true) {
            return;
        }
        let Some(kept) = self.host.secret(CREDENTIALS) else {
            self.view = View::SignIn;
            return;
        };
        match Credentials::from_json(&kept).and_then(Client::from_credentials) {
            Ok(client) => self.adopt(client, false),
            Err(e) => {
                self.view = View::SignIn;
                self.form = SignIn { message: Some(plain(&e)), ..SignIn::default() };
            }
        }
    }

    // ---- signing in ----

    /// The sign-in form was sent: checked, then tried on a short thread. The password goes to
    /// that thread and nowhere else.
    fn sign_in(&mut self, mut values: BTreeMap<String, String>) {
        if self.form.busy {
            return;
        }
        let server = values.get("server").map_or("", |v| v.trim()).to_owned();
        let username = values.get("username").map_or("", |v| v.trim()).to_owned();
        let password = values.remove("password").unwrap_or_default();
        if server.is_empty() || username.is_empty() || password.is_empty() {
            self.form = SignIn { server, username, message: Some("Fill in the server address, your username and your password.".into()), busy: false };
            return self.show();
        }
        self.form = SignIn { server: server.clone(), username: username.clone(), message: None, busy: true };
        self.show();
        let (me, gen) = (self.me.clone(), self.client_gen);
        spawn("audiobooks-sign-in", move || {
            let work = match Client::sign_in(&server, &username, &password) {
                Ok(client) => Work::Adopt { gen, client, fresh: true },
                Err(e) => Work::SignInFailed { gen, server, username, message: plain(&e) },
            };
            let _ = me.send(work);
        });
    }

    fn sign_in_failed(&mut self, server: String, username: String, message: String) {
        self.form = SignIn { server, username, message: Some(message), busy: false };
        self.view = View::SignIn;
        self.show();
    }

    /// A working sign-in: kept as the secret when it is new (each rotated refresh token too, the
    /// moment it arrives), then the library.
    fn adopt(&mut self, client: Client, fresh: bool) {
        if fresh {
            let json = client.credentials().to_json();
            self.host.set_secret(CREDENTIALS, Some(&json));
            if self.host.secret(CREDENTIALS).as_deref() != Some(json.as_str()) {
                self.host.notice("Signed in, but the sign-in could not be kept: you will be asked again next time.");
            }
        }
        let host = self.host.clone();
        client.on_renewed(move |credentials| host.set_secret(CREDENTIALS, Some(&credentials.to_json())));
        self.client_gen += 1;
        let (me, gen) = (self.me.clone(), self.client_gen);
        client.on_route_lost(move || {
            let _ = me.send(Work::RouteLost { gen });
        });
        let client = Arc::new(client);
        // Before anything reads the library: requests wait for the kept route's check.
        self.looking = false;
        self.settle_route(&client);
        self.client = Some(client);
        self.form = SignIn::default();
        if matches!(self.view, View::Starting | View::SignIn) {
            self.view = View::Signed;
        }
        if self.mode_open {
            self.load_library(true);
        }
        self.show();
    }

    /// Asks before signing out.
    fn ask_sign_out(&mut self) {
        if self.client.is_none() {
            return;
        }
        self.question = Some(Question::SignOut);
        self.host.ask("sign-out", "Sign out of Audiobookshelf?");
    }

    /// Signs out on the server (on a short thread) and on this PC. A book held stops first, its
    /// place reported by the rules, and downloads stop (what arrived stays on this PC).
    fn sign_out(&mut self) {
        self.finish_playback(false, false);
        self.stop_downloads();
        self.client_gen += 1;
        if let Some(client) = self.client.take() {
            spawn("audiobooks-sign-out", move || {
                let _ = client.sign_out();
            });
        }
        self.host.set_secret(CREDENTIALS, None);
        self.forget_library();
        self.form = SignIn::default();
        self.view = View::SignIn;
        self.show();
    }

    /// The sign-in stopped working: back to the form, with the server and username, and the
    /// question left open forgotten, so a late yes does nothing.
    pub(crate) fn lost_sign_in(&mut self, message: &str) {
        let (server, username) = self.client.as_ref().map(|c| (c.server().to_owned(), c.username())).unwrap_or_default();
        self.client = None;
        self.client_gen += 1;
        self.forget_library();
        self.form = SignIn { server, username, message: Some(message.into()), busy: false };
        self.view = View::SignIn;
        self.show();
    }

    fn forget_library(&mut self) {
        self.question = None;
        self.libraries.clear();
        self.library_query.clear();
        self.home = None;
        self.library = None;
        self.books_sig = None;
        self.books_reading = None;
        self.books_read_at = None;
        self.downloads.forget_order();
        self.places.clear();
        self.stack.clear();
        self.book = None;
        self.home_failed = None;
        self.books_failed = None;
        self.book_failed = None;
        self.server_note = None;
    }

    fn answer(&mut self, id: &str, yes: bool) {
        match self.question.take() {
            Some(Question::SignOut) if id == "sign-out" && yes => self.sign_out(),
            Some(Question::Remove(book)) if id == "remove" && yes => self.remove_download(&book),
            _ => {}
        }
    }

    /// A failure from the server: back to sign in when the sign-in stopped working, otherwise a
    /// notice.
    pub(crate) fn failed(&mut self, e: &anyhow::Error) {
        if AbsError::of(e).is_some_and(AbsError::needs_sign_in) {
            self.lost_sign_in("Sign in again.");
        } else {
            self.host.notice(&plain(e));
        }
    }

    // ---- the books and a book's page (read on short threads) ----

    /// `r`: the places, the shelves and every book, read again at once, and shown when the list
    /// differs (unless a read of the books is already
    /// under way, which is as fresh as this one would be).
    fn reload(&mut self) {
        // On a book's page that could not be read, r reads the book again.
        if let Some((id, _)) = self.book_failed.take() {
            if self.page_book() == Some(id.as_str()) {
                self.read_book(id);
                return self.show();
            }
        }
        let books = !self.books_in_flight();
        let failed = self.home_failed.is_some() || self.books_failed.is_some();
        self.load_library(books);
        // A failure on screen gives way to "Loading..." until the read comes back.
        if failed {
            self.show();
        }
    }

    /// Whether a read of the books with the current sign-in is under way.
    fn books_in_flight(&self) -> bool {
        self.books_reading.is_some_and(|(gen, _)| gen == self.client_gen)
    }

    /// Whether a mode opening should read the books again: none is under way, and either none
    /// has been read or the last complete read finished more than the configured time ago.
    fn books_due(&self) -> bool {
        if self.books_in_flight() {
            return false;
        }
        match self.books_read_at {
            Some(at) => self.config.clock.now().saturating_duration_since(at) > self.config.books_stale_after,
            None => true,
        }
    }

    /// Reads Home's shelves and the user's places on a thread of their own, and, with `books`,
    /// every book on that same thread's side: Home shows as soon as its half is in, the Library
    /// when the books are. The orders and the groups are made on that thread, never on the
    /// worker, and only when the list differs from the one held.
    ///
    /// Only a thread that reads the books owns the in-flight marker: it is set here with a token
    /// and cleared only by that thread's own `ReadDone`.
    ///
    /// Every read, `r` included, reads at once and builds the Library and sends the screens only
    /// when the list differs from the one held.
    fn load_library(&mut self, books: bool) {
        let Some(client) = self.client.clone() else { return };
        let (me, gen) = (self.me.clone(), self.client_gen);
        let token = if books {
            self.read_token += 1;
            self.books_reading = Some((gen, self.read_token));
            self.read_token
        } else {
            0
        };
        // Read again: what failed before is no longer the news.
        self.home_failed = None;
        if books {
            self.books_failed = None;
        }
        let known = if self.library.is_some() { self.books_sig } else { None };
        // The library chosen (by id) is read; one the server no longer has gives way to the first.
        let want = self.settings.library.clone();
        spawn("audiobooks-library", move || {
            // Whether every book was read, whatever became of the shelves and the places.
            let mut read_all = false;
            // The library read, once known; before that, the one asked for.
            let chosen = RefCell::new(want.clone().unwrap_or_default());
            let read = || -> anyhow::Result<(Option<anyhow::Error>, Option<anyhow::Error>, bool)> {
                let libraries = client.libraries()?;
                let library = want.as_deref().and_then(|id| libraries.iter().find(|l| l.id == id)).or(libraries.first()).ok_or_else(|| anyhow::anyhow!("The server has no book library."))?;
                *chosen.borrow_mut() = library.id.clone();
                let _ = me.send(Work::Libraries { gen, list: libraries.clone(), chosen: library.id.clone() });
                std::thread::scope(|scope| {
                    // The book pages start at once, beside the shelves and the places.
                    let all = books.then(|| scope.spawn(|| client.books(&library.id)));
                    let shelves = scope.spawn(|| client.personalized(&library.id, 30));
                    let places = client.places();
                    let shelves = shelves.join().unwrap_or_else(|_| Err(anyhow::anyhow!("Reading the shelves failed.")));
                    let home = shelves.and_then(|shelves| Ok((shelves, places?)));
                    let home_failed = match home {
                        Ok((shelves, places)) => {
                            let places = places.into_iter().map(|p| (p.item_id.clone(), p)).collect();
                            let _ = me.send(Work::Home { gen, library: library.id.clone(), shelves: screens::home_order(shelves), places });
                            None
                        }
                        Err(e) => Some(e),
                    };
                    let mut books_failed = None;
                    let mut complete = false;
                    if let Some(all) = all {
                        match all.join().unwrap_or_else(|_| Err(anyhow::anyhow!("Reading the books failed."))) {
                            Ok(list) => {
                                complete = true;
                                let sig = books_signature(&list);
                                if known != Some(sig) {
                                    let _ = me.send(Work::Books { gen, library_id: library.id.clone(), library: Box::new(Library::new(list)), sig });
                                }
                            }
                            Err(e) => books_failed = Some(e),
                        }
                    }
                    Ok((home_failed, books_failed, complete))
                })
            };
            match read() {
                // The library list itself failed: every tab that needed it says why.
                Err(error) => {
                    let _ = me.send(Work::LoadFailed { gen, library: chosen.borrow().clone(), home: true, books: true, error });
                }
                Ok((home, books_err, complete)) => {
                    read_all = complete;
                    if let Some(error) = home {
                        let _ = me.send(Work::LoadFailed { gen, library: chosen.borrow().clone(), home: true, books: false, error });
                    }
                    if let Some(error) = books_err {
                        let _ = me.send(Work::LoadFailed { gen, library: chosen.borrow().clone(), home: false, books: true, error });
                    }
                }
            }
            if books {
                let _ = me.send(Work::ReadDone { gen, token, complete: read_all });
            }
        });
    }

    /// Whether `id` is the library shown: what a read of another one brings is dropped.
    fn is_chosen(&self, id: &str) -> bool {
        self.settings.library.as_deref().is_none_or(|chosen| chosen == id)
    }

    /// The server's book libraries, and the one the read that found them is of. A chosen library
    /// the server no longer has gives way to the one read, in memory only: the kept id stays.
    fn libraries_read(&mut self, list: Vec<BookLibrary>, chosen: String) {
        let kept = self.settings.library.as_deref().is_some_and(|id| list.iter().any(|l| l.id == id));
        if !kept {
            self.settings.library = Some(chosen);
        }
        let changed = self.libraries.len() != list.len() || self.libraries.iter().zip(&list).any(|(a, b)| a.id != b.id || a.name != b.name);
        self.libraries = list;
        if changed && self.library.is_some() {
            self.show();
        }
    }

    /// `L`: the next book library. What was read of this one is dropped, "Loading..." shows, and
    /// the next is read. Places stay: they are the user's, across libraries. The choice is kept.
    fn next_library(&mut self) {
        if self.libraries.len() < 2 || !self.stack.is_empty() {
            return;
        }
        let at = self.libraries.iter().position(|l| Some(l.id.as_str()) == self.settings.library.as_deref()).unwrap_or(0);
        let next = self.libraries[(at + 1) % self.libraries.len()].id.clone();
        self.host.set_setting("library", prestissimo_plugin::serde_json::json!(next));
        self.settings.library = Some(next);
        self.home = None;
        self.library = None;
        self.books_sig = None;
        self.books_read_at = None;
        self.books_reading = None;
        self.home_failed = None;
        self.books_failed = None;
        self.stack.clear();
        self.library_query.clear();
        self.book = None;
        self.book_failed = None;
        self.downloads.forget_order();
        self.show();
        self.load_library(true);
    }

    /// A read of Home's shelves or of the books failed. A lost sign-in goes to the form. Else the
    /// tab that has nothing to show says why (and no notice comes: the screen says it); a half
    /// already on screen gets a notice, as the screen has no place for it.
    fn load_failed(&mut self, home: bool, books: bool, error: &anyhow::Error) {
        if AbsError::of(error).is_some_and(AbsError::needs_sign_in) {
            return self.lost_sign_in("Sign in again.");
        }
        let message = plain_for(error, Asked::Libraries);
        // What lasts, said in the title row until a read works.
        let note = note_for(error, Asked::Libraries);
        let mut changed = self.server_note != note;
        self.server_note = note;
        let mut known = false;
        if home {
            if self.home.is_some() {
                known = true;
            } else {
                self.home_failed = Some(message.clone());
                changed = true;
            }
        }
        if books {
            if self.library.is_some() {
                known = true;
            } else {
                self.books_failed = Some(message.clone());
                changed = true;
            }
        }
        if known {
            self.host.notice(&message);
        }
        if changed {
            self.show();
        }
    }

    /// The thread that read the books is done: its marker is cleared (only if it is the one
    /// held), and a complete read is dated.
    fn read_done(&mut self, token: u64, complete: bool) {
        if self.books_reading.is_some_and(|(_, held)| held == token) {
            self.books_reading = None;
            if complete {
                self.books_read_at = Some(self.config.clock.now());
            }
        }
    }

    /// Home's shelves and the places as read: shown only when they are not what is known (a mode
    /// opening that finds nothing moved sends no screen).
    fn home_loaded(&mut self, shelves: Vec<PersonalShelf>, places: HashMap<String, Progress>) {
        self.home_failed = None;
        self.server_note = None;
        if self.home.as_ref() == Some(&shelves) && self.places == places {
            return;
        }
        self.home = Some(shelves);
        self.places = places;
        self.show();
    }

    fn books_loaded(&mut self, library: Library, sig: u64) {
        self.books_failed = None;
        self.server_note = None;
        self.library = Some(library);
        self.books_sig = Some(sig);
        self.downloads.forget_order();
        self.show();
        // A cover is known now: the plain port can be looked for, when the https route is not.
        self.look_plain();
    }

    /// Opens a page on top of the one shown, from what is known at once; a book's chapters are
    /// read on a short thread and fill the page in.
    fn open(&mut self, page: Page) {
        if self.view != View::Signed {
            return;
        }
        let book = if let Page::Book(id) = &page { Some(id.clone()) } else { None };
        self.stack.push(page);
        // The Library's search stays, so going back from a page found by it shows the results.
        self.book = None;
        self.book_failed = None;
        if let Some(id) = book {
            self.read_book(id);
        }
        self.show();
    }

    fn read_book(&mut self, id: String) {
        let Some(client) = self.client.clone() else { return };
        let (me, gen) = (self.me.clone(), self.client_gen);
        spawn("audiobooks-book", move || {
            let _ = me.send(match client.book(&id) {
                Ok(book) => Work::BookLoaded { gen, book: Box::new(book) },
                Err(error) => Work::BookFailed { gen, id, error },
            });
        });
    }

    /// The page's book could not be read: the page says why, with `r` to try again. A lost
    /// sign-in goes to the form.
    fn book_failed(&mut self, id: String, error: &anyhow::Error) {
        if AbsError::of(error).is_some_and(AbsError::needs_sign_in) {
            return self.lost_sign_in("Sign in again.");
        }
        if self.page_book() == Some(id.as_str()) {
            self.book_failed = Some((id, plain_for(error, Asked::Book)));
            self.server_note = note_for(error, Asked::Book);
            self.show();
        }
    }

    fn book_loaded(&mut self, book: Box<Book>) {
        self.server_note = None;
        // The place just read is the freshest there is.
        if let Some(place) = book.progress.clone() {
            self.places.insert(book.summary.id.clone(), place);
        }
        if self.page_book() == Some(book.summary.id.as_str()) {
            self.book_failed = None;
            self.book = Some(book);
            self.show();
        }
    }

    /// A tab's first page.
    fn go_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.library_query.clear();
        self.stack.clear();
        self.book = None;
        self.book_failed = None;
        self.show();
    }

    fn back(&mut self) {
        if self.stack.pop().is_some() {
            self.book = None;
            self.book_failed = None;
            // Back on a book's page (a series' page opened it): its chapters again.
            if let Some(Page::Book(id)) = self.stack.last().cloned() {
                self.read_book(id);
            }
            self.show();
        }
    }

    /// The id of the book whose page is on top.
    pub(crate) fn page_book(&self) -> Option<&str> {
        match self.stack.last() {
            Some(Page::Book(id)) => Some(id),
            _ => None,
        }
    }

    /// A book by id: as read in full when its page has been read (the most exact), else as the
    /// library or Home knows it.
    fn summary_of(&self, id: &str) -> Option<&BookSummary> {
        self.book
            .as_ref()
            .filter(|b| b.summary.id == id)
            .map(|b| &b.summary)
            .or_else(|| self.library.as_ref().and_then(|l| l.book(id)))
            .or_else(|| self.home.iter().flatten().flat_map(|s| &s.books).find(|b| b.id == id))
    }

    // ---- showing ----

    fn header(&self) -> Option<String> {
        let account = self.client.as_ref().map(|c| screens::header(&c.username(), c.server(), c.local_route().is_some(), c.local_plain()))?;
        // With more than one book library, the title row names the one shown.
        Some(match self.library_name() {
            Some(name) => format!("{name} · {account}"),
            None => account,
        })
    }

    /// The name of the library shown, when the server has two or more.
    fn library_name(&self) -> Option<&str> {
        if self.libraries.len() < 2 {
            return None;
        }
        let chosen = self.settings.library.as_deref()?;
        self.libraries.iter().find(|l| l.id == chosen).map(|l| l.name.as_str())
    }

    /// Where Back leads from the page on top, named in the hint row.
    fn back_label(&self) -> String {
        match self.stack.len().checked_sub(2).and_then(|i| self.stack.get(i)) {
            Some(Page::Book(_)) => "book".into(),
            Some(Page::Series(_)) => "series".into(),
            Some(Page::Author(_)) => "author".into(),
            None => self.tab.title().to_lowercase(),
        }
    }

    fn screen(&self) -> Screen {
        match &self.view {
            View::Starting => screens::text(None, "Signing in...", Vec::new(), None),
            View::SignIn => screens::sign_in(&self.form),
            View::Signed => self.signed_screen(),
        }
    }

    fn signed_screen(&self) -> Screen {
        let header = self.header().unwrap_or_default();
        let here = |id: &str| self.downloads.here(id);
        let ctx = Ctx { header: &header, held: self.held(), places: &self.places, here: &here, note: self.server_note, failed: &self.download_failed, library: self.library_name() };
        let loading = |tab: Tab| screens::loading(&header, tab);
        match self.stack.last() {
            Some(Page::Book(id)) => {
                let back = self.back_label();
                let book = self.book.as_deref().filter(|b| b.summary.id == *id);
                let failure = self.book_failed.as_ref().filter(|(failed, _)| failed == id).map(|(_, why)| why.as_str());
                match (self.summary_of(id), failure) {
                    (None, Some(why)) => screens::failed(&header, Some(self.tab), self.server_note, why, Some(&back)),
                    (None, None) => screens::text(Some(header.clone()), "Opening the book...", Vec::new(), Some(&back)),
                    (Some(summary), failure) => screens::book_page(&BookPage { account: &header, summary, book, place: self.places.get(id), held: ctx.held, here: here(id), back: &back, tab: self.tab, failure }),
                }
            }
            Some(Page::Series(name)) => match &self.library {
                Some(lib) => screens::series_page(&ctx, lib, name, &self.back_label()),
                None => Screen { tabs: screens::tab_bar(Tab::Series), back: Some(self.back_label()), ..loading(Tab::Series) },
            },
            Some(Page::Author(name)) => match &self.library {
                Some(lib) => screens::author_page(&ctx, lib, name, &self.back_label()),
                None => Screen { tabs: screens::tab_bar(Tab::Authors), back: Some(self.back_label()), ..loading(Tab::Authors) },
            },
            None => match (self.tab, &self.library, &self.home) {
                (Tab::Home, _, Some(shelves)) => screens::home(&ctx, shelves),
                (Tab::Library, Some(lib), _) if !self.library_query.is_empty() => screens::library_search(&ctx, lib, self.sort, &self.library_query),
                (Tab::Library, Some(lib), _) => screens::library_table(&ctx, lib, self.sort),
                (Tab::Series, Some(lib), _) => screens::series_table(&ctx, lib),
                (Tab::Authors, Some(lib), _) => screens::authors_table(&ctx, lib),
                (Tab::Downloads, lib, _) => {
                    let title_key = |id: &str| crate::library::natural_key(lib.as_ref().and_then(|l| l.book(id)).map_or(id, |b| b.title.as_str()));
                    screens::downloads_table(&ctx, &self.downloads.statuses(title_key), lib.as_ref())
                },
                // Nothing to show yet: why it could not be read, else that it is being read.
                (tab, ..) => {
                    let why = match tab {
                        Tab::Home => self.home_failed.as_deref(),
                        _ => self.books_failed.as_deref(),
                    };
                    match why {
                        Some(why) => screens::failed(&header, Some(tab), self.server_note, why, None),
                        None => loading(tab),
                    }
                }
            },
        }
    }

    /// Shows the screen for where the mode is, while it is on screen. Prestissimo keeps the last
    /// one shown, and the mode opening shows it again.
    pub(crate) fn show(&self) {
        if self.mode_open {
            self.stale.set(false);
            *self.page_place.borrow_mut() = self.place_on_page();
            *self.held_left.borrow_mut() = self.held_left_now();
            self.host.show(self.screen());
        } else {
            // Something changed that the player has not seen: the next mode opening shows it.
            self.stale.set(true);
        }
    }

    /// A place moved: while the mode is closed, the screen the player holds says the old one, so
    /// the next opening shows a new screen. While it is open nothing is shown (see
    /// `follow_page`).
    pub(crate) fn stale_when_closed(&self) {
        if !self.mode_open {
            self.stale.set(true);
        }
    }

    /// What the page of the book open says of the place now.
    fn place_on_page(&self) -> Option<PagePlace> {
        let id = self.page_book()?;
        let summary = self.summary_of(id)?;
        let book = self.book.as_deref().filter(|b| b.summary.id == id);
        Some(screens::page_place(summary, book, self.places.get(id), self.held()))
    }

    /// The book held and the time left in it as a screen of books says it now.
    fn held_left_now(&self) -> Option<(String, String)> {
        let held = self.held()?;
        let summary = self.summary_of(held.id)?;
        Some((held.id.to_owned(), screens::left_now(summary, self.places.get(held.id), Some(held))))
    }

    /// The page of the book playing, while it is on screen, shown again when what it says of the
    /// place changed (another chapter, another minute left): not for each place heard. Nothing
    /// else is shown for a place heard: never a tab, and never the library.
    pub(crate) fn follow_page(&self) {
        let on_page = self.playing_book().is_some_and(|id| self.page_of(id));
        if on_page {
            if self.place_on_page() != *self.page_place.borrow() {
                self.show();
            }
        } else if self.shows_times_left() && self.held_left_now() != *self.held_left.borrow() {
            // A screen of books says the time left in the book held: once a minute of play.
            self.show();
        }
    }

    /// Whether the screen on show says the time left in each book: Home, the Library, and a
    /// series' or an author's page.
    fn shows_times_left(&self) -> bool {
        self.on_books() && (!self.stack.is_empty() || matches!(self.tab, Tab::Home | Tab::Library))
    }

    /// Whether the page of book `id` is on screen.
    pub(crate) fn page_of(&self, id: &str) -> bool {
        self.mode_open && self.page_book() == Some(id)
    }

    /// Whether a screen of books with their marks (a tab or a series' or an author's page) is on
    /// screen.
    pub(crate) fn on_books(&self) -> bool {
        self.mode_open && self.view == View::Signed && self.page_book().is_none()
    }

    /// Whether the Downloads tab is on screen.
    pub(crate) fn on_downloads(&self) -> bool {
        self.mode_open && self.view == View::Signed && self.stack.is_empty() && self.tab == Tab::Downloads
    }

    /// Shows the screen again after the book held started or stopped playing (a play, a pause):
    /// the page of that book, or a screen of books, whose marks say `▶` or `‖`.
    pub(crate) fn show_page(&self) {
        // The Series and Authors tabs have no book marks: nothing on them changes with a play.
        let marked = self.on_books() && !(self.stack.is_empty() && matches!(self.tab, Tab::Series | Tab::Authors));
        if self.page_book().is_some_and(|id| self.playing_book() == Some(id)) || marked {
            self.show();
        }
    }

    // ---- quitting ----

    /// Prestissimo is quitting: the book's place, by the rules, within the quit limit.
    fn quit(&mut self) {
        self.quit_playback();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(status: u16, message: &str) -> anyhow::Error {
        AbsError::Server { status, message: message.into() }.into()
    }

    /// Every error becomes one plain sentence: a capital, a full stop, within 80 columns, and no
    /// status code, address or loopback name.
    #[test]
    fn every_error_is_one_plain_sentence() {
        let errors: Vec<(anyhow::Error, Vec<Asked>)> = vec![
            (AbsError::Offline("nothing answers at that address (connection refused)".into()).into(), vec![Asked::Anything]),
            (AbsError::Offline("the connection failed (http://127.0.0.1:1234/api: refused)".into()).into(), vec![Asked::Anything]),
            (AbsError::Offline("a secure connection could not be made, and a very long reason follows it that goes on and on and on".into()).into(), vec![Asked::Anything]),
            (AbsError::SignInNeeded.into(), vec![Asked::Anything]),
            (AbsError::LoginRefused.into(), vec![Asked::Anything]),
            (AbsError::BadAnswer("it does not speak HTTP at http://127.0.0.1".into()).into(), vec![Asked::Anything]),
            (AbsError::BadAddress("it is not a web address".into()).into(), vec![Asked::Anything]),
            (AbsError::Untrusted("UnknownIssuer".into()).into(), vec![Asked::Anything]),
            (server(301, "abs.example.com"), vec![Asked::Libraries]),
            (server(302, ""), vec![Asked::Anything]),
            (server(307, "a-very-long-host-name-that-goes-on-and-on.subdomain.another-long-label.example.com"), vec![Asked::Anything]),
            (server(404, "Not found"), vec![Asked::Anything, Asked::Book, Asked::Libraries]),
            (server(500, "boom 127.0.0.1"), vec![Asked::Anything]),
            (server(503, ""), vec![Asked::Anything]),
            (server(403, ""), vec![Asked::Anything]),
            (server(429, ""), vec![Asked::Anything]),
            (server(418, ""), vec![Asked::Anything]),
            (anyhow::anyhow!("This book has no audio to download."), vec![Asked::Anything]),
            (anyhow::anyhow!("os error 10061 at 127.0.0.1:80"), vec![Asked::Anything]),
            (anyhow::anyhow!(""), vec![Asked::Anything]),
        ];
        for (error, asked) in errors {
            for asked in asked {
                let text = plain_for(&error, asked);
                assert!(text.starts_with(char::is_uppercase), "{text}");
                assert!(text.ends_with('.'), "{text}");
                assert!(text.chars().count() <= 80, "{} chars: {text}", text.chars().count());
                assert!(!text.contains("127.0.0.1") && !text.contains("http://") && !text.contains("localhost"), "{text}");
                assert!(!text.as_bytes().windows(3).any(|w| w.iter().all(u8::is_ascii_digit)), "no bare status code: {text}");
            }
        }
        assert_eq!(plain_for(&server(301, "abs.example.com"), Asked::Libraries), "Audiobookshelf moved to abs.example.com: change it in Audiobooks' settings.");
        assert_eq!(plain_for(&server(302, ""), Asked::Anything), "Audiobookshelf moved to a new address: change it in Audiobooks' settings.");
        assert_eq!(plain_for(&server(404, ""), Asked::Book), "The server has no such book any more.");
        assert_eq!(plain_for(&server(404, ""), Asked::Libraries), "That address does not answer like an Audiobookshelf server.");
        assert_eq!(plain_for(&server(500, ""), Asked::Anything), "The server had a problem; try again later.");
        assert_eq!(plain_for(&AbsError::Offline("nothing answers at that address (connection refused)".into()).into(), Asked::Anything), "The server could not be reached: nothing answers at that address.");
        assert_eq!(note_for(&AbsError::Offline("x".into()).into(), Asked::Anything), Some("server not reached"));
        assert_eq!(note_for(&server(301, ""), Asked::Libraries), Some("address wrong"));
        assert_eq!(note_for(&server(404, ""), Asked::Book), None);
        assert_eq!(note_for(&server(500, ""), Asked::Libraries), None);
    }
}
