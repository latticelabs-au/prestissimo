//! Playing a book through Prestissimo's player service, with the place kept on the server as an
//! Audiobookshelf listening session, by the place rules of [`crate::places`]:
//!
//! - A playing session always reports: each [`crate::Config::report_every`] while position events
//!   come, at once on a skip, a chapter or a seek (a place [`JUMP_SLACK`] or more from where
//!   playing on would have put it), on each pause (whoever paused it), and as it closes. A place
//!   moved while paused is reported as the book plays on.
//! - A paused one writes its place as it closes only when the server's place is ours (it moved
//!   here since its last report, and nobody moved it on elsewhere meanwhile).
//! - A newer place set elsewhere wins: playing on after a pause of
//!   [`crate::Config::recheck_after`] or more first reads the server's place, holding reports
//!   until it knows, and moves there when another app moved the book on.
//!
//! Nothing here waits on the server: opening a session, each report, the read of the server's
//! place before playing on after a long pause and the close all run on the plugin's net lane
//! ([`crate::lane`]), in order, and what they find comes back to the worker as
//! [`crate::worker::Work`]. So a key (another tab, a page, Space) is answered at once while the
//! server takes its time.
//!
//! Reports take the place from the player service (`Host::position`). The plugin stops its own
//! book before it plays another, and drops the player's events until the `Stopped` of each stop
//! has come: until then they are the stopped book's. A stop the service refused while the
//! plugin held a book counts too: another plugin took the player service, and the book's
//! `Stopped` is on its way.

use crate::abs::{AbsError, Client, ListeningReport, PlaybackSession, Progress};
use crate::library::FINISH_MARGIN;
use crate::places::Ours;
use crate::screens::{Held, HeldBook};
use crate::settings::clamp_speed;
use crate::worker::{spawn, Work, Worker};
use std::sync::Arc;
use prestissimo_plugin::serde_json::{json, Value};
use prestissimo_plugin::{ChapterSpec, PlayRequest, PlayerCommand, PlayerEvent, TrackSpec};
use std::sync::atomic::Ordering;
use std::sync::mpsc::channel;
use std::time::Instant;

/// What Left skips back, and Right forward.
pub(crate) const BACK: f64 = 15.0;
pub(crate) const FORWARD: f64 = 30.0;
/// The setting that names the book playing when Prestissimo quit, to play on after a hand-over.
pub(crate) const PLAY_ON: &str = "play_on";
/// A place this many seconds or more from where playing on would have put it is a jump (a skip,
/// a chapter, a seek), as Prestissimo's watchers count it.
pub(crate) const JUMP_SLACK: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// Asked of the player service, not yet heard playing.
    Opening,
    Playing,
    Paused,
}

/// The book that holds the player service, and its listening session.
pub(crate) struct Playback {
    pub(crate) session: PlaybackSession,
    pub(crate) title: String,
    /// The place as last heard, in book seconds.
    pub(crate) position: f64,
    /// When the place was last heard from the player (milliseconds since 1970, as its event was
    /// handed over), to tell a jump from playing on.
    heard_ms: u64,
    pub(crate) state: State,
    /// Since when it has been playing, for the listened time.
    playing_since: Option<Instant>,
    /// Seconds listened since the last report that reached the server.
    listened: f64,
    paused_at: Option<Instant>,
    last_report: Instant,
    /// Played or moved since the last report that reached the server.
    dirty: bool,
    /// What the server can hold of ours, and its clock for it.
    ours: Ours,
    /// The server no longer knows this session (it restarted, say): playing on opens a new one.
    lost: bool,
    /// Some of it plays from its download on this PC (its files are open while it plays).
    pub(crate) local: bool,
    /// Playing on after a long pause: the server's place is being read, and reports wait.
    rechecking: bool,
    /// `P` on the paused book after a long pause: the server's place is being read before it
    /// plays on.
    checking: bool,
    /// The place the last report sent: a place moved from it (a skip while paused) is a move.
    sent: f64,
    /// Tells what short threads bring back for this playback from what they bring for another.
    generation: u64,
}

