//! Apple Music's queue on disk, so it comes back after Prestissimo is quit and opened again: the
//! songs in play order, the current one, shuffle and repeat, and what the queue plays from (the
//! algorithmic station, and which entries are live broadcasts). Never the place in the song, and
//! never a plugin's place: those stay with whoever keeps them.
//!
//! The file is `queue.json` in `%LOCALAPPDATA%\prestissimo` ([`crate::state::queue_path`]): it
//! belongs to this PC (it can be megabytes), unlike the settings, which roam. One JSON object,
//! written whole and atomically (a temporary file, synced to the disk, then a rename), so a crash
//! or a power loss leaves the file as it was:
//!
//! - `version`: 1. A file of another version is ignored, like a damaged one.
//! - `songs`: the songs in play order, each with `id` (the catalogue id), `name`, `artist`,
//!   `album`, `ms` (its length), `rating` (when it has one) and `art` (only a live station's).
//!   What a hand-over carries ([`prestissimo_protocol::control::SongInfo`]) and no more.
//! - `seq`: each song's place in the unshuffled order, so that shuffle off still restores it.
//! - `autoplay`: the indices of the songs Autoplay added, `current`: the index of the current
//!   song, `shuffle`, `repeat` (`off`, `all` or `one`) and `next_seq`: the next place to give.
//! - `station`: the algorithmic station playing, if one is; `live`: the ids of the live stations
//!   among the songs.
//!
//! Writing is off the UI thread and coalesced: [`Writer`] has a thread of its own, started with
//! the first queue to keep, asleep until it is handed one, and a queue that arrives while it
//! writes replaces any older one still waiting. What the UI thread pays is [`Snapshot`]: the
//! songs are shared (`Arc`), so a 50,000-song queue copies pointers.
//!
//! Reading ([`restore_in_background`]) is off the UI thread too: the parse and the checks are
//! done on a thread started with the player, and the app takes the finished queue from its inbox
//! ([`crate::inbox::Update::QueueRestored`]). A file that is missing, from another version,
//! unreadable or that does not describe a queue is ignored (the last three with a line in
//! `headless.log`); a row with no catalogue id (the writer never writes one, as only songs that
//! have one are queued: a file edited by hand may) is left out, and the current song becomes the
//! next one that stays. A song that Apple has taken off the catalogue since is not known here: the
//! engine says so when Apple will not serve it ([`crate::app::App::skip_unplayable_restored`]).
//!
//! This module reads and writes files and knows nothing of the app.

use crate::queue::{Entry, Parts, Queue, Repeat};
use prestissimo_apple::browse::Station;
use prestissimo_apple::{ContentRating, Song};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

/// The file's `version`.
pub const VERSION: u32 = 1;

/// A file longer than this is not a queue the player wrote (50,000 songs are some 10 MB).
const MAX_FILE: u64 = 512 * 1024 * 1024;

/// Apple Music's queue as it is when it is handed to [`Writer::save`].
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub queue: Parts,
    /// The algorithmic station playing, if one is.
    pub station: Option<Station>,
    /// The live stations played this session, by id: the ones among the songs are written.
    pub live: Vec<String>,
}

/// A queue read back, ready to be the app's.
#[derive(Debug)]
pub struct Restored {
    pub queue: Queue,
    pub station: Option<Station>,
    /// The ids among the songs that are live broadcasts.
    pub live: Vec<String>,
}

/// What the player does about the queue file as it starts ([`plan`]).
#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    /// Where the queue is kept as it changes (the writer's file); None keeps nothing.
    pub keep: Option<PathBuf>,
    /// Where the last run's queue is read from, on a thread of its own; None reads nothing.
    pub restore: Option<PathBuf>,
}

/// What a player does about `path`, the queue file. The demo's songs are not Apple Music's: it
/// keeps and restores nothing. A player that took a queue over from another (`handed`) has that
/// queue, so it reads none, but it keeps its own from the first change on. Any other player reads
/// the file as it starts and keeps the queue as it changes.
pub fn plan(demo: bool, handed: bool, path: PathBuf) -> Plan {
    if demo {
        return Plan { keep: None, restore: None };
    }
    Plan { keep: Some(path.clone()), restore: (!handed).then_some(path) }
}

/// What reading the file found.
#[derive(Debug)]
pub enum Read {
    /// There is no file: nothing was kept.
    Missing,
    Restored(Restored),
    /// There is a file, and it is no queue this build can use: why, in one line.
    Damaged(String),
}

