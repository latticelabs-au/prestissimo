//! The plugin's worker thread. It owns all of the plugin's state and does all of its work, one
//! piece at a time, in the order the events came: `Plugin::event` only hands each event over and
//! returns.
//!
//! Signing in and reading the library and a book run on short threads of their own, so a slow
//! server never holds up the worker; what they bring back comes here as [`Work`], tagged with the
//! sign-in it was read with, and is dropped when that sign-in has gone since.
//!
//! Playing a book, opening its listening session, reporting its place and closing it happen here
//! (see [`crate::playback`]): the worker may wait on the server, but `Plugin::event` never does.
//!
//! The worker sleeps on its channel. Nothing wakes it but an event or a short thread's answer:
//! no timer, so an idle plugin costs no CPU. While a book plays, the player service's position
//! events drive the reports.

use crate::abs::{AbsError, Book, Client, Credentials, Progress};
use crate::carry_over::{carry_over, CREDENTIALS};
use crate::downloads::DownloadsView;
use crate::playback::Playback;
use crate::screens::{self, PagePlace, Shelf, SignIn};
use crate::settings::{Settings, DEFAULT_SPEED, DEFAULT_VOLUME};
use crate::{Config, Shared};
use prestissimo_plugin::{DownloadJob, Event, Host, Screen};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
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
    /// The library, read with the sign-in `gen`.
    Loaded { gen: u64, shelf: Shelf },
    /// A book, read for its page.
    BookLoaded { gen: u64, book: Box<Book> },
    /// A short thread's failure, to decide whether to sign in again.
    Failed { gen: u64, error: anyhow::Error },
    /// The server's place and clock as a session opened, for the playback `generation`.
    Baseline { generation: u64, place: Option<Progress> },
    /// The server's place read after a long pause: where another app moved the book on to, if it
    /// did.
    Rechecked { generation: u64, elsewhere: Option<f64> },
    /// A download ready to hand to the service, with each file's length (ino, seconds).
    DownloadReady { gen: u64, job: DownloadJob, lengths: Vec<(String, f64)> },
    /// A renewed token for a download refused as not signed in.
    DownloadRenewed { gen: u64, job: String, token: String },
}

/// The screen the mode shows.
#[derive(Clone, Debug, PartialEq)]
enum View {
    /// Before the first time the mode opened, and while the kept sign-in is tried.
    Starting,
    SignIn,
    Library,
    /// A book's page, by the book's id.
    Book(String),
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
    pub(crate) client: Option<Arc<Client>>,
    /// Raised on every sign-in adopted, sign out and sign-in lost: what a thread brings back for
    /// an older one is dropped.
    pub(crate) client_gen: u64,
    view: View,
    form: SignIn,
    shelf: Option<Shelf>,
    /// The book of the page open, once read.
    book: Option<Box<Book>>,
    /// What the page last shown says of the place, when a book's page was shown last.
    page_place: RefCell<Option<PagePlace>>,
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
}

/// Runs `work` on a short thread of its own.
pub(crate) fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).spawn(work);
}

/// A failure as one plain sentence for the screen. Never a token: the client's errors carry none.
pub(crate) fn plain(e: &anyhow::Error) -> String {
    match AbsError::of(e) {
        Some(AbsError::LoginRefused) => "That username and password were not accepted.".into(),
        Some(AbsError::SignInNeeded) => "Sign in again.".into(),
        Some(AbsError::Offline(why)) => format!("The server could not be reached: {why}"),
        _ => {
            let text = e.to_string();
            if text.is_empty() {
                "Something went wrong talking to the server.".into()
            } else {
                text
            }
        }
    }
}

