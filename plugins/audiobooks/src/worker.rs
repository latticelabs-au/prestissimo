//! The plugin's worker thread. It owns all of the plugin's state and does all of its work, one
//! piece at a time, in the order the events came: `Plugin::event` only hands each event over and
//! returns.
//!
//! Signing in and reading the library and a book run on short threads of their own, so a slow
//! server never holds up the worker; what they bring back comes here as [`Work`], tagged with the
//! sign-in it was read with, and is dropped when that sign-in has gone since.
//!
//! The worker sleeps on its channel. Nothing wakes it but an event or a short thread's answer:
//! no timer, so an idle plugin costs no CPU.

use crate::abs::{AbsError, Book, Client, Credentials};
use crate::carry_over::{carry_over, CREDENTIALS};
use crate::screens::{self, OnThisPc, Shelf, SignIn};
use crate::settings::{Settings, DEFAULT_SPEED, DEFAULT_VOLUME};
use prestissimo_plugin::{Event, Host, Screen};
use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

/// What reaches the worker.
pub(crate) enum Work {
    /// An event, with the plugin's play epoch as it stood when the event was handed over.
    Event { event: Event, epoch: u64 },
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
enum Question {
    SignOut,
}

pub(crate) struct Worker {
    host: Host,
    me: Sender<Work>,
    settings: Settings,
    client: Option<Arc<Client>>,
    /// Raised on every sign-in adopted, sign out and sign-in lost: what a thread brings back for
    /// an older one is dropped.
    client_gen: u64,
    view: View,
    form: SignIn,
    shelf: Option<Shelf>,
    /// The book of the page open, once read.
    book: Option<Box<Book>>,
    question: Option<Question>,
    /// The plugin's mode is on screen: only then is a screen shown.
    mode_open: bool,
    /// The mode has opened once: the kept sign-in has been tried.
    restored: bool,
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
    pub(crate) fn new(host: Host, me: Sender<Work>) -> Worker {
        Worker {
            host,
            me,
            // Loaded at Started, after the carry-over.
            settings: Settings { speed: DEFAULT_SPEED, volume: DEFAULT_VOLUME, device_id: String::new() },
            client: None,
            client_gen: 0,
            view: View::Starting,
            form: SignIn::default(),
            shelf: None,
            book: None,
            question: None,
            mode_open: false,
            restored: false,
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
                Work::Event { event, epoch } => self.event(event, epoch),
                Work::Adopt { gen, client, fresh } if gen == self.client_gen => self.adopt(client, fresh),
                Work::SignInFailed { gen, server, username, message } if gen == self.client_gen => self.sign_in_failed(server, username, message),
                Work::Loaded { gen, shelf } if gen == self.client_gen => self.loaded(shelf),
                Work::BookLoaded { gen, book } if gen == self.client_gen => self.book_loaded(book),
                Work::Failed { gen, error } if gen == self.client_gen => self.failed(&error),
                Work::Adopt { .. } | Work::SignInFailed { .. } | Work::Loaded { .. } | Work::BookLoaded { .. } | Work::Failed { .. } => {}
            }
        }
    }

    fn event(&mut self, event: Event, _epoch: u64) {
        match event {
            Event::Started => self.started(),
            Event::ModeOpened => self.mode_opened(),
            Event::ModeClosed => self.mode_open = false,
            Event::Form { form, values } if form == screens::SIGN_IN => self.sign_in(values),
            Event::Row { list, row } if list == screens::LIBRARY => {
                let id = row.strip_prefix(screens::CONTINUING).unwrap_or(&row).to_owned();
                self.open_book(id);
            }
            Event::Action { key: 'r', .. } => self.reload(),
            Event::Action { key: 'X', .. } => self.ask_sign_out(),
            Event::Answer { id, yes } => self.answer(&id, yes),
            Event::Back => self.back(),
            _ => {}
        }
    }

    // ---- starting ----

    /// The plugin runs: the old sign-in and settings carried over (once), the settings read, and
    /// what plays watched. Nothing reaches the network until the mode opens.
    fn started(&mut self) {
        carry_over(&self.host);
        self.settings = Settings::load(&self.host);
        self.host.watch(true);
    }

    /// The first time, the kept sign-in, then the library; later, the library again (places may
    /// have moved on in another app meanwhile).
    fn mode_opened(&mut self) {
        self.mode_open = true;
        if !self.restored {
            self.restored = true;
            self.restore();
        } else if self.client.is_some() {
            self.load_library();
        }
        self.show();
    }

    fn restore(&mut self) {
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
        self.load_library();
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

    /// Signs out on the server (on a short thread) and on this PC.
    fn sign_out(&mut self) {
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
    fn lost_sign_in(&mut self, message: &str) {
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
            _ => {}
        }
    }

    /// A failure from the server: back to sign in when the sign-in stopped working, otherwise a
    /// notice.
    fn failed(&mut self, e: &anyhow::Error) {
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
                Some(shelf) => screens::library(&self.header().unwrap_or_default(), shelf, None, |_| None),
            },
            View::Book(_) => match &self.book {
                None => screens::text(self.header(), "Opening the book...", Vec::new(), Some("library")),
                Some(book) => screens::book_page(self.header(), book, None, OnThisPc::Nothing),
            },
        }
    }

    /// Shows the screen for where the mode is, while it is on screen. Prestissimo keeps the last
    /// one shown, and the mode opening shows it again.
    fn show(&self) {
        if self.mode_open {
            self.host.show(self.screen());
        }
    }

    // ---- quitting ----

    /// Prestissimo is quitting: nothing to finish yet.
    fn quit(&mut self) {}
}
