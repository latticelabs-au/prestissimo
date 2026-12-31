//! Keeping Apple Music's queue between runs, the app's side (the file's own is
//! [`crate::queue_file`]).
//!
//! The queue is kept as it changes, by the player's loop ([`crate::player`]): once the queue (its
//! songs, the current one, shuffle, repeat) or the station it plays from has stopped changing for
//! [`crate::SAVE_DELAY`], the loop takes a snapshot ([`App::take_queue_snapshot`]: pointers, not
//! songs) and hands it to the writer thread, and takes one more as the player goes. What tells it
//! the queue changed is a stamp ([`App::queue_stamp`]), two integers compared each pass, and no
//! timer runs while the stamp stays as it was. Plugins' places are not here: they stay with the
//! plugins.
//!
//! It is restored as the player starts, from a file read and checked on a thread of its own
//! ([`crate::queue_file::restore_in_background`]). The first frame never waits for it: it arrives
//! through the inbox, as one more update, and a read that is done by the first pass is in the first
//! frame. The engine's warm-up does not wait for it: it starts at once, with the library's first
//! song, as it does with no queue kept, so a big queue's parse never delays the engine (or an Enter
//! in the first seconds). The queue's own song is built by the held Prefetch ([`App::send_prefetch`])
//! that goes as the restore arrives, or as the engine's Ready does.
//!
//! What comes back is the queue as it was and nothing playing: the current song is paused at its
//! start, with no track in the engine, exactly as a paused song after a take-over is
//! ([`crate::app::hand_over`]). The engine is sent the song to build paused at 0:00 and the songs
//! after it, so Space (or Next) starts at once. The place the song had reached is never kept. A
//! player that took a queue over from another player of another build has that queue, and restores
//! none.
//!
//! A song of a restored queue that Apple will not serve (it took the song off the catalogue after
//! the queue was kept) is passed over: the engine's error for the current song, while no song of the
//! queue has played yet, moves the queue on to the next song ([`App::skip_unplayable_restored`]).
//! Only the engine's words for that, Apple's answer that the song has no assets (`webPlayback HTTP
//! 200: no assets ...`, [`apple_will_not_serve`]), count: a dropped connection, an Apple server
//! error or a licence that would not come fail a song for a moment, and are shown as any playback
//! error is, with the queue where it was. A song the person started (Space, Enter) goes on with the
//! next one at once; one they stopped while it loaded (Space again, the error already on its way)
//! leaves the queue paused at the next song's start. Nothing is said on the status line for a song
//! nobody chose. Apple may say the same of every song alike (an account it serves nothing to), so at
//! most [`RESTORED_SKIPS`] songs in a row are passed over: the next error is shown, and the queue is
//! not walked to its end.
//!
//! Until something plays, a restored queue asks for nothing (no Autoplay songs, no more of a
//! station's songs: the network is not touched for a queue nobody started), and the media overlay
//! does not show it (a session with a paused song nobody played this run would be taken for the one
//! to answer the keyboard's play key). The first song that starts clears both.

use super::{App, Hold, PlayState};
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use crate::pages::StationPlay;
use crate::queue_file::{Restored, Snapshot};
use prestissimo_protocol::control::NowPlaying;
use std::hash::{Hash, Hasher};

/// How many songs of a restored queue, one after another, are passed over for the engine's error
/// before it is shown as any other: a song taken off the catalogue is one, an album a few, and an
/// account Apple serves nothing to is every song, which must not walk the queue to its end.
const RESTORED_SKIPS: u8 = 3;