// ---- writing ----

#[derive(Serialize)]
struct FileOut<'a> {
    version: u32,
    songs: Rows<'a>,
    seq: Seqs<'a>,
    autoplay: Vec<usize>,
    current: Option<usize>,
    shuffle: bool,
    repeat: &'static str,
    next_seq: u64,
    station: Option<StationOut<'a>>,
    live: Vec<&'a str>,
}

#[derive(Serialize)]
struct StationOut<'a> {
    id: &'a str,
    name: &'a str,
    subtitle: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    art: Option<&'a str>,
}

#[derive(Serialize)]
struct RowOut<'a> {
    id: &'a str,
    name: &'a str,
    artist: &'a str,
    album: &'a str,
    ms: u32,
    #[serde(skip_serializing_if = "no_rating")]
    rating: ContentRating,
    #[serde(skip_serializing_if = "Option::is_none")]
    art: Option<&'a str>,
}

fn no_rating(rating: &ContentRating) -> bool {
    *rating == ContentRating::None
}

/// The songs, one row each, written as they are walked: no copy of a song is made.
struct Rows<'a> {
    entries: &'a [Entry],
    live: &'a HashSet<&'a str>,
}

impl Serialize for Rows<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.entries.iter().map(|e| {
            let song: &Song = &e.song;
            let id = song.catalog_id.as_deref().unwrap_or_default();
            // A live station's artwork is what the actions menu makes a station from: kept for
            // those entries only, as no other song's is used from the queue.
            let art = song.artwork.as_deref().filter(|_| self.live.contains(id));
            RowOut { id, name: &song.name, artist: &song.artist, album: &song.album, ms: song.duration_ms, rating: song.rating, art }
        }))
    }
}

struct Seqs<'a>(&'a [Entry]);

impl Serialize for Seqs<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(|e| e.seq))
    }
}

/// Writes `snapshot` as the file's JSON to `out`.
pub fn encode(out: impl Write, snapshot: &Snapshot) -> serde_json::Result<()> {
    let Parts { entries, pos, shuffle, repeat, next_seq } = &snapshot.queue;
    let here: HashSet<&str> = snapshot.live.iter().map(String::as_str).collect();
    // The live stations that are among the songs: the rest of the session's are not kept.
    let live: HashSet<&str> = entries.iter().filter_map(|e| e.song.catalog_id.as_deref()).filter(|id| here.contains(id)).collect();
    let mut live_ids: Vec<&str> = live.iter().copied().collect();
    live_ids.sort_unstable();
    let file = FileOut {
        version: VERSION,
        songs: Rows { entries, live: &live },
        seq: Seqs(entries),
        autoplay: entries.iter().enumerate().filter(|(_, e)| e.autoplay).map(|(i, _)| i).collect(),
        current: *pos,
        shuffle: *shuffle,
        repeat: repeat.label(),
        next_seq: *next_seq,
        station: snapshot.station.as_ref().filter(|s| !s.live).map(|s| StationOut { id: &s.id, name: &s.name, subtitle: &s.subtitle, art: s.artwork.as_deref() }),
        live: live_ids,
    };
    serde_json::to_writer(out, &file)
}

