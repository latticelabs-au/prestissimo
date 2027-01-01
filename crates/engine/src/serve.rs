//! `prestissimo-engine serve`: the long-running engine the TUI drives over stdin/stdout (prestissimo_protocol).
//!
//! The control loop is crate::machine's [`run`]: this starts the process's parts (the Apple client,
//! Windows' DRM module, the seed warm-up, the reader of commands) and gives the loop the real
//! [`Media`]: protected pipelines through Media Foundation, and preparations over the network on
//! worker threads.
//!
//! The process exits after `PRESTISSIMO_ENGINE_IDLE_SECS` (default 600) with nothing playing, and
//! never on idle when it is 0: the player's engine with Settings' warm-up on (the default) gets 0
//! and stays warm, a paused song built at its place however long the pause. A change of the setting
//! while it runs comes as Command::StayWarm. Windows' PlayReady stack keeps a display-polling
//! watchdog thread alive for as long as the process lives. What that costs depends on the PC,
//! measured with a song paused: in a Windows 11 virtual machine with no graphics card of its own,
//! the engine 0.04% of one core and 68 MB (0.000% and 14 MB with nothing held); on a desktop with a
//! dedicated graphics card, about half of one core for the engine and Windows' protected media
//! process together. Settings' warm-up off has the engine exit after 600 s instead.
//!
//! It also exits after a fatal error (see crate::fatal: Apple refused the sign-in token, none is
//! set up, or PlayReady is not available), which it reports first: no song can play, and a fresh
//! engine reads the token again once the user has fixed it.
//!
//! Every exit says `Exiting` before it tears anything down, and the teardown runs under a time
//! limit ([`TEARDOWN_LIMIT`]): a protected Media Engine's shutdown is a synchronous call that can
//! block, and neither the report nor the exit may wait on it for ever.

use crate::apple::Client;
use crate::drm::{Drm, License};
use crate::fatal::{fatal_of, forget_dev_token, playready_unavailable, start_client, user_token_present, Fatal};
use crate::machine::{run, Exit, Media, Msg, Pipeline, Say, Song, Start, LAPSED_WAIT, RENEW_MARGIN, RENEW_PAST_END, UNBUILDABLE_FOR};
use crate::meter;
use crate::outbox::Outbox;
use crate::player::{load_seed, prepare, retire, save_seed, Prepared, Track, TrackEvent, Waker};
use prestissimo_protocol::{decode, Command, Event};
use anyhow::Result;
use std::io::BufRead;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Position report cadence while playing; `PRESTISSIMO_POSITION_MS` overrides it (benchmarks use 10).
const POSITION_EVERY_DEFAULT_MS: u64 = 250;
/// How long the teardown after `Exiting` may take before the process exits anyway (the link
/// kills an engine that outstays its `Exiting` a little later still).
const TEARDOWN_LIMIT: Duration = Duration::from_secs(3);

/// Runs `f`, turning a panic into an error, so a worker always answers: a preparation that
/// never answered left its Play waiting for ever and kept the engine from idling out.
fn without_panics<T>(what: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("{what} failed unexpectedly (see the engine log)")))
}

/// Leaves once `Exiting` is out: `teardown` releases the tracks here, and should that hang, the
/// process exits after [`TEARDOWN_LIMIT`] anyway (so does the PlayReady watchdog thread, the CPU
/// cost the idle exit is for).
fn leave(out: Outbox, teardown: impl FnOnce()) -> Result<()> {
    let _ = std::thread::Builder::new().name("exit-deadline".into()).spawn(|| {
        std::thread::sleep(TEARDOWN_LIMIT);
        eprintln!("tearing down took over {} s: exiting anyway", TEARDOWN_LIMIT.as_secs());
        std::process::exit(0);
    });
    teardown();
    out.close(Duration::from_millis(500));
    Ok(())
}

/// Tells the app that no song can play, then exits (tearing down only after the report, so a
/// hang there cannot hold it back): a later Play starts a fresh engine, which reads the token (or
/// tries PlayReady) again. `cause` goes to the log only.
fn exit_fatal(out: Outbox, fatal: Fatal, cause: &anyhow::Error, teardown: impl FnOnce()) -> Result<()> {
    eprintln!("no song can play: {cause:#}");
    out.emit(Event::Error { catalog_id: None, message: fatal.to_string(), fatal: true });
    out.emit(Event::Exiting { reason: fatal.exit_reason() });
    leave(out, teardown)
}

impl Say for Outbox {
    fn emit(&self, ev: Event) {
        Outbox::emit(self, ev);
    }
}

impl Song for Prepared {
    fn begins_at(&self) -> f64 {
        Prepared::begins_at(self)
    }

    fn prepared_at(&self) -> Instant {
        self.prepared_at
    }

