//! Audiobooks, a Prestissimo plugin (see prestissimo_inproc): the books on an Audiobookshelf
//! server, played on the PC, with the place kept on the server so the Prologue app (or any other
//! Audiobookshelf app) carries on where Prestissimo stopped, and the other way round.
//!
//! The screen lives here; the server client, the player and the listening session live on the
//! plugin's worker thread ([`worker`]), which answers through the mailbox. Opening the screen is
//! the first time anything reaches the network. A book keeps playing after the screen closes; the
//! player then shows it in its now-playing bar and sends it the transport keys.

mod downloads;
mod settings;
mod ui;
mod worker;

#[cfg(test)]
mod tests;
/// Held by tests with a wall-clock budget, and by tests that make thousands of files, so a budget
/// never shares the CPU and the disk with another heavy test.
#[cfg(test)]
pub(crate) fn budget_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
/// The client's fake Audiobookshelf, for tests that run the real worker.
#[cfg(test)]
#[path = "../../audiobookshelf/tests/support/mod.rs"]
mod fake_abs;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use prestissimo_audiobookshelf::{Book, BookSummary, Chapter, Progress};
use prestissimo_inproc::{Command, Mailbox, NowPlaying, Plugin, Reply, SongInfo};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::any::Any;
use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Instant;
use worker::Work;

/// What the screen asks of the worker.
#[derive(Debug, PartialEq)]
pub(crate) enum Request {
    /// The saved sign-in, then the library (or the sign-in screen).
    Restore,
    SignIn { server: String, username: String, password: String },
    SignOut,
    /// The library again (it also brings places moved on elsewhere).
    Reload,
    /// A book's page: its chapters and place.
    Open(String),
    /// Play a book from `at` (book seconds), or from its place on the server.
    Play { book: String, at: Option<f64>, epoch: u64 },
    Transport(Command),
    Speed(f64),
    /// Apple Music is about to play: pause, report the place, close the session.
    Release { epoch: u64 },
    /// Download a book to this PC (after any download under way).
    Download(String),
    /// Stop a book's download, or take it off the waiting list.
    StopDownload(String),
    /// Remove a book's download from this PC.
    RemoveDownload(String),
}

/// The downloads as the screen shows them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct DownloadsView {
    /// Books downloaded whole.
    pub done: std::collections::HashSet<String>,
    /// Books partly downloaded (stopped, stalled or failed), with the bytes they hold here.
    pub partial: HashMap<String, u64>,
    /// The book downloading: bytes so far and its total.
    pub active: Option<(String, u64, u64)>,
    /// Books waiting their turn.
    pub waiting: Vec<String>,
}

impl DownloadsView {
    /// Whether a book is downloading or waiting its turn.
    pub fn busy(&self, id: &str) -> bool {
        self.active.as_ref().is_some_and(|(a, _, _)| a == id) || self.waiting.iter().any(|w| w == id)
    }
}

/// What the worker tells the screen.
#[derive(Debug)]
pub(crate) enum Update {
    NeedSignIn { server: String, username: String, message: Option<String> },
    SignedIn { server: String, username: String },
    Library { continuing: Vec<BookSummary>, books: Vec<BookSummary>, places: HashMap<String, Progress> },
    Book(Box<Book>),
    /// What plays; None when nothing of this plugin holds the speakers. `epoch` is the screen's
    /// epoch of the play or letting go behind it: anything older than the screen's is stale.
    Now { epoch: u64, now: Option<Now> },
    Downloads(DownloadsView),
    Notice(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// The player is opening the book (a long single-file book takes a few seconds).
    Opening,
    Playing,
    Paused,
}

/// The book that holds the speakers.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Now {
    pub book_id: String,
    pub title: String,
    pub author: String,
    pub chapters: Arc<Vec<Chapter>>,
    pub duration: f64,
    /// Book seconds.
    pub position: f64,
    pub state: State,
    pub speed: f64,
    pub volume: u8,
}

/// The chapter that holds `position`.
pub(crate) fn chapter_at(chapters: &[Chapter], position: f64) -> Option<&Chapter> {
    chapters.iter().find(|c| c.start <= position && position < c.end).or_else(|| chapters.last().filter(|c| position >= c.end))
}

