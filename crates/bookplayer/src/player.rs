//! [`Player`]: a book's tracks played as one timeline by a decode thread and a render thread.
//!
//! The decode thread reads the current track ahead into a bounded buffer of decoded audio (up to
//! [`QUEUE_HIGH`] seconds of the book) and opens the next track on a helper thread well before the
//! current one ends, so the move between them leaves no gap. The render thread takes from the
//! buffer, changes the speed with [`Sonic`], applies the volume and feeds the [`AudioOutput`].
//!
//! Both threads sleep on waits when there is nothing to do: the decode thread on a condition
//! variable when the buffer is full (or playback stopped on an error, or the book is done), the
//! render thread on its [`Wake`] event while paused. A paused player uses no CPU.

use std::collections::VecDeque;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::decode::Decoder;
use crate::error::{is_url, Error, ErrorKind};
use crate::output::AudioOutput;
use crate::sonic::Sonic;
use crate::wasapi::{device_change_may_fix, WasapiOutput};
use crate::win::{ensure_com, Wake};
use crate::{Event, Format, Track};

/// The slowest speed the player plays at.
pub const MIN_SPEED: f64 = 0.5;
/// The fastest speed the player plays at.
pub const MAX_SPEED: f64 = 3.0;

/// The decode thread stops reading ahead with this much of the book decoded and waiting.
const QUEUE_HIGH: f64 = 10.0;
/// ... and starts again when it is down to this.
const QUEUE_LOW: f64 = 7.0;
/// The next track is opened when the current one has this much left to decode.
const PREOPEN_LEAD: f64 = 30.0;
/// Pauses between tries when a network source fails: four tries in all, about five seconds.
const RETRY_PAUSES: [Duration; 3] = [Duration::from_millis(500), Duration::from_millis(1500), Duration::from_secs(3)];
/// Position events come at most this often.
const POSITION_EVERY: Duration = Duration::from_millis(250);
/// How long close waits for the decode thread (which may be inside a slow network read).
const DECODE_EXIT_WAIT: Duration = Duration::from_secs(2);
/// A safety net for waits on the output while playing: a device that stops signalling with no word
/// from Windows (which wakes the wait at once, see [`AudioOutput::moved`]) is noticed within this
/// time. Also the longest a lost output waits for Windows to name another before the book stops
/// (see [`RenderThread::reopen`]).
const OUTPUT_WAIT: Duration = Duration::from_secs(2);
/// The most frames the render thread moves per write.
const SCRATCH_FRAMES: usize = 4096;

/// Decoded audio on its way from the decode thread to the render thread.
struct Chunk {
    generation: u64,
    track: usize,
    /// Book time of the first frame.
    book_start: f64,
    format: Format,
    samples: Vec<f32>,
}

impl Chunk {
    fn frames(&self) -> usize {
        self.samples.len() / self.format.channels.max(1) as usize
    }

    fn seconds(&self) -> f64 {
        self.frames() as f64 / self.format.sample_rate as f64
    }
}

/// The decode thread could not go on: the source failed after its retries.
struct Failure {
    message: String,
    /// The render thread has stopped on it (played out what was buffered, reported it, paused).
    reported: bool,
}

/// A next track opened ahead of time by a helper thread.
struct Preopened {
    index: usize,
    version: u64,
    result: Result<Decoder, Error>,
}

struct State {
    tracks: Vec<Track>,
    /// Bumped by replace_source, so readers opened from an older source are not used.
    versions: Vec<u64>,
    closing: bool,
    paused: bool,
    speed: f64,
    volume: u8,
    /// Bumped by every seek: audio from before it is dropped wherever it is.
    generation: u64,
    /// Book time of the latest seek (or of the start).
    target: f64,
    /// Book time as heard, kept by the render thread.
    heard: f64,
    queue: VecDeque<Chunk>,
    queued_secs: f64,
    decode_waiting: bool,
    end_of_book: bool,
    failure: Option<Failure>,
    /// Next tracks opened ahead by helper threads, waiting to be taken.
    preopened: Vec<Preopened>,
    decode_done: bool,
}

struct Shared {
    st: Mutex<State>,
    /// The decode thread waits on it; so does close, for the decode thread to finish.
    cv: Condvar,
    /// The render thread waits on it.
    wake: Wake,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wakes both threads after a change of state.
    fn poke(&self) {
        self.cv.notify_all();
        self.wake.set();
    }
}

/// An audiobook player: a book of one or more tracks played as one timeline, with speed change
/// that keeps the pitch.
///
/// Every method returns at once (each takes a lock held only for moments) except
/// [`Player::close`] and drop, which wait for the player's threads, at most about two seconds.
/// What happens is reported on the event channel given to [`Player::start`]. `Player` is `Send`
/// and `Sync`: share it with `Arc` to control it from several threads.
pub struct Player {
    shared: Arc<Shared>,
    render: Mutex<Option<JoinHandle<()>>>,
    decode: Mutex<Option<JoinHandle<()>>>,
}