    fn timings(&self) -> (u64, u64, u64) {
        (self.lookup_ms, self.license_ms, self.bytes_ms)
    }

    fn licence_expires(&self) -> Option<Instant> {
        self.license.expires
    }
}

impl Pipeline for Track {
    type Licence = License;

    fn serial(&self) -> u64 {
        Track::serial(self)
    }

    fn output(&self) -> Option<&str> {
        Track::output(self)
    }

    fn output_went(&mut self) {
        Track::output_went(self)
    }

    fn take_licences_from(&mut self, other: &mut Track) {
        Track::take_licences_from(self, other)
    }

    fn movable(&self) -> bool {
        Track::movable(self)
    }

    fn licence_expires(&self) -> Option<Instant> {
        Track::licence_expires(self)
    }

    fn keep_licence(&mut self, licence: License) {
        Track::keep_licence(self, licence)
    }

    fn fatal(&mut self) -> Option<(Fatal, anyhow::Error)> {
        Track::fatal(self)
    }

    fn id(&self) -> &str {
        &self.catalog_id
    }

    fn duration(&self) -> f64 {
        self.duration
    }

    fn begins_at(&self) -> f64 {
        Track::begins_at(self)
    }

    fn reaches(&self, position: f64) -> bool {
        Track::reaches(self, position)
    }

    fn seek(&self, position: f64) -> Result<()> {
        Track::seek(self, position)
    }

    fn set_volume(&self, volume: f64) -> Result<()> {
        Track::set_volume(self, volume)
    }

    fn is_playing(&self) -> bool {
        Track::is_playing(self)
    }

    fn pause(&mut self) -> Result<()> {
        Track::pause(self)
    }

    fn resume(&mut self) -> Result<()> {
        Track::resume(self)
    }

    fn position(&self) -> f64 {
        Track::position(self)
    }

    fn poll(&mut self) -> Vec<TrackEvent> {
        Track::poll(self)
    }
}

/// The real [`Media`]: songs prepared over the network on worker threads, pipelines built through
/// Windows' protected Media Foundation path.
struct Real {
    client: Client,
    drm: Arc<Drm>,
    /// The loop's channel, for finished preparations and renewals.
    tx: mpsc::Sender<Msg<Prepared, License>>,
    /// Wakes the loop when a pipeline has events.
    waker: Waker,
}

impl Media for Real {
    type Song = Prepared;
    type Track = Track;

    fn output_available(&self) -> bool {
        meter::output_available()
    }

    fn default_output(&self) -> Option<String> {
        meter::default_output()
    }

    fn output_active(&self, id: &str) -> bool {
        meter::output_active(id)
    }

    fn prepare(&self, id: String, position: f64) {
        let (client, drm, tx) = (self.client.clone(), self.drm.clone(), self.tx.clone());
        std::thread::spawn(move || {
            prestissimo_media::win::ensure_com();
            // Live stations and radio episodes (`ra.` ids) come through the radio path.
            let r = without_panics(&format!("preparing {id}"), || {
                if crate::apple::radio::is_radio_id(&id) {
                    crate::radio::prepare(&client, &drm, &id, position)
                } else {
                    prepare(&client, &drm, &id, position)
                }
            });
            let _ = tx.send(Msg::Prepared(id, r));
        });
    }

    fn start(&self, song: Prepared, volume: f64, position: f64, autoplay: bool) -> Result<Track> {
        // The seed has its first bytes and no more to fetch: it never reaches Apple.
        let client = (song.catalog_id != SEED).then_some(&self.client);
        Track::start(client, &self.drm, song, volume, position, autoplay, Some(self.waker.clone()))
    }

    fn rebuild(&self, track: &mut Track, volume: f64, position: f64, autoplay: bool) -> Result<Track> {
        let client = track.movable().then_some(&self.client);
        track.rebuild(client, &self.drm, volume, position, autoplay, Some(self.waker.clone()))
    }

    fn retire(&self, track: Track) {
        retire(track);
    }

    fn keep_as_seed(&self, song: &Prepared) {
        save_seed(song);
    }

    fn set_output(&self, songs: Option<String>, stations: Option<String>) -> Option<String> {
        crate::player::set_output(songs, stations)
    }

    fn seed(&self) -> Option<Prepared> {
        load_seed(&self.drm)
    }

    fn renew(&self, track: &Track) {
        let (renew, serial, tx) = (track.renewer(), track.serial(), self.tx.clone());
        let id = track.catalog_id.clone();
        std::thread::spawn(move || {
            prestissimo_media::win::ensure_com();
            let r = without_panics(&format!("renewing the licence of {id}"), || match renew {
                Some(renew) => renew(),
                None => Err(anyhow::anyhow!("{id} has no licence to renew")),
            });
            let _ = tx.send(Msg::Renewed(serial, r));
        });
    }

