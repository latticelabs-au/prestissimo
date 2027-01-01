//! Tracks through the protected Media Foundation pipeline, in two steps:
//!
//! - [`prepare`]: stream lookup, license and the first audio bytes (all network), safe to run on
//!   a worker thread ahead of time. This is what prefetching keeps warm.
//! - [`Track::start`]: the protected source fed with still-encrypted AAC samples and a protected
//!   Media Engine on it; the rest of the file streams in behind playback.
//!
//! Radio (crate::radio) goes the same way: an episode is a song whose segments are files of their
//! own, and a live station's streamer reads its playlist again as it goes ([`live_streamer`]).
//! Radio streams count their sample times from when they began: they are moved to start at 0:00.

use crate::apple::Client;
use crate::drm::{Drm, License, Renew};
use crate::fatal::{fatal_of, fresh_dev_token, with_fresh_dev_token, Call, Fatal};
use crate::hls::{self, MediaPlaylist};
use crate::machine::{keep_fresh, renew_due, Renewal, RENEW_MARGIN};
use crate::radio::{self, Live, LiveKey};
use prestissimo_media::fmp4::{Output, Sample, SampleReader};
use prestissimo_media::win::{playready, protected_source};
use anyhow::{anyhow, Context, Result};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::BSTR;
use windows::Win32::Media::MediaFoundation::*;

/// Segments per range request once playback has started (~1.2 MB, ~30 s of audio).
const SEGMENTS_PER_FETCH: usize = 3;
/// A seek further than this re-fills the source from the target segment instead of letting the
/// protected decoder chew through (and discard) every sample in between (measured: 1.2 s for a
/// 4-minute jump that way).
const SEEK_REFILL_OVER: f64 = 20.0;

/// Pauses after the first, second and third failed try of a segment download; later pauses
/// double from 4 s up to [`RETRY_PAUSE_MAX`]. Each try is bounded by the HTTP client's 30 s
/// timeout.
const QUICK_RETRY_PAUSES: [Duration; 3] = [Duration::from_millis(500), Duration::from_secs(1), Duration::from_secs(2)];
const RETRY_PAUSE_MAX: Duration = Duration::from_secs(30);
/// A download that failed this many tries in a row is stalled: the song stops with its error once
/// playback reaches the audio still missing (see [`at_gap`]), and not before. Until then the
/// audio already downloaded plays on and the download keeps trying, so a network drop shorter
/// than what is buffered costs nothing.
const TRIES_BEFORE_STALL: usize = 4;
/// Playback this close to the end of the audio in the source is at the gap.
const GAP_MARGIN: f64 = 0.5;
/// A radio episode (an hour or more) is not downloaded whole as a song is: its streamer stays at
/// most this many seconds of audio ahead of playback ([`read_ahead_rest`]) ...
const EPISODE_AHEAD: f64 = 120.0;
/// ... and, once there, rests until about this much is left (at the pace of playback).
const EPISODE_LOW: f64 = 60.0;

/// A track's downloaded segment bytes (kept so a far seek can re-parse from its target) and the
/// next segment whose samples go into the source. The streamer and seeks share it under one
/// lock, so their pushes never interleave out of order.
struct Store {
    init: Vec<u8>,
    segs: Vec<Option<Arc<Vec<u8>>>>,
    next_push: usize,
    /// The latest error of a download that keeps failing ([`TRIES_BEFORE_STALL`] tries in a row)
    /// while the streamer keeps trying; cleared when a try works. [`Track::poll`] reports it once
    /// playback reaches the gap.
    stalled: Option<String>,
    /// Set when the track is torn down: the streamer stops fetching.
    closed: bool,
    /// A live track: seconds of audio in the source so far (its gap, see [`at_gap`]).
    live_until: Option<f64>,
    /// A live track: the licenses of the keys its stream moved on to, and their renewals (kept while
    /// it plays, until they run out: see [`live_streamer`]).
    licenses: Vec<License>,
    /// A live track: a sign-in Apple refused as its streamer licensed a key, for the engine's loop to
    /// end the engine with ([`Track::fatal`]).
    fatal: Option<anyhow::Error>,
    /// Bumped by a seek and by the engine running short of samples: wakes a resting streamer.
    nudges: u64,
}

impl Store {
    /// Whether a seek into segment `k` is served at once, or by the download's next request: the
    /// segment is downloaded already, or the streamer fetches it next (it goes forward in order,
    /// [`SEGMENTS_PER_FETCH`] segments in a request). Waiting for that one request is less than the
    /// stream lookup, license and first bytes that starting the song again at that place takes. Not
    /// while the download keeps failing, which nobody should wait for, and never for a segment
    /// before the one the song was built at (it is never fetched), or past the song.
    fn reaches(&self, k: usize) -> bool {
        self.segs.get(k).is_some_and(|s| s.is_some())
            || (self.stalled.is_none() && k < self.segs.len() && (self.next_push..self.next_push + SEGMENTS_PER_FETCH).contains(&k))
    }
}

/// The [`Store`] of a track, and the signal that wakes a streamer pausing between tries when the
/// track is torn down.
struct Download {
    store: Mutex<Store>,
    closed: Condvar,
}

impl Download {
    fn lock(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_open(&self) -> bool {
        !self.lock().closed
    }

    /// Waits `d`, or less when the track is torn down meanwhile: false once it is.
    fn pause(&self, d: Duration) -> bool {
        let st = self.lock();
        let (st, _) = self.closed.wait_timeout_while(st, d, |s| !s.closed).unwrap_or_else(|e| e.into_inner());
        !st.closed
    }

    fn close(&self) {
        self.lock().closed = true;
        self.closed.notify_all();
    }

    /// Rests `d`, or less when the track is torn down or [`Download::nudge`]d meanwhile: false once
    /// it is torn down.
    fn rest(&self, d: Duration) -> bool {
        let st = self.lock();
        let seen = st.nudges;
        let (st, _) = self.closed.wait_timeout_while(st, d, |s| !s.closed && s.nudges == seen).unwrap_or_else(|e| e.into_inner());
        !st.closed
    }

    /// Wakes a resting streamer (a seek, or the engine waiting for samples).
    fn nudge(&self) {
        self.lock().nudges += 1;
        self.closed.notify_all();
    }
}

/// How long an episode's streamer rests before fetching more, with `queued` seconds of audio
/// waiting in the source: not at all below [`EPISODE_AHEAD`]; else until playback, at its own pace,
/// would bring it down to [`EPISODE_LOW`]. A seek or the engine running short wakes it sooner
/// ([`Download::nudge`]), so a pause in playback costs nothing but a wake now and then.
fn read_ahead_rest(queued: f64) -> Option<Duration> {
    (queued.is_finite() && queued >= EPISODE_AHEAD).then(|| Duration::from_secs_f64(queued - EPISODE_LOW))
}

/// The pause after `failures` failed tries in a row: 0.5, 1 and 2 s, then 4, 8, 16 s and 30 s
/// from then on.
fn retry_pause(failures: usize) -> Duration {
    match QUICK_RETRY_PAUSES.get(failures.saturating_sub(1)) {
        Some(p) => *p,
        None => {
            let doublings = (failures - QUICK_RETRY_PAUSES.len()).min(16) as u32;
            Duration::from_secs(2u64 << doublings).min(RETRY_PAUSE_MAX)
        }
    }
}

/// Runs `fetch` until it succeeds. After each failed try it pauses `pause_after(failures)`
/// through `pause`, which returns false once nobody needs the result (the last error then comes
/// back); from the `stall_after`-th failure in a row on, `stalled` hears each error.
fn fetch_until<T>(
    pause_after: impl Fn(usize) -> Duration,
    stall_after: usize,
    pause: impl Fn(Duration) -> bool,
    mut stalled: impl FnMut(&anyhow::Error),
    mut fetch: impl FnMut() -> Result<T>,
) -> Result<T> {
    let mut failures = 0;
    loop {
        let e = match fetch() {
            Ok(v) => return Ok(v),
            Err(e) => e,
        };
        failures += 1;
        if failures >= stall_after {
            stalled(&e);
        }
        if !pause(pause_after(failures)) {
            return Err(e);
        }
    }
}

/// Whether playback has reached the gap in a stalled download: it is at the end of the audio in
/// the source (`audio_until` seconds into the song), or the media engine said it waits for data.
fn at_gap(position: f64, audio_until: f64, waiting: bool) -> bool {
    waiting || position + GAP_MARGIN >= audio_until
}

/// `PRESTISSIMO_TRACE=1`: millisecond-stamped diagnostics on stderr (events, fetches, source queue).
pub fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PRESTISSIMO_TRACE").is_some())
}
pub fn trace_ms() -> u128 {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis()
}
macro_rules! trace {
    ($($a:tt)*) => {
        if tracing() {
            eprintln!("[{:>6} ms] {}", trace_ms(), format!($($a)*));
        }
    };
}

fn event_name(e: i32) -> &'static str {
    match e {
        1 => "LOADSTART", 2 => "PROGRESS", 3 => "SUSPEND", 4 => "ABORT", 5 => "ERROR", 6 => "EMPTIED",
        7 => "STALLED", 8 => "PLAY", 9 => "PAUSE", 10 => "LOADEDMETADATA", 11 => "LOADEDDATA",
        12 => "WAITING", 13 => "PLAYING", 14 => "CANPLAY", 15 => "CANPLAYTHROUGH", 16 => "SEEKING",
        17 => "SEEKED", 18 => "TIMEUPDATE", 19 => "ENDED", 20 => "RATECHANGE", 21 => "DURATIONCHANGE",
        22 => "VOLUMECHANGE", 1000 => "FORMATCHANGE", 1001 => "PURGEQUEUEDEVENTS", 1002 => "TIMELINE_MARKER",
        1003 => "BALANCECHANGE", 1004 => "DOWNLOADCOMPLETE", 1005 => "BUFFERINGSTARTED", 1006 => "BUFFERINGENDED",
        1007 => "FRAMESTEPCOMPLETED", 1008 => "NOTIFYSTABLESTATE", 1009 => "FIRSTFRAMEREADY", 1010 => "TRACKSCHANGE",
        1011 => "OPMINFO", 1012 => "RESOURCELOST", 1013 => "DELAYLOADEVENT_CHANGED", 1014 => "STREAMRENDERINGERROR",
        1015 => "SUPPORTEDRATES_CHANGED", 1016 => "AUDIOENDPOINTCHANGE",
        _ => "?",
    }
}