impl Player {
    /// Starts playing `tracks` from `book_time` (seconds on the book's timeline) at `speed`
    /// (0.5 to 3.0, clamped) and `volume` (0 to 100, clamped), on Windows' default audio output,
    /// moving to the next one as Windows makes another output the default.
    ///
    /// Returns at once: opening the first track and the device happens on the player's threads,
    /// and problems there arrive as [`Event::Error`]. Fails only on bad arguments (no tracks, a
    /// time or speed that is not a number, tracks out of order) or when Windows cannot start a
    /// thread.
    pub fn start(
        tracks: Vec<Track>,
        book_time: f64,
        speed: f64,
        volume: u8,
        events: Sender<Event>,
    ) -> Result<Player, Error> {
        Player::start_with_output(tracks, book_time, speed, volume, events, Box::new(WasapiOutput::new()))
    }

    /// [`Player::start`] with another output, such as [`crate::NullOutput`] in tests.
    pub fn start_with_output(
        tracks: Vec<Track>,
        book_time: f64,
        speed: f64,
        volume: u8,
        events: Sender<Event>,
        output: Box<dyn AudioOutput>,
    ) -> Result<Player, Error> {
        let invalid = |m: &str| Err(Error::new(ErrorKind::InvalidInput, m));
        if tracks.is_empty() {
            return invalid("The book has no tracks.");
        }
        let mut last_start = 0.0;
        for t in &tracks {
            if !t.start_offset.is_finite() || t.start_offset < 0.0 || !t.duration.is_finite() || t.duration < 0.0 {
                return invalid("A track's start or length is not a valid number of seconds.");
            }
            if t.start_offset < last_start {
                return invalid("The tracks are not in book order.");
            }
            if t.source.trim().is_empty() {
                return invalid("A track has no source.");
            }
            last_start = t.start_offset;
        }
        if !book_time.is_finite() {
            return invalid("The start time is not a number.");
        }
        if !speed.is_finite() {
            return invalid("The speed is not a number.");
        }
        let target = book_time.clamp(0.0, book_end(&tracks));
        let versions = vec![0; tracks.len()];
        let shared = Arc::new(Shared {
            st: Mutex::new(State {
                tracks,
                versions,
                closing: false,
                paused: false,
                speed: speed.clamp(MIN_SPEED, MAX_SPEED),
                volume: volume.min(100),
                generation: 1,
                target,
                heard: target,
                queue: VecDeque::new(),
                queued_secs: 0.0,
                decode_waiting: false,
                end_of_book: false,
                failure: None,
                preopened: Vec::new(),
                decode_done: false,
            }),
            cv: Condvar::new(),
            wake: Wake::new()?,
        });
        let thread_error = |_| Error::new(ErrorKind::Other, "Windows could not start the player's threads.");

        let decode = DecodeThread::new(shared.clone(), events.clone());
        let decode = std::thread::Builder::new()
            .name("bookplayer-decode".into())
            .spawn(move || decode.run())
            .map_err(thread_error)?;
        let render = RenderThread::new(shared.clone(), output, events, target);
        let render = match std::thread::Builder::new().name("bookplayer-render".into()).spawn(move || render.run()) {
            Ok(h) => h,
            Err(e) => {
                shared.lock().closing = true;
                shared.poke();
                let _ = decode.join();
                return Err(thread_error(e));
            }
        };
        Ok(Player { shared, render: Mutex::new(Some(render)), decode: Mutex::new(Some(decode)) })
    }

    /// Pauses. [`Event::Paused`] follows once the output has stopped. What was buffered stays,
    /// so resuming is instant.
    pub fn pause(&self) {
        self.shared.lock().paused = true;
        self.shared.poke();
    }

    /// Resumes. [`Event::Playing`] follows once audio plays again. After a fatal error this tries
    /// again from where playback stopped. At the end of the book it reports [`Event::Ended`] again.
    pub fn resume(&self) {
        {
            let mut st = self.shared.lock();
            st.paused = false;
            st.failure = None;
        }
        self.shared.poke();
    }

    /// Moves to `book_time` (clamped to the book). Playing or paused stays as it was; audio
    /// already buffered is dropped and [`Player::position`] reports the new time at once. A
    /// time that is not a number is ignored.
    pub fn seek(&self, book_time: f64) {
        if !book_time.is_finite() {
            return;
        }
        {
            let mut st = self.shared.lock();
            let t = book_time.clamp(0.0, book_end(&st.tracks));
            st.generation += 1;
            st.target = t;
            st.heard = t;
            st.queue.clear();
            st.queued_secs = 0.0;
            st.end_of_book = false;
            st.failure = None;
        }
        self.shared.poke();
    }

    /// Sets the speed, clamped to 0.5 to 3.0. Heard within about a tenth of a second. Not a
    /// number is ignored.
    pub fn set_speed(&self, speed: f64) {
        if !speed.is_finite() {
            return;
        }
        self.shared.lock().speed = speed.clamp(MIN_SPEED, MAX_SPEED);
        self.shared.poke();
    }

    /// Sets the volume, 0 (silent) to 100 (as recorded), a linear gain applied by the player.
    pub fn set_volume(&self, volume: u8) {
        self.shared.lock().volume = volume.min(100);
        self.shared.wake.set();
    }

    /// Swaps in a new source for a track, such as a fresh URL when the old one's token expires.
    /// If the track is being read it reopens at the same point, without a gap the ear notices;
    /// if playback stopped on an error it tries again with the new source (call
    /// [`Player::resume`] to play once it stopped).
    pub fn replace_source(&self, track_index: usize, new_source: String) -> Result<(), Error> {
        if new_source.trim().is_empty() {
            return Err(Error::new(ErrorKind::InvalidInput, "The new source is empty."));
        }
        {
            let mut st = self.shared.lock();
            if track_index >= st.tracks.len() {
                return Err(Error::new(ErrorKind::InvalidInput, "There is no such track in the book."));
            }
            st.tracks[track_index].source = new_source;
            st.versions[track_index] += 1;
            st.failure = None;
        }
        self.shared.poke();
        Ok(())
    }