impl Worker {
    pub(crate) fn new(host: Host, config: Config, shared: Arc<Shared>, me: Sender<Work>) -> Worker {
        Worker {
            host,
            config,
            shared,
            me,
            // Loaded at Started, after the carry-over.
            settings: Settings { speed: DEFAULT_SPEED, volume: DEFAULT_VOLUME, device_id: String::new() },
            client: None,
            client_gen: 0,
            view: View::Starting,
            form: SignIn::default(),
            shelf: None,
            book: None,
            page_place: RefCell::new(None),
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
                Work::Loaded { gen, shelf } if gen == self.client_gen => self.loaded(shelf),
                Work::BookLoaded { gen, book } if gen == self.client_gen => self.book_loaded(book),
                Work::Failed { gen, error } if gen == self.client_gen => self.failed(&error),
                Work::Adopt { .. } | Work::SignInFailed { .. } | Work::Loaded { .. } | Work::BookLoaded { .. } | Work::Failed { .. } => {}
                Work::Baseline { generation, place } => self.baseline(generation, place),
                Work::Rechecked { generation, elsewhere } => self.rechecked(generation, elsewhere),
                Work::DownloadReady { gen, job, lengths } if gen == self.client_gen => self.download_ready(job, lengths),
                Work::DownloadRenewed { gen, job, token } if gen == self.client_gen => self.download_renewed(&job, &token),
                Work::DownloadReady { .. } | Work::DownloadRenewed { .. } => {}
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
            Event::Row { list, row } if list == screens::LIBRARY => {
                let id = row.strip_prefix(screens::CONTINUING).unwrap_or(&row).to_owned();
                self.open_book(id);
            }
            // Enter on a chapter: the book from the chapter's start.
            Event::Row { list, row } if list.starts_with(screens::BOOK_LIST) => {
                let book = &list[screens::BOOK_LIST.len()..];
                let chapter = self.book.as_ref().filter(|b| b.summary.id == book).and_then(|b| b.chapters.get(row.parse::<usize>().ok()?));
                if let Some(start) = chapter.map(|c| c.start) {
                    self.play_intent(book, Some(start), epoch, at_ms);
                }
            }
            // P on a row of the library, or on a book's page.
            Event::Action { key: 'P', row } => {
                let book = match (row, &self.view) {
                    (Some(row), _) => Some(row.strip_prefix(screens::CONTINUING).unwrap_or(&row).to_owned()),
                    (None, View::Book(id)) => Some(id.clone()),
                    (None, _) => None,
                };
                if let Some(book) = book {
                    self.play_intent(&book, None, epoch, at_ms);
                }
            }
            Event::Player(event) => self.player_event(event, at_ms),
            // D and x on a book's page.
            Event::Action { key: 'D', .. } => {
                if let View::Book(id) = self.view.clone() {
                    self.download_key(&id);
                }
            }
            Event::Action { key: 'x', .. } => {
                if let View::Book(id) = self.view.clone() {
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

    /// The first time, the kept sign-in, then the library; later, the library again (places may
    /// have moved on in another app meanwhile).
    fn mode_opened(&mut self) {
        self.mode_open = true;
        if !self.restored {
            self.restore();
        } else if self.client.is_some() {
            self.load_library();
        }
        self.show();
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
        self.client = Some(Arc::new(client));
        self.client_gen += 1;
        self.form = SignIn::default();
        if matches!(self.view, View::Starting | View::SignIn) {
            self.view = View::Library;
        }
        if self.mode_open {
            self.load_library();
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
        self.shelf = None;
        self.book = None;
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

    // ---- the library and a book's page (read on short threads) ----

    fn reload(&mut self) {
        self.load_library();
    }

    fn load_library(&mut self) {
        let Some(client) = self.client.clone() else { return };
        let (me, gen) = (self.me.clone(), self.client_gen);
        spawn("audiobooks-library", move || {
            let loaded = (|| -> anyhow::Result<Shelf> {
                let libraries = client.libraries()?;
                let library = libraries.first().ok_or_else(|| anyhow::anyhow!("The server has no book library."))?;
                let books = client.books(&library.id)?;
                let continuing = client.continue_listening(&library.id, 30)?;
                let places = client.places()?.into_iter().map(|p| (p.item_id.clone(), p)).collect();
                Ok(Shelf::new(continuing, books, places))
            })();
            let _ = me.send(match loaded {
                Ok(shelf) => Work::Loaded { gen, shelf },
                Err(error) => Work::Failed { gen, error },
            });
        });
    }

    fn loaded(&mut self, shelf: Shelf) {
        self.shelf = Some(shelf);
        if self.view == View::Library {
            self.show();
        }
    }

    fn open_book(&mut self, id: String) {
        let Some(client) = self.client.clone() else { return };
        self.view = View::Book(id.clone());
        self.book = None;
        self.show();
        let (me, gen) = (self.me.clone(), self.client_gen);
        spawn("audiobooks-book", move || {
            let _ = me.send(match client.book(&id) {
                Ok(book) => Work::BookLoaded { gen, book: Box::new(book) },
                Err(error) => Work::Failed { gen, error },
            });
        });
    }

    fn book_loaded(&mut self, book: Box<Book>) {
        if self.view == View::Book(book.summary.id.clone()) {
            self.book = Some(book);
            self.show();
        }
    }

    fn back(&mut self) {
        if matches!(self.view, View::Book(_)) {
            self.view = View::Library;
            self.book = None;
            self.show();
        }
    }

    // ---- showing ----

    fn header(&self) -> Option<String> {
        self.client.as_ref().map(|c| screens::header(&c.username(), c.server()))
    }

    fn screen(&self) -> Screen {
        match &self.view {
            View::Starting => screens::text(None, "Signing in...", Vec::new(), None),
            View::SignIn => screens::sign_in(&self.form),
            View::Library => match &self.shelf {
                None => screens::library_loading(self.header()),
                Some(shelf) => screens::library(&self.header().unwrap_or_default(), shelf, self.playing_book(), |id| self.downloads.here(id).mark()),
            },
            View::Book(id) => match &self.book {
                None => screens::text(self.header(), "Opening the book...", Vec::new(), Some("library")),
                Some(book) => screens::book_page(self.header(), book, self.playing_at(id), self.downloads.here(id)),
            },
        }
    }

    /// Shows the screen for where the mode is, while it is on screen. Prestissimo keeps the last
    /// one shown, and the mode opening shows it again.
    pub(crate) fn show(&self) {
        if self.mode_open {
            *self.page_place.borrow_mut() = self.place_on_page();
            self.host.show(self.screen());
        }
    }

    /// What the page of the book open says of the place now, once the book is read.
    fn place_on_page(&self) -> Option<PagePlace> {
        let View::Book(id) = &self.view else { return None };
        self.book.as_ref().map(|book| screens::page_place(book, self.playing_at(id)))
    }

    /// The page of the book playing, while it is on screen, shown again when what it says of the
    /// place changed (another chapter, another minute left): not for each place heard.
    pub(crate) fn follow_page(&self) {
        let on_page = self.playing_book().is_some_and(|id| self.page_of(id));
        if on_page && self.place_on_page() != *self.page_place.borrow() {
            self.show();
        }
    }

    /// Whether the page of book `id` is on screen.
    pub(crate) fn page_of(&self, id: &str) -> bool {
        self.mode_open && matches!(&self.view, View::Book(open) if open == id)
    }

    /// Whether the library is on screen.
    pub(crate) fn on_library(&self) -> bool {
        self.mode_open && self.view == View::Library
    }

    /// Shows the page of the book held again, when it is on screen: its place line changed.
    pub(crate) fn show_page(&self) {
        if matches!(&self.view, View::Book(id) if self.playing_book() == Some(id.as_str())) {
            self.show();
        }
    }

    // ---- quitting ----

    /// Prestissimo is quitting: the book's place, by the rules, within the quit limit.
    fn quit(&mut self) {
        self.quit_playback();
    }
}