/// Everything a track needs before its pipeline starts.
pub struct Prepared {
    pub catalog_id: String,
    pub playlist: MediaPlaylist,
    pub license: License,
    /// Takes a fresh licence for the same key, as the track renews its licence before it runs out
    /// (see crate::drm). None for the seed, which has no licence.
    pub renew: Option<Renew>,
    pub init: Vec<u8>,
    /// The segment playback starts in, and its bytes.
    pub start_segment: usize,
    pub first: Vec<u8>,
    pub prepared_at: Instant,
    /// Lookup, license, first bytes: milliseconds from the start of `prepare`.
    pub lookup_ms: u64,
    pub license_ms: u64,
    pub bytes_ms: u64,
    /// A live radio station: how its stream goes on (see crate::radio). None for songs and
    /// episodes.
    pub live: Option<Live>,
    /// Sample times are moved so the stream starts at 0:00 (radio streams count from when they
    /// began).
    pub rebase: bool,
}

// SAFETY: the only non-Send field is the license's PlayReady session, a free-threaded Media
// Foundation object; every engine thread joins the multithreaded apartment (`ensure_com`).
unsafe impl Send for Prepared {}

/// Where a stream's audio begins, in seconds: the start of the segment its first bytes are of. A
/// song prepared from its start begins at 0:00; one prepared at a place (for a new player that
/// takes over mid-song) begins there. A live station always begins at 0:00: its stream is joined a
/// few segments behind the live edge, and counts from there, so the segment it starts in says
/// nothing about where in a song it is. The one rule for [`Prepared::begins_at`] and
/// [`Track::begins_at`], and for where a radio stream's first sample goes.
pub(crate) fn audio_begins_at(live: bool, playlist: &MediaPlaylist, start_segment: usize) -> f64 {
    if live {
        0.0
    } else {
        playlist.start_of(start_segment)
    }
}

impl Prepared {
    /// Where the song's audio begins, in seconds (see [`audio_begins_at`]).
    pub fn begins_at(&self) -> f64 {
        audio_begins_at(self.live.is_some(), &self.playlist, self.start_segment)
    }
}

/// Stream lookup, license and the first audio bytes for one track, starting at `position` s.
pub fn prepare(client: &Client, drm: &Arc<Drm>, catalog_id: &str, position: f64) -> Result<Prepared> {
    let t0 = Instant::now();
    // A 401 is tried once more with a fresh developer token (see crate::fatal).
    let assets = with_fresh_dev_token(Call::WebPlayback, || client.web_playback(catalog_id), || fresh_dev_token(client))?;
    let asset = ["ctrp256", "ctrp64"]
        .iter()
        .find_map(|f| assets.iter().find(|a| a.flavor.ends_with(f)))
        .ok_or_else(|| {
            anyhow!("no AES-CTR stream for {catalog_id} (flavors: {:?})", assets.iter().map(|a| &a.flavor).collect::<Vec<_>>())
        })?;
    let playlist = hls::parse(&client.get_text(&asset.url)?, &asset.url)?;
    let lookup_ms = t0.elapsed().as_millis() as u64;

    // First bytes on another thread while the license is acquired here.
    let start_segment = playlist.segment_at(position);
    let fetcher = client.clone();
    let (file, init, seg) = (playlist.file.clone(), playlist.init.clone(), playlist.segments[start_segment].clone());
    let bytes = std::thread::spawn(move || -> Result<(Vec<u8>, Vec<u8>, u64)> {
        let (init_bytes, first) = if init.offset + init.len == seg.offset {
            // Init and start segment are adjacent: one request.
            let mut all = fetcher.get_range(&file, init.offset, seg.offset + seg.len - 1)?;
            let first = all.split_off(init.len as usize);
            (all, first)
        } else {
            let f2 = fetcher.clone();
            let file2 = file.clone();
            let init_req = std::thread::spawn(move || f2.get_range(&file2, init.offset, init.offset + init.len - 1));
            let first = fetcher.get_range(&file, seg.offset, seg.offset + seg.len - 1)?;
            (init_req.join().map_err(|_| anyhow!("init fetch panicked"))??, first)
        };
        Ok((init_bytes, first, t0.elapsed().as_millis() as u64))
    });
    // The licence, and the way to take it again for the same key as the track renews it.
    let renew: Renew = {
        let (client, drm, id, key_id, key_uri) = (client.clone(), drm.clone(), catalog_id.to_string(), playlist.key_id, playlist.key_uri.clone());
        Arc::new(move || drm.license(&client, &id, &key_id, &key_uri))
    };
    let license = renew()?;
    let license_ms = t0.elapsed().as_millis() as u64;
    let (init, first, bytes_ms) = bytes.join().map_err(|_| anyhow!("first-bytes thread panicked"))??;
    Ok(Prepared {
        catalog_id: catalog_id.to_string(),
        playlist,
        license,
        renew: Some(renew),
        init,
        start_segment,
        first,
        prepared_at: Instant::now(),
        lookup_ms,
        license_ms,
        bytes_ms,
        live: None,
        rebase: false,
    })
}

/// A sample moved `base` (100 ns units) earlier.
fn shifted(mut s: Sample, base: i64) -> Sample {
    if base != 0 {
        s.time -= base;
        s.decode -= base;
    }
    s
}

/// Where each of segments `i..=last` lies in one range request for them (offset from the first
/// one's start, length): a song's segments are byte ranges of one file.
fn range_spans(pl: &MediaPlaylist, i: usize, last: usize) -> Vec<(usize, usize)> {
    (i..=last).map(|j| ((pl.segments[j].offset - pl.segments[i].offset) as usize, pl.segments[j].len as usize)).collect()
}

/// Segments `i..=last` in one piece, and where each lies in it: one range request for a song's
/// file, a request per file for a radio episode's.
fn fetch_run(client: &Client, pl: &MediaPlaylist, i: usize, last: usize) -> Result<(Vec<u8>, Vec<(usize, usize)>)> {
    if pl.urls.is_empty() {
        let bytes = client.get_range(&pl.file, pl.segments[i].offset, pl.end_of(last) - 1)?;
        return Ok((bytes, range_spans(pl, i, last)));
    }
    let (mut bytes, mut spans) = (Vec::new(), Vec::new());
    for j in i..=last {
        let s = &pl.segments[j];
        let part = radio::Part { url: pl.urls[j].clone(), range: (s.len > 0).then_some((s.offset, s.len)) };
        let b = radio::fetch_part(client, &part)?;
        spans.push((bytes.len(), b.len()));
        bytes.extend_from_slice(&b);
    }
    Ok((bytes, spans))
}

/// What a running track reports.
#[derive(Debug, PartialEq)]
pub enum TrackEvent {
    /// Audio started; `first` on the first time only.
    Playing { first: bool },
    Paused,
    Ended,
    Waiting,
    Error(String),
}

/// Whether a track error is Windows reporting that the protected pipeline reached decryption
/// without a license (0x8004B896). For the seed warm-up, which has no license by design, that is
/// the expected end: Windows' protected path is set up by then, which is all the warm-up is for.
pub fn is_no_license(message: &str) -> bool {
    message.contains("0x8004B896")
}

/// Whether a track error is Windows reporting that the licence the pipeline decrypts with ran out
/// (0x8004C009: it decrypts on past the licence's end, issue #106). Windows says nothing as a licence
/// runs out, so this is how one that was not renewed in time shows (the PC slept past its end, or
/// the network was gone for its last minute and a half): the song plays again from a fresh
/// licence.
pub fn is_licence_expired(message: &str) -> bool {
    message.contains("0x8004C009")
}

/// Whether a pipeline error is Windows having no output to play on: none at all
/// (MF_E_NO_AUDIO_PLAYBACK_DEVICE, 0xC00D36FA: "Activate failed to create mediasink"), or the one it
/// was built on gone (AUDCLNT_E_DEVICE_INVALIDATED, 0x88890004). Building again cannot help until
/// an output arrives.
pub fn is_no_output(message: &str) -> bool {
    message.contains("0xC00D36FA") || message.contains("0x88890004")
}

/// What a listener should read for the Windows audio errors that have a plain cause; None for
/// everything else (the message stays as it is).
pub fn plain_error(message: &str) -> Option<&'static str> {
    // MF_E_NO_AUDIO_PLAYBACK_DEVICE, MF_E_AUDIO_PLAYBACK_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED.
    if message.contains("0xC00D36FA") {
        Some("No speakers or headphones are connected. Plug some in (or wake a monitor with speakers) and play the song again.")
    } else if message.contains("0xC00D36FB") {
        Some("Another app has the speakers to itself. Close it (or turn off its exclusive mode) and play the song again.")
    } else if message.contains("0x88890004") {
        Some("The speakers or headphones were disconnected. Connect them and play the song again.")
    } else {
        None
    }
}

/// The audio endpoints tracks started from now on play on (see [`OUTPUT`]).
struct Endpoints {
    /// A song's, or a radio episode's.
    songs: Option<String>,
    /// A live station's.
    stations: Option<String>,
}

/// The audio endpoints tracks started from now on play on: Windows ids, or None for Windows' default
/// stream, which Windows moves by itself as the default changes. Set by [`set_output`], for the
/// engine's life: crate::machine names the output chosen in Settings while Windows has it active,
/// else the default output by its id for songs, and the default stream for live stations (see its
/// `Outputs`). Unset (a `play` run) both are the default stream.
static OUTPUT: Mutex<Endpoints> = Mutex::new(Endpoints { songs: None, stations: None });

/// Songs started from now on play on `songs`, and live stations on `stations` (see [`OUTPUT`]).
/// Returns the endpoint songs played on until now.
pub fn set_output(songs: Option<String>, stations: Option<String>) -> Option<String> {
    let mut endpoints = OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    endpoints.stations = stations;
    std::mem::replace(&mut endpoints.songs, songs)
}

/// The endpoint a track started now plays on: a live station's, or a song's.
fn output(live: bool) -> Option<String> {
    let endpoints = OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    if live { endpoints.stations.clone() } else { endpoints.songs.clone() }
}

/// Called (from a Media Foundation thread) whenever a track has engine events to poll.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// The serial the next track built gets (see [`Track::serial`]).
static NEXT_SERIAL: AtomicU64 = AtomicU64::new(1);