/// Whether the engine's words for a song's failure say that Apple will not serve the song: its
/// stream source answered, and had no assets for it. That is the error `prestissimo-apple` makes
/// for it (`webPlayback HTTP {status}: no assets (failureType ..)`, `Client::web_playback`; a test
/// holds the words), which the engine passes on with any context in front. An answer that says
/// Apple could not serve it now (a 5xx, 408 or 429), or that the sign-in is refused (401, 403),
/// is no word on the song. Neither is a failure that has no such answer: a connection that broke
/// (`webPlayback: ...`), a licence, a first read of the stream, an output that went.
fn apple_will_not_serve(message: &str) -> bool {
    const ANSWER: &str = "webPlayback HTTP ";
    let Some(at) = message.find(ANSWER) else { return false };
    let rest = &message[at + ANSWER.len()..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (status, after) = rest.split_at(digits);
    let Ok(status) = status.parse::<u16>() else { return false };
    after.starts_with(": no assets") && status < 500 && !matches!(status, 401 | 403 | 408 | 429)
}

/// What says whether the queue changed since it was kept: the queue's revision, and a number for
/// the station playing (0 for none).
pub type QueueStamp = (u64, u64);

impl<C: Catalog, E: EngineLink> App<C, E> {
    /// Changes whenever the queue or the station it plays from does, and is the same while they
    /// stay as they are. O(1): two integers.
    pub fn queue_stamp(&self) -> QueueStamp {
        let station = self.station_id().map_or(0, |id| {
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            id.hash(&mut hash);
            hash.finish() | 1
        });
        (self.queue.rev(), station)
    }

    /// This player keeps the queue in a file (the loop's keeper has a place for it, see
    /// [`crate::player`]): a hand-over to another player says so.
    pub fn set_keeps_queue_file(&mut self, keeps: bool) {
        self.keeps_queue_file = keeps;
    }

    /// Whether the queue is not what was last kept.
    pub fn queue_unkept(&self) -> bool {
        self.queue_stamp() != self.queue_kept
    }

    /// The queue as it is now, to keep it, and it counts as kept from here; None when it is as it
    /// was when it last was. The songs are shared with the queue, not copied.
    pub fn take_queue_snapshot(&mut self) -> Option<Snapshot> {
        let stamp = self.queue_stamp();
        if stamp == self.queue_kept {
            return None;
        }
        self.queue_kept = stamp;
        let station = self.pages.station.as_ref().filter(|s| s.started).map(|s| s.station.clone());
        Some(Snapshot { queue: self.queue.parts(), station, live: self.pages.live.iter().cloned().collect() })
    }

    /// What was kept of the queue has been read (None: nothing to restore). It becomes the queue,
    /// with nothing playing, only if nothing has taken the queue meanwhile: a song played, or songs
    /// queued, or a station started and not answered yet, or a queue handed over, before it arrived
    /// are what the person chose last. The
    /// engine was warmed already (see the module's words): it is sent the queue's songs to build
    /// now if it is up, or as its Ready comes.
    pub(super) fn queue_restored(&mut self, restored: Option<Box<Restored>>) {
        // A station the person started waits for its songs with the queue empty and nothing playing:
        // the old queue must not take its place, and its answer would be dropped.
        let station_waits = self.pages.station.as_ref().is_some_and(|s| s.pending);
        let free = self.queue.is_empty() && self.player.state == PlayState::Stopped && !self.hand_over_waiting && !station_waits;
        if let Some(restored) = restored.filter(|r| free && !r.queue.is_empty()) {
            let Restored { queue, station, live } = *restored;
            self.queue.adopt(queue);
            self.restored_skips = (self.queue.rev(), RESTORED_SKIPS);
            self.pages.live.extend(live);
            self.pages.station = station.map(StationPlay::kept);
            self.queue_idle = true;
            if let Some(song) = self.queue.current() {
                // Paused at the start with no track in the engine: Space plays it from there, and
                // the Prefetch that follows the engine's Ready builds it (see
                // [`App::send_prefetch`]).
                let duration = song.duration_ms as f64 / 1000.0;
                let p = &mut self.player;
                p.state = PlayState::Paused;
                p.position = 0.0;
                p.shown = 0.0;
                p.duration = duration;
                p.at = None;
                p.hold = Hold::Released;
            }
            self.queue_cursor.selected = self.queue.pos().unwrap_or(0);
            self.queue_cursor.fit(self.queue.len(), self.rows);
            // It is what is on disk already.
            self.queue_kept = self.queue_stamp();
            self.dirty = true;
        }
        // Nothing is sent for an empty set, so an engine that just came up is not told a thing.
        self.send_prefetch(false);
    }

    /// The engine says Apple will not serve the queue's current song ([`apple_will_not_serve`] of
    /// `message`), and the queue is one restored from the last run of which no song has played: it
    /// moves on to the next song, as a queue passes a song that cannot play. The song the person had
    /// started (Space, Enter) goes on with the next one at once; one they stopped while it loaded
    /// (Space again, and the error was already on its way) leaves the queue paused at the next
    /// song's start. True when the error is dealt with and is not to be shown; any other failure of
    /// the song is shown, with the queue where it was.
    ///
    /// It holds only for the queue as it was restored (any change the person makes ends it: the
    /// next song they pick is theirs, and its error is shown), and for [`RESTORED_SKIPS`] songs.
    pub(super) fn skip_unplayable_restored(&mut self, message: &str) -> bool {
        let (rev, left) = self.restored_skips;
        if left == 0 || rev != self.queue.rev() || !apple_will_not_serve(message) {
            return false;
        }
        let asked = match self.player.state {
            PlayState::Loading => true,
            PlayState::Paused => false,
            _ => return false,
        };
        let Some(next) = self.queue.next_index(false).filter(|&i| Some(i) != self.queue.pos()) else {
            // Nothing to move on to: a song the person stopped is left alone, and one they are
            // waiting on says why it did not play, as any does.
            return !asked;
        };
        self.queue.jump(next);
        self.restored_skips = (self.queue.rev(), left - 1);
        if asked {
            self.start_current(None, true);
        } else {
            let duration = self.queue.current().map_or(0.0, |s| s.duration_ms as f64 / 1000.0);
            let p = &mut self.player;
            p.state = PlayState::Paused;
            p.position = 0.0;
            p.shown = 0.0;
            p.duration = duration;
            p.at = None;
            p.hold = Hold::Released;
        }
        self.queue_cursor.selected = self.queue.pos().unwrap_or(0);
        self.queue_cursor.fit(self.queue.len(), self.rows);
        self.update_prefetch();
        self.dirty = true;
        true
    }

    /// What the media overlay shows: [`App::now_playing`], except a restored queue that nothing
    /// has played yet.
    pub fn overlay_playing(&self) -> Option<NowPlaying> {
        if self.queue_idle && !self.plugin_has_transport() {
            return None;
        }
        self.now_playing()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autoplay::Request;
    use crate::catalog::FakeCatalog;
    use crate::engine::RecordingEngine;
    use crate::pages::BrowseRequest;
    use crate::queue_file;
    use crate::state::Saved;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use prestissimo_apple::browse::Station;
    use prestissimo_apple::Song;
    use prestissimo_protocol::control::{ControlRequest, ControlResponse, SongInfo};
    use prestissimo_protocol::{Command, Event};
    use std::cell::RefCell;
    use std::rc::Rc;

    type TestApp = App<FakeCatalog, RecordingEngine>;

    fn library(n: usize) -> Vec<Song> {
        (0..n).map(|i| Song { catalog_id: Some(format!("c{i}")), name: format!("Song {i:03}"), duration_ms: 200_000, ..Song::default() }).collect()
    }

    fn info(i: usize) -> SongInfo {
        SongInfo { catalog_id: Some(format!("c{i}")), name: format!("Song {i:03}"), artist: format!("Artist {}", i % 3), album: format!("Album {}", i / 4), duration_ms: 200_000, rating: None }
    }

    /// A player's app as it starts: the library of twenty songs, nothing queued, and the commands it
    /// has sent so far forgotten.
    fn app() -> TestApp {
        let mut app = App::new(FakeCatalog::new(library(20)), RecordingEngine::default(), Saved::default()).with_seed(11);
        app.set_rows(10);
        // On the songs list, where the keys that shuffle, repeat and move on are the plain ones.
        app.handle_key(KeyEvent::new(KeyCode::Char('5'), KeyModifiers::NONE));
        app.prepare();
        app.engine_mut().take_sent();
        app
    }

    fn key(app: &mut TestApp, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        app.prepare();
    }

    fn sent(app: &mut TestApp) -> Vec<Command> {
        app.engine_mut().take_sent()
    }

    fn ids(app: &TestApp) -> Vec<String> {
        app.queue().entries().iter().map(|e| e.song.catalog_id.clone().unwrap()).collect()
    }

    fn cur(app: &TestApp) -> String {
        app.queue().current().and_then(|s| s.catalog_id.clone()).unwrap_or_default()
    }

    /// An app playing ten songs from `start` at 42 seconds in, shuffled and repeating all.
    fn played(start: usize) -> TestApp {
        let mut a = app();
        assert_eq!(a.handle_control(ControlRequest::Play { songs: (0..10).map(info).collect(), start }), ControlResponse::Ok);
        a.on_engine_event(Event::Playing { catalog_id: format!("c{start}"), position: 42.0, duration: 200.0, first_audio_ms: Some(80) });
        key(&mut a, KeyCode::Char('s'));
        key(&mut a, KeyCode::Char('r'));
        assert!(a.queue().shuffle() && a.queue().repeat() == crate::queue::Repeat::All);
        a
    }

    /// What the next run reads of what `a` keeps: through the file's bytes.
    fn kept(a: &mut TestApp) -> Restored {
        let snapshot = a.take_queue_snapshot().expect("the queue changed since it was kept");
        let mut bytes = Vec::new();
        queue_file::encode(&mut bytes, &snapshot).unwrap();
        queue_file::decode(&bytes).unwrap()
    }

    /// An app playing ten songs from `start`, in order, with no shuffle or repeat.
    fn plain(start: usize) -> TestApp {
        let mut a = app();
        assert_eq!(a.handle_control(ControlRequest::Play { songs: (0..10).map(info).collect(), start }), ControlResponse::Ok);
        a
    }

    /// The engine could not play the song.
    fn failing(id: &str) -> Event {
        Event::Error { catalog_id: Some(id.into()), message: "webPlayback HTTP 200: no assets (failureType 3, gone)".into(), fatal: false }
    }

    /// Nothing says a playback error on the status line.
    fn no_error(app: &TestApp) -> bool {
        app.status().is_none_or(|s| !s.contains("Playback error"))
    }

    /// A player that starts: the warm-up on, and the kept queue still being read. The engine is
    /// warmed at once, with the library's first song: nothing waits for the queue.
    fn starting() -> TestApp {
        let mut b = app();
        b.enable_auto_warm();
        assert_eq!(sent(&mut b), vec![Command::Warm { catalog_id: "c0".into() }], "warmed before any queue has come");
        b
    }

    #[test]
    fn a_restored_queue_is_the_queue_as_it_was_paused_at_the_start_of_its_song() {
        let mut a = played(3);
        let restored = kept(&mut a);
        let mut b = starting();
        b.queue_restored(Some(Box::new(restored)));
        assert_eq!(ids(&b), ids(&a), "the songs, in the order they were to play");
        assert_eq!(cur(&b), "c3", "the song it was on");
        assert!(b.queue().shuffle() && b.queue().repeat() == crate::queue::Repeat::All, "shuffle and repeat");
        let p = b.player();
        assert_eq!((p.state, p.position, p.shown, p.duration, p.hold), (crate::app::PlayState::Paused, 0.0, 0.0, 200.0, Hold::Released), "paused at the start, not at 42 seconds");
        assert_eq!(b.queue_cursor.selected, b.queue().pos().unwrap(), "the queue view is on the current song");
        // The engine was warmed already and is not warmed again; as it comes up it is told to build
        // the song at its start, and the two after it.
        assert!(sent(&mut b).is_empty(), "nothing more to the engine while it starts");
        b.on_engine_event(Event::Ready { startup_ms: 900 });
        let next = b.queue().upcoming_ids(2);
        assert_eq!(sent(&mut b), vec![Command::Prefetch { catalog_ids: vec!["c3".into(), next[0].clone(), next[1].clone()], from: Some(0.0), held: true }]);
        // Space plays it from its start.
        key(&mut b, KeyCode::Char(' '));
        assert_eq!(sent(&mut b)[0], Command::Play { catalog_id: "c3".into(), position: None });
        assert_eq!(b.player().state, crate::app::PlayState::Loading);
    }

    #[test]
    fn the_place_in_the_song_is_never_kept() {
        let mut a = played(3);
        a.on_engine_event(Event::Position { catalog_id: "c3".into(), position: 99.0, duration: 200.0 });
        let snapshot = a.take_queue_snapshot().unwrap();
        let mut bytes = Vec::new();
        queue_file::encode(&mut bytes, &snapshot).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("42.0") && !text.contains("99.0"), "{text}");
    }

    #[test]
    fn what_the_queue_plays_from_comes_back_with_it() {
        let mut a = app();
        // Playing a list ends the station before it, so the station is set once the list plays.
        a.handle_control(ControlRequest::Play { songs: (0..4).map(info).collect(), start: 0 });
        let station = Station { id: "ra.u-1".into(), name: "A Station".into(), subtitle: "For you".into(), live: false, artwork: None };
        a.pages.station = Some(StationPlay::kept(station));
        a.pages.live.insert("c1".into());
        assert_eq!((a.station_name(), a.playing_live()), (Some("A Station"), false));
        let restored = kept(&mut a);
        let mut b = starting();
        b.queue_restored(Some(Box::new(restored)));
        assert_eq!(b.station_name(), Some("A Station"), "the play bar names the station again");
        assert!(b.is_live(b.queue().get(1).unwrap()) && !b.is_live(b.queue().get(0).unwrap()), "the live entries are live again");
        // No station was playing: none comes back.
        let mut c = starting();
        let mut plain = app();
        plain.handle_control(ControlRequest::Play { songs: (0..4).map(info).collect(), start: 0 });
        c.queue_restored(Some(Box::new(kept(&mut plain))));
        assert_eq!(c.station_name(), None);
    }

    #[test]
    fn the_warm_up_is_the_librarys_first_song_whether_or_not_a_queue_was_kept_and_never_waits_for_it() {
        // Nothing kept: the engine was warmed as before, and the answer changes nothing.
        let mut b = starting();
        b.queue_restored(None);
        assert!(sent(&mut b).is_empty(), "no second warm-up, no prefetch of nothing");
        b.on_engine_event(Event::Ready { startup_ms: 900 });
        assert!(sent(&mut b).is_empty(), "an engine that just came up is sent nothing for an empty queue");
        assert!(b.queue().is_empty());
        assert_eq!(b.player().state, crate::app::PlayState::Stopped);
        // A queue kept: still the library's first song for the warm-up (it was sent before the
        // queue came, and `starting` checked that), and the queue's song is prefetched held.
        let mut a = played(3);
        let restored = kept(&mut a);
        let mut c = starting();
        c.queue_restored(Some(Box::new(restored)));
        assert!(sent(&mut c).iter().all(|cmd| !matches!(cmd, Command::Warm { .. })), "the restore warms nothing");
    }

    #[test]
    fn a_kept_queue_that_arrives_after_the_engine_is_up_is_prefetched_at_once() {
        let mut a = played(3);
        let restored = kept(&mut a);
        let mut b = starting();
        b.on_engine_event(Event::Ready { startup_ms: 900 });
        assert!(sent(&mut b).is_empty());
        b.queue_restored(Some(Box::new(restored)));
        let next = b.queue().upcoming_ids(2);
        assert_eq!(sent(&mut b), vec![Command::Prefetch { catalog_ids: vec!["c3".into(), next[0].clone(), next[1].clone()], from: Some(0.0), held: true }]);
    }

    #[test]
    fn an_empty_kept_queue_restores_nothing() {
        let mut b = starting();
        let empty = Restored { queue: crate::queue::Queue::default(), station: None, live: vec![] };
        b.queue_restored(Some(Box::new(empty)));
        assert!(b.queue().is_empty());
        assert!(sent(&mut b).is_empty());
        assert!(!b.queue_unkept());
    }

    #[test]
    fn a_queue_the_person_started_before_the_kept_one_arrived_is_left_as_it_is() {
        let mut a = played(3);
        let restored = kept(&mut a);
        let mut b = starting();
        b.handle_control(ControlRequest::Play { songs: (10..13).map(info).collect(), start: 1 });
        b.queue_restored(Some(Box::new(restored)));
        assert_eq!(ids(&b), ["c10", "c11", "c12"]);
        assert_eq!(cur(&b), "c11");
        assert_eq!(b.player().state, crate::app::PlayState::Loading, "what plays goes on");
        // Songs queued with nothing playing count as well.
        let mut c = starting();
        c.handle_control(ControlRequest::Enqueue { songs: vec![info(15)], next: false });
        c.queue_restored(Some(Box::new(kept(&mut played(2)))));
        assert_eq!(ids(&c), ["c15"]);
    }

    #[test]
    fn a_station_started_before_the_kept_queue_arrived_is_not_replaced_by_it() {
        let mut a = played(3);
        let restored = kept(&mut a);
        let mut b = starting();
        // Started and not answered yet: the queue is empty and nothing plays.
        b.set_browse_source(|_| {});
        b.start_station(Station { id: "ra.u-9".into(), name: "Chosen".into(), ..Station::default() });
        assert!(b.queue().is_empty() && b.player().state == crate::app::PlayState::Stopped);
        b.queue_restored(Some(Box::new(restored)));
        assert!(b.queue().is_empty(), "the old queue did not take the empty queue the station's songs are for");
        assert_eq!(b.pages.station.as_ref().map(|s| (s.station.id.as_str(), s.pending)), Some(("ra.u-9", true)), "the station is still the one that waits");
        // Its songs come, and are the queue.
        b.station_songs("ra.u-9".into(), library(5));
        assert_eq!(b.station_name(), Some("Chosen"));
        assert_eq!(ids(&b).first().map(String::as_str), Some("c0"));
        assert!(!ids(&b).contains(&"c9".to_string()), "nothing of the old queue: {:?}", ids(&b));
    }

    #[test]
    fn a_restored_queue_is_on_disk_already_and_the_next_change_is_not() {
        let mut a = played(3);
        let restored = kept(&mut a);
        let mut b = starting();
        b.queue_restored(Some(Box::new(restored)));
        assert!(!b.queue_unkept(), "nothing to write for a queue just read");
        assert!(b.take_queue_snapshot().is_none());
        key(&mut b, KeyCode::Char('n'));
        assert!(b.queue_unkept());
        let snapshot = b.take_queue_snapshot().expect("moving to the next song changes what is kept");
        assert_eq!(snapshot.queue.pos, b.queue().pos());
        assert!(b.take_queue_snapshot().is_none(), "handed over once");
    }

    #[test]
    fn the_stamp_moves_with_the_queue_and_the_station_and_with_nothing_else() {
        let mut a = app();
        assert_eq!(a.queue_stamp(), (0, 0));
        assert!(!a.queue_unkept() && a.take_queue_snapshot().is_none(), "an empty queue nobody touched keeps nothing");
        let mut seen = a.queue_stamp();
        let mut changed = |a: &TestApp, what: &str| {
            let now = a.queue_stamp();
            assert_ne!(now, seen, "{what} did not move the stamp");
            seen = now;
        };
        a.handle_control(ControlRequest::Play { songs: (0..6).map(info).collect(), start: 1 });
        changed(&a, "playing a list");
        key(&mut a, KeyCode::Char('n'));
        changed(&a, "the next song");
        key(&mut a, KeyCode::Char('s'));
        changed(&a, "shuffle");
        key(&mut a, KeyCode::Char('r'));
        changed(&a, "repeat");
        a.handle_control(ControlRequest::Enqueue { songs: vec![info(8)], next: true });
        changed(&a, "a song queued");
        let station = Station { id: "ra.u-7".into(), name: "S".into(), ..Station::default() };
        a.pages.station = Some(StationPlay::kept(station));
        changed(&a, "a station playing");
        // The volume, a seek, the song's own reports and the view are not the queue's.
        let before = a.queue_stamp();
        a.on_engine_event(Event::Position { catalog_id: cur(&a), position: 12.0, duration: 200.0 });
        key(&mut a, KeyCode::Char('9'));
        a.handle_control(ControlRequest::SetVolume { percent: 30 });
        a.handle_control(ControlRequest::Seek { seconds: 20.0 });
        assert_eq!(a.queue_stamp(), before);
    }

    #[test]
    fn a_restored_queue_asks_for_nothing_until_a_song_of_it_plays() {
        // Its current song is its last, so Autoplay would ask for songs like it; it is a station's, so
        // the station would ask for more.
        let mut a = app();
        a.handle_control(ControlRequest::Play { songs: (0..3).map(info).collect(), start: 2 });
        let station = Station { id: "ra.u-1".into(), name: "A Station".into(), ..Station::default() };
        a.pages.station = Some(StationPlay::kept(station));
        let restored = kept(&mut a);
        let mut b = starting();
        let asked: Rc<RefCell<Vec<Request>>> = Rc::default();
        let browsed: Rc<RefCell<Vec<BrowseRequest>>> = Rc::default();
        let (r, s) = (asked.clone(), browsed.clone());
        b.set_autoplay_source(move |request| r.borrow_mut().push(request));
        b.set_browse_source(move |request| s.borrow_mut().push(request));
        // Pages ask for themselves; it is the station's songs that must not be asked for.
        let stations = || browsed.borrow().iter().filter(|r| matches!(r, BrowseRequest::StationTracks(_))).cloned().collect::<Vec<_>>();
        b.queue_restored(Some(Box::new(restored)));
        for _ in 0..3 {
            key(&mut b, KeyCode::Char('j'));
        }
        assert!(asked.borrow().is_empty() && stations().is_empty(), "{:?} {:?}", asked.borrow(), stations());
        // Space plays it: the station asks for more, as it does for any song near its end.
        key(&mut b, KeyCode::Char(' '));
        assert_eq!(stations(), [BrowseRequest::StationTracks("ra.u-1".into())]);
        // The same with no station: Autoplay asks once the last song plays.
        let mut plain = app();
        plain.handle_control(ControlRequest::Play { songs: (0..3).map(info).collect(), start: 2 });
        let restored = kept(&mut plain);
        let mut c = starting();
        let asked: Rc<RefCell<Vec<Request>>> = Rc::default();
        let r = asked.clone();
        c.set_autoplay_source(move |request| r.borrow_mut().push(request));
        c.queue_restored(Some(Box::new(restored)));
        key(&mut c, KeyCode::Char('j'));
        assert!(asked.borrow().is_empty());
        key(&mut c, KeyCode::Char(' '));
        assert_eq!(asked.borrow().iter().map(|r| r.seed.as_str()).collect::<Vec<_>>(), ["c2"]);
    }

    #[test]
    fn the_media_overlay_shows_a_restored_queue_only_once_a_song_of_it_plays() {
        let mut a = played(3);
        let restored = kept(&mut a);
        let mut b = starting();
        b.queue_restored(Some(Box::new(restored)));
        assert!(b.overlay_playing().is_none(), "no media session for a song nobody played this run");
        let now = b.now_playing().expect("an AI client still sees the queue's song");
        assert_eq!((now.song.name.as_str(), now.state.as_str(), now.position), ("Song 003", "paused", 0.0));
        key(&mut b, KeyCode::Char(' '));
        assert_eq!(b.overlay_playing().map(|n| n.song.name), Some("Song 003".to_string()));
    }

    /// What a player that took a queue over is handed: six songs, the third current, paused.
    fn handed(queue_kept: bool) -> crate::control::HandedOver {
        crate::control::HandedOver { songs: (0..6).map(info).collect(), current: Some(2), position: 0.0, playing: false, volume: 50, plugin: None, queue_kept, started: false }
    }

    #[test]
    fn a_player_that_took_a_queue_over_from_one_that_kept_it_leaves_the_file_as_it_is_until_its_queue_changes() {
        let mut b = app();
        b.hold_warm_up_for_hand_over();
        b.take_handed_over(handed(true));
        assert_eq!((b.queue().len(), cur(&b)), (6, "c2".to_string()));
        assert!(!b.queue_unkept(), "the file holds what the player it took over from kept, with the station and the modes: not written over with this reduced queue");
        assert!(b.take_queue_snapshot().is_none());
        key(&mut b, KeyCode::Char('n'));
        assert!(b.queue_unkept(), "from its first change on, the queue is kept as any is");
        let snapshot = b.take_queue_snapshot().expect("the change is kept");
        assert_eq!(snapshot.queue.pos, b.queue().pos());
    }

    #[test]
    fn a_player_that_took_a_queue_over_from_one_that_kept_none_keeps_the_queue_it_was_handed() {
        // An older build keeps no queue file: there is nothing there to leave as it is.
        let mut b = app();
        b.hold_warm_up_for_hand_over();
        b.take_handed_over(handed(false));
        assert_eq!((b.queue().len(), cur(&b)), (6, "c2".to_string()));
        assert!(b.queue_unkept(), "the queue it was handed is to be written, as any queue that changed is");
        let snapshot = b.take_queue_snapshot().expect("the queue handed over is kept");
        assert_eq!((snapshot.queue.entries.len(), snapshot.queue.pos), (6, b.queue().pos()));
        assert!(b.take_queue_snapshot().is_none(), "handed over once");
    }

    #[test]
    fn a_player_says_in_its_hand_over_whether_it_keeps_a_queue_file() {
        for keeps in [true, false] {
            let mut a = app();
            a.set_headless();
            a.set_build("a");
            a.set_keeps_queue_file(keeps);
            assert_eq!(a.handle_control(ControlRequest::Play { songs: (0..4).map(info).collect(), start: 1 }), ControlResponse::Ok);
            match a.handle_control(ControlRequest::HandOver { build: Some("b".into()) }) {
                ControlResponse::HandedOver { queue_kept, songs, .. } => assert_eq!((queue_kept, songs.len()), (keeps, 4)),
                other => panic!("{other:?}"),
            }
        }
    }

    /// A restored queue's player, on the song it was on and with the engine up.
    fn restored_on(start: usize) -> TestApp {
        let mut b = starting();
        b.queue_restored(Some(Box::new(kept(&mut plain(start)))));
        b.on_engine_event(Event::Ready { startup_ms: 900 });
        sent(&mut b);
        b
    }

    #[test]
    fn a_restored_song_the_engine_cannot_play_is_passed_over_for_the_next_one_with_no_error() {
        let mut b = restored_on(3);
        // Space plays the song that was current, and the engine cannot.
        key(&mut b, KeyCode::Char(' '));
        assert_eq!(sent(&mut b)[0], Command::Play { catalog_id: "c3".into(), position: None });
        b.on_engine_event(failing("c3"));
        assert_eq!(cur(&b), "c4", "on to the next song");
        assert_eq!(b.player().state, PlayState::Loading, "which plays at once, as the person asked for a song to play");
        assert_eq!(sent(&mut b)[0], Command::Play { catalog_id: "c4".into(), position: None });
        assert!(no_error(&b), "nothing is said for a song nobody chose: {:?}", b.status());
        assert!(b.queue_unkept(), "the new place is kept");
        // It plays, and from then on the queue is the person's own: a failure is shown.
        b.on_engine_event(Event::Playing { catalog_id: "c4".into(), position: 0.0, duration: 200.0, first_audio_ms: Some(80) });
        key(&mut b, KeyCode::Char('n'));
        b.on_engine_event(failing("c5"));
        assert_eq!((cur(&b), b.player().state), ("c5".to_string(), PlayState::Stopped));
        assert!(b.status().is_some_and(|s| s.starts_with("Playback error: ")), "{:?}", b.status());
    }

    #[test]
    fn a_restored_song_stopped_while_it_loads_is_passed_over_silently_and_stays_paused() {
        let mut b = restored_on(3);
        // Space starts it, and Space again stops the load. The engine's answer for the Play, that
        // Apple will not serve the song, was on its way already.
        key(&mut b, KeyCode::Char(' '));
        key(&mut b, KeyCode::Char(' '));
        assert_eq!(b.player().state, PlayState::Paused);
        assert!(sent(&mut b).contains(&Command::Stop), "the load was stopped");
        b.on_engine_event(failing("c3"));
        assert_eq!(cur(&b), "c4");
        let p = b.player();
        assert_eq!((p.state, p.position, p.shown, p.duration, p.hold), (PlayState::Paused, 0.0, 0.0, 200.0, Hold::Released), "paused at the start of the next song, as the person left it");
        assert!(no_error(&b));
        assert_eq!(b.queue_cursor.selected, b.queue().pos().unwrap(), "the queue view follows");
        let cmds = sent(&mut b);
        assert!(cmds.contains(&Command::Prefetch { catalog_ids: vec!["c4".into(), "c5".into(), "c6".into()], from: Some(0.0), held: true }), "the engine builds the new song, held at its start: {cmds:?}");
        assert!(cmds.iter().all(|c| !matches!(c, Command::Play { .. })), "nothing starts by itself: {cmds:?}");
        // Space plays that one.
        key(&mut b, KeyCode::Char(' '));
        assert_eq!(sent(&mut b)[0], Command::Play { catalog_id: "c4".into(), position: None });
    }

    #[test]
    fn only_apples_word_that_it_will_not_serve_the_song_passes_it_over() {
        // A failure of the moment (a connection that broke, an Apple server error, a licence that
        // would not come, an output that went) is shown, and the queue stays on the person's song.
        for message in [
            "webPlayback: io: connection reset",
            "webPlayback HTTP 503: no assets (failureType null, null)",
            "webPlayback HTTP 429: no assets (failureType null, null)",
            "webPlayback HTTP 200: <html>",
            "license HTTP 500: no license (status 500, errorCode null)",
            "first bytes: timed out",
            "media engine error 0xC00D36B4",
            "no assets",
        ] {
            let mut b = restored_on(3);
            key(&mut b, KeyCode::Char(' '));
            b.on_engine_event(Event::Error { catalog_id: Some("c3".into()), message: message.into(), fatal: false });
            assert_eq!((cur(&b), b.player().state), ("c3".to_string(), PlayState::Stopped), "{message}");
            assert!(b.status().is_some_and(|s| s.starts_with("Playback error: ")), "{message}: {:?}", b.status());
            assert!(!b.queue_unkept(), "{message}: the queue stays as it was kept");
        }
        // Apple's answer that the song has no assets does, with the engine's context in front of it.
        let mut b = restored_on(3);
        key(&mut b, KeyCode::Char(' '));
        b.on_engine_event(Event::Error { catalog_id: Some("c3".into()), message: "preparing c3: webPlayback HTTP 200: no assets (failureType \"3076\", null)".into(), fatal: false });
        assert_eq!((cur(&b), b.player().state), ("c4".to_string(), PlayState::Loading));
        assert!(no_error(&b));
    }

    #[test]
    fn apples_no_assets_answer_is_told_by_the_words_the_apple_client_makes_it_with() {
        // The skip reads prestissimo-apple's own wording. Should it change, this fails rather than
        // every song Apple will not serve turning into a playback error again.
        let src = include_str!("../../apple/src/client.rs");
        let template = "webPlayback HTTP {status}: no assets";
        assert!(src.contains(&format!("\"{template}")), "prestissimo-apple no longer words the answer as {template}: update apple_will_not_serve");
        let filled = format!("{} (failureType 3, \"gone\")", template.replace("{status}", "200"));
        assert!(apple_will_not_serve(&filled), "{filled}");
        // What it says of the answers around it.
        for (message, serves) in [
            ("webPlayback HTTP 200: no assets (failureType 3, null)", true),
            ("preparing c3: webPlayback HTTP 404: no assets (failureType null, null)", true),
            ("webPlayback HTTP 401: no assets (failureType \"\", null)", false),
            ("webPlayback HTTP 403: no assets (failureType \"\", null)", false),
            ("webPlayback HTTP 408: no assets (failureType null, null)", false),
            ("webPlayback HTTP 429: no assets (failureType null, null)", false),
            ("webPlayback HTTP 500: no assets (failureType null, null)", false),
            ("webPlayback HTTP 503: no assets (failureType null, null)", false),
            ("webPlayback HTTP : no assets", false),
            ("webPlayback HTTP 99999: no assets", false),
            ("webPlayback HTTP 200: {\"songList\": []}", false),
            ("webPlayback: io: connection reset", false),
            ("license HTTP 200: no assets", false),
            ("", false),
        ] {
            assert_eq!(apple_will_not_serve(message), serves, "{message}");
        }
    }

    #[test]
    fn at_most_three_restored_songs_in_a_row_are_passed_over_and_the_next_error_is_shown() {
        let mut b = restored_on(3);
        key(&mut b, KeyCode::Char(' '));
        for (failed, then) in [("c3", "c4"), ("c4", "c5"), ("c5", "c6")] {
            b.on_engine_event(failing(failed));
            assert_eq!(cur(&b), then);
            assert_eq!(b.player().state, PlayState::Loading);
            assert!(no_error(&b));
        }
        // A network that is down fails every song alike: the fourth is not passed over.
        b.on_engine_event(failing("c6"));
        assert_eq!((cur(&b), b.player().state), ("c6".to_string(), PlayState::Stopped));
        assert!(b.status().is_some_and(|s| s.starts_with("Playback error: ")), "{:?}", b.status());
    }

    #[test]
    fn a_song_the_person_picked_is_never_passed_over() {
        // After the person changes the restored queue, the songs they start are theirs.
        let mut b = restored_on(3);
        key(&mut b, KeyCode::Char(' '));
        key(&mut b, KeyCode::Char('n'));
        b.on_engine_event(failing("c4"));
        assert_eq!((cur(&b), b.player().state), ("c4".to_string(), PlayState::Stopped));
        assert!(b.status().is_some_and(|s| s.starts_with("Playback error: ")), "{:?}", b.status());
        // A queue nobody restored has no skips at all.
        let mut c = plain(3);
        c.on_engine_event(failing("c3"));
        assert_eq!((cur(&c), c.player().state), ("c3".to_string(), PlayState::Stopped));
        assert!(c.status().is_some_and(|s| s.starts_with("Playback error: ")), "{:?}", c.status());
        // Nor is an error that names no song.
        let mut d = restored_on(3);
        d.on_engine_event(Event::Error { catalog_id: None, message: "slow".into(), fatal: false });
        assert_eq!(cur(&d), "c3");
    }

    #[test]
    fn a_restored_song_with_nothing_after_it_shows_its_error_only_when_the_person_waits_on_it() {
        let mut b = restored_on(9);
        // Started and stopped while it loaded, and the error comes: nothing moves, nothing is said.
        key(&mut b, KeyCode::Char(' '));
        key(&mut b, KeyCode::Char(' '));
        b.on_engine_event(failing("c9"));
        assert_eq!((cur(&b), b.player().state), ("c9".to_string(), PlayState::Paused));
        assert!(no_error(&b));
        // Space asks for it again, and there is nothing to move on to: it says why it did not play.
        key(&mut b, KeyCode::Char(' '));
        b.on_engine_event(failing("c9"));
        assert_eq!((cur(&b), b.player().state), ("c9".to_string(), PlayState::Stopped));
        assert!(b.status().is_some_and(|s| s.starts_with("Playback error: ")), "{:?}", b.status());
    }

    #[test]
    fn the_snapshot_holds_what_is_kept() {
        let mut a = played(5);
        a.pages.live.insert("c6".into());
        a.pages.live.insert("not-in-the-queue".into());
        let station = Station { id: "ra.u-1".into(), name: "A Station".into(), ..Station::default() };
        a.pages.station = Some(StationPlay::kept(station.clone()));
        let snapshot = a.take_queue_snapshot().unwrap();
        assert_eq!(snapshot.queue.entries.len(), 10);
        assert_eq!(snapshot.queue.pos, a.queue().pos());
        assert!(snapshot.queue.shuffle);
        assert_eq!(snapshot.station, Some(station));
        let mut live = snapshot.live.clone();
        live.sort();
        assert_eq!(live, ["c6", "not-in-the-queue"], "the session's live stations: the file keeps those in the queue");
        // The snapshot is of the queue as it was: a change after it does not reach it.
        key(&mut a, KeyCode::Char('n'));
        assert_ne!(snapshot.queue.pos, a.queue().pos());
    }

    #[test]
    fn a_50k_queue_is_taken_for_keeping_and_taken_in_within_a_frame_each_and_read_within_the_hand_over_budget() {
        let _lock = crate::budget_lock();
        let mut a = app();
        assert_eq!(a.handle_control(ControlRequest::Play { songs: (0..50_000).map(info).collect(), start: 25_000 }), ControlResponse::Ok);
        let t = std::time::Instant::now();
        let snapshot = a.take_queue_snapshot().unwrap();
        let taking = t.elapsed();
        let mut bytes = Vec::new();
        queue_file::encode(&mut bytes, &snapshot).unwrap();
        let t = std::time::Instant::now();
        let restored = queue_file::decode(&bytes).unwrap();
        let reading = t.elapsed();
        let mut b = starting();
        let t = std::time::Instant::now();
        b.queue_restored(Some(Box::new(restored)));
        let taking_in = t.elapsed();
        assert_eq!((b.queue().len(), cur(&b)), (50_000, "c25000".to_string()));
        assert_eq!(b.queue().pos(), Some(25_000));
        let frame = std::time::Duration::from_millis(16);
        assert!(taking < frame, "taking the snapshot of 50,000 songs took {taking:?}");
        assert!(taking_in < frame, "taking 50,000 restored songs in took {taking_in:?}");
        assert!(reading < std::time::Duration::from_millis(500), "reading 50,000 songs took {reading:?}");
    }

    #[test]
    fn a_kept_queue_with_a_row_that_has_no_id_restores_the_other_songs() {
        // The writer never writes such a row (only songs with a catalogue id are queued): a file
        // edited by hand, or damaged, may hold one.
        let mut a = played(3);
        let snapshot = a.take_queue_snapshot().unwrap();
        let mut bytes = Vec::new();
        queue_file::encode(&mut bytes, &snapshot).unwrap();
        let mut json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        // The row after the current one in play order has no id.
        let at = a.queue().pos().unwrap() + 1;
        json["songs"][at]["id"] = "".into();
        let restored = queue_file::decode(json.to_string().as_bytes()).unwrap();
        let mut b = starting();
        b.queue_restored(Some(Box::new(restored)));
        assert_eq!(b.queue().len(), 9);
        assert_eq!(cur(&b), "c3");
        let mut want = ids(&a);
        want.remove(at);
        assert_eq!(ids(&b), want);
    }
}