    fn let_go(&self, licence: License) {
        // Closing its session is a call into Windows: not on the loop's thread.
        let _ = std::thread::Builder::new().name("licence-close".into()).spawn(move || {
            prestissimo_media::win::ensure_com();
            drop(licence);
        });
    }
}

/// The seed warm-up's song id (see crate::player::load_seed).
const SEED: &str = "seed";

pub fn serve() -> Result<()> {
    let t0 = Instant::now();
    let started = std::time::SystemTime::now();
    let out = Outbox::new(std::io::stdout());
    prestissimo_media::win::ensure_com();
    // Apple (network) and Windows' DRM module (local, ~2 s) start side by side. Its first request
    // with the token is the storefront check: see start_client for what a failure there means.
    let client = std::thread::spawn(move || {
        start_client(
            Client::new,
            || {
                let overridden = std::env::var("PRESTISSIMO_DEV_TOKEN").is_ok_and(|t| !t.trim().is_empty());
                forget_dev_token(&crate::apple::cache_dir().join("dev-token.txt"), started, overridden)
            },
            || {
                let env = std::env::var("PRESTISSIMO_USER_TOKEN").ok();
                user_token_present(env.as_deref(), &crate::apple::user_token_path())
            },
        )
    });
    let drm = match Drm::open() {
        Ok(drm) => Arc::new(drm),
        Err(e) => return exit_fatal(out, playready_unavailable(&e), &e, || {}),
    };
    let (tx, rx) = mpsc::channel::<Msg<Prepared, License>>();
    let waker: Waker = {
        let tx = std::sync::Mutex::new(tx.clone());
        Arc::new(move || {
            if let Ok(tx) = tx.lock() {
                let _ = tx.send(Msg::Wake);
            }
        })
    };
    // Windows says when the endpoints change (an output arrives, the default changes, the last one
    // goes), so nothing waiting for one needs a timer. Many at once are one message: the loop looks
    // once for all of them.
    let outputs_asked = Arc::new(AtomicBool::new(false));
    let watch = prestissimo_bookplayer::watch_devices({
        let (tx, asked) = (std::sync::Mutex::new(tx.clone()), outputs_asked.clone());
        move || {
            if !asked.swap(true, Ordering::AcqRel) {
                if let Ok(tx) = tx.lock() {
                    let _ = tx.send(Msg::Outputs);
                }
            }
        }
    })
    .map_err(|e| {
        eprintln!(
            "Windows does not tell this engine when an audio output arrives ({}): a Play waiting for one looks every 2 s, and a chosen output is looked at as each song is built",
            e.message()
        )
    })
    .ok();
    // Warm from the seed at once: no network, no license, side by side with the Apple client. Not
    // with no output to play on (it would fail): it warms once one arrives.
    let output = meter::default_output();
    let seed: Option<(Track, Instant)> = output
        .is_some()
        .then(|| load_seed(&drm))
        .flatten()
        .and_then(|p| {
            Track::start(None, &drm, p, 0.0, 0.0, true, Some(waker.clone()))
                .map_err(|e| eprintln!("seed warm-up failed to start: {e:#}"))
                .ok()
        })
        .map(|t| (t, Instant::now()));
    let client = match client.join().map_err(|_| anyhow::anyhow!("the Apple client thread panicked"))? {
        Ok(client) => client,
        Err(e) => {
            if let Some(f) = fatal_of(&e).cloned() {
                return exit_fatal(out, f, &e, move || drop(seed));
            }
            // About this start only (no network, say): the app hears why, and may try again.
            eprintln!("starting failed: {e:#}");
            let why = crate::apple::clip(&format!("{e:#}"), 160);
            out.emit(Event::Exiting { reason: format!("it could not start: {why}") });
            return leave(out, move || drop(seed));
        }
    };
    out.emit(Event::Ready { startup_ms: t0.elapsed().as_millis() as u64 });
    let position_every = Duration::from_millis(
        std::env::var("PRESTISSIMO_POSITION_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(POSITION_EVERY_DEFAULT_MS).max(5),
    );
    let idle_setting = std::env::var("PRESTISSIMO_ENGINE_IDLE_SECS").ok();
    let idle_limit = idle_limit(idle_setting.as_deref());
    // What staying warm turned off while it runs leaves (Command::StayWarm): the limit it was
    // started with, or 600 s for an engine started to stay warm.
    let cold_limit = idle_limit.unwrap_or(DEFAULT_IDLE);
    {
        let tx = tx.clone();
        std::thread::Builder::new().name("stdin".into()).spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                // Some writers (PowerShell's redirected stdin) open with a UTF-8 byte-order mark.
                let line = line.trim_start_matches('\u{feff}').trim();
                if line.is_empty() {
                    continue;
                }
                match decode::<Command>(line) {
                    Ok(c) => {
                        if tx.send(Msg::Cmd(c)).is_err() {
                            return;
                        }
                    }
                    Err(e) => eprintln!("bad command line ({e}): {line}"),
                }
            }
            // The TUI went away: shut down.
            let _ = tx.send(Msg::Cmd(Command::Shutdown));
        })?;
    }
    let media = Real { client, drm, tx, waker };
    let next_msg = |due: Option<Instant>| {
        let msg = match due {
            Some(due) => match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                Ok(m) => Some(m),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => Some(Msg::Cmd(Command::Shutdown)),
            },
            None => Some(rx.recv().unwrap_or(Msg::Cmd(Command::Shutdown))),
        };
        // A change after this is a message of its own: the loop looks at the outputs after it took this.
        if matches!(msg, Some(Msg::Outputs)) {
            outputs_asked.store(false, Ordering::Release);
        }
        msg
    };
    let start = Start {
        seed,
        idle_limit,
        cold_limit,
        position_every,
        output,
        notified: watch.is_some(),
        renew_margin: RENEW_MARGIN,
        lapsed_wait: LAPSED_WAIT,
        renew_past_end: RENEW_PAST_END,
        unbuildable_for: UNBUILDABLE_FOR,
    };
    let exit = run(&media, &out, next_msg, start);
    drop(watch);
    match exit {
        Exit::Leave(tracks) => leave(out, move || drop(tracks)),
        Exit::Fatal { fatal, cause, tracks } => exit_fatal(out, fatal, &cause, move || drop(tracks)),
    }
}