    /// Book time as heard, in seconds: what has left the speakers, allowing for the audio
    /// buffered in the output (approximately: a few milliseconds of device latency are not counted).
    pub fn position(&self) -> f64 {
        self.shared.lock().heard
    }

    /// True while paused, including after [`Event::Ended`] and after a fatal error.
    pub fn is_paused(&self) -> bool {
        self.shared.lock().paused
    }

    /// The current speed.
    pub fn speed(&self) -> f64 {
        self.shared.lock().speed
    }

    /// The current volume.
    pub fn volume(&self) -> u8 {
        self.shared.lock().volume
    }

    /// Stops, releases the audio device and closes the tracks. Blocks until the render thread
    /// has finished (moments) and the decode thread too, for at most about two seconds: a decode
    /// thread stuck in a slow network read is left to end on its own, releasing its reader then.
    /// Calling it again does nothing. Drop calls it.
    pub fn close(&self) {
        self.shared.lock().closing = true;
        self.shared.poke();
        if let Some(h) = self.render.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = h.join();
        }
        let handle = self.decode.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = handle {
            let deadline = Instant::now() + DECODE_EXIT_WAIT;
            let mut st = self.shared.lock();
            while !st.decode_done {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                st = self.shared.cv.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0;
            }
            let done = st.decode_done;
            drop(st);
            if done {
                let _ = h.join();
            }
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.close();
    }
}

impl std::fmt::Debug for Player {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let st = self.shared.lock();
        f.debug_struct("Player")
            .field("tracks", &st.tracks.len())
            .field("paused", &st.paused)
            .field("speed", &st.speed)
            .field("volume", &st.volume)
            .field("heard", &st.heard)
            .finish()
    }
}

/// Where the book ends: the end of its last-ending track.
fn book_end(tracks: &[Track]) -> f64 {
    tracks.iter().map(|t| t.start_offset + t.duration).fold(0.0, f64::max)
}

/// The track a book time falls in, and the time within it.
fn locate(tracks: &[Track], book_time: f64) -> (usize, f64) {
    let mut index = 0;
    for (i, t) in tracks.iter().enumerate() {
        if t.start_offset <= book_time + 1e-9 {
            index = i;
        }
    }
    (index, (book_time - tracks[index].start_offset).max(0.0))
}

/// A plain-language message about a track, numbered from 1 as people count.
fn track_message(e: &Error, track: usize) -> String {
    let n = track + 1;
    match e.kind() {
        ErrorKind::Network => format!("Track {n} could not be loaded: the server could not be reached."),
        ErrorKind::Refused => format!("The server refused the link to track {n}. It may have expired."),
        ErrorKind::NotFound => format!("Track {n} could not be found."),
        ErrorKind::Unsupported => format!("Windows cannot decode track {n}."),
        ErrorKind::InvalidInput => format!("Track {n} has no source."),
        _ => format!("Track {n} could not be played."),
    }
}

// ---------------------------------------------------------------------------------------------
// Decode thread

enum Opened {
    Ready(Decoder, u64),
    /// A seek, a new source or close came in while waiting to try again.
    Interrupted,
    Failed(Error),
}

enum Job {
    Seek(u64, f64),
    Open,
    Read,
}

struct DecodeThread {
    shared: Arc<Shared>,
    events: Sender<Event>,
    generation: u64,
    track: usize,
    /// Track time of the next frame to decode.
    pos: f64,
    decoder: Option<(Decoder, u64)>,
    /// The helper thread opening the next track, for this (track, source version).
    preopening: Option<(usize, u64)>,
}

impl DecodeThread {
    fn new(shared: Arc<Shared>, events: Sender<Event>) -> DecodeThread {
        DecodeThread { shared, events, generation: 0, track: 0, pos: 0.0, decoder: None, preopening: None }
    }

    fn run(mut self) {
        ensure_com();
        while let Some(job) = self.next_job() {
            match job {
                Job::Seek(generation, target) => self.seek(generation, target),
                Job::Open => self.open_current(),
                Job::Read => self.read(),
            }
        }
        // Closing: release the readers here, on a thread in the multithreaded apartment.
        self.decoder = None;
        let pre = {
            let mut st = self.shared.lock();
            st.decode_done = true;
            std::mem::take(&mut st.preopened)
        };
        drop(pre);
        self.shared.cv.notify_all();
    }