pub(crate) enum Screen {
    /// Waiting for the saved sign-in to be tried.
    Starting,
    SignIn,
    Library,
    Book,
}

/// The sign-in form: server, username, password.
#[derive(Default)]
pub(crate) struct Form {
    pub fields: [String; 3],
    pub focus: usize,
    pub busy: bool,
    pub message: Option<String>,
}

/// One row of the library list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Row {
    Heading(&'static str),
    Continuing(usize),
    Book(usize),
}

#[derive(Default)]
pub(crate) struct Shelf {
    pub loaded: bool,
    pub continuing: Vec<BookSummary>,
    pub books: Vec<BookSummary>,
    pub places: HashMap<String, Progress>,
    /// Each book's title, authors, narrators and series in lower case, for search.
    pub folded: Vec<String>,
    pub search: Option<String>,
    pub rows: Vec<Row>,
    pub cursor: usize,
}

impl Shelf {
    fn set(&mut self, continuing: Vec<BookSummary>, mut books: Vec<BookSummary>, places: HashMap<String, Progress>) {
        books.sort_by_cached_key(|b| b.title.to_lowercase());
        self.folded = books
            .iter()
            .map(|b| {
                let series: Vec<&str> = b.series.iter().map(|s| s.name.as_str()).collect();
                format!("{} {} {} {}", b.title, b.authors.join(" "), b.narrators.join(" "), series.join(" ")).to_lowercase()
            })
            .collect();
        let selected = self.selected().map(|b| b.id.clone());
        self.continuing = continuing;
        self.books = books;
        self.places = places;
        self.loaded = true;
        self.rebuild();
        if let Some(id) = selected {
            if let Some(i) = self.rows.iter().position(|r| self.book_of(*r).is_some_and(|b| b.id == id)) {
                self.cursor = i;
            }
        }
    }

    /// The rows: Continue Listening and All Books, or the books matching the search.
    fn rebuild(&mut self) {
        self.rows.clear();
        match self.search.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
            Some(query) => {
                let words: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_owned).collect();
                self.rows.extend((0..self.books.len()).filter(|&i| words.iter().all(|w| self.folded[i].contains(w.as_str()))).map(Row::Book));
            }
            None => {
                if !self.continuing.is_empty() {
                    self.rows.push(Row::Heading("Continue Listening"));
                    self.rows.extend((0..self.continuing.len()).map(Row::Continuing));
                }
                self.rows.push(Row::Heading("All Books"));
                self.rows.extend((0..self.books.len()).map(Row::Book));
            }
        }
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        self.skip_heading(true);
    }

    pub fn book_of(&self, row: Row) -> Option<&BookSummary> {
        match row {
            Row::Heading(_) => None,
            Row::Continuing(i) => self.continuing.get(i),
            Row::Book(i) => self.books.get(i),
        }
    }

    pub fn selected(&self) -> Option<&BookSummary> {
        self.rows.get(self.cursor).and_then(|r| self.book_of(*r))
    }

    fn step(&mut self, by: isize) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() as isize - 1;
        self.cursor = (self.cursor as isize + by).clamp(0, last) as usize;
        self.skip_heading(by >= 0);
        if matches!(self.rows.get(self.cursor), Some(Row::Heading(_))) {
            self.skip_heading(by < 0);
        }
    }

    fn skip_heading(&mut self, down: bool) {
        while let Some(Row::Heading(_)) = self.rows.get(self.cursor) {
            if down {
                if self.cursor + 1 >= self.rows.len() {
                    break;
                }
                self.cursor += 1;
            } else {
                if self.cursor == 0 {
                    break;
                }
                self.cursor -= 1;
            }
        }
    }
}

/// A book's page.
pub(crate) struct Page {
    pub id: String,
    pub book: Option<Box<Book>>,
    pub cursor: usize,
}