/// A track playing (or paused) through the protected pipeline.
pub struct Track {
    pub catalog_id: String,
    pub duration: f64,
    engine: IMFMediaEngineEx,
    events: mpsc::Receiver<(u32, usize, u32)>,
    /// The licences of its key: the one it was prepared with and every renewal's that has not run
    /// out yet (see [`Track::keep_licence`]). They drop after the engine is shut down.
    licences: Vec<License>,
    /// Takes a fresh licence for its key (None for the seed, which has none).
    renew: Option<Renew>,
    serial: u64,
    pub(crate) _feed: protected_source::Feed,
    _streamer: JoinHandle<Result<()>>,
    download: Arc<Download>,
    playlist: MediaPlaylist,
    track_id: u32,
    started_audio: bool,
    playing: bool,
    /// The media engine said it waits for data, and has not played since.
    waiting: bool,
    /// A live radio station: no seeking, no end, no duration.
    live: bool,
    /// How far sample times were moved (see [`shifted`]).
    base: i64,
    /// Where its audio begins, in seconds (see [`Track::begins_at`]).
    begins_at: f64,
    /// The output it was built for: the Windows id of the output tracks were built on then
    /// ([`set_output`]), or None for Windows' default stream (see [`Track::output`]).
    output: Option<String>,
}

/// A protected media engine on `device` (a Windows id; None for the default output), its events to
/// `etx`. The loop names an output only while Windows has it active (crate::machine's `Outputs`):
/// the media engine takes an id that is not, and fails only later, as it makes its audio sink. A
/// call that fails outright with an output named is tried once more on the default output.
fn engine_on_output(drm: &Drm, etx: mpsc::Sender<(u32, usize, u32)>, extension: &IMFMediaEngineExtension, device: Option<&str>) -> Result<IMFMediaEngineEx> {
    match playready::protected_engine(&drm.cdm, etx.clone(), Some(extension), None, device) {
        Ok(engine) => Ok(engine),
        Err(e) if device.is_some() => {
            trace!("the media engine would not take the chosen output ({e}); the default output plays");
            playready::protected_engine(&drm.cdm, etx, Some(extension), None, None).context("protected media engine")
        }
        Err(e) => Err(e).context("protected media engine"),
    }
}

/// The media engine's events through a forwarder thread that also wakes the caller (`wake`):
/// where the engine sends them, and where the track reads them.
fn forward_events(wake: Option<Waker>) -> Result<(mpsc::Sender<(u32, usize, u32)>, mpsc::Receiver<(u32, usize, u32)>)> {
    let (etx, engine_events) = mpsc::channel::<(u32, usize, u32)>();
    let (ftx, events) = mpsc::channel();
    std::thread::Builder::new().name("engine-events".into()).spawn(move || {
        for e in engine_events {
            if ftx.send(e).is_err() {
                return;
            }
            if let Some(w) = &wake {
                w();
            }
        }
    })?;
    Ok((etx, events))
}

/// Sets a media engine made for a track going: its volume, its source, its place (`position`
/// seconds, when past 0:00), and playing with `autoplay`, else preloading paused.
fn start_engine(engine: &IMFMediaEngineEx, volume: f64, position: f64, autoplay: bool) -> Result<()> {
    // SAFETY: plain calls on the engine the caller just created.
    unsafe {
        engine.SetVolume(volume.clamp(0.0, 1.0))?;
        engine.SetSource(&BSTR::from(protected_source::URL))?;
        if position > 0.0 {
            engine.SetCurrentTime(position)?;
        }
        if autoplay {
            engine.Play()?;
        } else {
            engine.SetPreload(MF_MEDIA_ENGINE_PRELOAD_AUTOMATIC)?;
        }
    }
    Ok(())
}

/// A song's streamer (not a live station's, see [`live_streamer`]): fetches its segments from
/// segment `from` on, in order, [`SEGMENTS_PER_FETCH`] at a time, keeps their bytes in the store for
/// far seeks, and feeds their samples while the feed is at that segment, until the song is all
/// there or the track is torn down. `reader` has read the init segment and what was fed before.
/// Without a client (the seed) there is nothing more to fetch.
#[allow(clippy::too_many_arguments)]
fn song_streamer(
    client: Option<Client>,
    feed: protected_source::Feed,
    pl: MediaPlaylist,
    dl: Arc<Download>,
    mut reader: SampleReader,
    track_id: u32,
    base: i64,
    from: usize,
    stream_wake: Option<Waker>,
) -> JoinHandle<Result<()>> {
    let mut i = from;
    // A radio episode (a file per segment): only so far ahead of playback.
    let bounded = !pl.urls.is_empty();
    std::thread::spawn(move || -> Result<()> {
        // No client (a warm-up seed): nothing more to fetch.
        let Some(client) = client.filter(|_| i < pl.segments.len()) else {
            feed.end(0);
            return Ok(());
        };
        while i < pl.segments.len() {
            if !dl.is_open() {
                return Ok(()); // the track is gone: nobody needs the rest
            }
            if bounded {
                if let Some(rest) = read_ahead_rest(feed.queued_duration(0) as f64 / 10_000_000.0) {
                    trace!("episode read-ahead full: resting {:.0} s", rest.as_secs_f64());
                    if !dl.rest(rest) {
                        return Ok(());
                    }
                    continue;
                }
            }
            let last = (i + SEGMENTS_PER_FETCH).min(pl.segments.len()) - 1;
            trace!("fetch segments {i}..={last} begins");
            // Tries until it works or the track is torn down; a stall is only noted here
            // (see TRIES_BEFORE_STALL), and the track reports it at the gap.
            let fetched = fetch_until(
                retry_pause,
                TRIES_BEFORE_STALL,
                |d| dl.pause(d),
                |e| {
                    let first = {
                        let mut st = dl.lock();
                        let first = st.stalled.is_none();
                        st.stalled = Some(format!("downloading the song failed: {e:#}"));
                        first
                    };
                    if first {
                        eprintln!("downloading segments {i}..={last} keeps failing (trying on): {e:#}");
                        if let Some(w) = &stream_wake {
                            w();
                        }
                    }
                },
                || fetch_run(&client, &pl, i, last),
            );
            let Ok((bytes, spans)) = fetched else {
                return Ok(()); // torn down while trying: nobody needs the rest
            };
            let outs = reader.push(&bytes); // the streamer's reader keeps its sequential state
            let mut st = dl.lock();
            st.stalled = None;
            for (k, (from, len)) in spans.into_iter().enumerate() {
                let to = (from + len).min(bytes.len());
                st.segs[i + k] = Some(Arc::new(bytes[from.min(to)..to].to_vec()));
            }
            let mut n = 0;
            if st.next_push == i {
                for o in outs {
                    if let Output::Sample(id, s) = o {
                        if id == track_id {
                            feed.push(0, shifted(s, base));
                            n += 1;
                        }
                    }
                }
                st.next_push = last + 1;
                if st.next_push == pl.segments.len() {
                    feed.end(0);
                }
            }
            drop(st);
            trace!("fetch segments {i}..={last} done: {} KB, {n} samples pushed", bytes.len() / 1024);
            i = last + 1;
        }
        Ok(())
    })
}

/// Where a track built again from what another downloaded ([`Track::rebuild`]) feeds from, for a
/// place in segment `k` of `segs` (each Some once downloaded): the segments from `k` that are
/// downloaded, without a gap, go into its source at once (`k..until`), and its streamer fetches
/// from `until` on. The download goes forward in order from where its track was built, so nothing
/// after `until` is downloaded either. When segment `k` itself is not downloaded the span is empty
/// and the streamer starts at `k`; a `k` past the song is the song's end, so the span is always a
/// range of `segs`.
fn rebuild_span(segs: &[Option<Arc<Vec<u8>>>], k: usize) -> std::ops::Range<usize> {
    let k = k.min(segs.len());
    let until = (k..segs.len()).find(|j| segs[*j].is_none()).unwrap_or(segs.len());
    k..until
}

impl Track {
    /// Builds the pipeline from a prepared track at `position` seconds. With `autoplay` it starts
    /// playing; without, it preloads paused (the next track, ready to start on [`Track::resume`]).
    /// `wake` is called whenever engine events arrive, for an event-driven caller.
    pub fn start(
        client: Option<&Client>,
        drm: &Drm,
        p: Prepared,
        volume: f64,
        position: f64,
        autoplay: bool,
        wake: Option<Waker>,
    ) -> Result<Track> {
        let mut reader = SampleReader::new();
        let mut outs = reader.push(&p.init);
        outs.extend(reader.push(&p.first));
        let track = reader
            .tracks()
            .iter()
            .find(|t| !t.video)
            .cloned()
            .ok_or_else(|| anyhow!("no audio track in the init segment"))?;
        let media_type = protected_source::media_type(&track)
            .ok_or_else(|| anyhow!("unsupported codec {:?}", track.codec))??;
        // A radio stream's first sample goes where its segment starts (live: at 0:00).
        let live = p.live.is_some();
        let position = if live { 0.0 } else { position };
        let base = if p.rebase {
            let first_time = outs.iter().find_map(|o| match o {
                Output::Sample(id, s) if *id == track.id => Some(s.time),
                _ => None,
            });
            let origin = audio_begins_at(live, &p.playlist, p.start_segment);
            first_time.map_or(0, |t| t - (origin * 10_000_000.0) as i64)
        } else {
            0
        };
        let mut first_until = None;
        let trust = Arc::new(protected_source::Trust::new(drm.cdm.clone()));
        let default_key_id = (p.playlist.key_id != [0; 16]).then_some(p.playlist.key_id);
        let spec = protected_source::StreamSpec { media_type, protected: track.encryption.is_some(), default_key_id };
        let (source, feed) = protected_source::create(vec![spec], trust).context("protected source")?;
        let mut first_n = 0;
        for o in outs {
            if let Output::Sample(id, s) = o {
                if id == track.id {
                    let s = shifted(s, base);
                    first_until = Some(s.time + s.duration);
                    feed.push(0, s);
                    first_n += 1;
                }
            }
        }
        trace!(
            "source created: {first_n} samples from the first segment ({} KB init, {} KB segment); codec {:?}, {} Hz, {} ch",
            p.init.len() / 1024, p.first.len() / 1024, track.codec, track.sample_rate, track.channels
        );

        // Engine events go through a forwarder that also wakes the caller. The streamer wakes the
        // caller too, when it gives up on the rest of the song.
        let stream_wake = wake.clone();
        let (etx, events) = forward_events(wake)?;
        let extension = protected_source::extension(source);
        let device = output(live);
        let engine = engine_on_output(drm, etx, &extension, device.as_deref())?;
        start_engine(&engine, volume, position, autoplay)?;
        trace!("{} engine created ({}); queue: {}", p.catalog_id, if autoplay { "playing" } else { "preloading paused" }, feed.describe());

        // The rest of the file, from the segment after the first one we have. Bytes are kept per
        // segment for far seeks; samples go into the source while the feed is at this segment.
        let mut segs = vec![None; p.playlist.segments.len()];
        segs[p.start_segment] = Some(Arc::new(p.first.clone()));
        let download = Arc::new(Download {
            store: Mutex::new(Store {
                init: p.init.clone(),
                segs,
                next_push: p.start_segment + 1,
                stalled: None,
                closed: false,
                live_until: first_until.filter(|_| live).map(|t| t as f64 / 10_000_000.0),
                licenses: Vec::new(),
                fatal: None,
                nudges: 0,
            }),
            closed: Condvar::new(),
        });
        let streamer = if let Some(live) = p.live {
            let (client, feed, dl, wake) = (client.cloned(), feed.clone(), download.clone(), stream_wake.clone());
            let track_id = track.id;
            std::thread::spawn(move || -> Result<()> {
                match client {
                    Some(client) => live_streamer(&client, &feed, reader, track_id, base, first_until, &dl, live, wake),
                    None => {
                        feed.end(0);
                        Ok(())
                    }
                }
            })
        } else {
            song_streamer(client.cloned(), feed.clone(), p.playlist.clone(), download.clone(), reader, track.id, base, p.start_segment + 1, stream_wake)
        };

        Ok(Track {
            catalog_id: p.catalog_id,
            duration: if live { 0.0 } else { p.playlist.duration() },
            engine,
            events,
            licences: vec![p.license],
            renew: p.renew,
            serial: NEXT_SERIAL.fetch_add(1, Ordering::Relaxed),
            _feed: feed,
            _streamer: streamer,
            download,
            playlist: p.playlist.clone(),
            track_id: track.id,
            started_audio: false,
            playing: autoplay,
            waiting: false,
            live,
            base,
            begins_at: audio_begins_at(live, &p.playlist, p.start_segment),
            output: device,
        })
    }