/// Writes `snapshot` to `path`: whole, to a temporary file beside it first and renamed over it, so
/// a crash or a full disk leaves the file as it was.
pub fn save(path: &Path, snapshot: &Snapshot) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let result = (|| {
        let mut out = BufWriter::with_capacity(1 << 16, std::fs::File::create(&tmp)?);
        encode(&mut out, snapshot)?;
        out.flush()?;
        // The data is on the disk before the rename is: a power loss or a hard reset never leaves
        // an empty or cut file under the queue's name (the write is off the UI thread, so the wait
        // costs nothing anyone sees).
        out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

// ---- reading ----

#[derive(Deserialize)]
struct FileIn {
    version: u32,
    songs: Vec<RowIn>,
    seq: Vec<u64>,
    #[serde(default)]
    autoplay: Vec<usize>,
    #[serde(default)]
    current: Option<usize>,
    #[serde(default)]
    shuffle: bool,
    #[serde(default)]
    repeat: String,
    next_seq: u64,
    #[serde(default)]
    station: Option<StationIn>,
    #[serde(default)]
    live: Vec<String>,
}

#[derive(Deserialize)]
struct RowIn {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    artist: String,
    #[serde(default)]
    album: String,
    #[serde(default)]
    ms: u32,
    #[serde(default)]
    rating: ContentRating,
    #[serde(default)]
    art: Option<String>,
}

#[derive(Deserialize)]
struct StationIn {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    subtitle: String,
    #[serde(default)]
    art: Option<String>,
}

fn parse_repeat(word: &str) -> Option<Repeat> {
    [Repeat::Off, Repeat::All, Repeat::One].into_iter().find(|r| r.label() == word)
}

/// The queue the file's `bytes` describe, or why they do not describe one.
pub fn decode(bytes: &[u8]) -> Result<Restored, String> {
    let file: FileIn = serde_json::from_slice(bytes).map_err(|e| format!("it cannot be read ({e})"))?;
    if file.version != VERSION {
        return Err(format!("it is version {}, and this build reads version {VERSION}", file.version));
    }
    let n = file.songs.len();
    if file.seq.len() != n {
        return Err("its places do not match its songs".into());
    }
    if file.current.is_some_and(|c| c >= n) {
        return Err("its current song is not among its songs".into());
    }
    if file.autoplay.windows(2).any(|w| w[0] >= w[1]) || file.autoplay.last().is_some_and(|&i| i >= n) {
        return Err("its Autoplay songs are not among its songs".into());
    }
    let repeat = if file.repeat.is_empty() { Repeat::Off } else { parse_repeat(&file.repeat).ok_or("its repeat is not one this build knows")? };
    // A row with no catalogue id is left out (the writer writes none: only playable songs are
    // queued). When the current song is one of them, the next song that stays is current (the last
    // one, when none follows).
    let mut autoplay = file.autoplay.iter().copied().peekable();
    let mut entries: Vec<Entry> = Vec::with_capacity(n);
    let mut pos = None;
    let mut current_left_out = false;
    for (i, (row, seq)) in file.songs.into_iter().zip(file.seq).enumerate() {
        let is_autoplay = autoplay.next_if_eq(&i).is_some();
        let kept = !row.id.trim().is_empty();
        if file.current == Some(i) {
            if kept {
                pos = Some(entries.len());
            } else {
                current_left_out = true;
            }
        }
        if !kept {
            continue;
        }
        if current_left_out && pos.is_none() {
            pos = Some(entries.len());
        }
        let song = Song { catalog_id: Some(row.id), name: row.name, artist: row.artist, album: row.album, duration_ms: row.ms, rating: row.rating, artwork: row.art, ..Song::default() };
        entries.push(Entry { seq, song: Arc::new(song), autoplay: is_autoplay });
    }
    if current_left_out && pos.is_none() {
        pos = entries.len().checked_sub(1);
    }
    let queue = Queue::from_parts(Parts { entries: Arc::new(entries), pos, shuffle: file.shuffle, repeat, next_seq: file.next_seq }).map_err(|why| format!("it is no queue: {why}"))?;
    let station = file.station.filter(|s| !s.id.trim().is_empty()).map(|s| Station { id: s.id, name: s.name, subtitle: s.subtitle, live: false, artwork: s.art });
    // Only the live stations that are among the songs (none, almost always: nothing is looked up).
    let live = if file.live.is_empty() {
        Vec::new()
    } else {
        let here: HashSet<&str> = queue.entries().iter().filter_map(|e| e.song.catalog_id.as_deref()).collect();
        file.live.into_iter().filter(|id| here.contains(id.as_str())).collect()
    };
    Ok(Restored { queue, station, live })
}

/// Reads the file at `path`.
pub fn read(path: &Path) -> Read {
    let len = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Read::Missing,
        Err(e) => return Read::Damaged(format!("it cannot be read ({e})")),
    };
    if len > MAX_FILE {
        return Read::Damaged(format!("it is {len} bytes long, too long for a queue"));
    }
    match std::fs::read(path) {
        Ok(bytes) => match decode(&bytes) {
            Ok(restored) => Read::Restored(restored),
            Err(why) => Read::Damaged(why),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Read::Missing,
        Err(e) => Read::Damaged(format!("it cannot be read ({e})")),
    }
}

/// Reads the file on a thread of its own and gives `done` what it found: the queue, or None when
/// there is nothing to restore (no file, or one that is ignored, which `log` says in a line first).
/// `done` is always called exactly once, wherever the thread ends or fails to start.
pub fn restore_in_background(path: PathBuf, log: impl Fn(&str) + Send + 'static, done: impl FnOnce(Option<Restored>) + Send + 'static) {
    let report = Report(Some(done));
    let _ = std::thread::Builder::new().name("queue-restore".into()).spawn(move || {
        let report = report;
        let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(&path)));
        match found {
            Ok(Read::Restored(restored)) => report.send(Some(restored)),
            Ok(Read::Missing) => report.send(None),
            Ok(Read::Damaged(why)) => {
                log(&format!("the saved queue is ignored: {why}"));
                report.send(None);
            }
            Err(_) => {
                log("the saved queue is ignored: reading it failed");
                report.send(None);
            }
        }
    });
}