/// The plugin.
pub struct Audiobooks {
    config: Option<worker::Config>,
    mailbox: Option<Mailbox>,
    worker: Option<Sender<Work>>,
    /// The player of the book that plays, for an instant pause (see [`worker::Audio`]).
    audio: worker::Audio,
    /// Raised by every play and every letting go (see [`Update::Now`]).
    epoch: u64,
    /// The same, for the worker to read at once (see [`worker::Epoch`]).
    shared_epoch: worker::Epoch,
    open: bool,
    /// The same, for the worker (see [`worker::ScreenOpen`]).
    shared_open: worker::ScreenOpen,
    pub(crate) screen: Screen,
    pub(crate) form: Form,
    pub(crate) shelf: Shelf,
    pub(crate) page: Option<Page>,
    pub(crate) now: Option<Now>,
    pub(crate) notice: Option<String>,
    pub(crate) account: Option<(String, String)>,
    pub(crate) confirm_sign_out: bool,
    pub(crate) downloads: DownloadsView,
    /// A book whose download waits for `y` to be removed.
    pub(crate) confirm_remove: Option<String>,
    /// The title of the mode `0` moves to, for the hints.
    pub(crate) next_mode: String,
}

impl Default for Audiobooks {
    fn default() -> Self {
        Self::new()
    }
}

impl Audiobooks {
    pub fn new() -> Self {
        Self::with_config(worker::Config::standard())
    }

    pub(crate) fn with_config(config: worker::Config) -> Self {
        Audiobooks {
            config: Some(config),
            mailbox: None,
            worker: None,
            audio: worker::Audio::default(),
            epoch: 0,
            shared_epoch: worker::Epoch::default(),
            open: false,
            shared_open: worker::ScreenOpen::default(),
            screen: Screen::Starting,
            form: Form::default(),
            shelf: Shelf::default(),
            page: None,
            now: None,
            notice: None,
            account: None,
            confirm_sign_out: false,
            downloads: DownloadsView::default(),
            confirm_remove: None,
            next_mode: "Apple Music".into(),
        }
    }

    fn ask(&mut self, request: Request) {
        if self.worker.is_none() {
            if let (Some(mailbox), Some(config)) = (self.mailbox.clone(), self.config.take()) {
                match worker::start(mailbox, config, self.audio.clone(), self.shared_epoch.clone(), self.shared_open.clone()) {
                    Ok(worker) => self.worker = Some(worker),
                    Err(e) => self.notice = Some(format!("Audiobooks could not start: {e}")),
                }
            }
        }
        if let Some(worker) = &self.worker {
            let _ = worker.send(Work::Request(request));
        }
    }

    /// Plays the selected book (or from a chapter), taking the speakers at once: the player stops
    /// Apple Music while the book opens.
    fn play(&mut self, book: &BookSummary, at: Option<f64>) {
        let place = self.shelf.places.get(&book.id).map_or(0.0, |p| p.current_time);
        self.now = Some(Now {
            book_id: book.id.clone(),
            title: book.title.clone(),
            author: book.authors.join(", "),
            chapters: Arc::new(Vec::new()),
            duration: book.duration,
            position: at.unwrap_or(place),
            state: State::Opening,
            speed: self.now.as_ref().map_or(settings::DEFAULT_SPEED, |n| n.speed),
            volume: self.now.as_ref().map_or(settings::DEFAULT_VOLUME, |n| n.volume),
        });
        let epoch = self.next_epoch();
        self.ask(Request::Play { book: book.id.clone(), at, epoch });
    }

    fn next_epoch(&mut self) -> u64 {
        self.epoch += 1;
        self.shared_epoch.store(self.epoch, std::sync::atomic::Ordering::Release);
        self.epoch
    }