    /// This track's song built again in a new pipeline on the output tracks are built on now
    /// ([`set_output`]), at `position` seconds, playing with `autoplay` and preloading paused
    /// without: what moves a song to another output (issue #6). Nothing is asked of Apple, no stream
    /// lookup, licence request or first bytes. The new pipeline is fed what this one downloaded,
    /// from the segment of the place on (the samples that end before the place are left out, as a
    /// far seek's refill does), and its streamer fetches the rest from where this download got to.
    /// It keeps every segment this one has for far seeks, where its audio begins, and its sample
    /// times. It takes this track's licences, renewer and serial: a key is the module's, not one
    /// pipeline's, so a licence taken before a pipeline was built serves it (as a preparation's
    /// serves the pipeline built from it), and the licence goes on being renewed by the one rule
    /// (crate::machine). Not for a live station, whose stream goes on from the live edge (it is
    /// joined again), nor the seed. On Err this track is as it was: it keeps its licences.
    pub fn rebuild(&mut self, client: Option<&Client>, drm: &Drm, volume: f64, position: f64, autoplay: bool, wake: Option<Waker>) -> Result<Track> {
        if self.live || self.renew.is_none() {
            anyhow::bail!("{} cannot be built again from what it holds", self.catalog_id);
        }
        let started = Instant::now();
        let position = position.clamp(0.0, self.duration.max(0.0));
        let (init, segs) = {
            let st = self.download.lock();
            (st.init.clone(), st.segs.clone())
        };
        let mut reader = SampleReader::new();
        let _ = reader.push(&init);
        let track = reader
            .tracks()
            .iter()
            .find(|t| !t.video)
            .cloned()
            .ok_or_else(|| anyhow!("no audio track in the init segment"))?;
        let media_type = protected_source::media_type(&track)
            .ok_or_else(|| anyhow!("unsupported codec {:?}", track.codec))??;
        let trust = Arc::new(protected_source::Trust::new(drm.cdm.clone()));
        let default_key_id = (self.playlist.key_id != [0; 16]).then_some(self.playlist.key_id);
        let spec = protected_source::StreamSpec { media_type, protected: track.encryption.is_some(), default_key_id };
        let (source, feed) = protected_source::create(vec![spec], trust).context("protected source")?;
        // What is downloaded from the place on, without a gap, goes in now.
        let span = rebuild_span(&segs, self.playlist.segment_at(position));
        let cutoff = (position * 10_000_000.0) as i64;
        let mut fed = 0;
        for bytes in segs[span.clone()].iter().flatten() {
            for o in reader.push(bytes) {
                if let Output::Sample(id, s) = o {
                    let s = shifted(s, self.base);
                    if id == self.track_id && s.time + s.duration > cutoff {
                        feed.push(0, s);
                        fed += 1;
                    }
                }
            }
        }
        if span.end == self.playlist.segments.len() {
            feed.end(0);
        }
        let stream_wake = wake.clone();
        let (etx, events) = forward_events(wake)?;
        let extension = protected_source::extension(source);
        let device = output(false);
        let engine = engine_on_output(drm, etx, &extension, device.as_deref())?;
        start_engine(&engine, volume, position, autoplay)?;
        let download = Arc::new(Download {
            store: Mutex::new(Store {
                init,
                segs,
                next_push: span.end,
                stalled: None,
                closed: false,
                live_until: None,
                licenses: Vec::new(),
                fatal: None,
                nudges: 0,
            }),
            closed: Condvar::new(),
        });
        let streamer = song_streamer(client.cloned(), feed.clone(), self.playlist.clone(), download.clone(), reader, self.track_id, self.base, span.end, stream_wake);
        eprintln!(
            "{} built again at {position:.1} s ({}) on {}: {fed} samples from {} segments it had, in {} ms",
            self.catalog_id,
            if autoplay { "playing" } else { "paused" },
            if device.is_some() { "the output named by its id" } else { "Windows' default stream" },
            span.len(),
            started.elapsed().as_millis()
        );
        Ok(Track {
            catalog_id: self.catalog_id.clone(),
            duration: self.duration,
            engine,
            events,
            // Taken only now, when nothing more can fail: on Err this track keeps them.
            licences: std::mem::take(&mut self.licences),
            renew: self.renew.clone(),
            serial: self.serial,
            _feed: feed,
            _streamer: streamer,
            download,
            playlist: self.playlist.clone(),
            track_id: self.track_id,
            // The song's first audio was heard already from this track, unless it never played.
            started_audio: self.started_audio,
            playing: autoplay,
            waiting: false,
            live: false,
            base: self.base,
            begins_at: self.begins_at,
            output: device,
        })
    }

    /// The output it plays on, as the engine's loop reads it: the one it was built for (its Windows
    /// id; None for Windows' default stream), and None once that one went while it played
    /// ([`Track::output_went`]). One whose media engine would not take the output named, and plays
    /// on the default for it, still counts as built for that output, so it is not built again for
    /// it on every word of Windows.
    pub fn output(&self) -> Option<&str> {
        self.output.as_deref()
    }

    /// The output it played on went, and Windows moves it to the default output by itself (a live
    /// station: crate::machine builds a song again itself).
    pub fn output_went(&mut self) {
        self.output = None;
    }

    /// Takes the licences `other` holds: a pipeline of the same song built again from it, so that the
    /// one that plays holds them until a hand-off to the other (crate::machine's `Handoff`), and the
    /// other from then on. A key is the module's, so either decrypts with them.
    pub fn take_licences_from(&mut self, other: &mut Track) {
        self.licences.append(&mut other.licences);
    }

    /// Whether [`Track::rebuild`] can build it again from what it holds: not a live station, nor
    /// the seed.
    pub fn movable(&self) -> bool {
        !self.live && self.renew.is_some()
    }

    /// Engine events since the last call, without blocking.
    pub fn poll(&mut self) -> Vec<TrackEvent> {
        let mut out = Vec::new();
        while let Ok((e, p1, p2)) = self.events.try_recv() {
            trace!("{} event {} ({e}) {p1:#x} {p2:#x}; queue: {}", self.catalog_id, event_name(e as i32), self._feed.describe());
            let e = MF_MEDIA_ENGINE_EVENT(e as i32);
            if e == MF_MEDIA_ENGINE_EVENT_PLAYING {
                self.playing = true;
                self.waiting = false;
                out.push(TrackEvent::Playing { first: !std::mem::replace(&mut self.started_audio, true) });
            } else if e == MF_MEDIA_ENGINE_EVENT_PAUSE {
                self.playing = false;
                out.push(TrackEvent::Paused);
            } else if e == MF_MEDIA_ENGINE_EVENT_ENDED {
                self.playing = false;
                out.push(TrackEvent::Ended);
            } else if e == MF_MEDIA_ENGINE_EVENT_WAITING {
                self.waiting = true;
                // An episode's streamer resting on a full read-ahead fetches on at once.
                self.download.nudge();
                out.push(TrackEvent::Waiting);
            } else if e == MF_MEDIA_ENGINE_EVENT_ERROR {
                self.playing = false;
                // SAFETY: reading the engine's error object.
                let detail = unsafe { self.engine.GetError() }
                    .ok()
                    .map(|m| unsafe { format!("code {} ({:?})", m.GetErrorCode(), m.GetExtendedErrorCode()) })
                    .unwrap_or_else(|| "unknown".into());
                out.push(TrackEvent::Error(format!("media engine error {detail}")));
            }
        }
        // The rest of the song keeps failing to download: once playback reaches the audio still
        // missing it would wait there for good, so the song stops with the error then (and only
        // then: what is downloaded plays to its end first, in case the download recovers).
        let stalled = {
            let st = self.download.lock();
            st.stalled.clone().map(|m| (m, st.next_push, st.live_until))
        };
        if let Some((m, next_push, live_until)) = stalled {
            let audio_until = if self.live { live_until.unwrap_or(0.0) } else { self.playlist.start_of(next_push) };
            if at_gap(self.position(), audio_until, self.waiting) {
                self.download.lock().stalled = None;
                self.playing = false;
                out.push(TrackEvent::Error(m));
            }
        }
        out
    }