/// Calls its function with what was found, or with nothing when it is dropped first (the thread
/// could not start).
struct Report<F: FnOnce(Option<Restored>)>(Option<F>);

impl<F: FnOnce(Option<Restored>)> Report<F> {
    fn send(mut self, found: Option<Restored>) {
        if let Some(done) = self.0.take() {
            done(found);
        }
    }
}

impl<F: FnOnce(Option<Restored>)> Drop for Report<F> {
    fn drop(&mut self) {
        if let Some(done) = self.0.take() {
            done(None);
        }
    }
}

// ---- the writer ----

/// Keeps the queue in a file from a thread of its own. [`Writer::save`] never waits for a write:
/// the thread writes the newest snapshot it was handed, one at a time, and a snapshot it has not
/// started on when a newer one arrives is dropped. Dropping the writer (or [`Writer::finish`])
/// waits for the write in hand and for the newest snapshot, so that what was handed over last is
/// on disk when it returns.
pub struct Writer {
    path: PathBuf,
    log: Arc<dyn Fn(&str) + Send + Sync>,
    sender: Option<Sender<Snapshot>>,
    thread: Option<JoinHandle<()>>,
}

impl Writer {
    /// A writer for the file at `path`. No thread runs until there is a snapshot to write. `log`
    /// gets a line when a write fails, and again only after one has worked.
    pub fn new(path: PathBuf, log: impl Fn(&str) + Send + Sync + 'static) -> Writer {
        Writer { path, log: Arc::new(log), sender: None, thread: None }
    }

    /// Hands `snapshot` to the thread (started now if it is not running) and returns at once.
    pub fn save(&mut self, snapshot: Snapshot) {
        if self.sender.is_none() {
            let (tx, rx) = mpsc::channel::<Snapshot>();
            let (path, log) = (self.path.clone(), self.log.clone());
            match std::thread::Builder::new().name("queue-save".into()).spawn(move || write_each(&path, rx, &*log)) {
                Ok(thread) => {
                    self.sender = Some(tx);
                    self.thread = Some(thread);
                }
                Err(e) => {
                    (self.log)(&format!("could not keep the queue: its thread did not start ({e})"));
                    return;
                }
            }
        }
        if self.sender.as_ref().is_some_and(|tx| tx.send(snapshot).is_err()) {
            // The thread is gone (it panicked): the next snapshot starts another.
            self.sender = None;
            self.thread = None;
        }
    }