    /// Silences the book at once (the player returns at once); the worker reports the place.
    fn quiet_now(&self) {
        if let Some(player) = self.audio.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            player.pause();
        }
    }

    /// A transport command for the worker, with an instant pause when it pauses, and the state
    /// shown flipped at once so a second press reads right.
    fn transport(&mut self, command: Command) {
        let Some(now) = self.now.as_mut() else { return };
        let going = matches!(now.state, State::Playing | State::Opening);
        // The screen pauses at once, so the worker is told what was decided here, not a toggle
        // it could read the other way round once the player's own Paused has reached it.
        let command = match command {
            Command::PlayPause if going => Command::Pause,
            Command::PlayPause => Command::Play,
            other => other,
        };
        if command == Command::Pause {
            now.state = State::Paused;
            self.quiet_now();
        }
        self.ask(Request::Transport(command));
    }

    fn update(&mut self, update: Update) {
        match update {
            Update::NeedSignIn { server, username, message } => {
                self.account = None;
                self.screen = Screen::SignIn;
                // A question left open would show over the form and take the first key after it.
                self.confirm_sign_out = false;
                self.confirm_remove = None;
                self.form.fields = [server, username, String::new()];
                self.form.focus = if self.form.fields[0].is_empty() { 0 } else if self.form.fields[1].is_empty() { 1 } else { 2 };
                self.form.busy = false;
                self.form.message = message;
            }
            Update::SignedIn { server, username } => {
                self.account = Some((server, username));
                self.form = Form::default();
                if matches!(self.screen, Screen::Starting | Screen::SignIn) {
                    self.screen = Screen::Library;
                }
            }
            Update::Library { continuing, books, places } => self.shelf.set(continuing, books, places),
            Update::Book(book) => {
                if let Some(page) = self.page.as_mut().filter(|p| p.id == book.summary.id) {
                    let place = book.progress.as_ref().map_or(0.0, |p| p.current_time);
                    page.cursor = book.chapters.iter().rposition(|c| c.start <= place).unwrap_or(0);
                    page.book = Some(book);
                }
            }
            Update::Now { epoch, now } => {
                if epoch >= self.epoch {
                    self.now = now;
                }
            }
            Update::Notice(message) => {
                self.form.busy = false;
                self.notice = Some(message);
            }
            Update::Downloads(view) => self.downloads = view,
        }
    }

    fn form_key(&mut self, key: KeyEvent) -> Reply {
        let form = &mut self.form;
        match key.code {
            KeyCode::Esc => return Reply::Ignored,
            KeyCode::Tab | KeyCode::Down => form.focus = (form.focus + 1) % 3,
            KeyCode::BackTab | KeyCode::Up => form.focus = (form.focus + 2) % 3,
            KeyCode::Backspace => {
                form.fields[form.focus].pop();
            }
            KeyCode::Enter if form.focus < 2 => form.focus += 1,
            KeyCode::Enter => {
                if form.busy {
                    return Reply::Handled;
                }
                let [server, username, password] = &form.fields;
                if server.trim().is_empty() || username.trim().is_empty() || password.is_empty() {
                    form.message = Some("Fill in the server address, your username and your password.".into());
                    return Reply::Handled;
                }
                let request = Request::SignIn { server: server.trim().to_owned(), username: username.trim().to_owned(), password: password.clone() };
                form.busy = true;
                form.message = None;
                form.fields[2].clear();
                self.ask(request);
            }
            KeyCode::Char(c) if !c.is_control() => {
                if form.fields[form.focus].chars().count() < 512 {
                    form.fields[form.focus].push(c);
                }
            }
            _ => {}
        }
        Reply::Handled
    }

    fn search_key(&mut self, key: KeyEvent) -> Reply {
        let shelf = &mut self.shelf;
        let Some(query) = shelf.search.as_mut() else { return Reply::Ignored };
        match key.code {
            KeyCode::Esc => {
                shelf.search = None;
                shelf.cursor = 0;
            }
            KeyCode::Enter => {
                if let Some(book) = shelf.selected().cloned() {
                    self.open_page(&book);
                }
                return Reply::Handled;
            }
            KeyCode::Backspace => {
                query.pop();
            }
            KeyCode::Up => {
                shelf.step(-1);
                return Reply::Handled;
            }
            KeyCode::Down => {
                shelf.step(1);
                return Reply::Handled;
            }
            KeyCode::Char(c) if !c.is_control() => query.push(c),
            _ => return Reply::Handled,
        }
        shelf.cursor = 0;
        shelf.rebuild();
        Reply::Handled
    }

    fn open_page(&mut self, book: &BookSummary) {
        self.page = Some(Page { id: book.id.clone(), book: None, cursor: 0 });
        self.screen = Screen::Book;
        self.ask(Request::Open(book.id.clone()));
    }

    /// Space, Left, Right, n, p, [ ] and + - while a book holds the speakers.
    fn transport_key(&mut self, code: KeyCode, repeat: bool) -> bool {
        let Some(now) = &self.now else { return false };
        let command = match code {
            KeyCode::Char(' ') if !repeat => Command::PlayPause,
            KeyCode::Left => Command::Back,
            KeyCode::Right => Command::Forward,
            KeyCode::Char('n') => Command::Next,
            KeyCode::Char('p') => Command::Previous,
            KeyCode::Char('+' | '=') => Command::SetVolume(now.volume.saturating_add(5).min(100)),
            KeyCode::Char('-' | '_') => Command::SetVolume(now.volume.saturating_sub(5)),
            KeyCode::Char('[' | ']') => {
                let step = if code == KeyCode::Char('[') { -0.1 } else { 0.1 };
                let speed = settings::clamp_speed(now.speed + step);
                self.ask(Request::Speed(speed));
                return true;
            }
            _ => return false,
        };
        self.transport(command);
        true
    }
}