    pub fn position(&self) -> f64 {
        // SAFETY: reading the playback clock.
        unsafe { self.engine.GetCurrentTime() }
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn pause(&mut self) -> Result<()> {
        // SAFETY: plain call on our engine.
        unsafe { self.engine.Pause() }?;
        self.playing = false;
        Ok(())
    }

    pub fn resume(&mut self) -> Result<()> {
        // SAFETY: plain call on our engine.
        unsafe { self.engine.Play() }?;
        self.playing = true;
        Ok(())
    }

    pub fn set_volume(&self, volume: f64) -> Result<()> {
        // SAFETY: plain call on our engine.
        Ok(unsafe { self.engine.SetVolume(volume.clamp(0.0, 1.0)) }?)
    }

    /// A number no other track of this process has: what a renewal's answer names it by.
    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// When the newest licence it holds runs out; None when it holds none (the seed), and for a live
    /// station, whose streamer renews the licences of its keys itself ([`live_streamer`]).
    pub fn licence_expires(&self) -> Option<Instant> {
        if self.live {
            return None;
        }
        self.licences.iter().filter_map(|l| l.expires).max()
    }

    /// A sign-in Apple refused as a live station's streamer licensed a key, and the error, once.
    pub fn fatal(&self) -> Option<(Fatal, anyhow::Error)> {
        let e = self.download.lock().fatal.take()?;
        Some((fatal_of(&e)?.clone(), e))
    }

    /// What takes a fresh licence for its key; None for the seed.
    pub fn renewer(&self) -> Option<Renew> {
        self.renew.clone()
    }

    /// Keeps a fresh licence for its key (a renewal's) for as long as it lives. The licences it holds
    /// that have run out go ([`keep_fresh`]), closed on a thread of their own (a call into Windows).
    pub fn keep_licence(&mut self, licence: License) {
        let spent = keep_fresh(&mut self.licences, [licence], |l| l.expires, Instant::now());
        if !spent.is_empty() {
            let _ = std::thread::Builder::new().name("licence-close".into()).spawn(move || {
                prestissimo_media::win::ensure_com();
                drop(spent);
            });
        }
    }

    /// Where its audio begins, in seconds: the start of the segment it was built from
    /// ([`Prepared::begins_at`]). 0 for a song built from its start. A song built at a place (for a
    /// new player that takes over mid-song) has nothing before it: its download goes forward from
    /// there, so it can never play from the start.
    pub fn begins_at(&self) -> f64 {
        self.begins_at
    }

    /// Whether a [`Track::seek`] to `position` seconds starts at once, or after the download's next
    /// request (see [`Store::reaches`]), instead of waiting for the download to come a long way. Never
    /// for a live station.
    pub fn reaches(&self, position: f64) -> bool {
        if self.live {
            return false;
        }
        let k = self.playlist.segment_at(position.clamp(0.0, self.duration.max(0.0)));
        self.download.lock().reaches(k)
    }

    /// Seeks to `position` seconds. A far seek (over [`SEEK_REFILL_OVER`]) whose target segment
    /// is downloaded re-fills the source from that segment, so the decoder starts right at the
    /// target instead of decoding and discarding everything in between.
    pub fn seek(&self, position: f64) -> Result<()> {
        if self.live {
            return Ok(()); // a live broadcast plays on where it is
        }
        let target = position.clamp(0.0, self.duration.max(0.0));
        if (target - self.position()).abs() > SEEK_REFILL_OVER {
            self.refill_from(target);
        }
        // SAFETY: plain call on our engine.
        unsafe { self.engine.SetCurrentTime(target) }?;
        // The source's queue changed: an episode's resting streamer looks again.
        self.download.nudge();
        Ok(())
    }

    /// Replaces the source's queue with the samples from `target` on (from stored segment bytes,
    /// re-parsed after the init segment). Does nothing when the target segment is not downloaded
    /// yet: the seek then works the slow way.
    fn refill_from(&self, target: f64) {
        let started = Instant::now();
        let k = self.playlist.segment_at(target);
        let mut st = self.download.lock();
        if st.segs.get(k).is_none_or(|s| s.is_none()) {
            return;
        }
        let cutoff = (target * 10_000_000.0) as i64;
        let mut reader = SampleReader::new();
        let _ = reader.push(&st.init);
        self._feed.flush();
        let (mut j, mut n) = (k, 0usize);
        while let Some(Some(bytes)) = st.segs.get(j) {
            for o in reader.push(bytes) {
                if let Output::Sample(id, s) = o {
                    // Audio samples are all independently decodable: drop the ones that end
                    // before the target.
                    let s = shifted(s, self.base);
                    if id == self.track_id && s.time + s.duration > cutoff {
                        self._feed.push(0, s);
                        n += 1;
                    }
                }
            }
            j += 1;
        }
        st.next_push = j;
        if j == st.segs.len() {
            self._feed.end(0);
        }
        trace!(
            "{} far seek to {target:.1} s: refilled from segment {k} ({n} samples, {} segments) in {} ms",
            self.catalog_id,
            j - k,
            started.elapsed().as_millis()
        );
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        // The streamer stops, at once even while it pauses between tries.
        self.download.close();
        // SAFETY: tearing down our own engine; its licences drop after it.
        unsafe {
            let _ = self.engine.Pause();
            let _ = self.engine.Shutdown();
        }
    }
}

/// A live radio track's streamer: reads its stream's playlist again as it goes (see crate::radio)
/// and feeds the samples of every segment after the last one played, licensing a key the stream
/// moves on to and reading an init segment it moves on to first, until the track is torn down or
/// the broadcast ends. A download that keeps failing is noted as a stall, as for songs: what is
/// buffered plays out first, and the track stops at the gap only if it does not come back.
///
/// Its sample times are moved by `base` to start at 0:00. After a discontinuity (a segment marked
/// `EXT-X-DISCONTINUITY`, a new init segment, or sample times that jump) the stream's own times
/// start afresh, so `base` is worked out again there ([`radio::rebase`]): the feed's timeline goes
/// on from the end of the last sample fed (`fed_until`, the first segment's end at the start).
#[allow(clippy::too_many_arguments)]
fn live_streamer(
    client: &Client,
    feed: &protected_source::Feed,
    mut reader: SampleReader,
    track_id: u32,
    mut base: i64,
    mut fed_until: Option<i64>,
    dl: &Download,
    mut live: Live,
    wake: Option<Waker>,
) -> Result<()> {
    prestissimo_media::win::ensure_com();
    // A key licensed with a sign-in Apple refuses: the streamer stops, and the engine's loop ends the
    // engine with the cause (Track::fatal), as from a song's renewal.
    let refused = |e: anyhow::Error| {
        eprintln!("licensing a key of the live stream failed for good: {e:#}");
        dl.lock().fatal = Some(e);
        if let Some(w) = &wake {
            w();
        }
    };
    let stall = |e: &anyhow::Error| {
        let first = {
            let mut st = dl.lock();
            let first = st.stalled.is_none();
            st.stalled = Some(format!("the live stream stopped coming: {e:#}"));
            first
        };
        if first {
            eprintln!("the live stream keeps failing (trying on): {e:#}");
            if let Some(w) = &wake {
                w();
            }
        }
    };
    loop {
        if !dl.is_open() {
            return Ok(());
        }
        let Ok(text) = fetch_until(retry_pause, TRIES_BEFORE_STALL, |d| dl.pause(d), &stall, || client.get_text(&live.media_url)) else {
            return Ok(()); // torn down
        };
        let pl = match radio::parse_stream(&text, &live.media_url) {
            Ok(pl) => pl,
            Err(e) => {
                stall(&e);
                if !dl.pause(radio::live_refresh(0.0, false)) {
                    return Ok(());
                }
                continue;
            }
        };
        let (first, behind) = radio::live_new(&pl, live.next_seq);
        if behind {
            eprintln!("the live stream moved on past segment {}: going on from {}", live.next_seq, pl.media_sequence);
        }
        // The licences of the keys the stream names now are renewed before they run out, here: the
        // streamer reads the playlist every target duration anyway, and only it knows which keys the
        // stream uses. Those of its keys that ran out go, closed here (a call into Windows) and not
        // under the lock.
        match radio::renew_keys(&pl, &mut live.keys, RENEW_MARGIN, |key| (live.relicense)(key), |l: &License| l.expires) {
            Ok(fresh) if !fresh.is_empty() => {
                let spent = keep_fresh(&mut dl.lock().licenses, fresh, |l| l.expires, Instant::now());
                drop(spent);
            }
            Ok(_) => {}
            Err(e) => {
                refused(e);
                return Ok(());
            }
        }
        let news = first < pl.segments.len();
        for seg in &pl.segments[first..] {
            if !dl.is_open() {
                return Ok(());
            }
            // A key it has no licence for (a new one, or one whose licence ran out) is licensed
            // before its first segment is fed.
            if let Some(key) = seg.key.map(|k| &pl.keys[k]).filter(|key| radio::needs_licence(key, &live.keys, Instant::now())) {
                match (live.relicense)(key) {
                    Ok(lic) => {
                        live.keys.retain(|k| k.uri != key.uri);
                        live.keys.push(LiveKey { uri: key.uri.clone(), expires: lic.expires, renewal: Default::default() });
                        dl.lock().licenses.push(lic);
                    }
                    Err(e) if fatal_of(&e).is_some() => {
                        refused(e);
                        return Ok(());
                    }
                    Err(e) => {
                        // What is buffered plays out; the track stops at the gap (Track::poll).
                        dl.lock().stalled = Some(format!("licensing the stream's next key failed: {e:#}"));
                        if let Some(w) = &wake {
                            w();
                        }
                        return Ok(());
                    }
                }
            }
            let init = &pl.inits[seg.init];
            let mut new_timeline = seg.discontinuity;
            if *init != live.init {
                let Ok(bytes) = fetch_until(retry_pause, TRIES_BEFORE_STALL, |d| dl.pause(d), &stall, || radio::fetch_part(client, init)) else {
                    return Ok(());
                };
                let _ = reader.push(&bytes);
                live.init = init.clone();
                new_timeline = true;
            }
            let Ok(bytes) = fetch_until(retry_pause, TRIES_BEFORE_STALL, |d| dl.pause(d), &stall, || radio::fetch_part(client, &seg.part)) else {
                return Ok(());
            };
            let mut until = None;
            let mut first = true;
            for o in reader.push(&bytes) {
                if let Output::Sample(id, s) = o {
                    if id == track_id {
                        if std::mem::take(&mut first) {
                            let was = base;
                            base = radio::rebase(base, s.time, fed_until, new_timeline);
                            if base != was {
                                eprintln!("the live stream's times started afresh at segment {}: going on from {:.1} s", seg.seq, fed_until.unwrap_or(0) as f64 / 1e7);
                            }
                        }
                        let s = shifted(s, base);
                        until = Some(s.time + s.duration);
                        feed.push(0, s);
                    }
                }
            }
            if until.is_some() {
                fed_until = until;
            }
            live.next_seq = seg.seq + 1;
            let mut st = dl.lock();
            st.stalled = None;
            if let Some(u) = until {
                st.live_until = Some(u as f64 / 10_000_000.0);
            }
            drop(st);
            trace!("live segment {} fed ({} KB)", seg.seq, bytes.len() / 1024);
        }
        if pl.ended {
            feed.end(0);
            return Ok(());
        }
        if !dl.pause(radio::live_refresh(pl.target_duration, news)) {
            return Ok(());
        }
    }
}

/// The `play` command: prepare, start, and run until the end or `limit`. The track's licence is
/// renewed by the engine's rule ([`renew_due`]): on a thread of its own the margin before it runs
/// out, one renewal at a time, tried again after one that failed, so a song or an episode longer
/// than a licence plays through. A sign-in Apple refuses ends it with that error.
pub fn play_once(client: &Client, drm: &Arc<Drm>, catalog_id: &str, volume: f64, limit: Option<Duration>) -> Result<()> {
    let t0 = Instant::now();
    // A live station or an episode (`ra.` ids) through the radio path.
    let p = if crate::apple::radio::is_radio_id(catalog_id) {
        radio::prepare(client, drm, catalog_id, 0.0)?
    } else {
        prepare(client, drm, catalog_id, 0.0)?
    };
    eprintln!("  prepared: lookup {} ms, license {} ms, first bytes {} ms", p.lookup_ms, p.license_ms, p.bytes_ms);
    let mut track = Track::start(Some(client), drm, p, volume, 0.0, true, None)?;
    eprintln!("  pipeline built at {} ms", t0.elapsed().as_millis());
    let meter = crate::meter::Meter::open().ok();
    let (mut peak, mut last_report, started) = (0f32, Instant::now(), Instant::now());
    let mut last_desc = String::new();
    let mut renewal = Renewal::default();
    let mut renewing: Option<JoinHandle<Result<License>>> = None;
    loop {
        if tracing() {
            let d = track._feed.describe();
            if d != last_desc {
                trace!("queue: {d}  (clock {:.3} s)", track.position());
                last_desc = d;
            }
        }
        for e in track.poll() {
            match e {
                TrackEvent::Playing { first: true } => eprintln!("  first audio at {} ms", t0.elapsed().as_millis()),
                TrackEvent::Ended => return Ok(()),
                TrackEvent::Error(m) => anyhow::bail!(m),
                TrackEvent::Waiting => eprintln!("  waiting for data"),
                _ => {}
            }
        }
        let now = Instant::now();
        match renewing.take() {
            Some(under_way) if under_way.is_finished() => match under_way.join().unwrap_or_else(|_| Err(anyhow!("the renewal panicked"))) {
                Ok(licence) => {
                    renewal.answered(true, now);
                    track.keep_licence(licence);
                    let left = track.licence_expires().map_or(0.0, |e| e.saturating_duration_since(now).as_secs_f64());
                    eprintln!("  licence renewed: it runs out in {left:.0} s");
                }
                Err(e) if fatal_of(&e).is_some() => return Err(e),
                Err(e) => {
                    let failures = renewal.answered(false, now);
                    eprintln!("  renewing the licence failed ({failures} in a row): {e:#}");
                }
            },
            Some(under_way) => renewing = Some(under_way),
            None => {
                let expires = track.licence_expires();
                if expires.and_then(|e| renew_due(e, RENEW_MARGIN, Some(&renewal), track.is_playing())).is_some_and(|due| due <= now) {
                    if let Some(renew) = track.renewer() {
                        let left = expires.map_or(0.0, |e| e.saturating_duration_since(now).as_secs_f64());
                        eprintln!("  renewing the licence ({left:.0} s left)");
                        renewing = Some(std::thread::spawn(move || {
                            prestissimo_media::win::ensure_com();
                            renew()
                        }));
                    }
                }
            }
        }
        if let Some(m) = &meter {
            peak = peak.max(m.peak());
        }
        if last_report.elapsed() >= Duration::from_secs(5) {
            eprintln!("  {:6.1} / {:6.1} s   speaker peak (last 5 s) {peak:.3}", track.position(), track.duration);
            peak = 0.0;
            last_report = Instant::now();
        }
        if limit.is_some_and(|l| started.elapsed() >= l) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(if tracing() { 10 } else { 50 }));
    }
}