/// The idle limit of an engine that is not told otherwise.
const DEFAULT_IDLE: Duration = Duration::from_secs(600);

/// The idle limit `PRESTISSIMO_ENGINE_IDLE_SECS` names: 600 s when it is not set (or not a number),
/// none at all for 0 (the engine never exits on idle), else that many seconds (the loop takes one
/// too long to add to its clock as none).
fn idle_limit(value: Option<&str>) -> Option<Duration> {
    match value.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(0) => None,
        Some(secs) => Some(Duration::from_secs(secs)),
        None => Some(DEFAULT_IDLE),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_idle_limit_is_none_for_0_and_600_s_unless_named() {
        use std::time::Duration;
        assert_eq!(super::idle_limit(None), Some(Duration::from_secs(600)));
        assert_eq!(super::idle_limit(Some("0")), None, "0: never idles out");
        assert_eq!(super::idle_limit(Some("15")), Some(Duration::from_secs(15)));
        assert_eq!(super::idle_limit(Some("soon")), Some(Duration::from_secs(600)));
        assert_eq!(super::idle_limit(Some("18446744073709551615")), Some(Duration::from_secs(u64::MAX)), "the loop takes it as none");
    }

    use super::*;
    use crate::machine::{begins_at_start, serves};

    /// A playlist of `count` segments of 16 s each, as Apple's live window is.
    fn playlist(count: usize) -> crate::hls::MediaPlaylist {
        let segment = |i: u64| crate::hls::Segment { duration: 16.0, offset: i * 100, len: 100 };
        crate::hls::MediaPlaylist {
            file: "https://h/f.mp4".into(),
            key_uri: String::new(),
            key_id: [0; 16],
            init: crate::hls::Segment { duration: 0.0, offset: 0, len: 0 },
            segments: (0..count as u64).map(segment).collect(),
            urls: Vec::new(),
        }
    }

    /// A live station is joined three segments behind the live edge (segment 7 of 10), and a Play of
    /// it comes at 0:00. It begins at 0:00 whatever segment it starts in, so the Play is served by
    /// the preparation: if it began at the segment's start (112 s), the Play would find it too late
    /// and prepare the station again, for ever.
    #[test]
    fn a_live_station_begins_at_0_and_serves_a_play_at_0() {
        let pl = playlist(10);
        let live = crate::player::audio_begins_at(true, &pl, 7);
        assert_eq!(live, 0.0);
        assert!(begins_at_start(live));
        assert!(serves(live, 0.0), "the Play at 0:00 is served");
        // A song prepared at a place does begin where its segment starts, and serves from there on.
        let song = crate::player::audio_begins_at(false, &pl, 7);
        assert_eq!(song, 112.0);
        assert!(!serves(song, 0.0));
        assert!(serves(song, 120.0));
        assert_eq!(crate::player::audio_begins_at(false, &pl, 0), 0.0);
    }

    #[test]
    fn a_panicking_preparation_still_answers() {
        let r: Result<u8> = without_panics("preparing 5", || panic!("a bug"));
        let e = r.unwrap_err().to_string();
        assert!(e.contains("preparing 5") && e.contains("unexpectedly"), "{e}");
        assert_eq!(without_panics("preparing 6", || Ok(6)).unwrap(), 6);
    }
}