impl Audiobooks {
    /// Lets go of the book at once: it pauses, its place is reported and its session closes.
    pub fn release_audio(&mut self) {
        if self.now.take().is_some() {
            self.quiet_now();
            let epoch = self.next_epoch();
            self.ask(Request::Release { epoch });
        }
    }
}

impl Plugin for Audiobooks {
    fn title(&self) -> &str {
        "Audiobooks"
    }

    fn next_mode(&mut self, title: &str) {
        if self.next_mode != title {
            self.next_mode = title.to_owned();
        }
    }

    fn id(&self) -> &str {
        "audiobooks"
    }

    fn attach(&mut self, mailbox: Mailbox) {
        self.mailbox = Some(mailbox);
    }

    fn open(&mut self) {
        self.open = true;
        self.shared_open.store(true, std::sync::atomic::Ordering::Release);
        match self.screen {
            Screen::Starting => self.ask(Request::Restore),
            // Places may have moved on in another app meanwhile.
            Screen::Library | Screen::Book => self.ask(Request::Reload),
            Screen::SignIn => {}
        }
    }

    fn close(&mut self) {
        self.open = false;
        self.shared_open.store(false, std::sync::atomic::Ordering::Release);
        self.confirm_sign_out = false;
        self.confirm_remove = None;
    }

    fn holds_audio(&self) -> bool {
        self.now.is_some()
    }