/// Tears a track down on a thread of its own. Shutting a protected Media Engine down sometimes
/// blocks for about half a second (measured: 24 ms or ~540 ms), which must never delay the next
/// track. The track is silenced first, so nothing overlaps audibly.
pub fn retire(track: Track) {
    let _ = track.set_volume(0.0);
    struct Retiring(Track);
    // SAFETY: the Media Engine and the PlayReady session are free-threaded Media Foundation
    // objects; the retiring thread joins the multithreaded apartment before releasing them.
    unsafe impl Send for Retiring {}
    impl Retiring {
        // A by-value method makes the closure capture the whole (Send) wrapper: destructuring
        // inside the closure would capture just the field (Rust 2021 disjoint captures).
        fn into_inner(self) -> Track {
            self.0
        }
    }
    let retiring = Retiring(track);
    let _ = std::thread::Builder::new().name("retire".into()).spawn(move || {
        prestissimo_media::win::ensure_com();
        let t = retiring.into_inner();
        let started = Instant::now();
        let id = t.catalog_id.clone();
        drop(t);
        trace!("{id} retired in {} ms (off the main thread)", started.elapsed().as_millis());
    });
}

/// Where the warm-up seed lives: the encrypted init and first segment of a recently prepared
/// track (unplayable without a license, which is never stored).
fn seed_dir() -> std::path::PathBuf {
    crate::apple::cache_dir().join("warm-seed")
}
/// A seed is refreshed after this long.
const SEED_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// Keeps a prepared track's encrypted bytes as the warm-up seed (once a week at most), on a
/// thread of its own.
pub fn save_seed(p: &Prepared) {
    if p.start_segment != 0 || p.rebase {
        return;
    }
    let dir = seed_dir();
    let fresh = std::fs::metadata(dir.join("segment.bin"))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < SEED_MAX_AGE);
    if fresh {
        return;
    }
    let (init, first) = (p.init.clone(), p.first.clone());
    let _ = std::thread::Builder::new().name("seed".into()).spawn(move || {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("init.bin"), &init);
        let _ = std::fs::write(dir.join("segment.bin"), &first);
    });
}