impl Playback {
    /// Moves the listened time on to now.
    fn count_listening(&mut self) {
        if let Some(since) = self.playing_since.take() {
            self.listened += since.elapsed().as_secs_f64();
            if self.state == State::Playing {
                self.playing_since = Some(Instant::now());
            }
        }
    }

    /// A report of now, at `place` (the player service's) when it has one.
    fn report_now(&mut self, place: Option<f64>) -> ListeningReport {
        self.count_listening();
        if let Some(place) = place {
            self.position = place;
        }
        if (self.position - self.sent).abs() > 1.0 {
            self.dirty = true;
        }
        ListeningReport { current_time: self.position, time_listened: self.listened, duration: self.session.duration }
    }

    /// Playing for sure: its place is newer than any elsewhere. Not while the server's place is
    /// being read after a long pause.
    fn surely_playing(&self) -> bool {
        self.state == State::Playing && !self.rechecking
    }

    /// The place `at`, heard from the player in an event handed over at `at_ms`. True when it
    /// jumped: [`JUMP_SLACK`] or more from where playing on at `speed` since the place last heard
    /// would have put it. Measured by when the events were handed over, not by when the worker
    /// got to them, so a worker held up on the server never takes playing on for a jump.
    fn heard(&mut self, at: f64, at_ms: u64, speed: f64) -> bool {
        let moved = if self.state == State::Playing { at_ms.saturating_sub(self.heard_ms) as f64 / 1000.0 * speed } else { 0.0 };
        let jumped = (at - (self.position + moved)).abs() >= JUMP_SLACK;
        self.position = at;
        self.heard_ms = self.heard_ms.max(at_ms);
        jumped
    }

    /// Moved since the last report sent by a jump's worth: a skip while paused, say.
    fn moved_since_sent(&self) -> bool {
        (self.position - self.sent).abs() >= JUMP_SLACK
    }
}

/// The server's place for `item` when it was moved on elsewhere since our last report: it is not
/// a place we can have written, it is newer, and it differs from where we are (`here`).
pub(crate) fn moved_elsewhere(client: &Client, item: &str, ours: &Ours, here: f64) -> Option<f64> {
    let place = client.place(item).ok()??;
    ours.elsewhere(place.current_time, place.last_update_ms, here).then_some(place.current_time)
}

/// The player service's request for a session: its tracks, chapters, the plugin's speed and
/// the skips. The volume is the player's, so the field only says the default.
fn request(session: &PlaybackSession, tracks: Vec<TrackSpec>, at: f64, speed: f64) -> PlayRequest {
    PlayRequest {
        tracks,
        at,
        speed,
        volume: 100,
        chapters: session.chapters.iter().map(|c| ChapterSpec { title: c.title.clone(), start: c.start, end: c.end }).collect(),
        back_secs: BACK,
        forward_secs: FORWARD,
        title: session.display_title.clone(),
        author: session.display_author.clone(),
    }
}

impl Worker {
    /// The book that holds the player service, by id.
    pub(crate) fn playing_book(&self) -> Option<&str> {
        self.playback.as_ref().map(|p| p.session.item_id.as_str())
    }