    fn key(&mut self, key: KeyEvent) -> Reply {
        // Ctrl or Alt alone are the player's; both together is AltGr typing a character.
        let (ctrl, alt) = (key.modifiers.contains(KeyModifiers::CONTROL), key.modifiers.contains(KeyModifiers::ALT));
        if !self.open || ctrl != alt {
            return Reply::Ignored;
        }
        let repeat = key.kind == KeyEventKind::Repeat;
        self.notice = None;
        if matches!(self.screen, Screen::SignIn) {
            return self.form_key(key);
        }
        if matches!(self.screen, Screen::Library) && self.shelf.search.is_some() {
            return self.search_key(key);
        }
        if self.confirm_sign_out {
            self.confirm_sign_out = false;
            if key.code == KeyCode::Char('y') {
                self.ask(Request::SignOut);
            }
            return Reply::Handled;
        }
        if let Some(id) = self.confirm_remove.take() {
            if key.code == KeyCode::Char('y') {
                self.ask(Request::RemoveDownload(id));
            }
            return Reply::Handled;
        }
        if self.transport_key(key.code, repeat) {
            return Reply::Handled;
        }
        match self.screen {
            Screen::Library => match key.code {
                KeyCode::Up | KeyCode::Char('k') => self.shelf.step(-1),
                KeyCode::Down | KeyCode::Char('j') => self.shelf.step(1),
                KeyCode::PageUp => self.shelf.step(-20),
                KeyCode::PageDown => self.shelf.step(20),
                KeyCode::Home => self.shelf.step(-(self.shelf.rows.len() as isize)),
                KeyCode::End => self.shelf.step(self.shelf.rows.len() as isize),
                KeyCode::Enter => {
                    if let Some(book) = self.shelf.selected().cloned() {
                        self.open_page(&book);
                    }
                }
                KeyCode::Char('P' | ' ') if !repeat => {
                    if let Some(book) = self.shelf.selected().cloned() {
                        self.play(&book, None);
                    }
                }
                KeyCode::Char('/') => {
                    self.shelf.search = Some(String::new());
                    self.shelf.cursor = 0;
                    self.shelf.rebuild();
                }
                KeyCode::Char('r') if !repeat => self.ask(Request::Reload),
                KeyCode::Char('X') => self.confirm_sign_out = true,
                _ => return Reply::Ignored,
            },
            Screen::Book => {
                let Some(page) = self.page.as_mut() else { return Reply::Ignored };
                let chapters = page.book.as_ref().map_or(0, |b| b.chapters.len());
                match key.code {
                    KeyCode::Esc | KeyCode::Backspace => {
                        self.page = None;
                        self.screen = Screen::Library;
                    }
                    KeyCode::Up | KeyCode::Char('k') => page.cursor = page.cursor.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => page.cursor = (page.cursor + 1).min(chapters.saturating_sub(1)),
                    KeyCode::PageUp => page.cursor = page.cursor.saturating_sub(20),
                    KeyCode::PageDown => page.cursor = (page.cursor + 20).min(chapters.saturating_sub(1)),
                    KeyCode::Char('D') if !repeat => {
                        let id = page.id.clone();
                        if self.downloads.done.contains(&id) {
                            self.confirm_remove = Some(id);
                        } else if self.downloads.busy(&id) {
                            self.ask(Request::StopDownload(id));
                        } else {
                            self.ask(Request::Download(id));
                        }
                    }
                    // Removes what is on this PC of the book, whole or not (asked first).
                    KeyCode::Delete | KeyCode::Char('x') if !repeat => {
                        let id = page.id.clone();
                        let d = &self.downloads;
                        if d.done.contains(&id) || d.partial.contains_key(&id) || d.busy(&id) {
                            self.confirm_remove = Some(id);
                        }
                    }
                    KeyCode::Enter | KeyCode::Char('P' | ' ') if !repeat => {
                        let Some(book) = page.book.as_ref() else { return Reply::Handled };
                        let at = (key.code == KeyCode::Enter).then(|| book.chapters.get(page.cursor).map(|c| c.start)).flatten();
                        let summary = book.summary.clone();
                        self.play(&summary, at);
                    }
                    _ => return Reply::Ignored,
                }
            }
            Screen::Starting | Screen::SignIn => return Reply::Ignored,
        }
        Reply::Handled
    }

    fn message(&mut self, message: Box<dyn Any + Send>) {
        if let Ok(update) = message.downcast::<Update>() {
            self.update(*update);
        }
    }

    fn draw(&self, buf: &mut Buffer, area: Rect, _now: Instant) {
        ui::draw(buf, area, self);
    }

    fn now_playing(&self, _now: Instant) -> Option<NowPlaying> {
        let now = self.now.as_ref()?;
        let (name, start, length) = match chapter_at(&now.chapters, now.position) {
            Some(c) => (c.title.clone(), c.start, (c.end - c.start).max(0.0)),
            None => (now.title.clone(), 0.0, now.duration),
        };
        Some(NowPlaying {
            song: SongInfo { name, album: now.title.clone(), artist: now.author.clone(), duration_ms: (length * 1000.0) as u32, catalog_id: None },
            state: match now.state {
                State::Playing => "playing",
                State::Paused => "paused",
                State::Opening => "loading",
            }
            .into(),
            position: (now.position - start).clamp(0.0, length.max(0.0)),
            duration: length,
            volume_percent: now.volume,
        })
    }

    /// The book's speed, which moves its place.
    fn speed(&self) -> f64 {
        self.now.as_ref().map_or(1.0, |now| now.speed)
    }

    fn command(&mut self, command: Command) -> Result<(), String> {
        if self.now.is_none() {
            return Err("No book is playing.".into());
        }
        self.transport(command);
        Ok(())
    }

    fn notice(&mut self, message: String) {
        self.notice = Some(message);
    }
}

impl Drop for Audiobooks {
    /// Quitting Prestissimo: the book goes quiet at once, and the worker gets a moment to put the
    /// place on the server before the process ends.
    fn drop(&mut self) {
        self.quiet_now();
        if let Some(worker) = &self.worker {
            let (done, wait) = std::sync::mpsc::channel();
            if worker.send(Work::Quit(done)).is_ok() {
                let _ = wait.recv_timeout(worker::QUIT_LIMIT + std::time::Duration::from_secs(1));
            }
        }
    }
}