    /// Waits for what was handed over to be written.
    pub fn finish(self) {
        drop(self);
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        drop(self.sender.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The writer thread: the newest snapshot that waits, until the sender is gone.
fn write_each(path: &Path, rx: mpsc::Receiver<Snapshot>, log: &(dyn Fn(&str) + Send + Sync)) {
    let mut failing = false;
    while let Ok(mut snapshot) = rx.recv() {
        while let Ok(newer) = rx.try_recv() {
            snapshot = newer;
        }
        match save(path, &snapshot) {
            Ok(()) => failing = false,
            Err(e) => {
                if !failing {
                    log(&format!("could not keep the queue: {e}"));
                }
                failing = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng;
    use std::time::{Duration, Instant};

    fn song(i: usize) -> Song {
        Song { catalog_id: Some(format!("c{i}")), name: format!("Song {i}"), artist: format!("Artist {}", i % 7), album: format!("Album {}", i % 11), duration_ms: 180_000 + i as u32, ..Song::default() }
    }

    fn queue_of(n: usize) -> Queue {
        let mut q = Queue::default();
        q.replace((0..n).map(song), &mut Rng::new(1));
        q
    }

    fn snapshot(q: &Queue) -> Snapshot {
        Snapshot { queue: q.parts(), station: None, live: Vec::new() }
    }

    fn encoded(s: &Snapshot) -> Vec<u8> {
        let mut out = Vec::new();
        encode(&mut out, s).unwrap();
        out
    }

    fn ids(q: &Queue) -> Vec<String> {
        q.entries().iter().map(|e| e.song.catalog_id.clone().unwrap()).collect()
    }

    fn temp_dir(what: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("prestissimo-queue-file-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn songs_current_and_modes_survive_a_round_trip() {
        let mut rng = Rng::new(7);
        let mut q = queue_of(30);
        q.jump(12);
        q.set_shuffle(true, &mut rng);
        q.advance(false);
        q.cycle_repeat();
        let before = ids(&q);
        let back = decode(&encoded(&snapshot(&q))).unwrap();
        assert_eq!(ids(&back.queue), before, "the play order is kept, shuffled as it was");
        assert_eq!(back.queue.pos(), q.pos());
        assert_eq!(back.queue.current().unwrap().catalog_id, q.current().unwrap().catalog_id);
        assert!(back.queue.shuffle());
        assert_eq!(back.queue.repeat(), Repeat::All);
        for (a, b) in q.entries().iter().zip(back.queue.entries()) {
            assert_eq!((a.seq, a.autoplay, &*a.song), (b.seq, b.autoplay, &*b.song), "every song comes back as it was");
        }
        // The places are kept: shuffle off puts the songs in their order again, on the same song.
        let mut back = back.queue;
        let now = back.current().unwrap().catalog_id.clone();
        back.set_shuffle(false, &mut rng);
        assert_eq!(ids(&back), (0..30).map(|i| format!("c{i}")).collect::<Vec<_>>());
        assert_eq!(back.current().unwrap().catalog_id, now);
    }

    #[test]
    fn autoplay_songs_and_a_rating_are_kept() {
        let mut rng = Rng::new(3);
        let mut q = Queue::default();
        let mut loud = song(0);
        loud.rating = ContentRating::Explicit;
        let mut tame = song(1);
        tame.rating = ContentRating::Clean;
        q.replace([loud, tame, song(2)], &mut rng);
        q.add_autoplay([song(3), song(4)]);
        q.add([song(5)]);
        let back = decode(&encoded(&snapshot(&q))).unwrap().queue;
        assert_eq!(ids(&back), ids(&q));
        assert_eq!(back.entries().iter().map(|e| e.autoplay).collect::<Vec<_>>(), [false, false, false, false, true, true]);
        assert_eq!(back.autoplay_start(), Some(4));
        assert_eq!(back.entries().iter().map(|e| e.song.rating).collect::<Vec<_>>()[..3], [ContentRating::Explicit, ContentRating::Clean, ContentRating::None]);
        // A song added after it comes back goes where it would have gone: before Autoplay's.
        let mut back = back;
        back.add([song(6)]);
        assert_eq!(ids(&back)[4], "c6");
    }

    #[test]
    fn the_station_and_the_live_stations_come_back_but_only_those_in_the_queue() {
        let mut q = Queue::default();
        let live = Song { catalog_id: Some("ra.live".into()), name: "Live One".into(), artist: "Live radio".into(), artwork: Some("https://art/{w}x{h}.jpg".into()), ..Song::default() };
        q.replace([live, song(1)], &mut Rng::new(1));
        let station = Station { id: "ra.u-1".into(), name: "Some Station".into(), subtitle: "Made for you".into(), live: false, artwork: Some("https://art/s/{w}x{h}.jpg".into()) };
        let snap = Snapshot { queue: q.parts(), station: Some(station.clone()), live: vec!["ra.live".into(), "ra.gone".into()] };
        let back = decode(&encoded(&snap)).unwrap();
        assert_eq!(back.station, Some(station));
        assert_eq!(back.live, ["ra.live"], "a station no longer in the queue is not kept");
        assert_eq!(back.queue.get(0).unwrap().artwork.as_deref(), Some("https://art/{w}x{h}.jpg"), "a live entry keeps its artwork");
        assert_eq!(back.queue.get(1).unwrap().artwork, None);
        // No station playing: none comes back. A live one is no algorithmic station.
        assert!(decode(&encoded(&snapshot(&q))).unwrap().station.is_none());
        let live_station = Station { id: "ra.live".into(), live: true, ..Station::default() };
        assert!(decode(&encoded(&Snapshot { station: Some(live_station), ..snapshot(&q) })).unwrap().station.is_none());
    }

    #[test]
    fn nothing_of_the_place_in_the_song_is_written() {
        let json = String::from_utf8(encoded(&snapshot(&queue_of(3)))).unwrap();
        for word in ["position", "shown", "seconds", "volume"] {
            assert!(!json.contains(word), "{word} is not kept: {json}");
        }
    }

    #[test]
    fn an_empty_queue_round_trips_as_an_empty_one() {
        let back = decode(&encoded(&snapshot(&Queue::default()))).unwrap();
        assert!(back.queue.is_empty());
        assert_eq!(back.queue.pos(), None);
    }

    #[test]
    fn a_queue_with_songs_and_no_current_one_keeps_none() {
        let mut q = Queue::default();
        q.add((0..4).map(song));
        let back = decode(&encoded(&snapshot(&q))).unwrap().queue;
        assert_eq!((back.len(), back.pos()), (4, None));
    }

    #[test]
    fn a_row_with_no_catalogue_id_is_left_out_and_the_current_one_moves_on() {
        // The writer writes no such row; a file edited by hand may hold one.
        let mut q = queue_of(6);
        q.jump(2);
        let mut json: serde_json::Value = serde_json::from_slice(&encoded(&snapshot(&q))).unwrap();
        // Rows 2 (the current song's) and 3 have no id: the song after them is current.
        for i in [2, 3] {
            json["songs"][i]["id"] = "".into();
        }
        let back = decode(json.to_string().as_bytes()).unwrap().queue;
        assert_eq!(ids(&back), ["c0", "c1", "c4", "c5"]);
        assert_eq!(back.current().unwrap().catalog_id.as_deref(), Some("c4"));
        // The current one last, and left out: the last that stays.
        let mut json: serde_json::Value = serde_json::from_slice(&encoded(&snapshot(&{
            let mut q = queue_of(4);
            q.jump(3);
            q
        })))
        .unwrap();
        json["songs"][3]["id"] = "  ".into();
        let back = decode(json.to_string().as_bytes()).unwrap().queue;
        assert_eq!(ids(&back), ["c0", "c1", "c2"]);
        assert_eq!(back.current().unwrap().catalog_id.as_deref(), Some("c2"));
        // Nothing playable at all: an empty queue.
        let mut json: serde_json::Value = serde_json::from_slice(&encoded(&snapshot(&queue_of(2)))).unwrap();
        json["songs"][0]["id"] = "".into();
        json["songs"][1]["id"] = "".into();
        let back = decode(json.to_string().as_bytes()).unwrap().queue;
        assert!(back.is_empty());
        assert_eq!(back.pos(), None);
    }

    #[test]
    fn a_file_that_is_no_queue_is_refused_with_a_reason() {
        let good = serde_json::from_slice::<serde_json::Value>(&encoded(&snapshot(&queue_of(5)))).unwrap();
        let refused = |mutate: &dyn Fn(&mut serde_json::Value)| {
            let mut json = good.clone();
            mutate(&mut json);
            decode(json.to_string().as_bytes()).err()
        };
        assert!(refused(&|_| {}).is_none(), "the unchanged file reads");
        for (what, mutate) in [
            ("another version", Box::new(|j: &mut serde_json::Value| j["version"] = 2.into()) as Box<dyn Fn(&mut serde_json::Value)>),
            ("a place missing", Box::new(|j| {
                j["seq"].as_array_mut().unwrap().pop();
            })),
            ("a current song past the end", Box::new(|j| j["current"] = 5.into())),
            ("an Autoplay song past the end", Box::new(|j| j["autoplay"] = serde_json::json!([5]))),
            ("Autoplay songs out of order", Box::new(|j| j["autoplay"] = serde_json::json!([3, 1]))),
            ("a repeat nobody wrote", Box::new(|j| j["repeat"] = "twice".into())),
            ("places out of order with shuffle off", Box::new(|j| j["seq"] = serde_json::json!([0, 2, 1, 3, 4]))),
            ("a place twice", Box::new(|j| {
                j["seq"] = serde_json::json!([0, 1, 1, 3, 4]);
                j["shuffle"] = true.into();
            })),
            ("a place past the next one", Box::new(|j| j["next_seq"] = 4.into())),
            ("no songs list", Box::new(|j| {
                j.as_object_mut().unwrap().remove("songs");
            })),
            ("songs of the wrong kind", Box::new(|j| j["songs"] = "none".into())),
        ] {
            let why = refused(&*mutate).unwrap_or_else(|| panic!("{what} was read as a queue"));
            assert!(!why.is_empty() && !why.contains('\n'), "{what}: one line, said: {why:?}");
        }
        for garbage in [&b""[..], b"not json", b"[1,2,3]", b"{", b"null", &[0xff, 0xfe, 0x00]] {
            assert!(decode(garbage).is_err(), "{garbage:?}");
        }
        let whole = encoded(&snapshot(&queue_of(50)));
        assert!(decode(&whole[..whole.len() / 2]).is_err(), "a file cut short is damaged");
    }

    #[test]
    fn a_file_with_shuffle_on_may_have_places_in_any_order() {
        let mut rng = Rng::new(5);
        let mut q = queue_of(20);
        q.set_shuffle(true, &mut rng);
        assert!(decode(&encoded(&snapshot(&q))).is_ok());
    }

    #[test]
    fn a_plain_player_reads_and_keeps_the_queue_and_the_demo_and_a_handed_player_read_none() {
        let path = PathBuf::from("queue.json");
        let both = |keep: bool, restore: bool| Plan { keep: keep.then(|| path.clone()), restore: restore.then(|| path.clone()) };
        assert_eq!(plan(false, false, path.clone()), both(true, true), "a plain player reads it as it starts and keeps it as it changes");
        assert_eq!(plan(false, true, path.clone()), both(true, false), "one that took a queue over reads none: it has that queue, and keeps it from its first change");
        assert_eq!(plan(true, false, path.clone()), both(false, false), "the demo's songs are not Apple Music's");
        assert_eq!(plan(true, true, path.clone()), both(false, false));
    }

    #[test]
    fn a_file_is_written_whole_and_read_back_and_a_missing_one_is_missing() {
        let dir = temp_dir("file");
        let path = dir.join("queue.json");
        assert!(matches!(read(&path), Read::Missing));
        let mut q = queue_of(8);
        q.jump(3);
        save(&path, &snapshot(&q)).unwrap();
        assert!(!path.with_extension("json.tmp").exists(), "the temporary file is gone");
        match read(&path) {
            Read::Restored(r) => assert_eq!((ids(&r.queue), r.queue.pos()), (ids(&q), Some(3))),
            other => panic!("{other:?}"),
        }
        // A second write replaces the first, whole.
        q.advance(false);
        save(&path, &snapshot(&q)).unwrap();
        match read(&path) {
            Read::Restored(r) => assert_eq!(r.queue.pos(), Some(4)),
            other => panic!("{other:?}"),
        }
        // A damaged file is damaged, not missing.
        std::fs::write(&path, b"{\"version\": 1,").unwrap();
        assert!(matches!(read(&path), Read::Damaged(_)));
        std::fs::write(&path, b"").unwrap();
        assert!(matches!(read(&path), Read::Damaged(_)));
        // A folder where the file should be cannot be read as one.
        let _ = std::fs::remove_file(&path);
        std::fs::create_dir(&path).unwrap();
        assert!(matches!(read(&path), Read::Damaged(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_write_leaves_the_file_as_it_was() {
        let dir = temp_dir("failed");
        let path = dir.join("queue.json");
        save(&path, &snapshot(&queue_of(3))).unwrap();
        // The temporary file's name is taken by a folder: the write fails, and the old file stays.
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(save(&path, &snapshot(&queue_of(9))).is_err());
        match read(&path) {
            Read::Restored(r) => assert_eq!(r.queue.len(), 3),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restoring_in_the_background_says_what_it_found_once() {
        let dir = temp_dir("restore");
        let path = dir.join("queue.json");
        let lines = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let found = |path: &Path| {
            let (tx, rx) = mpsc::channel();
            let lines = lines.clone();
            restore_in_background(path.to_path_buf(), move |l| lines.lock().unwrap().push(l.to_owned()), move |r| tx.send(r).unwrap());
            let first = rx.recv_timeout(Duration::from_secs(10)).expect("it answers");
            assert!(rx.recv_timeout(Duration::from_millis(50)).is_err(), "it answers once");
            first
        };
        assert!(found(&path).is_none(), "no file: nothing");
        assert!(lines.lock().unwrap().is_empty(), "and nothing said");
        save(&path, &snapshot(&queue_of(4))).unwrap();
        assert_eq!(found(&path).map(|r| r.queue.len()), Some(4));
        std::fs::write(&path, b"nonsense").unwrap();
        assert!(found(&path).is_none(), "a damaged file is ignored");
        let said = lines.lock().unwrap().clone();
        assert_eq!(said.len(), 1, "with one line: {said:?}");
        assert!(said[0].contains("ignored") && !said[0].contains('\n'));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_writer_keeps_the_newest_queue_and_finish_waits_for_it() {
        let dir = temp_dir("writer");
        let path = dir.join("queue.json");
        let mut w = Writer::new(path.clone(), |_| {});
        for n in 1..=40 {
            w.save(snapshot(&queue_of(n * 50)));
        }
        w.finish();
        match read(&path) {
            Read::Restored(r) => assert_eq!(r.queue.len(), 2000, "the last one handed over is the one on disk"),
            other => panic!("{other:?}"),
        }
        // A writer that was never given a queue writes nothing and starts no thread.
        let other = dir.join("never.json");
        Writer::new(other.clone(), |_| {}).finish();
        assert!(!other.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_writer_says_a_failure_once_until_a_write_works_again() {
        let dir = temp_dir("writer-fails");
        let path = dir.join("queue.json");
        // The file's own name is a folder, so the rename fails.
        std::fs::create_dir_all(path.join("inside")).unwrap();
        let lines = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let l = lines.clone();
        let mut w = Writer::new(path.clone(), move |line| l.lock().unwrap().push(line.to_owned()));
        for _ in 0..3 {
            w.save(snapshot(&queue_of(2)));
            // Let each be tried on its own, so none is coalesced into another.
            std::thread::sleep(Duration::from_millis(150));
        }
        w.finish();
        assert_eq!(lines.lock().unwrap().len(), 1, "{:?}", lines.lock().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A 50,000-song queue, shuffled, with a current song deep in it and Autoplay songs at its end.
    fn big() -> Queue {
        let mut rng = Rng::new(11);
        let mut q = queue_of(49_900);
        q.add_autoplay((49_900..50_000).map(song));
        q.jump(25_000);
        q.set_shuffle(true, &mut rng);
        q.advance(false);
        q
    }

    #[test]
    fn a_50k_queue_is_taken_for_saving_written_and_read_within_budget() {
        let q = big();
        let _lock = crate::budget_lock();
        let t = Instant::now();
        let snap = snapshot(&q);
        let taking = t.elapsed();
        let t = Instant::now();
        let bytes = encoded(&snap);
        let writing = t.elapsed();
        let t = Instant::now();
        let back = decode(&bytes).unwrap();
        let reading = t.elapsed();
        assert_eq!(back.queue.len(), 50_000);
        assert_eq!(back.queue.pos(), q.pos());
        assert_eq!(ids(&back.queue)[..100], ids(&q)[..100]);
        assert_eq!(back.queue.autoplay_start(), q.autoplay_start());
        // The UI thread only pays for taking the snapshot (pointers): well inside a frame. Reading
        // is the hand-over's budget for a queue this long, with room to spare.
        assert!(taking < Duration::from_millis(16), "taking the snapshot of 50,000 songs took {taking:?}");
        assert!(reading < Duration::from_millis(500), "reading 50,000 songs took {reading:?} ({} bytes)", bytes.len());
        assert!(writing < Duration::from_secs(2), "writing 50,000 songs took {writing:?}");
    }

    #[test]
    fn a_50k_queue_goes_through_the_writer_and_back_from_disk() {
        let dir = temp_dir("big");
        let path = dir.join("queue.json");
        let q = big();
        let _lock = crate::budget_lock();
        let mut w = Writer::new(path.clone(), |_| {});
        let t = Instant::now();
        w.save(snapshot(&q));
        assert!(t.elapsed() < Duration::from_millis(16), "handing it over took {:?}", t.elapsed());
        w.finish();
        let t = Instant::now();
        let read = read(&path);
        let reading = t.elapsed();
        match read {
            Read::Restored(r) => assert_eq!(r.queue.len(), 50_000),
            other => panic!("{other:?}"),
        }
        assert!(reading < Duration::from_millis(500), "reading the file of 50,000 songs took {reading:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