    /// The book that holds the player service, whether it plays or is paused, and where it is.
    /// One still opening counts as playing: `P` does nothing for it either.
    pub(crate) fn held(&self) -> Option<HeldBook<'_>> {
        self.playback.as_ref().map(|p| HeldBook { id: p.session.item_id.as_str(), state: if p.state == State::Paused { Held::Paused } else { Held::Playing }, at: p.position })
    }

    /// Whether a play asked for with `epoch` at `asked_ms` was overtaken: a later play intent
    /// came, or another source started to play since.
    fn overtaken(&self, epoch: u64, asked_ms: u64) -> bool {
        self.shared.epoch.load(Ordering::SeqCst) > epoch || self.shared.other_started_ms.load(Ordering::SeqCst) > asked_ms
    }

    /// `P` on a book, or Enter on a chapter (`at`). `P` on the book already held plays it on from
    /// where it paused, checking the server's place first; on one playing, it does nothing.
    pub(crate) fn play_intent(&mut self, book: &str, at: Option<f64>, epoch: u64, asked_ms: u64) {
        match self.playback.as_ref().filter(|p| p.session.item_id == book && at.is_none()).map(|p| p.state) {
            Some(State::Paused) => {
                // Paused within the finish margin of the end: the page says "Finished.", so `P`
                // starts the book again rather than playing out its last seconds.
                let held = self.playback.as_ref().map(|p| (p.position, p.session.duration));
                let here = self.host.position().or(held.map(|h| h.0));
                match (here, held) {
                    (Some(at), Some((_, total))) if total > 0.0 && total - at <= crate::library::FINISH_MARGIN => self.play(book, Some(0.0), epoch, asked_ms),
                    _ => self.resume(epoch, asked_ms),
                }
            }
            Some(State::Playing | State::Opening) => {}
            None => self.play(book, at, epoch, asked_ms),
        }
    }

    /// After a hand-over, the book that played at Quit plays on, from the server's place.
    pub(crate) fn play_on(&mut self, epoch: u64, asked_ms: u64) {
        let Some(book) = self.host.setting(PLAY_ON).and_then(|v| v.as_str().map(str::to_owned)) else { return };
        self.restore();
        self.play(&book, None, epoch, asked_ms);
    }

    /// Plays a book from `at`, or from the server's place: the book held stops first (its place
    /// reported by the rules), then a session opens on the net lane, and the player service plays
    /// it when it has opened ([`Worker::session_opened`]). A play overtaken while its session
    /// opened never starts, and its session closes without a report.
    pub(crate) fn play(&mut self, book: &str, at: Option<f64>, epoch: u64, asked_ms: u64) {
        self.finish_playback(false, false);
        let Some(client) = self.client.clone() else {
            self.host.notice("Sign in first.");
            return self.show();
        };
        self.opening += 1;
        let (token, me, device, book) = (self.opening, self.me.clone(), self.settings.device_id.clone(), book.to_owned());
        self.lane.run(move || {
            let result = client.play(&book, &device);
            if let Err(gone) = me.send(Work::SessionOpened { token, result, at, epoch, asked_ms, client: Arc::clone(&client) }) {
                // The worker has quit: a session nobody will play is closed.
                if let Work::SessionOpened { result: Ok(session), .. } = gone.0 {
                    let _ = client.close_without_report(&session.id);
                }
            }
        });
    }

    /// The session a play asked for opened, or failed.
    pub(crate) fn session_opened(&mut self, token: u64, result: Result<PlaybackSession, anyhow::Error>, at: Option<f64>, epoch: u64, asked_ms: u64, client: Arc<Client>) {
        let current = token == self.opening && self.client.as_ref().is_some_and(|c| Arc::ptr_eq(c, &client));
        let session = match result {
            Ok(session) => session,
            Err(e) => {
                if current {
                    self.failed(&e);
                    self.show();
                }
                return;
            }
        };
        if !current || self.overtaken(epoch, asked_ms) {
            let id = session.id;
            self.lane.run(move || {
                let _ = client.close_without_report(&id);
            });
            return;
        }
        let book = session.item_id.clone();
        let finished = session.duration > 0.0 && session.current_time >= session.duration - FINISH_MARGIN;
        let start = at.unwrap_or(if finished { 0.0 } else { session.current_time }).clamp(0.0, session.duration.max(0.0));
        // From this PC for a book downloaded whole; otherwise the session's own addresses, which
        // need no token while it is open.
        let (tracks, local) = self.tracks_for(&session, |index| client.session_track_url(&session.id, index));
        if let Err(message) = self.host.play(request(&session, tracks, start, self.settings.speed)) {
            let id = session.id;
            self.lane.run(move || {
                let _ = client.close_without_report(&id);
            });
            self.host.notice(&message);
            return self.show();
        }
        self.generation += 1;
        let session_start = session.current_time;
        self.playback = Some(Playback {
            title: session.display_title.clone(),
            session,
            position: start,
            heard_ms: crate::now_ms(),
            state: State::Opening,
            playing_since: None,
            listened: 0.0,
            paused_at: None,
            last_report: Instant::now(),
            // Starting somewhere other than the server's place is a move to report.
            dirty: at.is_some(),
            ours: Ours::opened(session_start),
            lost: false,
            local,
            rechecking: false,
            checking: false,
            sent: session_start,
            generation: self.generation,
        });
        // The server's own place and clock as the session opened (a finished book's session opens
        // at 0 while its place stays at the end): the baseline for "moved on elsewhere".
        let (me, generation, item) = (self.me.clone(), self.generation, book);
        self.lane.run(move || {
            let _ = me.send(Work::Baseline { generation, place: client.place(&item).ok().flatten() });
        });
        self.show();
    }

    /// The server's place and clock as the session opened, until a report of ours lands.
    pub(crate) fn baseline(&mut self, generation: u64, place: Option<Progress>) {
        let (Some(p), Some(place)) = (self.playback.as_mut().filter(|p| p.generation == generation), place) else { return };
        p.ours.baseline(place.current_time, place.last_update_ms);
    }

    /// `P` on the book held, paused: after a long pause the server's place may have moved on
    /// elsewhere (Prologue on the phone), so it is read first, on the net lane, and then it plays
    /// from there ([`Worker::resume_checked`]). After a short pause it plays on at once.
    fn resume(&mut self, epoch: u64, asked_ms: u64) {
        let recheck_after = self.config.recheck_after;
        let place = self.host.position();
        let client = self.client.clone();
        let Some(p) = self.playback.as_mut() else { return };
        if p.checking {
            return;
        }
        if let (true, Some(client)) = (p.paused_at.is_some_and(|t| t.elapsed() >= recheck_after), client) {
            p.checking = true;
            p.rechecking = true;
            let here = place.unwrap_or(p.position);
            let (me, generation, item, ours) = (self.me.clone(), p.generation, p.session.item_id.clone(), p.ours.clone());
            self.lane.run(move || {
                let elsewhere = moved_elsewhere(&client, &item, &ours, here);
                let _ = me.send(Work::ResumeChecked { generation, elsewhere, epoch, asked_ms });
            });
            return;
        }
        self.resume_at(None, epoch, asked_ms);
    }

    /// The server's place, read before playing on: moved on elsewhere, the book plays from there.
    pub(crate) fn resume_checked(&mut self, generation: u64, elsewhere: Option<f64>, epoch: u64, asked_ms: u64) {
        let Some(p) = self.playback.as_mut().filter(|p| p.generation == generation) else { return };
        p.checking = false;
        p.rechecking = false;
        self.resume_at(elsewhere, epoch, asked_ms);
    }

    /// Plays the paused book on, from where another app moved it (`elsewhere`) or where it is.
    fn resume_at(&mut self, elsewhere: Option<f64>, epoch: u64, asked_ms: u64) {
        let place = self.host.position();
        let Some(p) = self.playback.as_mut() else { return };
        let here = place.unwrap_or(p.position);
        let mut target = here;
        if let Some(elsewhere) = elsewhere {
            target = elsewhere;
            p.dirty = false;
            // Adopted: from here on the server holding this place means nothing new.
            p.ours.adopted(elsewhere);
            p.sent = elsewhere;
        }
        if !p.lost {
            if (target - here).abs() > 0.5 {
                let _ = self.host.player(PlayerCommand::Seek(target));
                p.position = target;
            }
            if self.host.player(PlayerCommand::Resume).is_ok() {
                p.count_listening();
                p.state = State::Playing;
                p.playing_since = Some(Instant::now());
                p.paused_at = None;
                p.heard_ms = crate::now_ms();
                p.dirty = true;
                // Moved while paused (a skip): reported now it plays on.
                if p.moved_since_sent() {
                    self.report(false);
                }
                return self.show_page();
            }
        }
        // The server lost the session, or the service let the book go: a fresh session from here.
        let (book, moved) = (p.session.item_id.clone(), p.dirty);
        self.play(&book, Some(target), epoch, asked_ms);
        if let Some(p) = self.playback.as_mut() {
            p.dirty = moved;
        }
    }

    /// What the player service did for the plugin, in an event handed over at `at_ms`.
    pub(crate) fn player_event(&mut self, event: PlayerEvent, at_ms: u64) {
        if self.pending_stops > 0 {
            // The book stopped is still being heard from, up to its Stopped.
            if matches!(event, PlayerEvent::Stopped { .. }) {
                self.pending_stops -= 1;
            }
            return;
        }
        match event {
            // Kept for the next book, whoever changed them.
            PlayerEvent::Speed { speed } => {
                self.settings.speed = clamp_speed(speed);
                return self.settings.save(&self.host);
            }
            _ => {}
        }
        let (recheck_after, report_every, speed) = (self.config.recheck_after, self.config.report_every, self.settings.speed);
        let Some(p) = self.playback.as_mut() else { return };
        match event {
            PlayerEvent::Playing { at } => {
                p.heard(at, at_ms, speed);
                if p.state == State::Playing {
                    return;
                }
                let paused = p.state == State::Paused;
                let long_pause = p.paused_at.is_some_and(|t| t.elapsed() >= recheck_after);
                p.state = State::Playing;
                p.playing_since = Some(Instant::now());
                p.paused_at = None;
                p.dirty = true;
                if p.lost {
                    // Played on (a key, a media key, an AI client) with the session gone: a fresh one.
                    let (book, moved) = (p.session.item_id.clone(), p.dirty);
                    let epoch = self.shared.epoch.load(Ordering::SeqCst);
                    self.play(&book, Some(at), epoch, crate::now_ms());
                    if let Some(p) = self.playback.as_mut() {
                        p.dirty = moved;
                    }
                    return;
                }
                if long_pause {
                    self.recheck();
                } else if paused && p.moved_since_sent() {
                    // Moved while paused (a skip, a media key, an AI client): reported now it
                    // plays on.
                    self.report(false);
                }
                self.show_page();
            }
            PlayerEvent::Paused { at } => {
                p.heard(at, at_ms, speed);
                if p.state == State::Paused {
                    return;
                }
                p.count_listening();
                p.state = State::Paused;
                p.playing_since = None;
                p.paused_at = Some(Instant::now());
                self.report(true);
                self.show_page();
            }
            PlayerEvent::Position { at } => {
                // A jump (a skip, a chapter, a seek, by a key, a media key or an AI client) is
                // reported at once; playing on, each report interval.
                let jumped = p.heard(at, at_ms, speed);
                if p.surely_playing() && (jumped || p.last_report.elapsed() >= report_every) {
                    self.report(false);
                }
                self.follow_page();
            }
            PlayerEvent::Track { .. } => {}
            PlayerEvent::Ended => {
                p.position = p.session.duration;
                p.dirty = true;
                let title = p.title.clone();
                self.finish_playback(true, false);
                self.host.notice(&format!("Finished {title}."));
                self.show();
            }
            PlayerEvent::Error { message, fatal } => {
                if fatal {
                    // The stream broke: playing on opens a fresh session from the place.
                    p.lost = true;
                    if p.state == State::Opening {
                        p.state = State::Paused;
                        p.paused_at = Some(Instant::now());
                    }
                }
                self.host.notice(&message);
            }
            PlayerEvent::Stopped { at } => {
                // Another plugin played, or the service stopped by itself.
                p.position = at;
                self.finish_playback(false, true);
                self.show();
            }
            PlayerEvent::Speed { .. } | PlayerEvent::Volume { .. } => {}
        }
    }

    /// Playing on after a long pause: reports wait while a short thread reads the server's place.
    fn recheck(&mut self) {
        let Some(client) = self.client.clone() else { return };
        let Some(p) = self.playback.as_mut() else { return };
        p.rechecking = true;
        let (me, generation, item, ours, here) = (self.me.clone(), p.generation, p.session.item_id.clone(), p.ours.clone(), p.position);
        spawn("audiobooks-recheck", move || {
            let elsewhere = moved_elsewhere(&client, &item, &ours, here);
            let _ = me.send(Work::Rechecked { generation, elsewhere });
        });
    }

    /// The server's place, read after a long pause: moved on elsewhere, the book moves there and
    /// takes it as its own; otherwise a report that waited goes now.
    pub(crate) fn rechecked(&mut self, generation: u64, elsewhere: Option<f64>) {
        let Some(p) = self.playback.as_mut().filter(|p| p.generation == generation) else { return };
        p.rechecking = false;
        match elsewhere {
            Some(to) => {
                let _ = self.host.player(PlayerCommand::Seek(to));
                p.position = to;
                p.sent = to;
                p.ours.adopted(to);
                p.dirty = false;
            }
            None if p.state == State::Paused && p.dirty => self.report(true),
            None => {}
        }
    }

    /// Reports the place to the server (the listening session's sync), on the net lane: what it
    /// came to returns as [`Worker::synced`]. With `note_time`, the server's clock for the place
    /// is read after it, for the newer-place check. Never while the server's place is being read
    /// after a long pause.
    pub(crate) fn report(&mut self, note_time: bool) {
        if self.playback.as_ref().is_none_or(|p| p.rechecking) {
            return;
        }
        let place = self.host.position();
        let client = self.client.clone();
        let Some(p) = self.playback.as_mut() else { return };
        let report = p.report_now(place);
        p.last_report = Instant::now();
        let Some(client) = client else { return };
        // Sent: even if the answer is lost, this place on the server is ours. The listened time
        // goes with it and comes back if it fails.
        p.ours.sent(report.current_time);
        p.sent = report.current_time;
        p.listened = 0.0;
        p.dirty = false;
        let (me, session, item, generation) = (self.me.clone(), p.session.id.clone(), p.session.item_id.clone(), p.generation);
        self.lane.run(move || {
            let result = client.sync(&session, &report);
            let server_ms = if note_time && result.is_ok() { client.place(&item).ok().flatten().map(|p| p.last_update_ms) } else { None };
            let _ = me.send(Work::Synced { generation, place: report.current_time, listened: report.time_listened, result, server_ms });
        });
    }

    /// A report came back.
    pub(crate) fn synced(&mut self, generation: u64, place: f64, listened: f64, result: Result<(), anyhow::Error>, server_ms: Option<i64>) {
        let Some(p) = self.playback.as_mut().filter(|p| p.generation == generation) else { return };
        match result {
            Ok(()) => {
                // The server holds exactly this now, unless a later report went out since.
                if (p.sent - place).abs() < f64::EPSILON {
                    p.ours.acknowledged(place);
                }
                if let Some(ms) = server_ms {
                    p.ours.server_time(ms);
                }
                let (book, duration) = (p.session.item_id.clone(), p.session.duration);
                self.note_place(&book, place, duration, false);
            }
            Err(e) => {
                p.listened += listened;
                p.dirty = true;
                if AbsError::of(&e).and_then(AbsError::status) == Some(404) {
                    p.lost = true;
                    self.host.log("The server no longer has this listening session: playing on opens a new one.");
                } else {
                    self.failed(&e);
                }
            }
        }
    }

    /// Notes the place of a book as the user's, so a screen that shows it says the same as the
    /// server does. Nothing is shown for it: a screen reads it when it is next built.
    pub(crate) fn note_place(&mut self, book: &str, at: f64, duration: f64, finished: bool) {
        let entry = self.places.entry(book.to_owned()).or_insert_with(|| Progress {
            item_id: book.to_owned(),
            current_time: 0.0,
            duration: 0.0,
            progress: 0.0,
            is_finished: false,
            finished_at_ms: None,
            started_at_ms: None,
            last_update_ms: 0,
            hidden_from_continue_listening: false,
        });
        let moved = (entry.current_time - at).abs() > f64::EPSILON || entry.is_finished != finished;
        entry.current_time = at;
        entry.duration = entry.duration.max(duration);
        entry.is_finished = finished;
        if moved {
            self.stale_when_closed();
        }
    }

    /// Ends the listening session: the book stopped in the player service (unless the service
    /// stopped it, `by_service`), the last report by the rules (a paused book writes only when
    /// the server's place is ours), the session closed.
    pub(crate) fn finish_playback(&mut self, finished: bool, by_service: bool) {
        if self.playback.is_none() {
            return;
        }
        let place = if by_service { None } else { self.host.position() };
        if !by_service {
            // Its events until the Stopped are the stopped book's. Refused, the service let the
            // book go already (another plugin played) and its Stopped is still on the way: had it
            // come, no book would be held here.
            let _ = self.host.player(PlayerCommand::Stop);
            self.pending_stops += 1;
        }
        let Some(mut p) = self.playback.take() else { return };
        self.generation += 1;
        let mut report = p.report_now(place);
        if finished {
            report.current_time = p.session.duration;
        }
        self.note_place(&p.session.item_id.clone(), report.current_time, p.session.duration, finished);
        let Some(client) = self.client.clone() else { return };
        let playing = p.surely_playing();
        let moved = p.dirty || finished || playing;
        let (me, gen, id, item, ours) = (self.me.clone(), self.client_gen, p.session.id.clone(), p.session.item_id.clone(), p.ours.clone());
        self.lane.run(move || {
            let mut moved = moved;
            if moved && !finished && !playing && moved_elsewhere(&client, &item, &ours, report.current_time).is_some() {
                // Paused here with a move never reported, and moved on elsewhere since: the newer
                // place wins.
                moved = false;
            }
            let closed = if moved { client.close(&id, &report) } else { client.close_without_report(&id) };
            if let Err(error) = closed {
                if AbsError::of(&error).and_then(AbsError::status) != Some(404) {
                    let _ = me.send(Work::Failed { gen, error });
                }
            }
        });
    }

    /// Quitting (or handing over to a newer player): the place goes to the server on a short thread,
    /// waited for no longer than the quit limit. A book playing is kept in `play_on`, to play on
    /// after a hand-over; any other quit forgets it.
    pub(crate) fn quit_playback(&mut self) {
        let started = Instant::now();
        let playing = self.playback.as_ref().filter(|p| p.state == State::Playing).map(|p| p.session.item_id.clone());
        self.host.set_setting(PLAY_ON, playing.map_or(Value::Null, |id| json!(id)));
        let Some(mut p) = self.playback.take() else { return };
        let report = p.report_now(self.host.position());
        let Some(client) = self.client.clone() else { return };
        let (done, wait) = channel();
        // A book still playing has moved on since its last report; a paused one only writes its
        // place when nobody moved the book on elsewhere meanwhile.
        let (id, item) = (p.session.id.clone(), p.session.item_id.clone());
        let playing = p.surely_playing();
        let (dirty, ours) = (p.dirty || playing, p.ours.clone());
        spawn("audiobooks-quit", move || {
            let write = dirty && (playing || moved_elsewhere(&client, &item, &ours, report.current_time).is_none());
            let _ = if write { client.close(&id, &report) } else { client.close_without_report(&id) };
            let _ = done.send(());
        });
        let _ = wait.recv_timeout(self.config.quit_limit.saturating_sub(started.elapsed()));
    }
}