    /// Sleeps until there is something to do; `None` when closing.
    fn next_job(&mut self) -> Option<Job> {
        let mut st = self.shared.lock();
        loop {
            if st.closing {
                return None;
            }
            if st.generation != self.generation {
                return Some(Job::Seek(st.generation, st.target));
            }
            let stale = matches!(&self.decoder, Some((_, v)) if *v != st.versions[self.track]);
            if st.failure.is_none() && !st.end_of_book && (self.decoder.is_none() || stale) {
                return Some(Job::Open);
            }
            let full = st.queued_secs >= QUEUE_HIGH || (st.decode_waiting && st.queued_secs > QUEUE_LOW);
            if st.failure.is_some() || st.end_of_book || full {
                st.decode_waiting = full;
                st = self.shared.cv.wait(st).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            st.decode_waiting = false;
            return Some(Job::Read);
        }
    }

    fn seek(&mut self, generation: u64, target: f64) {
        self.generation = generation;
        let (track, pos) = {
            let st = self.shared.lock();
            locate(&st.tracks, target)
        };
        let current = self.shared.lock().versions[track];
        if self.track == track {
            if let Some((d, v)) = &mut self.decoder {
                if *v == current && d.seek(pos).is_ok() {
                    self.pos = pos;
                    return;
                }
            }
        }
        self.decoder = None;
        self.track = track;
        self.pos = pos;
        self.open_current();
    }

    /// Opens the current track at the current position, trying again on network failures.
    fn open_current(&mut self) {
        self.decoder = None;
        match self.open_at(self.track, self.pos) {
            Opened::Ready(d, v) => self.decoder = Some((d, v)),
            Opened::Interrupted => {}
            Opened::Failed(e) => self.fail(&e),
        }
    }

    fn open_at(&mut self, track: usize, pos: f64) -> Opened {
        let mut tries = 0;
        loop {
            let (source, version) = {
                let st = self.shared.lock();
                (st.tracks[track].source.clone(), st.versions[track])
            };
            let result = match self.take_preopened(track, version) {
                Ok(Some(r)) => r,
                Ok(None) => Decoder::open(&source),
                Err(()) => return Opened::Interrupted,
            };
            let result = result.and_then(|mut d| {
                if pos > 0.0 {
                    d.seek(pos)?;
                }
                Ok(d)
            });
            match result {
                Ok(d) => return Opened::Ready(d, version),
                Err(e) if retryable(&e, &source) && tries < RETRY_PAUSES.len() => {
                    if self.rest(RETRY_PAUSES[tries], track, version) {
                        return Opened::Interrupted;
                    }
                    tries += 1;
                }
                Err(e) => return Opened::Failed(e),
            }
        }
    }

    /// The reader the helper thread opened for this track and source, waiting for it if it is
    /// still opening. `Err` when a seek or close came in meanwhile.
    fn take_preopened(&mut self, track: usize, version: u64) -> Result<Option<Result<Decoder, Error>>, ()> {
        if self.preopening != Some((track, version)) {
            return Ok(None);
        }
        let mut st = self.shared.lock();
        loop {
            if st.closing || st.generation != self.generation {
                return Err(());
            }
            if let Some(i) = st.preopened.iter().position(|p| p.index == track && p.version == version) {
                let ours = st.preopened.swap_remove(i);
                // Any others are for tracks or sources no longer wanted.
                let others = std::mem::take(&mut st.preopened);
                drop(st);
                drop(others);
                self.preopening = None;
                return Ok(Some(ours.result));
            }
            st = self.shared.cv.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits before another try. True when a seek, a new source for the track or close came in.
    fn rest(&self, pause: Duration, track: usize, version: u64) -> bool {
        let deadline = Instant::now() + pause;
        let mut st = self.shared.lock();
        loop {
            if st.closing || st.generation != self.generation || st.versions[track] != version {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            st = self.shared.cv.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    fn read(&mut self) {
        let Some((decoder, _)) = &mut self.decoder else { return };
        match decoder.read() {
            Ok(Some(block)) => {
                let duration = decoder.duration();
                self.pos = block.time + block.duration();
                let chunk = {
                    let st = self.shared.lock();
                    Chunk {
                        generation: self.generation,
                        track: self.track,
                        book_start: st.tracks[self.track].start_offset + block.time,
                        format: block.format,
                        samples: block.samples,
                    }
                };
                self.push(chunk);
                self.maybe_preopen(duration);
            }
            Ok(None) => self.next_track(),
            Err(e) => {
                let source = self.shared.lock().tracks[self.track].source.clone();
                if retryable(&e, &source) {
                    // Reopen at the point reached, trying a few times.
                    self.open_current();
                } else {
                    self.decoder = None;
                    self.fail(&e);
                }
            }
        }
    }

    fn push(&self, chunk: Chunk) {
        if chunk.frames() == 0 {
            return;
        }
        let wake = {
            let mut st = self.shared.lock();
            if st.generation != chunk.generation || st.closing {
                return;
            }
            let was_empty = st.queue.is_empty();
            st.queued_secs += chunk.seconds();
            st.queue.push_back(chunk);
            was_empty && !st.paused
        };
        if wake {
            self.shared.wake.set();
        }
    }

    fn next_track(&mut self) {
        self.decoder = None;
        let count = self.shared.lock().tracks.len();
        if self.track + 1 < count {
            self.track += 1;
            self.pos = 0.0;
            self.open_current();
        } else {
            {
                let mut st = self.shared.lock();
                if st.generation == self.generation {
                    st.end_of_book = true;
                }
            }
            self.shared.wake.set();
        }
    }

    /// Opens the next track on a helper thread once the current one is near its end.
    fn maybe_preopen(&mut self, duration: Option<f64>) {
        let next = self.track + 1;
        let (source, version, length) = {
            let st = self.shared.lock();
            if next >= st.tracks.len() {
                return;
            }
            (st.tracks[next].source.clone(), st.versions[next], duration.unwrap_or(st.tracks[self.track].duration))
        };
        if self.preopening == Some((next, version)) || length - self.pos > PREOPEN_LEAD {
            return;
        }
        self.preopening = Some((next, version));
        let shared = self.shared.clone();
        let spawned = std::thread::Builder::new().name("bookplayer-open".into()).spawn(move || {
            ensure_com();
            // A result always arrives, even if opening panicked, so the decode thread never
            // waits for one that will not come.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Decoder::open(&source)))
                .unwrap_or_else(|_| Err(Error::new(ErrorKind::Other, "The track could not be opened.")));
            let mut st = shared.lock();
            if st.closing {
                drop(st);
                drop(result);
                return;
            }
            st.preopened.push(Preopened { index: next, version, result });
            drop(st);
            shared.cv.notify_all();
        });
        if spawned.is_err() {
            self.preopening = None;
        }
    }

    /// Records a failure the retries could not fix. The render thread plays out what is buffered,
    /// then reports it and pauses. If audio is still buffered, a non-fatal error goes out now, so
    /// the caller can swap in a fresh source in time.
    fn fail(&mut self, e: &Error) {
        let message = track_message(e, self.track);
        let audio_left = {
            let mut st = self.shared.lock();
            if st.generation != self.generation || st.closing {
                return;
            }
            st.failure = Some(Failure { message: message.clone(), reported: false });
            !st.queue.is_empty()
        };
        if audio_left {
            let _ = self.events.send(Event::Error { message, fatal: false });
        }
        self.shared.wake.set();
    }
}

fn retryable(e: &Error, source: &str) -> bool {
    match e.kind() {
        ErrorKind::Network => true,
        ErrorKind::Other => is_url(source),
        _ => false,
    }
}

// ---------------------------------------------------------------------------------------------
// Render thread

/// Book time at a frame written to the output: interpolated from there at `per_frame` seconds of
/// the book per frame (the speed over the sample rate).
#[derive(Clone, Copy)]
struct Anchor {
    frame: u64,
    book: f64,
    per_frame: f64,
}

enum Step {
    /// Wrote its share; go round again without waiting.
    More,
    /// The output is full.
    Full,
    /// Waiting for what is queued in the output to play out.
    Draining,
    /// Nothing decoded yet.
    Starved,
    Ended,
    Failed(String),
}

enum Pop {
    Chunk(Chunk),
    Empty { end: bool, failure: Option<String> },
    /// A seek came in.
    Stale,
}

/// What came of opening a lost output again ([`RenderThread::reopen`]).
enum Reopened {
    Open,
    /// A pause came first: the output is left not open, for the resume to open it.
    Paused,
    /// It could not be opened, or the player is closing.
    Failed,
}

struct Control {
    closing: bool,
    paused: bool,
    generation: u64,
    target: f64,
    speed: f64,
    volume: u8,
}

struct RenderThread {
    shared: Arc<Shared>,
    out: Box<dyn AudioOutput>,
    events: Sender<Event>,
    generation: u64,
    format: Option<Format>,
    sonic: Option<Sonic>,
    /// A chunk taken from the queue but not yet fed (waiting for the output to drain before a
    /// format change, or for the output to open).
    held: Option<Chunk>,
    fed_end: f64,
    fed_track: Option<usize>,
    /// Frames written to the output, ever.
    written: u64,
    anchors: VecDeque<Anchor>,
    /// (frame, track): where each track's audio starts in what was written.
    markers: VecDeque<(u64, usize)>,
    reported_track: Option<usize>,
    running: bool,
    playing_reported: bool,
    paused_reported: bool,
    /// An output that was lost and is not open again yet, because a pause came while it waited
    /// for Windows to name another: the error that lost it, said only if the resume cannot open
    /// it either. What was decoded stays, in the format it had.
    lost: Option<Error>,
    heard: f64,
    last_position: Option<Instant>,
    position_due: bool,
    gain: f32,
    scratch: Vec<f32>,
}

impl RenderThread {
    fn new(shared: Arc<Shared>, out: Box<dyn AudioOutput>, events: Sender<Event>, start: f64) -> RenderThread {
        RenderThread {
            shared,
            out,
            events,
            generation: 1,
            format: None,
            sonic: None,
            held: None,
            fed_end: start,
            fed_track: None,
            written: 0,
            anchors: VecDeque::new(),
            markers: VecDeque::new(),
            reported_track: None,
            running: false,
            playing_reported: false,
            paused_reported: false,
            lost: None,
            heard: start,
            last_position: None,
            position_due: false,
            gain: 1.0,
            scratch: Vec::new(),
        }
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    fn control(&self) -> Control {
        let st = self.shared.lock();
        Control {
            closing: st.closing,
            paused: st.paused,
            generation: st.generation,
            target: st.target,
            speed: st.speed,
            volume: st.volume,
        }
    }

    fn run(mut self) {
        ensure_com();
        self.gain = self.control().volume as f32 / 100.0;
        loop {
            let ctl = self.control();
            if ctl.closing {
                break;
            }
            if ctl.generation != self.generation {
                self.restart(ctl.generation, ctl.target);
            }
            if ctl.paused {
                self.idle_paused();
                continue;
            }
            self.paused_reported = false;
            // A lost output a pause came to before it opened again: the resume opens it now.
            if let Some(e) = self.lost.take() {
                self.output_failed(e);
                continue;
            }
            // Windows' word heard while waiting: a device that went is fallen back from now, and a
            // default that moved under an output following it is followed.
            if self.format.is_some() {
                let was_on_default = self.out.on_default();
                match self.out.moved() {
                    Ok(false) => {}
                    Ok(true) => {
                        // The output moved to another device by itself: its stream is new, stopped
                        // and empty. What was queued in the old one counts as heard, as after a
                        // fall-back. An output with no device chosen that followed the default says
                        // nothing: nothing failed, and it is on the default wherever that is. One
                        // that left its chosen device for the default (its endpoint read as gone),
                        // or came back to it, says where it landed, as after a fall-back.
                        self.running = false;
                        if self.out.on_default() != was_on_default {
                            self.emit(Event::OutputFellBack { on_default: self.out.on_default() });
                        }
                        continue;
                    }
                    Err(e) => {
                        self.output_failed(e);
                        continue;
                    }
                }
            }
            if let Some(s) = &mut self.sonic {
                s.set_speed(ctl.speed);
            }
            let step = match self.fill(ctl.volume) {
                Ok(step) => step,
                Err(e) => {
                    self.output_failed(e);
                    continue;
                }
            };
            self.update_heard();
            if let Err(e) = self.start_if_queued() {
                self.output_failed(e);
                continue;
            }
            self.maybe_position();
            match step {
                Step::More => {}
                Step::Full | Step::Draining => self.out.wait(&self.shared.wake, OUTPUT_WAIT),
                Step::Starved => {
                    let queued = self.format.is_some() && self.out.queued().unwrap_or(0) > 0;
                    if self.running && queued {
                        self.out.wait(&self.shared.wake, OUTPUT_WAIT);
                    } else {
                        self.shared.wake.wait(None);
                    }
                }
                Step::Ended => self.stop_at_end(),
                Step::Failed(message) => self.stop_on_failure(message),
            }
        }
        self.out.close();
    }

    /// Paused: stops the output (keeping what is queued), reports it once, and sleeps until
    /// something changes. A Position event owed to a seek goes out first, no sooner than the
    /// spacing allows.
    fn idle_paused(&mut self) {
        if self.running {
            let _ = self.out.stop();
            self.running = false;
        }
        self.playing_reported = false;
        self.update_heard();
        if !self.paused_reported {
            self.paused_reported = true;
            self.position_due = false;
            self.emit(Event::Paused { book_time: self.heard });
        }
        if self.position_due {
            let wait = self.last_position.map_or(Duration::ZERO, |t| POSITION_EVERY.saturating_sub(t.elapsed()));
            if wait.is_zero() {
                self.position_due = false;
                self.last_position = Some(Instant::now());
                self.emit(Event::Position { book_time: self.heard });
            } else {
                self.shared.wake.wait(Some(wait));
                return;
            }
        }
        self.shared.wake.wait(None);
    }

    /// After a seek: drops everything buffered here and in the output.
    fn restart(&mut self, generation: u64, target: f64) {
        self.generation = generation;
        if self.running {
            let _ = self.out.stop();
            self.running = false;
        }
        if self.format.is_some() {
            let _ = self.out.reset();
        }
        if let Some(s) = &mut self.sonic {
            s.clear();
        }
        self.held = None;
        self.fed_track = None;
        self.fed_end = target;
        self.anchors.clear();
        self.markers.clear();
        self.heard = target;
        self.position_due = true;
    }

    /// Moves audio along: queue into Sonic, Sonic into the output, until the output is full,
    /// the queue is empty, or this round's share is written.
    fn fill(&mut self, volume: u8) -> Result<Step, Error> {
        let target_gain = volume.min(100) as f32 / 100.0;
        // About 200 ms of output per round, so control calls are seen promptly even when the
        // output takes everything at once.
        let mut budget: Option<usize> = None;
        loop {
            if let (Some(format), Some(sonic)) = (self.format, self.sonic.as_mut()) {
                if sonic.available() > 0 {
                    let room = self.out.writable()?;
                    if room == 0 {
                        return Ok(Step::Full);
                    }
                    let left = budget.get_or_insert(format.sample_rate as usize / 5);
                    if *left == 0 {
                        return Ok(Step::More);
                    }
                    let ch = format.channels.max(1) as usize;
                    let rate = format.sample_rate as f64;
                    let speed = sonic.speed();
                    let book = self.fed_end
                        - sonic.pending_input() as f64 / rate
                        - sonic.available() as f64 * speed / rate;
                    let n = room.min(sonic.available()).min(*left).min(SCRATCH_FRAMES);
                    self.scratch.resize(n * ch, 0.0);
                    let got = sonic.read(&mut self.scratch[..n * ch]);
                    let samples = &mut self.scratch[..got * ch];
                    apply_gain(samples, ch, &mut self.gain, target_gain);
                    self.out.write(samples)?;
                    self.anchors.push_back(Anchor { frame: self.written, book, per_frame: speed / rate });
                    self.written += got as u64;
                    if let Some(left) = &mut budget {
                        *left = left.saturating_sub(got);
                    }
                    continue;
                }
            }
            let chunk = match self.held.take() {
                Some(c) => c,
                None => match self.pop() {
                    Pop::Chunk(c) => c,
                    Pop::Stale => return Ok(Step::More),
                    Pop::Empty { end, failure } => {
                        if !end && failure.is_none() {
                            return Ok(Step::Starved);
                        }
                        // The end of the book, or a failure: play out everything, then stop.
                        if let Some(s) = self.sonic.as_mut().filter(|s| s.pending_input() > 0) {
                            s.flush();
                            continue;
                        }
                        if self.format.is_some() && self.out.queued()? > 0 {
                            return Ok(Step::Draining);
                        }
                        return Ok(match failure {
                            Some(m) => Step::Failed(m),
                            None => Step::Ended,
                        });
                    }
                },
            };
            if Some(chunk.format) != self.format {
                if self.format.is_some() {
                    // A new format: what is left of the old one plays out first.
                    if let Some(s) = self.sonic.as_mut().filter(|s| s.pending_input() > 0) {
                        s.flush();
                        self.held = Some(chunk);
                        continue;
                    }
                    if self.out.queued()? > 0 {
                        self.held = Some(chunk);
                        return Ok(Step::Draining);
                    }
                }
                if let Err(e) = self.open_output(chunk.format) {
                    self.held = Some(chunk);
                    return Err(e);
                }
            }
            self.feed(chunk);
        }
    }

    fn open_output(&mut self, format: Format) -> Result<(), Error> {
        self.format = None;
        self.sonic = None;
        self.running = false;
        self.out.open(format)?;
        self.format = Some(format);
        let mut sonic = Sonic::new(format.sample_rate, format.channels as usize);
        sonic.set_speed(self.shared.lock().speed);
        self.sonic = Some(sonic);
        Ok(())
    }

    fn feed(&mut self, chunk: Chunk) {
        let Some(sonic) = self.sonic.as_mut() else { return };
        let rate = chunk.format.sample_rate as f64;
        if self.fed_track != Some(chunk.track) {
            // This track's first frame comes out after what is waiting in Sonic.
            let backlog = sonic.available() as f64 + sonic.pending_input() as f64 / sonic.speed();
            self.markers.push_back((self.written + backlog as u64, chunk.track));
            self.fed_track = Some(chunk.track);
        }
        self.fed_end = chunk.book_start + chunk.frames() as f64 / rate;
        sonic.write(&chunk.samples);
    }

    fn pop(&mut self) -> Pop {
        let mut st = self.shared.lock();
        if st.generation != self.generation {
            return Pop::Stale;
        }
        match st.queue.pop_front() {
            Some(c) => {
                st.queued_secs = (st.queued_secs - c.seconds()).max(0.0);
                if st.queue.is_empty() {
                    st.queued_secs = 0.0;
                }
                if st.decode_waiting && st.queued_secs <= QUEUE_LOW {
                    self.shared.cv.notify_all();
                }
                Pop::Chunk(c)
            }
            None => Pop::Empty {
                end: st.end_of_book,
                failure: st.failure.as_ref().map(|f| f.message.clone()),
            },
        }
    }

    /// Starts the output once there is audio in it, and reports Playing the first time.
    fn start_if_queued(&mut self) -> Result<(), Error> {
        if self.running || self.format.is_none() || self.out.queued()? == 0 {
            return Ok(());
        }
        self.out.start()?;
        self.running = true;
        if !self.playing_reported {
            self.playing_reported = true;
            self.last_position = Some(Instant::now());
            self.emit(Event::Playing { book_time: self.heard });
        }
        Ok(())
    }

    /// Works out the book time being heard, reports track changes that have been reached, and
    /// stores it for [`Player::position`].
    fn update_heard(&mut self) {
        let heard_frame = if self.format.is_some() {
            let queued = self.out.queued().unwrap_or(0) as u64;
            self.written.saturating_sub(queued)
        } else {
            self.written
        };
        while self.anchors.len() >= 2 && self.anchors[1].frame <= heard_frame {
            self.anchors.pop_front();
        }
        if let Some(a) = self.anchors.front() {
            let book = if heard_frame >= a.frame {
                a.book + (heard_frame - a.frame) as f64 * a.per_frame
            } else {
                a.book
            };
            // Small estimation wobble never moves the position backwards within one seek.
            self.heard = self.heard.max(book);
        }
        while let Some(&(frame, track)) = self.markers.front() {
            if frame > heard_frame {
                break;
            }
            self.markers.pop_front();
            if self.reported_track != Some(track) {
                self.reported_track = Some(track);
                self.emit(Event::TrackChanged { index: track });
            }
        }
        let mut st = self.shared.lock();
        if st.generation == self.generation {
            st.heard = self.heard;
        }
    }

    fn maybe_position(&mut self) {
        if !self.running || !self.playing_reported {
            return;
        }
        let due = self.last_position.map_or(true, |t| t.elapsed() >= POSITION_EVERY);
        if due {
            self.last_position = Some(Instant::now());
            self.position_due = false;
            self.emit(Event::Position { book_time: self.heard });
        }
    }

    fn stop_at_end(&mut self) {
        if self.running {
            let _ = self.out.stop();
            self.running = false;
        }
        self.update_heard();
        let current = {
            let mut st = self.shared.lock();
            let current = st.generation == self.generation && !st.closing;
            if current {
                st.paused = true;
            }
            current
        };
        if current {
            self.playing_reported = false;
            self.paused_reported = true;
            self.emit(Event::Ended);
        }
    }

    fn stop_on_failure(&mut self, message: String) {
        if self.running {
            let _ = self.out.stop();
            self.running = false;
        }
        self.update_heard();
        let current = {
            let mut st = self.shared.lock();
            let current = st.generation == self.generation && !st.closing && st.failure.is_some();
            if current {
                st.paused = true;
                if let Some(f) = &mut st.failure {
                    f.reported = true;
                }
            }
            current
        };
        if current {
            self.playing_reported = false;
            self.paused_reported = true;
            self.emit(Event::Error { message, fatal: true });
            self.emit(Event::Paused { book_time: self.heard });
        }
    }

    /// The output failed: open it again, on the default device when its own went (headphones
    /// unplugged, say), else report it and pause. Resuming tries the device again. A pause that
    /// comes while it waits to open again pauses at once, saying nothing of the output: the
    /// resume opens it, then says where it landed or why it could not.
    fn output_failed(&mut self, e: Error) {
        self.running = false;
        if e.kind() != ErrorKind::NoOutput {
            match self.reopen() {
                Reopened::Open => {
                    // What was queued in the old stream is gone; count it as heard.
                    self.emit(Event::OutputFellBack { on_default: self.out.on_default() });
                    return;
                }
                Reopened::Paused => {
                    self.lost = Some(e);
                    return;
                }
                Reopened::Failed => {}
            }
        }
        // Keep what was decoded: the chunk on hand stays held and opens the output on resume.
        self.out.close();
        self.format = None;
        self.sonic = None;
        self.anchors.clear();
        let current = {
            let mut st = self.shared.lock();
            let current = st.generation == self.generation && !st.closing;
            if current {
                st.paused = true;
            }
            current
        };
        if current {
            self.playing_reported = false;
            self.paused_reported = true;
            self.emit(Event::Error { message: e.message().to_string(), fatal: true });
            self.emit(Event::Paused { book_time: self.heard });
        }
    }

    /// Opens the output again in the format it had. The rule:
    ///
    /// - It opens at once. A device that went may leave Windows a moment behind in naming the next
    ///   default, so an open that fails because none was found, or because the device went (or was
    ///   being reconfigured) as it was opened ([`device_change_may_fix`]), is tried again each time
    ///   Windows says the outputs changed ([`AudioOutput::outputs_changed`]: the output's wait wakes
    ///   on its word), and once more as [`OUTPUT_WAIT`] runs out (a word Windows did not give, or
    ///   could not: it may have refused the callback). There is no count of tries: neither a word nor
    ///   a control call uses anything up, and that deadline is the only limit on the tries.
    /// - Nothing else opens it again. A control call (volume, speed, a seek) wakes the wait too,
    ///   which then goes on to the same deadline.
    /// - A success ends the wait, and so do a pause ([`Reopened::Paused`]) and closing, at once.
    /// - An open that fails any other way (another app holds the output alone, it refuses the
    ///   format) ends it at once: no word from Windows fixes that, and waiting would only hold the
    ///   error back.
    fn reopen(&mut self) -> Reopened {
        let Some(format) = self.format else { return Reopened::Failed };
        let deadline = Instant::now() + OUTPUT_WAIT;
        loop {
            match self.out.open(format) {
                Ok(()) => return Reopened::Open,
                Err(e) if !device_change_may_fix(&e) => return Reopened::Failed,
                Err(_) => {}
            }
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return if self.out.open(format).is_ok() { Reopened::Open } else { Reopened::Failed };
                }
                self.out.wait(&self.shared.wake, left);
                let ctl = self.control();
                if ctl.closing {
                    return Reopened::Failed;
                }
                if ctl.paused {
                    return Reopened::Paused;
                }
                if self.out.outputs_changed() {
                    break;
                }
            }
        }
    }
}

/// Scales by the volume, ramping from the previous gain across the block so a change never clicks.
fn apply_gain(samples: &mut [f32], channels: usize, gain: &mut f32, target: f32) {
    if *gain == target {
        if target != 1.0 {
            samples.iter_mut().for_each(|s| *s *= target);
        }
        return;
    }
    let frames = (samples.len() / channels).max(1);
    let step = (target - *gain) / frames as f32;
    for (i, frame) in samples.chunks_exact_mut(channels).enumerate() {
        let g = *gain + step * (i + 1) as f32;
        frame.iter_mut().for_each(|s| *s *= g);
    }
    *gain = target;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(start: f64, duration: f64) -> Track {
        Track { source: "x".into(), start_offset: start, duration }
    }

    #[test]
    fn player_can_be_shared_between_threads() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<Player>();
        send_sync::<crate::Wake>();
        fn send<T: Send>() {}
        send::<Decoder>();
        send::<Box<dyn AudioOutput>>();
    }

    #[test]
    fn locate_finds_the_track() {
        let tracks = vec![track(0.0, 10.0), track(10.0, 5.0), track(15.0, 20.0)];
        assert_eq!(locate(&tracks, 0.0), (0, 0.0));
        assert_eq!(locate(&tracks, 9.5), (0, 9.5));
        assert_eq!(locate(&tracks, 10.0), (1, 0.0));
        assert_eq!(locate(&tracks, 16.0), (2, 1.0));
        assert_eq!(book_end(&tracks), 35.0);
    }

    #[test]
    fn gain_ramps_then_holds() {
        let mut gain = 1.0;
        let mut s = vec![1.0f32; 8];
        apply_gain(&mut s, 2, &mut gain, 0.5);
        assert_eq!(gain, 0.5);
        assert!((s[7] - 0.5).abs() < 1e-6 && s[0] < 1.0 && s[0] > 0.5);
        let mut t = vec![1.0f32; 4];
        apply_gain(&mut t, 2, &mut gain, 0.5);
        assert!(t.iter().all(|&x| (x - 0.5).abs() < 1e-6));
    }
}