/// The warm-up seed as a track to start with no network and no license: Windows' protected path
/// does all of its one-time set-up for it (measured: a licensed play right after starts in about
/// 0.3 s, against 2.5 to 5.7 s cold), then the pipeline fails for want of a key, as intended.
pub fn load_seed(drm: &Drm) -> Option<Prepared> {
    let dir = seed_dir();
    let init = std::fs::read(dir.join("init.bin")).ok().filter(|b| !b.is_empty())?;
    let first = std::fs::read(dir.join("segment.bin")).ok().filter(|b| !b.is_empty())?;
    let playlist = MediaPlaylist {
        file: String::new(),
        key_uri: String::new(),
        key_id: [0; 16],
        init: crate::hls::Segment { duration: 0.0, offset: 0, len: init.len() as u64 },
        segments: vec![crate::hls::Segment { duration: 10.0, offset: init.len() as u64, len: first.len() as u64 }],
        urls: Vec::new(),
    };
    let (tx, _events) = mpsc::channel();
    let session = playready::session(&drm.cdm, tx).ok()?; // no request: no license, by design
    Some(Prepared {
        catalog_id: "seed".into(),
        playlist,
        license: License { session, expires: None },
        renew: None,
        init,
        start_segment: 0,
        first,
        prepared_at: Instant::now(),
        lookup_ms: 0,
        license_ms: 0,
        bytes_ms: 0,
        live: None,
        rebase: false,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        at_gap, fetch_until, is_licence_expired, is_no_license, is_no_output, plain_error, prepare, range_spans, read_ahead_rest, rebuild_span, retire, retry_pause, shifted, Download, Store, Track,
        TrackEvent, EPISODE_AHEAD, EPISODE_LOW, RETRY_PAUSE_MAX, SEGMENTS_PER_FETCH, TRIES_BEFORE_STALL,
    };
    use std::cell::Cell;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    fn download() -> Arc<Download> {
        Arc::new(Download {
            store: Mutex::new(Store { init: Vec::new(), segs: Vec::new(), next_push: 0, stalled: None, closed: false, live_until: None, licenses: Vec::new(), fatal: None, nudges: 0 }),
            closed: Condvar::new(),
        })
    }

    /// A store of a song of twelve segments built at segment `start` (as a new player that takes over
    /// mid-song has it built): that segment is downloaded, and the rest follow in order.
    fn store_built_at(start: usize) -> Store {
        let mut segs = vec![None; 12];
        segs[start] = Some(Arc::new(vec![1u8]));
        Store { init: Vec::new(), segs, next_push: start + 1, stalled: None, closed: false, live_until: None, licenses: Vec::new(), fatal: None, nudges: 0 }
    }

    #[test]
    fn a_seek_is_served_by_what_is_downloaded_or_by_the_request_the_download_makes_next() {
        let mut st = store_built_at(4);
        // Downloaded already.
        assert!(st.reaches(4));
        // Never fetched: the download goes forward from where the song was built.
        assert!(!st.reaches(3));
        assert!(!st.reaches(0));
        // In the next request (it fetches SEGMENTS_PER_FETCH segments at a time): a seek there waits
        // for one request, which is less than the lookup, license and first bytes of a new start.
        assert!(st.reaches(5));
        assert!(st.reaches(4 + SEGMENTS_PER_FETCH));
        // Two requests away: not served.
        assert!(!st.reaches(5 + SEGMENTS_PER_FETCH));
        assert!(!st.reaches(11));
        // Past the song: nothing.
        assert!(!st.reaches(12) && !st.reaches(99));
        // The segments after the first fetch are downloaded as they arrive.
        for k in 5..8 {
            st.segs[k] = Some(Arc::new(vec![1u8]));
        }
        st.next_push = 8;
        assert!(st.reaches(7), "downloaded");
        assert!(st.reaches(10), "the next request now reaches this far");
        assert!(!st.reaches(11));
        // A download that keeps failing is never waited for; what it holds still serves.
        st.stalled = Some("downloading the song failed".into());
        assert!(st.reaches(7));
        assert!(!st.reaches(8) && !st.reaches(10));
        // The whole song downloaded: every place is served.
        let mut done = store_built_at(0);
        done.segs.iter_mut().for_each(|s| *s = Some(Arc::new(vec![1u8])));
        done.next_push = 12;
        assert!((0..12).all(|k| done.reaches(k)));
    }

    #[test]
    fn a_download_that_fails_for_a_while_recovers_and_the_song_plays_on() {
        // The network is gone for 300 ms, then back: the download stalls (the track notes it,
        // reporting it only should playback reach the gap) and then goes on by itself.
        let schedule = |failures: usize| Duration::from_millis(10 << failures.min(3));
        let tries = Cell::new(0);
        let stalls = Cell::new(0);
        let t = Instant::now();
        let r = fetch_until(
            schedule,
            TRIES_BEFORE_STALL,
            |d| {
                std::thread::sleep(d);
                true
            },
            |e| {
                assert!(e.to_string().contains("no route"), "{e}");
                stalls.set(stalls.get() + 1);
            },
            || {
                tries.set(tries.get() + 1);
                if t.elapsed() < Duration::from_millis(300) { anyhow::bail!("no route to host") } else { Ok(7) }
            },
        );
        let took = t.elapsed();
        assert_eq!(r.unwrap(), 7);
        assert!(tries.get() > TRIES_BEFORE_STALL, "{} tries", tries.get());
        assert_eq!(stalls.get(), tries.get() - TRIES_BEFORE_STALL, "every failure from the stall on is noted");
        assert!(took < Duration::from_millis(300) + schedule(9) + Duration::from_millis(250), "recovered only after {took:?}");

        // A success before the stall notes nothing.
        let (tries, stalls) = (Cell::new(0), Cell::new(0));
        let r = fetch_until(schedule, TRIES_BEFORE_STALL, |_| true, |_| stalls.set(stalls.get() + 1), || {
            tries.set(tries.get() + 1);
            if tries.get() < 2 { anyhow::bail!("blip") } else { Ok(8) }
        });
        assert_eq!((r.unwrap(), tries.get(), stalls.get()), (8, 2, 0));
    }

    #[test]
    fn an_episode_downloads_only_so_far_ahead_of_playback() {
        // Under the bound: fetch on. At it: rest until playback would bring it down to the low mark.
        assert_eq!(read_ahead_rest(0.0), None);
        assert_eq!(read_ahead_rest(EPISODE_AHEAD - 0.1), None);
        assert_eq!(read_ahead_rest(EPISODE_AHEAD), Some(Duration::from_secs_f64(EPISODE_AHEAD - EPISODE_LOW)));
        assert_eq!(read_ahead_rest(600.0), Some(Duration::from_secs_f64(600.0 - EPISODE_LOW)));
        assert_eq!(read_ahead_rest(f64::NAN), None, "a queue that cannot be measured never stops the download");
        // A 4-hour episode at 256 kbps is about 460 MB; the bound keeps what waits in the source
        // to about 4 MB (two minutes).
        let ahead_bytes = (EPISODE_AHEAD * 256_000.0 / 8.0) as u64;
        assert!(ahead_bytes < 5_000_000, "{ahead_bytes}");

        // A resting streamer wakes at once for a seek (or the engine running short) ...
        let dl = download();
        let rester = {
            let dl = dl.clone();
            std::thread::spawn(move || {
                let t = Instant::now();
                let open = dl.rest(Duration::from_secs(3600));
                (open, t.elapsed())
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        dl.nudge();
        let (open, took) = rester.join().unwrap();
        assert!(open, "still open");
        assert!(took < Duration::from_secs(5), "woken after {took:?}");
        // ... and for the track torn down, which it reports.
        let rester = {
            let dl = dl.clone();
            std::thread::spawn(move || dl.rest(Duration::from_secs(3600)))
        };
        std::thread::sleep(Duration::from_millis(50));
        dl.close();
        assert!(!rester.join().unwrap(), "torn down");
        // A rest nobody wakes ends with its time, the track still open.
        assert!(download().rest(Duration::from_millis(5)));
    }

    #[test]
    fn a_track_torn_down_stops_its_download_at_once() {
        // Told while pausing an hour between tries: the pause ends within moments.
        let dl = download();
        let closer = {
            let dl = dl.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                dl.close();
            })
        };
        let t = Instant::now();
        let tries = Cell::new(0);
        let r: anyhow::Result<()> = fetch_until(|_| Duration::from_secs(3600), TRIES_BEFORE_STALL, |d| dl.pause(d), |_| {}, || {
            tries.set(tries.get() + 1);
            anyhow::bail!("offline")
        });
        closer.join().unwrap();
        assert!(r.is_err());
        assert_eq!(tries.get(), 1);
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        assert!(!dl.is_open());
        // Already torn down: no pause at all.
        let t = Instant::now();
        assert!(!dl.pause(Duration::from_secs(3600)));
        assert!(t.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn the_song_stops_only_once_playback_reaches_the_missing_audio() {
        // 60 s of audio in the source, the download stalled behind it.
        assert!(!at_gap(10.0, 60.0, false), "buffered audio plays on");
        assert!(!at_gap(59.0, 60.0, false));
        assert!(at_gap(59.6, 60.0, false), "at the gap");
        assert!(at_gap(61.0, 60.0, false), "a seek past the audio there is");
        assert!(at_gap(12.0, 60.0, true), "the media engine waits for data");
    }

    #[test]
    fn a_songs_segments_are_cut_from_one_range_and_radio_samples_start_at_zero() {
        use crate::hls::{MediaPlaylist, Segment};
        let seg = |offset, len| Segment { duration: 10.0, offset, len };
        let pl = MediaPlaylist {
            file: "f".into(),
            key_uri: String::new(),
            key_id: [0; 16],
            init: seg(0, 100),
            segments: vec![seg(100, 50), seg(150, 70), seg(220, 30)],
            urls: Vec::new(),
        };
        assert_eq!(range_spans(&pl, 1, 2), [(0, 70), (70, 30)]);
        assert_eq!(range_spans(&pl, 0, 2), [(0, 50), (50, 70), (120, 30)]);
        // A live stream's sample at 48.5 million seconds plays at 0:00.
        let base = 485_000_000_000_000i64;
        let s = prestissimo_media::fmp4::Sample { data: vec![1], time: base + 230_000, duration: 230_000, decode: base + 230_000, key: true, encryption: None };
        let moved = shifted(s.clone(), base);
        assert_eq!((moved.time, moved.decode, moved.duration), (230_000, 230_000, 230_000));
        assert_eq!(shifted(s.clone(), 0), s, "songs are not moved");
    }

    #[test]
    fn the_retry_pauses_are_quick_first_then_capped() {
        let pauses: Vec<u64> = (1..=9).map(|n| retry_pause(n).as_millis() as u64).collect();
        assert_eq!(pauses, vec![500, 1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]);
        assert_eq!(retry_pause(usize::MAX), RETRY_PAUSE_MAX);
    }

    #[test]
    fn budget_a_long_outage_costs_few_tries_and_is_noted_within_seconds() {
        // Largest plausible input: the network gone for 90 minutes (a long mix played offline)
        // with every try failing at once, on a virtual clock run against the wall clock.
        let outage = Duration::from_secs(90 * 60);
        let clock = Cell::new(Duration::ZERO);
        let tries = Cell::new(0usize);
        let stalled_at = Cell::new(None::<Duration>);
        let t = Instant::now();
        let r = fetch_until(
            retry_pause,
            TRIES_BEFORE_STALL,
            |d| {
                assert!(d <= RETRY_PAUSE_MAX);
                clock.set(clock.get() + d);
                true
            },
            |_| {
                if stalled_at.get().is_none() {
                    stalled_at.set(Some(clock.get()));
                }
            },
            || {
                tries.set(tries.get() + 1);
                if clock.get() < outage { anyhow::bail!("no route to host") } else { Ok(()) }
            },
        );
        let took = t.elapsed();
        assert!(r.is_ok());
        // Noted after the quick tries (3.5 s of pauses), so a song at the gap stops promptly.
        assert_eq!(stalled_at.get(), Some(Duration::from_millis(3500)));
        // At most one try per 30 s over the outage, plus the quick ones.
        assert!(tries.get() <= (outage.as_secs() / 30) as usize + 15, "{} tries", tries.get());
        assert!(clock.get() < outage + RETRY_PAUSE_MAX, "recovered {:?} after the outage", clock.get() - outage);
        assert!(took < Duration::from_millis(100), "{took:?}");
    }

    #[test]
    fn the_seed_warm_ups_expected_end_is_told_apart_from_real_failures() {
        // As the engine logs them.
        assert!(is_no_license(r#"media engine error code 3 (Err(Error { code: HRESULT(0x8004B896), message: "" }))"#));
        assert!(!is_no_license(r#"media engine error code 4 (Err(Error { code: HRESULT(0xC00D36FA), message: "Activate failed to create mediasink." }))"#));
        assert!(!is_no_license("media engine error unknown"));
        let no_output = r#"media engine error code 4 (Err(Error { code: HRESULT(0xC00D36FA), message: "Activate failed to create mediasink." }))"#;
        assert!(plain_error(no_output).is_some_and(|m| m.starts_with("No speakers or headphones")));
        assert!(plain_error("media engine error code 4 (HRESULT(0xC00D36FB))").is_some_and(|m| m.contains("Another app")));
        assert!(plain_error("render failed: HRESULT(0x88890004)").is_some_and(|m| m.contains("disconnected")));
        assert!(plain_error(r#"media engine error code 3 (HRESULT(0x8004B896))"#).is_none());
        assert!(plain_error("anything else").is_none());
    }

    /// A licence that ran out as the pipeline decrypts on is told apart from every other failure,
    /// the seed's missing licence included.
    #[test]
    fn a_licence_that_ran_out_is_told_apart_from_other_failures() {
        assert!(is_licence_expired(r#"media engine error code 6 (Err(Error { code: HRESULT(0x8004C009), message: "" }))"#));
        assert!(!is_licence_expired(r#"media engine error code 3 (HRESULT(0x8004B896))"#));
        assert!(!is_licence_expired(r#"media engine error code 4 (Err(Error { code: HRESULT(0xC00D36FA), message: "Activate failed to create mediasink." }))"#));
        assert!(!is_licence_expired("render failed: HRESULT(0x88890004)"));
    }

    /// The errors that say Windows has no output to play on, as the engine logs them, and the ones
    /// that do not: an output another app holds is there, and the seed's missing license is its
    /// expected end.
    #[test]
    fn a_missing_output_is_told_apart_from_every_other_failure() {
        assert!(is_no_output(r#"media engine error code 4 (Err(Error { code: HRESULT(0xC00D36FA), message: "Activate failed to create mediasink." }))"#));
        assert!(is_no_output("render failed: HRESULT(0x88890004)"));
        assert!(!is_no_output("media engine error code 4 (HRESULT(0xC00D36FB))"));
        assert!(!is_no_output(r#"media engine error code 3 (HRESULT(0x8004B896))"#));
        assert!(!is_no_output("no audio track in the init segment"));
    }

    /// What a pipeline built again from what another downloaded is fed at once, for a place in
    /// segment `k` ([`Track::rebuild`]): the segments from `k` on that are downloaded, up to the first
    /// gap, and its streamer fetches from the end of that span. The download goes forward in order
    /// from where its track was built, so nothing after the gap is downloaded either.
    #[test]
    fn a_move_feeds_what_is_downloaded_from_the_place_on_and_fetches_the_rest() {
        let have = |n: usize, downloaded: &[usize]| -> Vec<Option<Arc<Vec<u8>>>> { (0..n).map(|i| downloaded.contains(&i).then(|| Arc::new(vec![i as u8]))).collect() };
        // Everything downloaded: all of it from the place on, and nothing left to fetch.
        let all = have(12, &(0..12).collect::<Vec<_>>());
        assert_eq!(rebuild_span(&all, 0), 0..12);
        assert_eq!(rebuild_span(&all, 5), 5..12);
        // A gap after the place (the download got to segment 7): up to it, and the streamer fetches
        // from there.
        let to_seven = have(12, &(0..7).collect::<Vec<_>>());
        assert_eq!(rebuild_span(&to_seven, 3), 3..7);
        assert_eq!(rebuild_span(&to_seven, 6), 6..7);
        // A track built at a place (from segment 4): what it has from the place on.
        let from_four = have(12, &[4, 5, 6]);
        assert_eq!(rebuild_span(&from_four, 5), 5..7);
        // The place's own segment not downloaded: nothing fed, and the streamer starts there.
        assert_eq!(rebuild_span(&to_seven, 7), 7..7);
        assert_eq!(rebuild_span(&to_seven, 9), 9..9);
        assert_eq!(rebuild_span(&from_four, 2), 2..2, "before where its track was built");
        // The last segment: fed when it is downloaded (the feed ends after it), else fetched.
        assert_eq!(rebuild_span(&all, 11), 11..12);
        assert_eq!(rebuild_span(&to_seven, 11), 11..11);
        // Past the song: its end, never a range past the segments.
        assert_eq!(rebuild_span(&all, 12), 12..12);
        assert_eq!(rebuild_span(&all, 40), 12..12);
        assert_eq!(rebuild_span(&[], 0), 0..0);
    }

    /// How long a real song's move may take, from the call that builds it again on another output to
    /// its pipeline playing there (see the case below). A move was a Play at the place, prepared
    /// again: 2 to 3 s of silence measured (docs/speed.md). Built from what the pipeline holds, it is
    /// one pipeline's build, well under the shortest of those.
    const MOVE_BUDGET: Duration = Duration::from_millis(1000);

    /// Polls `track` until it says it plays, failing on an error; how long after `since` it did, or
    /// None when it did not within `limit` of `since`.
    fn playing_after(track: &mut Track, since: Instant, limit: Duration) -> Option<Duration> {
        while since.elapsed() < limit {
            for e in track.poll() {
                match e {
                    TrackEvent::Playing { .. } => return Some(since.elapsed()),
                    TrackEvent::Error(m) => panic!("the pipeline failed: {m}"),
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        None
    }

    /// Lets `track` play for `time`, failing should it fail or end meanwhile.
    fn plays_on(track: &mut Track, time: Duration) {
        let since = Instant::now();
        while since.elapsed() < time {
            for e in track.poll() {
                match e {
                    TrackEvent::Error(m) => panic!("the pipeline failed as it played: {m}"),
                    TrackEvent::Ended => panic!("the song ended: name a longer one"),
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A real song moved to another output from what its pipeline holds (issue #6), through Windows'
    /// PlayReady and Apple. It is prepared and built, and plays for a few seconds at volume 0. Then
    /// it is built again at its place ([`Track::rebuild`]) on the output tracks are built on now (the
    /// default), as the engine's loop does when the output moves, and the old pipeline is let go.
    /// The new pipeline must play within [`MOVE_BUDGET`] of the call, from the place, with no licence
    /// asked of Apple and the licences and serial carried over, and play on: it decrypts with the
    /// carried licences, which a pipeline whose key the module did not hold could not. Then a renewal
    /// through the carried renewer must ask for one licence, be kept by the new pipeline, and the
    /// song play on. Last, a hand-off, as the loop makes one while the old output is still there: the
    /// song is built again paused a second ahead of its place while it plays on (the one that plays
    /// keeping the licences), started as that one reaches the place, and the old one let go. It must
    /// play from that place, with no licence asked, and play on. It prints times and counts only.
    ///
    /// Run by hand: it needs the sign-in (`PRESTISSIMO_USER_TOKEN`, or a saved one), the network and
    /// an active audio output, and runs alone, as it counts the licences the process asks for.
    /// `PRESTISSIMO_MOVE_SONG` names the catalogue song, one of a minute or more:
    /// `.\build.ps1 test --release -p prestissimo-engine a_real_song_moves '--' --ignored --nocapture --test-threads=1`.
    #[test]
    #[ignore]
    fn a_real_song_moves_to_another_output_from_what_its_pipeline_holds() {
        use crate::drm::LICENCES_ASKED;
        use std::sync::atomic::Ordering::Relaxed;
        prestissimo_media::win::ensure_com();
        assert!(crate::meter::output_available(), "no audio output is active: connect one and run it again");
        let client = crate::apple::Client::new().expect("a sign-in: set PRESTISSIMO_USER_TOKEN, or sign in with `prestissimo setup`");
        let drm = Arc::new(crate::drm::Drm::open().expect("Windows' PlayReady module"));
        let id = std::env::var("PRESTISSIMO_MOVE_SONG").unwrap_or_else(|_| "1708274783".into());
        let p = prepare(&client, &drm, &id, 0.0).expect("the song prepared");
        let mut track = Track::start(Some(&client), &drm, p, 0.0, 0.0, true, None).expect("its pipeline built");
        assert!(track.duration >= 60.0, "name a song of a minute or more in PRESTISSIMO_MOVE_SONG ({:.0} s)", track.duration);
        let first = playing_after(&mut track, Instant::now(), Duration::from_secs(15)).expect("the song plays");
        eprintln!("first audio {} ms after its pipeline was built", first.as_millis());
        plays_on(&mut track, Duration::from_secs(6));
        let (serial, licences, expires, asked) = (track.serial(), track.licences.len(), track.licence_expires(), LICENCES_ASKED.load(Relaxed));
        let at = track.position();
        assert!(at > 4.0, "it played on, to {at:.1} s");

        // The move: built again at its place from what it holds, and the old pipeline let go.
        let called = Instant::now();
        let mut moved = track.rebuild(Some(&client), &drm, 0.0, at, true, None).expect("built again from what it holds");
        let built = called.elapsed();
        retire(track);
        let playing = playing_after(&mut moved, called, Duration::from_secs(10)).expect("the moved song plays");
        let heard_at = moved.position();
        eprintln!(
            "moved at {at:.2} s: built in {} ms, playing {} ms after the call (budget {} ms), from {heard_at:.2} s",
            built.as_millis(),
            playing.as_millis(),
            MOVE_BUDGET.as_millis()
        );
        assert!(playing <= MOVE_BUDGET, "the move took {playing:?}, over its {MOVE_BUDGET:?} budget");
        assert!((heard_at - at).abs() < 1.0, "it plays on from its place: {heard_at:.2} s for {at:.2} s");
        assert_eq!(LICENCES_ASKED.load(Relaxed), asked, "no licence asked of Apple for the move");
        assert_eq!((moved.serial(), moved.licences.len(), moved.licence_expires()), (serial, licences, expires), "the licences and the serial carried over");
        // It decrypts on with the licences it carried.
        plays_on(&mut moved, Duration::from_secs(5));
        let later = moved.position();
        assert!(later >= heard_at + 4.0, "it played on from {heard_at:.1} s, to {later:.1} s");

        // A renewal through the carried renewer, kept by the new pipeline, which plays on.
        let renew = moved.renewer().expect("the renewer carried over");
        let fresh = renew().expect("the licence renewed");
        assert_eq!(LICENCES_ASKED.load(Relaxed), asked + 1, "the renewal asked for one licence");
        let before = moved.licence_expires();
        moved.keep_licence(fresh);
        assert!(moved.licence_expires() > before, "the new pipeline keeps the renewal's licence");
        assert_eq!(moved.licences.len(), licences + 1);
        plays_on(&mut moved, Duration::from_secs(3));
        eprintln!("licences: {licences} carried, {} after the renewal; licence requests during the move: 0", moved.licences.len());

        // A hand-off, as the engine's loop makes one while the output the song plays on is still
        // there (crate::machine's `Handoff`): built again paused a second ahead of its place while it
        // plays on, the one that plays keeping the licences, and started as that one reaches the
        // place, the old one let go at once.
        let asked = LICENCES_ASKED.load(Relaxed);
        let ahead_at = moved.position() + 1.0;
        let called = Instant::now();
        let mut ahead = moved.rebuild(Some(&client), &drm, 0.0, ahead_at, false, None).expect("built ahead from what it holds");
        let built = called.elapsed();
        moved.take_licences_from(&mut ahead);
        while moved.position() < ahead_at - 0.010 {
            assert!(called.elapsed() < Duration::from_secs(5), "the playing pipeline did not reach {ahead_at:.2} s: at {:.2} s", moved.position());
            for e in moved.poll() {
                if let TrackEvent::Error(m) = e {
                    panic!("the playing pipeline failed as the other was built ahead: {m}");
                }
            }
            for e in ahead.poll() {
                if let TrackEvent::Error(m) = e {
                    panic!("the pipeline built ahead failed as it preloaded: {m}");
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let reached = moved.position();
        ahead.take_licences_from(&mut moved);
        let started = Instant::now();
        ahead.resume().expect("the hand-off started");
        retire(moved);
        let playing = playing_after(&mut ahead, started, Duration::from_secs(5)).expect("the handed-over song plays");
        let heard_at = ahead.position();
        eprintln!(
            "handed over at {ahead_at:.2} s (the old pipeline at {reached:.2} s): built ahead in {} ms, playing {} ms after its start, from {heard_at:.2} s",
            built.as_millis(),
            playing.as_millis()
        );
        assert!((heard_at - ahead_at).abs() < 0.5, "it plays on from the place it was built at: {heard_at:.2} s for {ahead_at:.2} s");
        assert_eq!(LICENCES_ASKED.load(Relaxed), asked, "no licence asked of Apple for the hand-off");
        assert_eq!(ahead.licences.len(), licences + 1, "the licences went with the hand-off");
        plays_on(&mut ahead, Duration::from_secs(3));
        let later = ahead.position();
        assert!(later >= heard_at + 2.0, "it played on from {heard_at:.1} s, to {later:.1} s");
        retire(ahead);
        // The retiring threads tear the pipelines down before the process goes.
        std::thread::sleep(Duration::from_secs(1));
    }
}
