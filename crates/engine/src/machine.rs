//! The engine's control loop ([`run`]): one thread owns the tracks and answers commands. It sleeps
//! on a single channel: commands, finished preparations and pipeline events all wake it at once,
//! and its timers ([`Timers`]) are set only while they can change anything: the 4 Hz position
//! report while playing, the idle exit, licence renewals, and the few others listed there. Network
//! work (stream lookup, license, first bytes) runs on worker threads, so a Play for a prefetched
//! track needs no round trip.
//!
//! While a track plays, the next one (the first id of the last Prefetch) is built paused with
//! preload, so skipping to it is just "start", and when a track ends the engine starts it at
//! once without waiting for the TUI (near-gapless). The same goes for an idle engine and the song
//! under the cursor.
//!
//! A new player that takes over from one that plays a song names the place in it with the Prefetch
//! (`from`): the first song is prepared and built there, with its first bytes from there, and the
//! download goes on forward from it. The Play that follows, at that place a little further on, seeks
//! the built track and starts it ([`starts_built`]) when the audio there is downloaded or comes with
//! the download's next request, which is less work than preparing the song again. Only a Play at a
//! place the build does not reach prepares the song at that place. A song built at a place has
//! nothing before it, so it is never started as if from its start ([`starts_built`]), never starts
//! by itself as the song before it ends ([`hands_over`]), and is let go once a Prefetch wants that
//! song with no place it serves ([`keeps_build`]). A seek before its place (Previous, which seeks to
//! 0:00) prepares the song again at the place sought, as a Play there does, and it plays from
//! there; a paused song is built there paused, for Resume (issue #81). A Pause that comes before a
//! song is built (the app had not heard it load) has it built paused, with no sound, and says it is
//! paused.
//!
//! A Prefetch that says its first song is held (`held`) comes from an app that has that song
//! paused with no track (the engine exited under it, say), with nothing playing. Then the song
//! after it, the second wanted, is built paused too ([`Second`]), so Space starts the held song and
//! Next the one after it, each from a built pipeline, as fast as from the next song built ahead
//! while one plays. A new player that takes over names a place and holds nothing: its Play follows
//! at once, and a second pipeline built meanwhile on this thread would hold it up, so the song
//! after the one taken over is only prepared, as before there was a second song. A held set whose
//! first song this engine still plays (the app took it for lost, and the report that it plays is
//! late) is the songs after it: the song built next stays, and starts by itself as that one ends.
//!
//! Warm: Windows pays a protected-path warm-up of seconds on the first protected pipeline of a
//! process. A Warm command runs one at volume 0 until it plays, then tears it down; the warmth
//! stays with the process, so the first real Play skips it.
//!
//! With no audio output nothing is prepared, built or warmed ahead (issue #102): each round would ask
//! Apple for a license to build a song that cannot play. The engine finds out by looking before it
//! builds, by a build that fails for want of one, or by Windows' word that the default output went.
//! It tells a Play that waits for one, once ([`Event::NoOutputDevice`], never with no Play waiting:
//! see [`Outputs::told`]), and builds again when Windows says an output arrived or another became
//! the default ([`Msg::Outputs`], from the endpoint notifications the real engine registers for),
//! never on a timer. A song whose build ahead failed in any other way is not prepared ahead again
//! until then either, nor for ten minutes ([`UNBUILDABLE_FOR`]), so no failure can loop; one that
//! lost its output while another is there is built again on that one, once.
//!
//! The output chosen in Settings (Command::SetOutput, issue #6) is where songs are built only while
//! Windows has it active ([`Media::output_active`]): one unplugged, a Bluetooth headset asleep, or one
//! turned off in Sound settings is still known to Windows, but a pipeline built on it fails as it
//! makes its audio sink, so the song is built on the default output instead, and the log says so.
//! Whether it is active is looked at as the player names it and again on Windows' word that the
//! endpoints changed ([`Msg::Outputs`]), never on a Play: with no output chosen there is none to look
//! at, and a Play costs no more with one. Without Windows' word (the notifications could not be
//! registered) it is looked at as each song is built. On each of Windows' words the output the song
//! that plays is on is looked at once too, chosen or not ([`follow_output`]: whether it is still
//! there), and never on a Play.
//!
//! With no output chosen (or the chosen one away), songs are built on the default output named by
//! its id ([`Outputs::songs`]), the one the loop knows from Windows' word, so no Windows call is
//! added to a Play: Windows' own default stream is never used for a song. Windows moves a song on
//! that stream by itself when the default changes, and the media engine then holds its clock and
//! jumps ahead to catch up, so about 2 s of the song was never heard at each change. A song built on
//! an output named by its id stays there, and the loop moves it itself, as below. Without Windows'
//! word the default stream is kept, since the loop could not know where the default is. A live
//! station is built on the default stream all the same ([`Outputs::stations`]): it cannot be built
//! again from what it holds, and Windows' move costs it less than joining it again would.
//!
//! What the engine holds follows the output songs are built on, whenever that changes: the player
//! names another (Settings, or the chosen output listed again or not), Windows says the chosen one
//! went or came back, or Windows names another default ([`follow_output`]). Each pipeline is built
//! again there from what it holds ([`Media::rebuild`]): its stream, the bytes it downloaded, its
//! licences and its serial, so there is no stream lookup, licence request or first bytes.
//!
//! - The song that plays, while the output it plays on is still there (another one chosen, the
//!   chosen one back, another default with the old one still plugged in), is handed over
//!   ([`Handoff`]): built there paused, [`HANDOFF_LEAD`] ahead of its place, while it plays on, and
//!   started as the old pipeline reaches that place, which is let go at once. The silence is the
//!   start of a pipeline built paused, as Next's, and no part of the song is skipped or heard twice.
//! - The song that plays when the output it played on went: Windows would move that pipeline to the
//!   default by itself a moment after its word, the media engine's clock jumping ahead. The loop
//!   reads the place it holds at Windows' word, silences and pauses it, builds it again there at once
//!   and lets the old pipeline go, so nothing of the song is skipped. Should Windows' first word
//!   still name the output that went the default, the song is silenced and paused there, its clock
//!   holding the place, and built again playing as Windows names another. It plays, for the app and
//!   for the idle exit, until then. A Pause ends that hold and gives the song its volume back, and
//!   should Windows name no output at all, the hold ends too: the song stays paused at its place,
//!   and the app hears it paused there. So does a song whose output went when Windows' first word
//!   names no output at all, so the order Windows speaks in changes nothing. A song paused on an
//!   output that went, before Windows names another, is never started there: Space puts it back in
//!   the hold, and the app hears it load (and that it waits for an output, with none). Next, from
//!   such a song, puts the song built ahead on that output in the hold the same way.
//! - A paused one is built again paused at its place, so Space is still a warm resume; the next song
//!   and the second song of a held set are built again paused where their audio begins.
//!
//! Should a song's pipeline fail for want of its output before Windows says so, it is built again
//! from what it holds at its place, on the output there is, before the app hears of any failure
//! ([`Rescue`]). A licensed warm-up on the old output is let go, so that a Play of its song cannot
//! adopt it there: that Play builds the song on the new one. A live station cannot be built again
//! from what it holds (its stream goes on from the live edge): one whose output went is left to
//! Windows' own move, and one moved elsewhere is joined again there, as a Play of it does
//! ([`join_again`]). So is a song whose new pipeline could not be built, or that failed in any way
//! before it played after it was built again: one preparation, as every move cost before, and the
//! song never stays behind on the output it left nor waits on the app. Only a failure of that goes to
//! the app, so nothing can loop. What is on that output already stays as it is, so a burst of
//! Windows' words, or a SetOutput naming the output songs are built on already, changes nothing.
//!
//! Licences (issue #106): Apple's run out 15 minutes after they are taken, and Windows says nothing
//! as one does (no renewal message, the key stays "usable"): a pipeline whose licence ran out stops
//! as it decrypts on. A fresh licence for the same key, taken in a new session of the same module
//! after the pipeline was built, serves that pipeline (measured, playing and built paused alike). So
//! there is one rule: every licence the loop holds (the song playing, the song built ahead, the
//! second song of a held set, a warm-up), playing or paused, is renewed [`Start::renew_margin`]
//! before it runs out. The [`Media`] takes the fresh licence on a worker, and the pipeline keeps it
//! for as long as it lives ([`Msg::Renewed`]), again for each new licence, so a song of any length
//! plays through, and a song built ahead starts as fast as ever however long it waited. A renewal
//! that fails is tried again, sooner at first ([`renew_due`]): until the licence runs out for a
//! pipeline that plays, and on past its end for one that does not, which decrypts nothing until it
//! starts, for [`RENEW_PAST_END`] at most ([`Renewals::due`]), then again once the person comes back
//! or asks for that song. A failure never stops playback, but a sign-in Apple refuses ends the
//! engine, as it does from a preparation. The renewal's time is one of the loop's timers only while
//! a pipeline holds a licence, and none is taken when the engine would idle out first. A pipeline
//! built again on another output takes over the licences and the serial of the one it replaces, so
//! their renewals go on by the same rule, a renewal under way included.
//!
//! An engine that stays up for days (issue #116): with Settings' warm-up on the player starts it with
//! no idle limit ([`Start::idle_limit`], and Command::StayWarm as the setting changes), so a paused
//! song stays built at its place however long the pause. What such an engine meets:
//!
//! - The PC sleeps. The timers the loop sleeps on do not count the time it slept, so a licence can
//!   run out unrenewed meanwhile. The player says the person came back as the PC wakes
//!   (Command::PersonBack): what ran out or came due is renewed on that pass, and a renewal that
//!   failed is tried again at once, as the network may take a few seconds to come back. A Resume
//!   (or the Play that starts a song built for it) never starts a pipeline whose licence ran out: it
//!   waits for the renewal ([`Awaiting`]), and prepares the song again at its place if none comes in
//!   time. A song that fails as it plays on for a licence that ran out (0x8004C009), which the loop
//!   could not know, is joined again at its place rather than told as an error, once per ask of the
//!   app's (a Play, a Resume, or the person coming back), so it cannot loop. A pipeline the loop held
//!   as the person came back (paused, built ahead, held, or playing) that fails in any other way as
//!   it is resumed or started, or while it waits, is joined again at its place too, once (`back` in
//!   [`run`]): sleep or hibernation may take the protected media path it was built on.
//! - Renewals keep failing: the PC is offline with a song paused, or Apple no longer serves the
//!   song. A pipeline that does not play has its licence renewed past its end for
//!   [`RENEW_PAST_END`], then no more until the person comes back or asks for that song, so a song
//!   paused for days asks Apple nothing meanwhile.
//! - Nothing plays for hours. A wanted song that is only prepared, not built (the queue's second
//!   next song, the song under the cursor), goes stale after [`PREPARED_TTL`]: while nothing plays
//!   or waits it is not prepared again until the app next asks for something (a Prefetch, a Play or
//!   a Resume), as a song whose build ahead failed is not after [`UNBUILDABLE_FOR`], so a paused
//!   engine asks Apple for no licence but those it renews.
//! - Apple's developer token expires (see crate::fatal: a 401 loads a fresh one and the call is made
//!   once more).
//!
//! The loop does nothing to Windows or Apple itself: it asks a [`Media`] (the real one in
//! crate::serve builds protected pipelines and prepares songs over the network), and says what
//! happens through a [`Say`]. So a test drives the very loop the engine runs, with a stand-in for
//! the audio output, the pipelines and Apple, and counts what it is asked to do.

use crate::fatal::{fatal_of, Fatal};
use crate::player::{is_licence_expired, is_no_license, is_no_output, TrackEvent};
use anyhow::Result;
use prestissimo_protocol::{Command, Event};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Prepared tracks older than this are dropped: their licence runs out 15 minutes after it was
/// taken, and only a built pipeline's licence is renewed (see the module docs). While nothing plays
/// or waits, one that goes stale is not prepared again until the app next asks for something (see
/// `went_stale` in [`run`]).
const PREPARED_TTL: Duration = Duration::from_secs(600);
/// How long a Resume of a song whose licence ran out waits for the renewal that brings a fresh one
/// ([`Awaiting`]) before the song is prepared again at its place instead: the network may take a
/// few seconds to come back after the PC wakes, and a renewal failed meanwhile is tried again after
/// 0.5, 1, 2 and 4 s.
pub(crate) const LAPSED_WAIT: Duration = Duration::from_secs(10);
/// A song whose build ahead failed is not prepared or built ahead again for this long
/// ([`Outputs::cannot_build`], [`Start::unbuildable_for`]), unless an output arrives first: long
/// enough that a build that keeps failing asks Apple for a licence a few times an hour at most, and
/// short enough that one failure does not keep the song from being built ahead while the player
/// runs.
pub(crate) const UNBUILDABLE_FOR: Duration = Duration::from_secs(600);
/// How long before a licence runs out the engine takes a fresh one ([`Start::renew_margin`]): about
/// 13.5 minutes into one of Apple's, with time for several tries should the network fail.
pub(crate) const RENEW_MARGIN: Duration = Duration::from_secs(90);
/// What a licence lasts when Windows does not say ([`licence_runs_out`]): Apple's, measured from
/// when it was asked for (917 s, 902 s and 902 s for three songs).
pub(crate) const LICENCE_LIFETIME: Duration = Duration::from_secs(15 * 60);
/// A licence Windows says lasts longer than this is renewed as if it lasted this long: a later
/// time could not be added to the clock.
const LICENCE_LONGEST: Duration = Duration::from_secs(24 * 3600);
/// The pauses after the first, second and third renewal that failed in a row; later ones double from
/// 4 s up to [`RENEW_RETRY_MAX`] (see [`renew_retry`]).
const RENEW_QUICK_RETRIES: [Duration; 3] = [Duration::from_millis(500), Duration::from_secs(1), Duration::from_secs(2)];
const RENEW_RETRY_MAX: Duration = Duration::from_secs(30);
/// How long past its licence's end a pipeline that does not play goes on having its licence renewed
/// while renewals fail ([`Renewals::due`], [`Start::renew_past_end`]), counted from the end, or from
/// the last time the person came back or asked for its song ([`Renewals::hurry`]), whichever is
/// later: about a dozen tries. Then its renewals stop until the next of those, so an engine that
/// stays up for days (issue #116) under a song paused on a PC that went offline, or a song Apple no
/// longer serves, does not ask Apple every 30 s for good. Its Resume still waits for a renewal
/// ([`Awaiting`]) and prepares the song again at its place when none comes.
pub(crate) const RENEW_PAST_END: Duration = Duration::from_secs(300);
const MAX_PREFETCH_WORKERS: usize = 3;
const DEVICE_RECHECK: Duration = Duration::from_secs(2);
/// A Play for the track the engine just advanced to by itself is the TUI's own auto-advance
/// arriving late: it is not a restart.
const AUTO_ADVANCE_GRACE: Duration = Duration::from_secs(3);
/// A prefetch that failed (an id that is unavailable, a network error) is not retried for this
/// long: without it a bad id in the wanted set was retried on every loop pass.
const FAILED_BACKOFF: Duration = Duration::from_secs(60);
/// A newly wanted song is prepared only once it has stayed wanted this long: the TUI sends the
/// song under the cursor, and scrolling through a list must not fire a license request per row.
const DWELL: Duration = Duration::from_millis(400);
/// Prepared songs no longer wanted are kept this long (at most `KEEP_PREPARED` of them), so moving
/// the cursor back and forth does not throw finished work away.
const KEEP_UNWANTED: Duration = Duration::from_secs(60);
const KEEP_PREPARED: usize = 10;
/// A warm-up (from the Warm command, or the seed) not done by then is given up: one stuck
/// waiting for a song that never prepares, for speakers, or for a pipeline that never reports
/// kept the engine from idling out at all.
const WARM_LIMIT: Duration = Duration::from_secs(60);
/// How far ahead of the place of the song that plays its pipeline on the new output is built, paused,
/// for a hand-off ([`Handoff`]), in seconds: time for the build (75 to 229 ms measured) and for its
/// preload (about 440 ms more) before the old pipeline reaches that place. A pipeline not loaded by
/// then starts once it is, still at that place: the silence is longer, and nothing is skipped.
const HANDOFF_LEAD: f64 = 1.0;
/// A song that would end within this many seconds of the hand-off's place is built again at its
/// place instead (playing), so its end never comes before the hand-off.
const HANDOFF_TAIL: f64 = 1.0;
/// A hand-off starts this many seconds before the old pipeline reaches its place: about the loop's
/// timer slack, so the place skipped is at most this.
const HANDOFF_EARLY: f64 = 0.010;
/// The shortest wait for a hand-off's place, so an old pipeline that stalls just short of it (waiting
/// for data) cannot make the loop spin.
const HANDOFF_RECHECK: Duration = Duration::from_millis(10);
/// A hand-off that has not started this long after the old pipeline should have reached its place
/// (it stalled) is given up, and the song is built again at its place instead. One whose old
/// pipeline says it waits for data short of that place is given up at once, unless it says it plays
/// again by the next pass.
const HANDOFF_GRACE: Duration = Duration::from_secs(1);

/// What the control loop waits for besides messages. Each is set only while it can change
/// anything, so with none set the loop sleeps until a message arrives (no polling).
#[derive(Debug, Default, PartialEq)]
struct Timers {
    /// The next position report, while a track plays.
    position: Option<Instant>,
    /// The next output-device check, while a Play waits for speakers with its song prepared, when
    /// Windows cannot tell the loop that an output arrived ([`Start::notified`]).
    device: Option<Instant>,
    /// The end of the first dwell still running for a wanted song that needs preparing.
    dwell: Option<Instant>,
    /// A warm-up's time limit.
    warm: Option<Instant>,
    /// The idle exit, while nothing keeps the engine busy.
    idle: Option<Instant>,
    /// The next licence renewal, while a pipeline holds a licence (see [`renew_due`]).
    renew: Option<Instant>,
    /// When the hand-off under way starts or is given up, while there is one ([`Handoff::due`]).
    handoff: Option<Instant>,
    /// When a Resume that waits for its licence's renewal gives up on it ([`Awaiting`]).
    lapse: Option<Instant>,
}

impl Timers {
    /// The loop's timers as of `now`: `waiting` is Some(whether it waits for speakers, see
    /// [`waits_for_speakers`]) while a Play waits, `dwell_ends` are the dwell ends of wanted
    /// songs that still need preparing, `warming_since` when the running warm-up was asked for,
    /// `busy` whether anything keeps the engine from idling out, and `renew_dues` when each held
    /// pipeline's licence is renewed next ([`renew_due`]: none while none holds one, or while each
    /// renewal is under way). A Play waiting for its song's preparation gets no timer (the finished
    /// preparation wakes the loop), and the idle exit none while busy: either, past due, made the
    /// loop spin.
    #[allow(clippy::too_many_arguments)]
    fn at(
        now: Instant,
        playing: bool,
        next_position: Instant,
        waiting: Option<bool>,
        last_device_check: Instant,
        dwell_ends: impl Iterator<Item = Instant>,
        warming_since: Option<Instant>,
        busy: bool,
        idle_at: Instant,
        renew_dues: impl Iterator<Item = Instant>,
    ) -> Timers {
        Timers {
            position: playing.then_some(next_position),
            device: (waiting == Some(true)).then_some(last_device_check + DEVICE_RECHECK),
            dwell: dwell_ends.filter(|due| *due > now).min(),
            warm: warming_since.map(|since| since + WARM_LIMIT),
            idle: (!busy).then_some(idle_at),
            renew: renew_dues.min(),
            handoff: None,
            lapse: None,
        }
    }

    fn earliest(&self) -> Option<Instant> {
        [self.position, self.device, self.dwell, self.warm, self.idle, self.renew, self.handoff, self.lapse].into_iter().flatten().min()
    }
}

/// When a licence taken (asked for) at `asked` runs out: at the expiration Windows reports for its
/// session (`expiration_ms`, milliseconds since 1970 as EME has it; `now_unix_ms` is the clock's now,
/// and `now` the same moment), or [`LICENCE_LIFETIME`] after it was asked for when Windows reports
/// none (NaN or 0) or one not after now, which no licence just taken could have. One Windows says
/// lasts longer than [`LICENCE_LONGEST`] (however much longer) runs out then.
pub(crate) fn licence_runs_out(asked: Instant, expiration_ms: Option<f64>, now: Instant, now_unix_ms: f64) -> Instant {
    let fallback = asked + LICENCE_LIFETIME;
    match expiration_ms.filter(|e| e.is_finite() && *e > now_unix_ms) {
        // Capped as seconds, before it is a Duration: a time too far off for one would panic.
        Some(e) => now.checked_add(Duration::from_secs_f64(((e - now_unix_ms) / 1000.0).min(LICENCE_LONGEST.as_secs_f64()))).unwrap_or(fallback),
        None => fallback,
    }
}

/// The pause after `failures` renewals that failed in a row: 0.5, 1 and 2 s, then 4, 8, 16 s and
/// 30 s from then on.
fn renew_retry(failures: u32) -> Duration {
    match RENEW_QUICK_RETRIES.get(failures.saturating_sub(1) as usize) {
        Some(p) => *p,
        None => {
            let doublings = (failures as usize - RENEW_QUICK_RETRIES.len()).min(16) as u32;
            Duration::from_secs(2u64 << doublings).min(RENEW_RETRY_MAX)
        }
    }
}

/// What the renewals of one licence did so far (see [`renew_due`]): a held pipeline's, or that of one
/// key of a live station, which its streamer renews (crate::player).
#[derive(Debug, Default)]
pub(crate) struct Renewal {
    /// One is under way: its answer comes as [`Msg::Renewed`].
    asked: bool,
    /// Renewals that failed in a row.
    failures: u32,
    /// The next try, after one that failed ([`renew_retry`]).
    retry_at: Option<Instant>,
    /// When the last renewal that worked was answered.
    renewed_at: Option<Instant>,
    /// When the renewals were last hurried ([`Renewals::hurry`]): the person came back, or asked for
    /// the song. Past the licence's end they go on from then for [`RENEW_PAST_END`].
    hurried_at: Option<Instant>,
}

impl Renewal {
    /// A renewal answered at `now`: `ok` when it brought a licence. Returns how many failed in a row.
    pub(crate) fn answered(&mut self, ok: bool, now: Instant) -> u32 {
        if ok {
            *self = Renewal { renewed_at: Some(now), ..Renewal::default() };
        } else {
            self.asked = false;
            self.failures += 1;
            self.retry_at = Some(now + renew_retry(self.failures));
        }
        self.failures
    }
}

/// When a licence that runs out at `expires` is renewed next: `margin` before it runs out, given what
/// its renewals did so far (`renewal`). After a failure, at the next try; and never sooner than
/// halfway through a licence a renewal just brought, so one that lasts less than the margin is not
/// renewed on every pass. None while a renewal is under way.
///
/// Past the licence's end it depends on whether its pipeline plays (`playing`). One that plays
/// decrypts as it goes: once that time is not before the licence runs out, it is not tried any more
/// (None), and the pipeline fails as it decrypts on, as it always did. One that does not play (the
/// song built ahead, the second song of a held set, a paused song) decrypts nothing until it starts,
/// so its renewals go on past the end, at the same pauses (30 s apart at most, [`RENEW_RETRY_MAX`]),
/// until one works: its Play then starts it with a fresh licence. The loop stops them after
/// [`RENEW_PAST_END`] ([`Renewals::due`]). A renewal that worked but brought a licence that had run
/// out already is tried again only after the longest pause, so that cannot loop.
pub(crate) fn renew_due(expires: Instant, margin: Duration, renewal: Option<&Renewal>, playing: bool) -> Option<Instant> {
    let mut due = expires.checked_sub(margin).unwrap_or(expires);
    if let Some(r) = renewal {
        if r.asked {
            return None;
        }
        if let Some(at) = r.retry_at {
            due = due.max(at);
        }
        if let Some(at) = r.renewed_at {
            due = due.max(at + expires.saturating_duration_since(at) / 2);
        }
    }
    if due < expires {
        return Some(due);
    }
    if playing {
        return None;
    }
    Some(match renewal.and_then(|r| r.renewed_at) {
        Some(at) => due.max(at + RENEW_RETRY_MAX),
        None => due,
    })
}

/// Adds `fresh` licences to those a track holds (`held`, each running out when `expires` says) and
/// takes out those that ran out by `now`, for the caller to close off the loop's thread (closing a
/// session is a call into Windows): they can decrypt nothing, and closing one does not stop
/// playback (measured). What a song's track does with a renewal's licence, and a live station's
/// streamer with those of its keys (crate::player).
pub(crate) fn keep_fresh<L>(held: &mut Vec<L>, fresh: impl IntoIterator<Item = L>, expires: impl Fn(&L) -> Option<Instant>, now: Instant) -> Vec<L> {
    let (spent, kept) = std::mem::take(held).into_iter().partition(|l| expires(l).is_some_and(|e| e <= now));
    *held = kept;
    held.extend(fresh);
    spent
}

/// The renewals of the licences of the pipelines the loop holds, by their serials
/// ([`Pipeline::serial`]).
struct Renewals {
    margin: Duration,
    /// How long past its licence's end a pipeline that does not play is renewed ([`RENEW_PAST_END`]).
    past_end: Duration,
    by_serial: HashMap<u64, Renewal>,
}

impl Renewals {
    /// When `t`'s licence is renewed next (see [`renew_due`]: on past its end while it does not play);
    /// None when it holds none. Past its end, only within [`RENEW_PAST_END`] of the end, or of the
    /// last time the renewals were hurried ([`Renewals::hurry`]) when that is later: then none, so
    /// renewals that keep failing (no network, a song Apple no longer serves) stop, and the loop sets
    /// no timer for them, until the person comes back or asks for the song.
    fn due(&self, t: &impl Pipeline) -> Option<Instant> {
        let expires = t.licence_expires()?;
        let renewal = self.by_serial.get(&t.serial());
        let due = renew_due(expires, self.margin, renewal, t.is_playing())?;
        let from = renewal.and_then(|r| r.hurried_at).map_or(expires, |at| at.max(expires));
        (due < expires || from.checked_add(self.past_end).is_none_or(|last| due <= last)).then_some(due)
    }

    /// Asks `media` for a fresh licence for `t`, unless one is under way already.
    fn ask<M: Media>(&mut self, media: &M, t: &M::Track) {
        let r = self.by_serial.entry(t.serial()).or_default();
        if !std::mem::replace(&mut r.asked, true) {
            media.renew(t);
        }
    }

    /// The renewal of the pipeline `serial` answered at `now`: `ok` when it brought a licence.
    /// Returns how many failed in a row.
    fn answered(&mut self, serial: u64, ok: bool, now: Instant) -> u32 {
        self.by_serial.entry(serial).or_default().answered(ok, now)
    }

    /// Has the licence of the pipeline `serial` renewed at once, rather than after the pause its last
    /// failure set (a Resume waits for it: [`Awaiting`]), and tried again past its end for
    /// [`RENEW_PAST_END`] from `now` should that fail. One under way is left to answer.
    fn hurry(&mut self, serial: u64, now: Instant) {
        let r = self.by_serial.entry(serial).or_default();
        r.hurried_at = Some(now);
        if !r.asked {
            r.failures = 0;
            r.retry_at = None;
        }
    }

    /// [`Renewals::hurry`] for every pipeline `held` (the person came back to the PC, and the
    /// network that failed the renewals may be back).
    fn hurry_all(&mut self, held: &[Option<u64>], now: Instant) {
        for serial in held.iter().flatten() {
            self.hurry(*serial, now);
        }
    }

    /// Forgets the pipelines that went: only the `held` serials are kept.
    fn keep_only(&mut self, held: &[Option<u64>]) {
        self.by_serial.retain(|serial, _| held.contains(&Some(*serial)));
    }
}

/// Whether a waiting Play waits for speakers (the device check runs) rather than for its song's
/// preparation (which wakes the loop when done): once its song is prepared, and also when that
/// preparation went stale while it waited, so none is running. It is then prepared again only
/// once there are speakers: preparing asks Apple for a license, and speakers can stay away all
/// night.
fn waits_for_speakers(prepared: bool, inflight: bool) -> bool {
    prepared || !inflight
}

/// A place under this many seconds in is the start of a song: a track is built to start there, and
/// a Prefetch that names no later place builds the song from its start.
const FROM_START: f64 = 1.0;

/// Whether a song built or prepared with its audio beginning at `begins_at` seconds
/// ([`Track::begins_at`], [`Prepared::begins_at`]) holds the song from its start. Every song is
/// built so, except the one a new player that takes over mid-song names a place in: that one
/// begins at the segment of the place, and has nothing before it.
pub(crate) fn begins_at_start(begins_at: f64) -> bool {
    begins_at <= 0.0
}

/// Whether a Play of `catalog_id` at `position` starts the track `built` ahead (the pre-built next
/// track, or the warm-up: its song, and where its audio begins) instead of preparing the song
/// again: it is that song, and either it plays from the start (a place under [`FROM_START`] in) of
/// a track that holds the start ([`begins_at_start`]), or the audio at `position` is downloaded or
/// comes with the download's next request (`reaches_position`, asked only then), so that a seek
/// there starts at once or after that one request. This is how a new player takes over from one
/// that plays a song: it has the song built at about the place, and plays it on from the place it
/// is told. A place the build does not reach is prepared as before: waiting for the download to
/// come that far could be slower than preparing it. A track built at a place never reaches its
/// song's start, which it has nothing of.
fn starts_built(built: Option<(&str, f64)>, catalog_id: &str, position: f64, reaches_position: impl FnOnce() -> bool) -> bool {
    built.is_some_and(|(id, begins_at)| id == catalog_id && ((position < FROM_START && begins_at_start(begins_at)) || reaches_position()))
}

/// Whether a song built or prepared ahead (a pre-built next track, or a prepared song), `catalog_id`
/// with its audio beginning at `begins_at` seconds, is kept. One that holds the song's start serves
/// any Play. One built at a place (for a new player that takes over mid-song, or by a Play at a
/// place) has nothing before that place. It is let go once the last Prefetch (`wanted`) wants that
/// song with no place it serves: as the next song, or the one under the cursor, it would be built
/// ahead from there, and play from the middle when a song's end starts it by itself, or when it is
/// played from its start. It stays while that song is named at a place it serves (`named`, see
/// [`first_place`] and [`serves`]), while the Play that waits asks for it at such a place
/// (`waiting`: its song and place), and while nothing wants it: only a Play at or after its place
/// starts from it then.
fn keeps_build(catalog_id: &str, begins_at: f64, wanted: &[String], named: Option<&(String, f64)>, waiting: Option<(&str, f64)>) -> bool {
    begins_at_start(begins_at)
        || named.is_some_and(|(id, place)| id == catalog_id && serves(begins_at, *place))
        || waiting.is_some_and(|(id, place)| id == catalog_id && serves(begins_at, place))
        || !wanted.iter().any(|id| id == catalog_id)
}

/// Whether pointing the builds at `asked` moves them to another output than `was`, the one they went
/// to: only then may what failed to build there be built on the new one. The player tells an engine
/// the output it was told already (as a player that took over a song starts, say): that changes
/// nothing, and the song built for the Play stays built.
fn moves_output(was: Option<&str>, asked: Option<&str>) -> bool {
    was != asked
}

/// The song a Prefetch builds at a place, and the place: the first of `catalog_ids` and `from`, when
/// `from` is a place in it (finite, and past [`FROM_START`]). A new player that takes over from one that
/// plays a song names the place; any other prefetch has none.
fn first_place(catalog_ids: &[String], from: Option<f64>) -> Option<(String, f64)> {
    let place = from.filter(|p| p.is_finite() && *p >= FROM_START)?;
    Some((catalog_ids.first()?.clone(), place))
}

/// The place, in seconds, to prepare `catalog_id` at: the place named for it ([`first_place`]), else
/// its start. A song after the first of a prefetch is never built at a place.
fn prepare_place(named: Option<&(String, f64)>, catalog_id: &str) -> f64 {
    named.filter(|(id, _)| id == catalog_id).map_or(0.0, |(_, place)| *place)
}

/// Whether a preparation whose audio begins at `begins_at` seconds ([`Prepared::begins_at`]) serves
/// a Play at `position`: it does unless the Play is before it, where the track would wait for audio
/// it never gets. A song prepared from its start begins at 0 and serves every place.
pub(crate) fn serves(begins_at: f64, position: f64) -> bool {
    begins_at <= position
}

/// Whether the pre-built next track (its song, and where its audio begins) starts by itself as
/// the current one goes: only after it played to its end, only while the next is still the first
/// wanted song, and only when it holds that song's start ([`begins_at_start`]): a next song starts
/// from 0:00. After a failure the app decides what plays: it shows the failed song stopped, and a
/// song starting by itself would play under it (and Space would then replace it with the failed
/// one).
fn hands_over(end: Option<TrackEnd>, next: Option<(&str, f64)>, first_wanted: Option<&str>) -> bool {
    end == Some(TrackEnd::Ended) && next.is_some_and(|(id, begins_at)| begins_at_start(begins_at) && Some(id) == first_wanted)
}

/// What becomes of the second song built ahead on a loop pass (see the module docs): built after a
/// held first song, so that Next on it is as fast as Space on the held one.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Second {
    /// It stays built.
    Keep,
    /// It is the next song now: the first wanted song plays, or a Play waits for it, and nothing
    /// else is built next (or only that song again, which is let go: the Play took the warm-up's
    /// pipeline instead). It starts by itself as that song ends, as any next song.
    Next,
    /// It is let go.
    LetGo,
}

/// [`Second`] for the second song built ahead, `second`, as of the last Prefetch (`wanted`, and
/// `held`: it said its first song is held), the song built next (`next`), and the song that
/// plays or that a Play waits for (`playing`). It stays while it is the second wanted song and the
/// first is held with nothing playing; it is the next song once the first plays or is waited for
/// (Space on the held song) with nothing else built next; anything else (another song plays, Next
/// started this one, the wanted set moved on) lets it go.
fn second_fate(second: &str, wanted: &[String], held: bool, next: Option<&str>, playing: Option<&str>) -> Second {
    if wanted.get(1).map(String::as_str) != Some(second) {
        return Second::LetGo;
    }
    match playing {
        None if held => Second::Keep,
        Some(id) if wanted.first().map(String::as_str) == Some(id) && next.is_none_or(|n| n == id) => Second::Next,
        _ => Second::LetGo,
    }
}

/// How the playing track's events of one loop pass ended it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum TrackEnd {
    /// It played to its end.
    Ended,
    /// It failed (a media error, or the rest of the song could not be downloaded).
    Failed,
}

/// The wanted ids to start preparing now, in order: not prepared, not in flight, not playing or
/// pre-built, not failed within [`FAILED_BACKOFF`], not held back (`held_back`: a song whose build
/// ahead failed, see [`Outputs::cannot_build`], or one whose preparation went stale while nothing
/// played, see [`run`]), and only as many as free worker slots.
#[allow(clippy::too_many_arguments)]
fn to_prefetch<'a>(
    wanted: &'a [String],
    dwelled: impl Fn(&str) -> bool,
    is_prepared: impl Fn(&str) -> bool,
    inflight: &HashSet<String>,
    live: &[&str],
    failed: &HashMap<String, Instant>,
    held_back: impl Fn(&str) -> bool,
    now: Instant,
    max_workers: usize,
) -> Vec<&'a String> {
    let free = max_workers.saturating_sub(inflight.len());
    wanted
        .iter()
        .filter(|id| dwelled(id) && !is_prepared(id) && !inflight.contains(*id) && !live.contains(&id.as_str()) && !held_back(id))
        .filter(|id| failed.get(*id).is_none_or(|at| now.duration_since(*at) >= FAILED_BACKOFF))
        .take(free)
        .collect()
}

/// What the loop knows of the audio output, and what it has said of it (issue #102).
#[derive(Debug, Default)]
struct Outputs {
    /// Windows has no output, as the last look or a build found: nothing is prepared, built or
    /// warmed ahead until one arrives ([`Outputs::arrived`]).
    away: bool,
    /// The default output as last looked at (its Windows id; None for none): where songs are built
    /// while no output is chosen ([`Outputs::songs`]), as Windows' word keeps it. Windows' word on
    /// the endpoints covers microphones and outputs that are not the default too, so only a word
    /// that moves this, or brings an output back, prepares again what was held back
    /// ([`Outputs::changed`]), and moves what the loop holds ([`follow_output`]).
    default: Option<String>,
    /// The Play that waits was told there is no output ([`Event::NoOutputDevice`]): each Play is told
    /// once, and only a Play is. The app shows the wait until that Play plays, fails or is stopped, or
    /// this engine exits, so a missing output with nothing waiting goes to the log only: the app could
    /// not take the warning back when an output arrives, and would say playback waits when nothing
    /// does.
    told: bool,
    /// Songs whose build ahead failed, for want of an output or any other way, and when: not
    /// prepared or built ahead again for [`UNBUILDABLE_FOR`], or until an output arrives, so a build
    /// that keeps failing cannot ask Apple for a license each time ([`Outputs::forget_failures`]).
    unbuildable: HashMap<String, Instant>,
    /// Songs whose build ahead failed for want of an output while another was there already (the
    /// one it was built on went, and another is the default): built once more, on that one, and
    /// unbuildable if that fails too. Forgotten when an output arrives, as `unbuildable` is, and as
    /// the song's failure is ([`Outputs::forget_failures`]).
    rebuilt: HashSet<String>,
    /// The output the player chose (Command::SetOutput: its Windows id; None for the default).
    chosen: Option<String>,
    /// Windows did not have the chosen output active at the last look: songs are built on the
    /// default output meanwhile ([`Outputs::songs`]).
    chosen_away: bool,
    /// Windows tells the loop when the endpoints change ([`Start::notified`]). Without that, the
    /// chosen output is looked at as each song is built ([`Outputs::before_build`]), and songs go on
    /// Windows' default stream while none is chosen ([`Outputs::songs`]).
    notified: bool,
}

impl Outputs {
    /// Windows has no output: nothing more is done ahead until one arrives.
    fn went_away(&mut self) {
        if !self.away {
            eprintln!("no audio output: nothing is prepared or built ahead until Windows says one arrived");
        }
        self.away = true;
    }

    /// A Play waits and Windows has no output: the app hears it, once for this Play.
    fn play_waits(&mut self, out: &impl Say) {
        self.went_away();
        if !self.told {
            self.told = true;
            out.emit(Event::NoOutputDevice);
        }
    }

    /// An output arrived or became the default: what was held back is prepared and built again.
    /// Whether it had been away.
    fn arrived(&mut self) -> bool {
        self.unbuildable.clear();
        self.rebuilt.clear();
        self.told = false;
        std::mem::replace(&mut self.away, false)
    }

    /// Windows said the endpoints changed, and the default output is `now`: none, and nothing more
    /// is done ahead from here; one that came back or is another than before, and what was held back
    /// is prepared and built again (whether it was). Anything else (a microphone, an output that is
    /// not the default) changes nothing, so it cannot have a song that failed prepared again.
    fn changed(&mut self, now: Option<String>) -> bool {
        let Some(id) = now else {
            self.went_away();
            self.default = None;
            return false;
        };
        let moved = self.away || self.default.as_deref() != Some(id.as_str());
        self.default = Some(id);
        if moved {
            self.arrived();
        }
        moved
    }

    /// The output the player chose, while Windows has it active.
    fn chosen_there(&self) -> Option<String> {
        self.chosen.clone().filter(|_| !self.chosen_away)
    }

    /// Where songs are built now: the chosen output while Windows has it active, else the default
    /// output named by its id, as the loop last heard it from Windows (no call to Windows: a Play
    /// costs no more). Without Windows' word ([`Outputs::notified`]) the loop cannot know where the
    /// default is, so a song goes on Windows' default stream (None) then, which Windows moves by
    /// itself. A song on an output named by its id is never moved by Windows: the loop moves it
    /// ([`follow_output`]).
    fn songs(&self) -> Option<String> {
        self.chosen_there().or_else(|| self.default.clone().filter(|_| self.notified))
    }

    /// Where a live station is built now: the chosen output while Windows has it active, else
    /// Windows' default stream (None). A station cannot be built again from what it holds (its
    /// stream goes on from the live edge), so as the default changes it is left to Windows' own
    /// move, which costs it less silence than being joined again would.
    fn stations(&self) -> Option<String> {
        self.chosen_there()
    }

    /// Points the builds from now on at [`Outputs::songs`] and [`Outputs::stations`]. When that
    /// moves the songs to another output than the one they went to until now (see
    /// [`moves_output`]), what failed to build on the other one may build here. What the loop holds
    /// follows ([`follow_output`]).
    fn aim<M: Media>(&mut self, media: &M) {
        let songs = self.songs();
        let was = media.set_output(songs.clone(), self.stations());
        if moves_output(was.as_deref(), songs.as_deref()) {
            self.unbuildable.clear();
            self.rebuilt.clear();
        }
    }

    /// The player chose `device` (Command::SetOutput): it is looked at once, and songs are built on
    /// it while Windows has it active, on the default output otherwise ([`Outputs::aim`]).
    fn choose<M: Media>(&mut self, media: &M, device: Option<String>) {
        self.chosen_away = device.as_deref().is_some_and(|id| !media.output_active(id));
        self.chosen = device;
        if self.chosen_away {
            eprintln!("the chosen audio output is not active (unplugged, asleep or turned off): songs are built on the default output until Windows says it is back");
        }
        self.aim(media);
    }

    /// Looks again at whether Windows has the chosen output active (it said the endpoints changed,
    /// or a song lost its output), when one is chosen: nothing is asked with none. The caller points
    /// the builds where songs go now ([`Outputs::aim`]): the default output when it went, and it
    /// again when it came back.
    fn look_at_chosen<M: Media>(&mut self, media: &M) {
        let Some(id) = self.chosen.as_deref() else { return };
        let away = !media.output_active(id);
        if away == self.chosen_away {
            return;
        }
        self.chosen_away = away;
        if away {
            eprintln!("the chosen audio output went: songs are built on the default output until Windows says it is back");
        } else {
            eprintln!("the chosen audio output is back: songs are built on it again");
        }
    }

    /// Before a song is built: without Windows' word on the endpoints, the chosen output is looked
    /// at now, so a song is never built on one that went. With it, nothing (the last word holds).
    fn before_build<M: Media>(&mut self, media: &M) {
        if !self.notified {
            self.look_at_chosen(media);
            self.aim(media);
        }
    }

    /// The build ahead of `id` failed (`why`): the song is not prepared or built ahead again until
    /// an output arrives. A failure for want of an output (one that went as the pipeline was built,
    /// see [`is_no_output`]) is the output going away, when Windows has none now (asked only then).
    /// When it has one (headphones went and the speakers are the default now, or the default was
    /// changed), the song is built again on it, once: Windows may not have said so yet, so the loop
    /// asks it where the default is and builds there from now on, and with no word to come the song
    /// would not be built ahead again, and its start would not be gapless.
    fn build_failed<M: Media>(&mut self, id: &str, why: &str, media: &M) {
        if is_no_output(why) {
            if media.output_available() {
                self.changed(media.default_output());
                self.aim(media);
                if self.rebuilt.insert(id.to_string()) {
                    eprintln!("{id} lost its output to another one: building it again there, once");
                    return;
                }
            } else {
                self.went_away();
            }
        }
        self.unbuildable.insert(id.to_string(), Instant::now());
    }

    /// Forgets the songs whose build ahead failed `after` ago or more ([`UNBUILDABLE_FOR`], tests
    /// shorten it), as of `now`: they may be prepared and built ahead again. Returns them.
    fn forget_failures(&mut self, now: Instant, after: Duration) -> Vec<String> {
        let mut forgotten = Vec::new();
        self.unbuildable.retain(|id, at| {
            let keep = now.saturating_duration_since(*at) < after;
            if !keep {
                forgotten.push(id.clone());
            }
            keep
        });
        for id in &forgotten {
            self.rebuilt.remove(id);
        }
        forgotten
    }

    /// Whether the build ahead of `id` failed, and is not tried again yet.
    fn cannot_build(&self, id: &str) -> bool {
        self.unbuildable.contains_key(id)
    }
}

/// A prepared song, as the loop reads it ([`crate::player::Prepared`], or a test's stand-in): what a
/// pipeline is built from.
pub(crate) trait Song {
    /// Where its audio begins, in seconds ([`crate::player::Prepared::begins_at`]).
    fn begins_at(&self) -> f64;
    /// When it was prepared: a preparation past [`PREPARED_TTL`] is not used (its license may lapse).
    fn prepared_at(&self) -> Instant;
    /// How long its stream lookup, license and first bytes took, in milliseconds, for the log.
    fn timings(&self) -> (u64, u64, u64);
    /// When its licence runs out, for the log; None when it has none (the seed).
    fn licence_expires(&self) -> Option<Instant>;
}

/// A built pipeline, as the loop drives it ([`crate::player::Track`], or a test's stand-in).
pub(crate) trait Pipeline {
    /// A licence for its key ([`crate::drm::License`], or a test's stand-in).
    type Licence;
    /// A number of its own, never given to another pipeline of this engine: what a renewal's answer
    /// ([`Msg::Renewed`]) names it by, whatever slot it has moved to meanwhile. One built again on
    /// another output ([`Media::rebuild`]) takes over the serial with the licences, and the one it
    /// replaces is let go at once: a renewal under way for the old one serves the new. One built for
    /// a hand-off ([`Handoff`]) shares the serial with the one that plays until it takes its place.
    fn serial(&self) -> u64;
    /// The output it plays on (its Windows id; None for Windows' default stream): the one it was
    /// built on, and None once that one went while it played ([`Pipeline::output_went`]).
    fn output(&self) -> Option<&str>;
    /// The output it played on went, and Windows moves it to the default output by itself: only for
    /// a live station, which cannot be built again from what it holds.
    fn output_went(&mut self);
    /// Takes the licences `other` holds (a pipeline of the same song, built again from it), so the
    /// one that plays holds them until a hand-off and the one that takes its place after it.
    fn take_licences_from(&mut self, other: &mut Self);
    /// Whether it can be built again on another output from what it holds ([`Media::rebuild`]): not
    /// a live station, whose stream goes on from the live edge, nor the seed.
    fn movable(&self) -> bool;
    /// When the newest licence it holds runs out; None when the loop has none to look after: the
    /// seed warm-up plays with no licence by design, and a live station's streamer renews the
    /// licences of its keys itself (crate::player).
    fn licence_expires(&self) -> Option<Instant>;
    /// Keeps a fresh licence for its key, from a renewal, for as long as it lives.
    fn keep_licence(&mut self, licence: Self::Licence);
    /// A failure after which no song can play that it met on a thread of its own, and its cause,
    /// once: a live station's streamer licensing a key with a sign-in Apple refuses (crate::player).
    /// The loop ends the engine with it, as it does from a preparation or a renewal.
    fn fatal(&mut self) -> Option<(Fatal, anyhow::Error)>;
    /// The song's catalogue id (`seed` for the seed warm-up).
    fn id(&self) -> &str;
    /// Seconds; 0 when unknown.
    fn duration(&self) -> f64;
    /// Where its audio begins, in seconds ([`crate::player::Track::begins_at`]).
    fn begins_at(&self) -> f64;
    /// Whether a seek to `position` starts at once or after the download's next request.
    fn reaches(&self, position: f64) -> bool;
    fn seek(&self, position: f64) -> Result<()>;
    fn set_volume(&self, volume: f64) -> Result<()>;
    fn is_playing(&self) -> bool;
    fn pause(&mut self) -> Result<()>;
    fn resume(&mut self) -> Result<()>;
    fn position(&self) -> f64;
    /// Its events since the last call, without blocking.
    fn poll(&mut self) -> Vec<TrackEvent>;
}

/// What the loop asks of Windows and Apple. The real one is crate::serve's; a test's stands in for
/// the audio output, the pipelines and Apple, and counts what it is asked.
pub(crate) trait Media {
    type Song: Song;
    type Track: Pipeline;
    /// Whether Windows has a default output to play on now.
    fn output_available(&self) -> bool;
    /// The default output's Windows id now; None when there is none.
    fn default_output(&self) -> Option<String>;
    /// Whether Windows has the output with this id active now (see crate::meter::output_active).
    fn output_active(&self, id: &str) -> bool;
    /// Prepares `id` at `position` seconds on a worker: a stream lookup, a license request and the
    /// first bytes. The result comes back to the loop as [`Msg::Prepared`].
    fn prepare(&self, id: String, position: f64);
    /// Builds a pipeline at `position` seconds, playing at once with `autoplay` and paused (preloaded)
    /// without, on the output songs (or, for a live station, stations) are built on now
    /// ([`Media::set_output`]).
    fn start(&self, song: Self::Song, volume: f64, position: f64, autoplay: bool) -> Result<Self::Track>;
    /// Builds `track`'s song again in a new pipeline on the output songs are built on now
    /// ([`Media::set_output`]), at `position` seconds, playing with `autoplay` and paused without, from
    /// what the track holds (crate::player::Track::rebuild): its stream, the bytes it downloaded, its
    /// licences and its serial. No preparation: what a move to another output costs is the build. The
    /// caller lets the old pipeline go. On Err the track is as it was. Only for one that is
    /// [`Pipeline::movable`].
    fn rebuild(&self, track: &mut Self::Track, volume: f64, position: f64, autoplay: bool) -> Result<Self::Track>;
    /// Tears a pipeline down, off the loop's thread.
    fn retire(&self, track: Self::Track);
    /// Keeps a prepared song's encrypted bytes as the seed the next engine warms from.
    fn keep_as_seed(&self, song: &Self::Song);
    /// Songs built from now on (and built again, [`Media::rebuild`]) play on the output `songs`, and
    /// live stations on `stations` (Windows ids; None for Windows' default stream, which Windows
    /// moves by itself as the default changes). Returns the output songs played on until now. The
    /// loop names an output only while Windows has it active ([`Outputs::songs`],
    /// [`Outputs::stations`]).
    fn set_output(&self, songs: Option<String>, stations: Option<String>) -> Option<String>;
    /// The seed to warm from (`seed`, no license: see crate::player::load_seed), when one is kept.
    fn seed(&self) -> Option<Self::Song>;
    /// Takes a fresh licence for `track`'s key in a new session of the same module, on a worker. The
    /// answer comes back to the loop as [`Msg::Renewed`], under the track's serial.
    fn renew(&self, track: &Self::Track);
    /// Lets go of a licence whose pipeline went before its renewal came, off the loop's thread
    /// (closing its session is a call into Windows).
    fn let_go(&self, licence: Licence<Self>);
}

/// The licence type of a [`Media`]'s pipelines.
pub(crate) type Licence<M> = <<M as Media>::Track as Pipeline>::Licence;

/// Where the loop's events go: the engine's stdout ([`crate::outbox::Outbox`]), or a test's list.
pub(crate) trait Say {
    fn emit(&self, ev: Event);
}

pub(crate) enum Msg<S, L> {
    Cmd(Command),
    Prepared(String, Result<S>),
    /// The answer to a renewal ([`Media::renew`]) of the licence of the pipeline with this serial: a
    /// fresh licence for its key, or why there is none.
    Renewed(u64, Result<L>),
    /// A track has engine events to poll.
    Wake,
    /// Windows says the audio endpoints changed: one was added, removed or changed state, or the
    /// default output changed (the endpoint notifications [`prestissimo_bookplayer::watch_devices`]
    /// registers for). The loop looks at the default output again, and at the chosen one.
    Outputs,
}

struct Pending {
    catalog_id: String,
    position: f64,
    /// The song was prepared again at `position` once already, because what was prepared began
    /// after it. Never a second time: a preparation that still begins after the place asked for
    /// would otherwise be prepared again for ever, and each round is a stream lookup, a license
    /// request and the first bytes from Apple.
    reprepared: bool,
    /// It is built paused at `position`, and plays on Resume: the song was paused when a seek to
    /// before where its track's audio began prepared it again (issue #81), or a Pause came before it
    /// was built.
    paused: bool,
}

/// A song whose pipeline lost its output while Windows has another, or that was built again on
/// another output, until it plays again: what the loop did for it (see the pipeline events in
/// [`run`]). Each step is taken once, and a failure after the last goes to the app, so a build that
/// keeps failing cannot loop.
#[derive(Debug, PartialEq)]
enum Rescue {
    /// Built again from what its failed pipeline held, or from what it held as it moved to another
    /// output ([`Media::rebuild`]), under that serial. A failure of that pipeline in any way before it
    /// plays joins the song again.
    Rebuilt(u64),
    /// Joined again at its place, as a Play there is: it could not be built again from what it held
    /// (a live station, a build that failed, or a second failure before it played). Its id, until it
    /// is built.
    Joining(String),
    /// Built from that preparation, under this serial.
    Joined(u64),
}

/// The song that plays moving to another output while the one it plays on is still there (another
/// output chosen, the chosen one back, or another default with the old one still plugged in): its
/// pipeline on the new output, built from what the one that plays holds ([`Media::rebuild`]), paused
/// at a place [`HANDOFF_LEAD`] ahead, while the old one plays on. As the old one reaches that place
/// the new one is started and the old one let go at once (a hand-off), so the silence is the start of
/// a pipeline built paused, as Next's, and no part of the song is skipped or heard twice. Building it
/// again at its place instead played the build's time of it twice, then was silent until the new
/// pipeline played (built in 112 ms and playing 548 ms after the call, measured: about 0.1 s heard
/// twice and 0.4 s of silence).
///
/// The one that plays keeps the licences until the hand-off ([`Pipeline::take_licences_from`]), and
/// both share its serial, so its renewals go on by the one rule. A hand-off is let go when its song no
/// longer plays (a Pause, a Stop, another song, its end), on a seek, when the song moves elsewhere, and
/// when it has not started [`HANDOFF_GRACE`] after the old pipeline should have reached its place (it
/// stalled): the song is then built again at its place, as any move without one. One whose old
/// pipeline says it waits for data short of the place, and has not said it plays again by the next
/// pass, is given up then, rather than after that grace of silence: the old one is silenced and
/// paused, and the song built again at the place it reached. So is one whose pipeline fails as it
/// preloads (the loop reads it on each pass until it starts), or will not start, while the old one
/// plays on.
struct Handoff<T> {
    track: T,
    /// The place it was built at, where it starts.
    at: f64,
    /// When it is given up if it has not started.
    give_up: Instant,
    /// The old pipeline said it waits for data short of the place, and has not said it plays since.
    stalled: bool,
}

impl<T: Pipeline> Handoff<T> {
    /// When the loop looks at it next, `now`, as the one that plays (`playing`) is at its place: as
    /// that reaches the hand-off's place, at least [`HANDOFF_RECHECK`] from now, and at the latest
    /// when it is given up (at once when it stalled).
    fn due(&self, playing: &T, now: Instant) -> Instant {
        if self.stalled {
            return now;
        }
        let left = (self.at - HANDOFF_EARLY - playing.position()).max(0.0);
        (now + Duration::from_secs_f64(left.min(3600.0)).max(HANDOFF_RECHECK)).min(self.give_up)
    }

    /// Whether the one that plays has reached its place.
    fn reached(&self, playing: &T) -> bool {
        playing.position() >= self.at - HANDOFF_EARLY
    }
}

/// The place a song that plays at `at` seconds, of `duration`, is built ahead at for a hand-off
/// ([`Handoff`]): [`HANDOFF_LEAD`] on. None near its end (within [`HANDOFF_TAIL`] of that place), or
/// when its length is not known: it is built again at its place then.
fn handoff_place(at: f64, duration: f64) -> Option<f64> {
    let ahead = at + HANDOFF_LEAD;
    (at.is_finite() && at >= 0.0 && duration > 0.0 && ahead + HANDOFF_TAIL <= duration).then_some(ahead)
}

/// Whether `t`'s licence has run out by `now`: started, it would fail as it decrypts (see the module
/// docs). False for a pipeline whose licence the loop does not look after (the seed, a live station).
fn lapsed(t: &impl Pipeline, now: Instant) -> bool {
    t.licence_expires().is_some_and(|expires| expires <= now)
}

/// A Resume (or a Play that starts the song built for it) of a song whose licence ran out: the PC
/// slept past its end, or its renewals failed while the network was gone. Started, the pipeline
/// would fail as it decrypts, so it stays paused: the app hears the song load, its renewal is asked
/// for at once ([`Renewals::hurry`]), and it starts as the fresh licence comes. After
/// [`Start::lapsed_wait`] ([`LAPSED_WAIT`]) with none, the pipeline is let go and the song prepared
/// again at its place, as a Play there is. A Pause, a Stop or another song ends the wait.
struct Awaiting {
    /// The pipeline that waits ([`Pipeline::serial`]).
    serial: u64,
    /// When it is given up for a preparation.
    give_up: Instant,
}

/// What the loop starts with.
pub(crate) struct Start<T> {
    /// The seed warm-up, started as the engine started, and when.
    pub seed: Option<(T, Instant)>,
    /// The engine exits after this long with nothing to do (`PRESTISSIMO_ENGINE_IDLE_SECS`); None
    /// when it never does (the player's engine with Settings' warm-up on: it stays warm). A limit too
    /// long to add to the clock is none.
    pub idle_limit: Option<Duration>,
    /// The idle limit from a Command::StayWarm that turns staying warm off: the one it was started
    /// with, or 600 s for an engine started to stay warm.
    pub cold_limit: Duration,
    /// How often a playing track's place is reported (`PRESTISSIMO_POSITION_MS`).
    pub position_every: Duration,
    /// The default output as the engine started (its Windows id); None when there was none, so the
    /// seed did not warm.
    pub output: Option<String>,
    /// Windows tells the loop when outputs change ([`Msg::Outputs`]). Without that (the
    /// notifications could not be registered) a Play waiting for an output looks every
    /// [`DEVICE_RECHECK`], as it always did.
    pub notified: bool,
    /// How long before a held pipeline's licence runs out it is renewed ([`RENEW_MARGIN`]; tests
    /// shorten it).
    pub renew_margin: Duration,
    /// How long a Resume of a song whose licence ran out waits for its renewal ([`LAPSED_WAIT`];
    /// tests shorten it).
    pub lapsed_wait: Duration,
    /// How long past its licence's end a pipeline that does not play is renewed ([`RENEW_PAST_END`];
    /// tests shorten it).
    pub renew_past_end: Duration,
    /// How long a song whose build ahead failed is not prepared or built ahead again
    /// ([`UNBUILDABLE_FOR`]; tests shorten it).
    pub unbuildable_for: Duration,
}

/// How the loop ended. It has said `Exiting` already, except for a fatal error, which the caller
/// reports (crate::serve::exit_fatal). The tracks still held are torn down as the process goes.
pub(crate) enum Exit<T> {
    /// It went idle, or was told to shut down.
    Leave(Vec<T>),
    /// No song can play (see crate::fatal): `cause` goes to the log only.
    Fatal { fatal: Fatal, cause: anyhow::Error, tracks: Vec<T> },
}

/// The tracks a loop that ends still holds, in the order they are torn down: a hand-off's pipeline
/// last.
fn tracks<T>(track: Option<T>, next: Option<T>, second: Option<T>, warm_track: Option<T>, handoff: Option<Handoff<T>>) -> Vec<T> {
    track.into_iter().chain(next).chain(second).chain(warm_track).chain(handoff.map(|h| h.track)).collect()
}

/// Builds `id`, prepared, paused where its audio begins, so a Play of it is just "start", on an
/// output that is there. None when it is not built: there is no output (then nothing more is built
/// ahead until one arrives), or the build failed, which [`Outputs::build_failed`] notes.
fn build_ahead<M: Media>(media: &M, prepared: &mut HashMap<String, M::Song>, id: &str, volume: f64, outputs: &mut Outputs) -> Option<M::Track> {
    if !media.output_available() {
        outputs.went_away();
        return None;
    }
    let prep = prepared.remove(id)?;
    outputs.before_build(media);
    // From the start, or from the place it was prepared at (the first song of a new player that
    // takes over mid-song, or the paused song): where its audio begins.
    let at = prep.begins_at();
    match media.start(prep, volume, at, false) {
        Ok(t) => Some(t),
        Err(e) => {
            let why = format!("{e:#}");
            eprintln!("pre-building {id} failed: {why}");
            outputs.build_failed(id, &why, media);
            None
        }
    }
}

/// Builds the pipeline in `slot` again on the output pipelines are built on now, from what it holds
/// ([`Media::rebuild`]), at `position`, playing with `autoplay`; the old one is let go once the new
/// one is built. On Err the slot keeps the old one.
fn rebuild_in<M: Media>(media: &M, slot: &mut Option<M::Track>, volume: f64, position: f64, autoplay: bool) -> Result<()> {
    let Some(t) = slot.as_mut() else { return Ok(()) };
    let new = media.rebuild(t, volume, position, autoplay)?;
    if let Some(old) = slot.replace(new) {
        media.retire(old);
    }
    Ok(())
}

/// Puts what the loop holds on the output songs are built on now, `songs` ([`Outputs::songs`]), and
/// a live station on `stations` ([`Outputs::stations`]), each pipeline built again from what it holds
/// ([`Media::rebuild`]: no preparation, so what a move costs is the build). Called whenever the player
/// names the output and whenever Windows says the endpoints changed; what is on its output already is
/// left as it is, so a burst of Windows' words, or the player naming the output songs are built on
/// already, builds nothing.
///
/// - The song that plays, or is paused: see [`move_song`]. A hand-off under way for another output
///   than `songs` is let go first, and one for `songs` is left to start, unless the output the song
///   plays on went meanwhile: it is built again at the place it holds then, as any song whose output
///   went. A song that plays while its output went, with Windows still naming that output the
///   default (its first word may come before it names another), cannot be built anywhere yet: it is
///   silenced and paused, so its clock holds and Windows' late move of it can neither be heard nor
///   jump it on, and `holding` keeps that it plays. It is built again playing at that place as Windows
///   names another default; should its output come back first, it plays on. Meanwhile it counts as
///   playing: the engine does not idle out under it, a Resume leaves it held, and a seek that prepares
///   it again has it play. A Pause ends the hold, with its volume back, and so does Windows' word that
///   no output is left at all ([`run`]): the song is paused at its place then, and the app hears it.
///   Paused so, on an output that went (`stranded`), a Resume puts it back in the hold. It is
///   stranded no longer once that output is back, or once Windows names another (it moves there,
///   paused, below).
/// - Built ahead (the next song, the second song of a held set, the paused song a held set names):
///   built again there, paused where its audio begins. One that cannot be is let go, and is
///   prepared and built again by the passes that follow.
/// - A licensed warm-up is let go, so that a Play of its song cannot adopt it on the old output: that
///   Play builds the song on the new one. The seed's, silent and never adopted, warms on.
///
/// Returns the song that plays (or is paused), its place, and whether it is paused, when it cannot
/// be built again from what it holds (see [`move_song`]). The caller joins it again there
/// ([`join_again`]), as a Play does, paused for Resume when it was paused, so it never stays on the
/// output it left.
#[allow(clippy::too_many_arguments)]
fn follow_output<M: Media>(
    media: &M,
    songs: Option<&str>,
    stations: Option<&str>,
    volume: f64,
    track: &mut Option<M::Track>,
    handoff: &mut Option<Handoff<M::Track>>,
    plain: &mut Option<(u64, bool)>,
    rescue: &mut Option<Rescue>,
    holding: &mut Option<u64>,
    stranded: &mut Option<u64>,
    next: &mut Option<M::Track>,
    second: &mut Option<M::Track>,
    warm_track: &mut Option<M::Track>,
    warming: &mut Option<(String, Instant)>,
) -> Option<(String, f64, bool)> {
    // A hand-off for another output than songs go to now is let go, and so is one whose song's
    // output went meanwhile: its clock holds, and the song is built again at that place below.
    let lost_under = |h: &mut Handoff<M::Track>| {
        h.track.output() != songs || track.as_ref().and_then(|t| t.output()).is_some_and(|o| !media.output_active(o))
    };
    if let Some(h) = handoff.take_if(lost_under) {
        media.retire(h.track);
    }
    // A song paused on an output that went moves to the output songs go to now, below.
    if track.as_ref().is_some_and(|t| t.output() != songs) {
        *stranded = None;
    }
    // The song is on the output songs go to, and that went: Windows names no other default yet.
    if let Some(t) = track.as_mut().filter(|t| t.movable() && t.output().is_some() && t.output() == songs) {
        let serial = t.serial();
        let gone = t.output().is_some_and(|o| !media.output_active(o));
        if !t.is_playing() && *holding != Some(serial) {
            // Paused there: never started there while it is gone (see [`hold_again`]).
            *stranded = gone.then_some(serial);
        } else if gone && *holding != Some(serial) {
            eprintln!("the output {} plays on went, and Windows names no other yet: holding it at {:.1} s until it does", t.id(), t.position());
            let _ = t.set_volume(0.0);
            let _ = t.pause();
            *holding = Some(serial);
        } else if !gone && *holding == Some(serial) {
            eprintln!("the output {} played on is back: it plays on", t.id());
            let _ = t.set_volume(volume);
            let _ = t.resume();
            *holding = None;
        }
    }
    // The song heard first: its new pipeline starts on threads of its own while the rest is built.
    let target = track.as_ref().map(|t| if t.movable() { songs } else { stations });
    let join_again = match target {
        Some(target) if handoff.is_none() && track.as_ref().is_some_and(|t| t.output() != target) => {
            move_song(media, target, volume, track, handoff, plain, rescue, holding)
        }
        _ => None,
    };
    for slot in [next, second] {
        let Some(t) = slot.as_ref().filter(|t| t.output() != songs) else { continue };
        let (at, movable) = (t.begins_at(), t.movable());
        let moved = movable && rebuild_in(media, slot, volume, at, false).map_err(|e| eprintln!("building ahead again on the output songs are built on now failed: {e:#}")).is_ok();
        if !moved {
            if let Some(t) = slot.take() {
                media.retire(t);
            }
        }
    }
    if let Some(w) = warm_track.take_if(|w| w.id() != "seed" && w.output() != songs) {
        media.retire(w);
        *warming = None;
    }
    join_again
}

/// Moves the song that plays, or is paused, to `target`, from what its pipeline holds, and returns
/// it (its id, place, and whether it is paused) when it must be joined again there instead
/// ([`join_again`]): it cannot be built again from what it holds, or its new pipeline could not be
/// built. Whether the output it plays on is still there is asked here, on a move only.
///
/// - Playing, its output still there: handed over ([`Handoff`]), built there paused a little ahead
///   while it plays on. Near its end, or when that build fails, built again at its place instead.
/// - Playing, its output gone: Windows would move this pipeline to the default by itself a moment
///   after its word, the media engine's clock jumping ahead to catch up (measured: 2 s and more of
///   the song never heard). Its place, as its clock holds it, is read here, at the word; it is
///   silenced and paused, so Windows' late move can neither be heard nor move it on, built again
///   there at once, and let go.
/// - Playing, its hand-off given up as its old pipeline stalled short of the hand-off's place (it
///   waits for data): silenced and paused as for an output that went, so the data that comes during
///   the build is not heard and then heard again from the new pipeline, and built again there.
/// - Paused: built again paused at its place, so Resume starts it at once.
/// - A live station cannot be built again from what it holds: one that plays while its output went,
///   with Windows' default stream to go to (`target` None), is left to Windows' own move, which costs
///   it less than joining it again; any other is joined again.
///
/// A song built again here is marked ([`Rescue::Rebuilt`]) until it plays: should its new pipeline
/// fail before then, in any way, it is joined again at its place rather than the app told of an
/// error. One held paused while its output went (`holding`, see [`follow_output`]) plays.
#[allow(clippy::too_many_arguments)]
fn move_song<M: Media>(
    media: &M,
    target: Option<&str>,
    volume: f64,
    track: &mut Option<M::Track>,
    handoff: &mut Option<Handoff<M::Track>>,
    plain: &mut Option<(u64, bool)>,
    rescue: &mut Option<Rescue>,
    holding: &mut Option<u64>,
) -> Option<(String, f64, bool)> {
    let t = track.as_mut()?;
    // Read first: the place the song is at, as its clock holds it at Windows' word.
    let serial = t.serial();
    let playing = holding.take_if(|s| *s == serial).is_some() || t.is_playing();
    let (at, id) = (t.position(), t.id().to_string());
    let gone = t.output().is_some_and(|o| !media.output_active(o));
    if !t.movable() {
        if playing && gone && target.is_none() {
            eprintln!("{id} plays on: the output it played on went, and Windows moves it to the default output");
            t.output_went();
            return None;
        }
        return Some((id, at, !playing));
    }
    // A hand-off that failed or was given up for this song: built again at its place this time.
    let (plain_move, stalled) = plain.take_if(|(s, _)| *s == serial).map_or((false, false), |(_, stalled)| (true, stalled));
    if playing && !gone && !plain_move {
        if let Some(ahead) = handoff_place(at, t.duration()) {
            match media.rebuild(t, volume, ahead, false) {
                Ok(mut new) => {
                    // The one that plays holds the licences until the hand-off.
                    t.take_licences_from(&mut new);
                    let give_up = Instant::now() + Duration::from_secs_f64(HANDOFF_LEAD) + HANDOFF_GRACE;
                    eprintln!("{id} is built at {ahead:.1} s on the output songs are built on now, paused: it moves there as it reaches that place");
                    *handoff = Some(Handoff { track: new, at: ahead, give_up, stalled: false });
                    return None;
                }
                Err(e) => eprintln!("building {id} ahead on the output songs are built on now failed ({e:#}): building it again at its place"),
            }
        }
    }
    if playing && (gone || stalled) {
        let _ = t.set_volume(0.0);
        let _ = t.pause();
        if gone {
            eprintln!("the output {id} played on went: building it again at {at:.1} s, the place it holds, on the output songs are built on now");
        }
    }
    match rebuild_in(media, track, volume, at, playing) {
        Ok(()) => {
            *rescue = Some(Rescue::Rebuilt(serial));
            None
        }
        Err(e) => {
            // Never left where it is: the player said it plays on the new output.
            eprintln!("moving {id} to the output songs are built on now failed ({e:#}): joining it again there");
            Some((id, at, !playing))
        }
    }
}

/// Joins `catalog_id` again at `position` on the output songs are built on now, as a Play there
/// does: it is prepared afresh ([`prepare_to_play`]), and the [`Pending`] returned builds it once it
/// is prepared, paused for Resume when it was `paused`. The app hears it load only when it played: a
/// paused song stays paused. What a song that cannot be built again from what its pipeline held
/// costs to move: one preparation, as every move did before.
fn join_again<M: Media>(media: &M, out: &impl Say, prepared: &mut HashMap<String, M::Song>, inflight: &mut HashSet<String>, catalog_id: String, position: f64, paused: bool) -> Pending {
    if !paused {
        out.emit(Event::Loading { catalog_id: catalog_id.clone() });
    }
    prepare_to_play(media, prepared, inflight, &catalog_id, position);
    Pending { catalog_id, position, reprepared: false, paused }
}

/// The person plays again a song paused on an output that went, before Windows names another
/// (`stranded`, see [`follow_output`]), or plays the song built ahead there (Next, see
/// Command::Play). Started there, Windows' late move of its pipeline could be heard and jump its
/// clock on, so it goes back in the hold instead (`holding`), silent and paused: it is built again
/// playing at its place as Windows names an output, or plays on should its own come back. The app
/// hears it load, and, with no output at all, that it waits for one.
fn hold_again<T: Pipeline>(t: &mut T, holding: &mut Option<u64>, outputs: &mut Outputs, out: &impl Say) {
    eprintln!("{} is paused on an output that went: held at {:.1} s until Windows names an output to play it on", t.id(), t.position());
    *holding = Some(t.serial());
    let _ = t.set_volume(0.0);
    out.emit(Event::Loading { catalog_id: t.id().to_string() });
    outputs.told = false;
    if outputs.away {
        outputs.play_waits(out);
    }
}

/// Asks for `catalog_id` to be prepared at `position` for the Play that waits for it, unless a
/// preparation of it is under way, or done and of use: one past its time is not used (its licence
/// may lapse), nor one that begins after the place (see [`serves`]). One under way that begins after
/// the place is prepared again there as it comes.
fn prepare_to_play<M: Media>(media: &M, prepared: &mut HashMap<String, M::Song>, inflight: &mut HashSet<String>, catalog_id: &str, position: f64) {
    if prepared.get(catalog_id).is_some_and(|p| p.prepared_at().elapsed() >= PREPARED_TTL || !serves(p.begins_at(), position)) {
        prepared.remove(catalog_id);
    }
    if !prepared.contains_key(catalog_id) && !inflight.contains(catalog_id) {
        inflight.insert(catalog_id.to_string());
        media.prepare(catalog_id.to_string(), position);
    }
}

/// `t`, whose licence ran out, waits paused for the renewal that brings a fresh one (see
/// [`Awaiting`]), which is asked for at once.
fn await_renewal<T: Pipeline>(t: &T, renewals: &mut Renewals, wait: Duration) -> Awaiting {
    let now = Instant::now();
    let ago = t.licence_expires().map_or(0.0, |e| -secs_until(e, now));
    eprintln!("the licence of {} ran out {ago:.0} s ago: it plays once its renewal brings a fresh one", t.id());
    renewals.hurry(t.serial(), now);
    Awaiting { serial: t.serial(), give_up: now + wait }
}

/// Seconds from `now` to `at` (negative once past), for the log.
fn secs_until(at: Instant, now: Instant) -> f64 {
    if at >= now {
        at.duration_since(now).as_secs_f64()
    } else {
        -now.duration_since(at).as_secs_f64()
    }
}

/// Runs the loop until the engine exits. `next_msg` waits for the next message until the time it is
/// given (for ever with None) and gives None when that time came first: the real one reads the
/// engine's channel, and a test's plays a script.
pub(crate) fn run<M: Media, O: Say>(media: &M, out: &O, mut next_msg: impl FnMut(Option<Instant>) -> Option<Msg<M::Song, Licence<M>>>, start: Start<M::Track>) -> Exit<M::Track> {
    let Start { seed, mut idle_limit, cold_limit, position_every, output, notified, renew_margin, lapsed_wait, renew_past_end, unbuildable_for } = start;
    let (mut warm_track, mut warming): (Option<M::Track>, Option<(String, Instant)>) = match seed {
        Some((t, since)) => (Some(t), Some(("seed".to_string(), since))),
        None => (None, None),
    };
    let mut track: Option<M::Track> = None;
    // The next track, built paused with preload while `track` plays.
    let mut next: Option<M::Track> = None;
    // The second wanted song, built paused too while the first is held (see [`Second`]).
    let mut second: Option<M::Track> = None;
    let mut prepared: HashMap<String, M::Song> = HashMap::new();
    let mut inflight: HashSet<String> = HashSet::new();
    let mut wanted: Vec<String> = Vec::new();
    // The place in the first wanted song that the last Prefetch named, for a new player that takes
    // over mid-song (see [`first_place`]): the song is prepared and built there.
    let mut wanted_from: Option<(String, f64)> = None;
    // The last Prefetch said its first song is held (`held`): the app has that song paused with no
    // track and nothing plays, and the song after it is built too.
    let mut held = false;
    // When each wanted id first became wanted (for the dwell).
    let mut wanted_since: HashMap<String, Instant> = HashMap::new();
    let mut pending: Option<Pending> = None;
    let mut volume = 1.0f64;
    let mut last_active = Instant::now();
    let mut next_position = Instant::now();
    let mut last_device_check = Instant::now() - DEVICE_RECHECK;
    let mut outputs = Outputs { notified, ..Outputs::default() };
    if output.is_none() {
        outputs.went_away();
    }
    outputs.default = output;
    // Songs go on the default output named by its id from the first build on (no output chosen yet:
    // the player names its saved one in its first command, when it has one).
    outputs.aim(media);
    let mut play_asked = Instant::now();
    // The serial of the track built paused for a song paused before it was built (see Command::Pause
    // and Command::Seek), until its Resume: that Resume starts its first audio.
    let mut built_paused: Option<u64> = None;
    let mut auto_advanced: Option<(String, Instant)> = None;
    let mut failed: HashMap<String, Instant> = HashMap::new();
    // Warm-up: the song being warmed (and when it was asked for), its silent pipeline, and
    // whether this process is warm already.
    let mut warm = false;
    // A Warm the app asked for while the seed warm-up ran: answered when the seed is done.
    let mut warm_asked: Option<String> = None;
    // The renewals of the held pipelines' licences (see the module docs).
    let mut renewals = Renewals { margin: renew_margin, past_end: renew_past_end, by_serial: HashMap::new() };
    // The player named the output, or Windows said the endpoints changed: what the loop holds goes
    // where songs are built now, after this pass's message (see [`follow_output`]).
    let mut follow = false;
    // The place of the song that plays as last read (its serial, and seconds): where it is built
    // again should its pipeline fail, if the failed one cannot say.
    let mut place: Option<(u64, f64)> = None;
    // What was done for the song whose pipeline lost its output, or was built again on another
    // output, until it plays (see [`Rescue`]).
    let mut rescue: Option<Rescue> = None;
    // The song that plays moving to another output while the one it plays on is still there (see
    // [`Handoff`]).
    let mut handoff: Option<Handoff<M::Track>> = None;
    // The serial of a song whose hand-off failed or was given up: it is built again at its place on
    // its next move instead, and whether its old pipeline stalled (it is silenced and paused first).
    let mut plain: Option<(u64, bool)> = None;
    // The serial of the song held paused while its output went and Windows named no other default
    // yet: it plays, and is built again playing as Windows names one (see [`follow_output`]).
    let mut holding: Option<u64> = None;
    // The serial of the song paused on an output that went, before Windows names another to build it
    // on (a Pause ended its hold, or Windows named no output at all): a Resume puts it back in the
    // hold, never starts it there (see [`hold_again`]).
    let mut stranded: Option<u64> = None;
    // A Resume of a song whose licence ran out, waiting for the renewal (see [`Awaiting`]).
    let mut awaiting: Option<Awaiting> = None;
    // The app asked for a song to play (a Play or a Resume), or said the person came back to the PC,
    // since the loop last joined a song again by itself: a failure of the song that plays for a
    // licence that ran out joins it again at its place rather than going to the app. Once per ask,
    // so a licence that runs out at once (a clock far off, say) cannot loop.
    let mut lapse_rescue = false;
    // Wanted songs whose preparation went stale, or whose build ahead failed long enough ago to be
    // tried again, while nothing played or waited: not prepared again until the next Prefetch, Play
    // or Resume. An engine that stays up under a paused song (Settings' warm-up) would otherwise ask
    // Apple for their licences again every ten minutes for as long as it waits.
    let mut went_stale: HashSet<String> = HashSet::new();
    // The serials of the pipelines the loop held as the person last came back to the PC
    // (Command::PersonBack): sleep or hibernation may have taken the protected media path they were
    // built on. One of them that fails in any way as it is resumed or started, or while it waits, is
    // joined again at its place (built again, for one built ahead) rather than told as an error, once:
    // its serial goes as it is, and the pipeline built in its place has another (see `again` below).
    let mut back: HashSet<u64> = HashSet::new();
    // The song's pipeline failed and is joined again at its place (its serial, why, and whether it
    // played), after the pass's message and before its pipeline events go anywhere: for a licence that
    // ran out as it played on, once per ask (see `lapse_rescue`), or in any way when it was held as the
    // person came back (see `back`). One set late in a pass (a song that started by itself at the end
    // of another) is taken on the next pass, which then waits for nothing.
    let mut again: Option<(u64, String, bool)> = None;

    loop {
        // Sleep until a message or the earliest timer (see Timers::at).
        let playing = track.as_ref().is_some_and(|t| t.is_playing());
        // A song held silent while its output went plays, for the app (see [`follow_output`]): it keeps
        // the engine as busy as one that plays, so the engine never idles out under it.
        let held_song = track.as_ref().is_some_and(|t| holding == Some(t.serial()));
        let now = Instant::now();
        // A paused song that waits to be built (for a seek, see Command::Seek) keeps it no busier than
        // a paused track would: nothing waits to play.
        let busy = playing || held_song || pending.as_ref().is_some_and(|q| !q.paused) || awaiting.is_some() || !inflight.is_empty() || warming.is_some();
        // While nothing keeps the engine busy, nothing is renewed for after its idle exit. A limit too
        // long to add to the clock is none.
        let idle_at = if busy { None } else { idle_limit.and_then(|limit| last_active.checked_add(limit)) };
        let renew_dues = [&track, &next, &second, &warm_track].into_iter().flatten().filter_map(|t| renewals.due(t)).filter(|due| idle_at.is_none_or(|idle| *due < idle));
        let timers = Timers::at(
            now,
            playing,
            next_position,
            // Told of outputs by Windows, a Play waiting for one sets no timer: the notification wakes
            // the loop. Nor does a paused song: nothing waits to play it, and Resume looks at once.
            pending
                .as_ref()
                .filter(|q| !notified && !q.paused)
                .map(|p| waits_for_speakers(prepared.contains_key(&p.catalog_id), inflight.contains(&p.catalog_id))),
            last_device_check,
            wanted_since
                .iter()
                .filter(|(id, _)| !prepared.contains_key(*id) && !inflight.contains(*id))
                .map(|(_, since)| *since + DWELL),
            warming.as_ref().map(|(_, asked)| *asked),
            // With no idle limit nothing idles out: as busy as a playing engine, for the idle timer.
            idle_at.is_none(),
            idle_at.unwrap_or(now),
            renew_dues,
        );
        let timers = Timers {
            handoff: handoff.as_ref().zip(track.as_ref()).map(|(h, t)| h.due(t, now)),
            lapse: awaiting.as_ref().map(|a| a.give_up),
            ..timers
        };
        let msg = if again.is_some() { Some(Msg::Wake) } else { next_msg(timers.earliest()) };

        match msg {
            Some(Msg::Cmd(cmd)) => {
                // The person coming back asks nothing of the engine: it does not hold off its idle
                // exit (with Settings' warm-up off), as a window gaining focus did not before.
                if cmd != Command::PersonBack {
                    last_active = Instant::now();
                }
                match cmd {
                    Command::Play { catalog_id, position } => {
                        // The user's choice wins over any warm-up. Playing the very song being
                        // warmed adopts its pipeline (real volume, from 0:00); any other song
                        // tears the warm-up down off this thread and its own pipeline finishes
                        // warming the protected path.
                        let position = position.unwrap_or(0.0).max(0.0);
                        // The app's own choice: whatever the loop did for a song that lost its output
                        // is over, and this Play's song gets the same help should its output go, or
                        // its licence run out as it plays. The wanted songs held back while nothing
                        // played may be prepared again.
                        rescue = None;
                        lapse_rescue = true;
                        went_stale.clear();
                        // A held song is held no longer: a song plays now. A Play of a song after it
                        // (Next) leaves it, and any song before the one played, behind: they are not
                        // prepared again before the app's Prefetch names what comes next.
                        if std::mem::take(&mut held) {
                            if let Some(i) = wanted.iter().position(|id| *id == catalog_id).filter(|i| *i > 0) {
                                wanted.drain(..i);
                                wanted_from = None;
                                wanted_since.retain(|id, _| wanted.contains(id));
                            }
                        }
                        // A seed warm-up (silent, no license: it can never become the user's
                        // song) keeps warming the path alongside the song's preparation and
                        // retires itself; a licensed warm-up is adopted or torn down.
                        let seed_warming = warm_track.as_ref().is_some_and(|w| w.id() == "seed");
                        if !seed_warming {
                            warming = None;
                        }
                        let adopt = warm_track
                            .as_ref()
                            .is_some_and(|w| starts_built(Some((w.id(), w.begins_at())), &catalog_id, position, || w.reaches(position)));
                        if adopt {
                            let mut w = warm_track.take().expect("checked above");
                            // It plays at volume 0: moved to the place first (from the start, or from
                            // the place a new player takes over at), and heard only once it is there.
                            match w.seek(if position < FROM_START { 0.0 } else { position }) {
                                Ok(()) => {
                                    if let Some(old) = track.take() {
                                        media.retire(old);
                                    }
                                    out.emit(Event::Loading { catalog_id: catalog_id.clone() });
                                    play_asked = Instant::now();
                                    let _ = w.set_volume(volume);
                                    if !w.is_playing() {
                                        let _ = w.resume();
                                    }
                                    track = Some(w);
                                    pending = None;
                                    continue;
                                }
                                // Not in the place it should be: it is not played from the wrong one,
                                // and the song is prepared at the place below, as without a warm-up.
                                Err(e) => {
                                    eprintln!("the warm-up could not move to {position:.1} s: {e:#}; preparing {catalog_id} there");
                                    media.retire(w);
                                }
                            }
                        }
                        if !seed_warming {
                            if let Some(w) = warm_track.take() {
                                media.retire(w);
                            }
                        }
                        let just_advanced = auto_advanced
                            .as_ref()
                            .is_some_and(|(id, at)| id == &catalog_id && at.elapsed() < AUTO_ADVANCE_GRACE);
                        let is_current = track.as_ref().is_some_and(|t| t.id() == catalog_id);
                        let advanced = just_advanced && is_current && position < FROM_START;
                        // The second song built ahead (see [`Second`]) starts this Play when the next
                        // one does not (Next while a song is held): they change places, and the held
                        // song is let go at the end of the pass.
                        if !advanced
                            && !next.as_ref().is_some_and(|n| n.id() == catalog_id)
                            && second.as_ref().is_some_and(|s| starts_built(Some((s.id(), s.begins_at())), &catalog_id, position, || s.reaches(position)))
                        {
                            std::mem::swap(&mut next, &mut second);
                        }
                        // The song built ahead starts this Play when it is that song at a place it
                        // reaches, and it moves there first (a new player taking over mid-song): one
                        // that cannot is let go, and the song is prepared at the place below.
                        let mut start_next = false;
                        if !advanced && next.as_ref().is_some_and(|n| starts_built(Some((n.id(), n.begins_at())), &catalog_id, position, || n.reaches(position))) {
                            // A Play from the start of a track built from the start starts it where it
                            // was built to start; any other is moved to the Play's place.
                            let moved = next.as_ref().map_or(Ok(()), |n| if position < FROM_START && begins_at_start(n.begins_at()) { Ok(()) } else { n.seek(position) });
                            match moved {
                                Ok(()) => start_next = true,
                                Err(e) => {
                                    eprintln!("the song built ahead could not move to {position:.1} s: {e:#}; preparing {catalog_id} there");
                                    if let Some(n) = next.take() {
                                        media.retire(n);
                                    }
                                }
                            }
                        }
                        if advanced {
                            // The TUI's auto-advance for the track we already started: keep it,
                            // playing (a Pause in between is undone by this Play, which would
                            // otherwise get no answer at all). One held while its output went plays,
                            // for the app, and stays held (see Command::Resume), and one paused on an
                            // output that went goes back in the hold.
                            auto_advanced = None;
                            if let Some(t) = track.as_mut().filter(|t| stranded == Some(t.serial())) {
                                stranded = None;
                                hold_again(t, &mut holding, &mut outputs, out);
                            } else if let Some(t) = track.as_mut().filter(|t| !t.is_playing() && holding != Some(t.serial())) {
                                if awaiting.as_ref().is_some_and(|a| a.serial == t.serial()) {
                                    // It started by itself onto a licence that ran out, and waits for
                                    // the renewal that brings a fresh one (see [`Awaiting`]): it plays
                                    // then, never on the licence that ran out.
                                } else if lapsed(t, Instant::now()) {
                                    // A Pause in between ended that wait: this Play waits again.
                                    awaiting = Some(await_renewal(t, &mut renewals, lapsed_wait));
                                } else if let Err(e) = t.resume() {
                                    if back.contains(&t.serial()) {
                                        // Held as the person came back: joined again at its place.
                                        again = Some((t.serial(), format!("resume: {e:#}"), true));
                                    } else {
                                        out.emit(Event::Error { catalog_id: Some(t.id().to_string()), message: format!("resume: {e:#}"), fatal: false });
                                    }
                                }
                            }
                        } else if start_next {
                            // Skipping to the pre-built next track: just start it (at the place it
                            // was moved to above). One built ahead on an output that went, as the
                            // song held or paused there is (Windows names no other output yet, or
                            // none at all), is never started there: it goes in the hold instead (see
                            // [`hold_again`]). Whether its output went is asked only then.
                            let gone = (outputs.away || track.as_ref().is_some_and(|t| holding == Some(t.serial()) || stranded == Some(t.serial())))
                                && next.as_ref().is_some_and(|n| n.movable() && n.output().is_some_and(|o| !media.output_active(o)));
                            if !gone {
                                out.emit(Event::Loading { catalog_id: catalog_id.clone() });
                            }
                            play_asked = Instant::now();
                            // Start the new track first; the old one is silenced and torn down
                            // off this thread (its shutdown can block for half a second).
                            let old = track.take();
                            if let Some(o) = &old {
                                let _ = o.set_volume(0.0);
                            }
                            track = next.take();
                            let resumed = match track.as_mut() {
                                Some(t) if gone => {
                                    hold_again(t, &mut holding, &mut outputs, out);
                                    Ok(())
                                }
                                // Its licence ran out (the PC slept past its end, say): it starts once
                                // its renewal brings a fresh one (see [`Awaiting`]).
                                Some(t) if lapsed(t, Instant::now()) => {
                                    awaiting = Some(await_renewal(t, &mut renewals, lapsed_wait));
                                    Ok(())
                                }
                                t => t.map_or(Ok(()), |t| t.resume()),
                            };
                            if let Some(o) = old {
                                media.retire(o);
                            }
                            if let Err(e) = resumed {
                                match track.as_ref().map(|t| t.serial()).filter(|s| back.contains(s)) {
                                    // Held as the person came back: joined again at its place.
                                    Some(serial) => again = Some((serial, format!("{e:#}"), true)),
                                    None => {
                                        out.emit(Event::Error { catalog_id: Some(catalog_id), message: format!("{e:#}"), fatal: false });
                                        track = None;
                                    }
                                }
                            }
                            pending = None;
                        } else {
                            if let Some(t) = track.take() {
                                media.retire(t); // stop what was playing, without waiting for its teardown
                            }
                            // The song built ahead, when it is this one and could not start this Play
                            // (it does not reach the place), is let go: it would go on downloading
                            // beside the preparation at the place.
                            if next.as_ref().is_some_and(|n| n.id() == catalog_id) {
                                if let Some(n) = next.take() {
                                    media.retire(n);
                                }
                            }
                            out.emit(Event::Loading { catalog_id: catalog_id.clone() });
                            play_asked = Instant::now();
                            prepare_to_play(media, &mut prepared, &mut inflight, &catalog_id, position);
                            pending = Some(Pending { catalog_id, position, reprepared: false, paused: false });
                            // This Play hears for itself that it waits for an output.
                            outputs.told = false;
                            last_device_check = Instant::now() - DEVICE_RECHECK;
                        }
                    }
                    Command::Pause => {
                        // A song held while its output went is the person's to pause: it is built
                        // again paused as Windows names another default, or stays where it is should
                        // its output come back first. Either way it has its volume back (the hold
                        // silenced it), so its Resume is heard once it is there; paused, nothing is
                        // heard meanwhile. Until then it sits on an output that went (`stranded`).
                        let held = holding.take();
                        // A Resume that waited for its licence's renewal waits no more.
                        awaiting = None;
                        if let Some(t) = track.as_mut() {
                            match t.pause() {
                                Ok(()) => out.emit(Event::Paused { catalog_id: t.id().to_string(), position: t.position() }),
                                Err(e) => out.emit(Event::Error { catalog_id: Some(t.id().to_string()), message: format!("pause: {e:#}"), fatal: false }),
                            }
                            if held == Some(t.serial()) {
                                let _ = t.set_volume(volume);
                                stranded = Some(t.serial());
                            }
                        } else if let Some(q) = pending.as_mut() {
                            // A song not built yet (a Play's, or one a seek prepares again, below) is
                            // built paused, so no sound gets out, and the app hears it paused at its
                            // place: the app may not have heard it load yet, and takes it as playing.
                            q.paused = true;
                            out.emit(Event::Paused { catalog_id: q.catalog_id.clone(), position: q.position });
                        }
                    }
                    Command::Resume => {
                        // As a Play: a licence that runs out as the song plays on joins it again, and
                        // the wanted songs held back while nothing played may be prepared again.
                        lapse_rescue = true;
                        went_stale.clear();
                        // A song held while its output went plays, for the app, and stays held:
                        // started there, silenced, Windows' late move of it could jump it on. It is
                        // built again playing as Windows names another default (see [`follow_output`]).
                        // One paused on an output that went goes back in the hold, for the same reason.
                        if let Some(t) = track.as_mut().filter(|t| stranded == Some(t.serial())) {
                            stranded = None;
                            hold_again(t, &mut holding, &mut outputs, out);
                            play_asked = Instant::now();
                        } else if let Some(t) = track.as_mut().filter(|t| holding != Some(t.serial())) {
                            // A track built paused (for a Pause or a seek before it was built) first
                            // plays now: its first audio is timed from here.
                            if built_paused.take() == Some(t.serial()) {
                                play_asked = Instant::now();
                            }
                            if !t.is_playing() && lapsed(t, Instant::now()) {
                                // Its licence ran out (the PC slept past its end, say): started, it
                                // would fail as it decrypts. The app hears it load, and it plays once
                                // its renewal brings a fresh licence (see [`Awaiting`]).
                                out.emit(Event::Loading { catalog_id: t.id().to_string() });
                                play_asked = Instant::now();
                                awaiting = Some(await_renewal(t, &mut renewals, lapsed_wait));
                            } else if let Err(e) = t.resume() {
                                if back.contains(&t.serial()) {
                                    // Held as the person came back (sleep may have taken what it was
                                    // built on): joined again at its place, playing, below.
                                    again = Some((t.serial(), format!("resume: {e:#}"), true));
                                } else {
                                    out.emit(Event::Error { catalog_id: Some(t.id().to_string()), message: format!("resume: {e:#}"), fatal: false });
                                }
                            }
                        } else if let Some(q) = pending.as_mut().filter(|q| q.paused) {
                            // A paused song not built yet plays once it is built, as from a Play: the
                            // app hears it load, and that it waits for an output.
                            q.paused = false;
                            out.emit(Event::Loading { catalog_id: q.catalog_id.clone() });
                            play_asked = Instant::now();
                            outputs.told = false;
                            last_device_check = Instant::now() - DEVICE_RECHECK;
                        }
                    }
                    Command::Seek { position } => {
                        let position = position.max(0.0);
                        // A hand-off was built for the place the song was at: it goes, and the song
                        // moves again from the place sought (see [`follow_output`]).
                        if let Some(h) = handoff.take() {
                            media.retire(h.track);
                            follow = true;
                        }
                        // A track built at a place (a take-over's, or a Play's at a place) has nothing
                        // before where its audio begins: its download goes forward from there, so a
                        // seek before that would wait for audio it never gets (issue #81). The song is
                        // prepared again at the place, as a Play there is, and the track goes. A song
                        // that played plays from the place once built; a paused one is built there
                        // paused, so Resume plays it from there at once. A song held silent while its
                        // output went plays, for the app: it is prepared again to play, and the app
                        // hears it load.
                        if let Some(t) = track.take_if(|t| !serves(t.begins_at(), position)) {
                            let held = holding.take_if(|s| *s == t.serial()).is_some();
                            let (catalog_id, paused) = (t.id().to_string(), !t.is_playing() && !held);
                            eprintln!("{catalog_id} was built from {:.1} s, and a seek asks for {position:.1} s: preparing it again there", t.begins_at());
                            media.retire(t);
                            if !paused {
                                out.emit(Event::Loading { catalog_id: catalog_id.clone() });
                                play_asked = Instant::now();
                            }
                            prepare_to_play(media, &mut prepared, &mut inflight, &catalog_id, position);
                            pending = Some(Pending { catalog_id, position, reprepared: false, paused });
                            outputs.told = false;
                            last_device_check = Instant::now() - DEVICE_RECHECK;
                        } else if let Some(t) = track.as_ref() {
                            if let Err(e) = t.seek(position) {
                                out.emit(Event::Error { catalog_id: Some(t.id().to_string()), message: format!("seek: {e:#}"), fatal: false });
                            }
                        } else if let Some(q) = pending.as_mut() {
                            // No track yet (the song a seek prepares again, say): it starts at the
                            // new place once built, and is prepared again there when what is
                            // prepared, or under way, begins after it.
                            q.position = position;
                            q.reprepared = false;
                            prepare_to_play(media, &mut prepared, &mut inflight, &q.catalog_id, position);
                        }
                    }
                    Command::SetOutput { device } => {
                        // Built on from now on while Windows has it active, on the default otherwise,
                        // and what the loop holds goes there below (see [`follow_output`]); the output
                        // songs are built on already changes nothing.
                        outputs.choose(media, device);
                        follow = true;
                    }
                    Command::SetVolume { volume: v } => {
                        volume = v.clamp(0.0, 1.0);
                        // A song held while its output went stays silent: it has the new volume once
                        // it plays again, or is paused.
                        for t in track.iter().filter(|t| holding != Some(t.serial())).chain(next.iter()).chain(second.iter()) {
                            let _ = t.set_volume(volume);
                        }
                    }
                    Command::Stop => {
                        if let Some(t) = track.take() {
                            media.retire(t);
                        }
                        pending = None;
                        rescue = None;
                        awaiting = None;
                    }
                    Command::Prefetch { catalog_ids, from, held: holds } => {
                        // The wanted songs held back while nothing played may be prepared again.
                        went_stale.clear();
                        // Radio is prepared on Play only: a live window moves on, and a prepared
                        // one would start behind it.
                        wanted = catalog_ids.into_iter().filter(|id| !crate::apple::radio::is_radio_id(id)).collect();
                        // A new player taking over mid-song names the place its first song is built at.
                        wanted_from = first_place(&wanted, from);
                        // A take-over names a place and holds nothing: only its song is built.
                        held = holds && !wanted.is_empty();
                        // The song held is the one this engine still plays: the app took it for lost
                        // (it went quiet after an error), and the report that says it plays is on its
                        // way. The set is the songs after it, as the app sends once that report comes,
                        // so the song built next stays built and starts by itself as this one ends.
                        if held && track.as_ref().is_some_and(|t| wanted.first().is_some_and(|first| *first == t.id())) {
                            wanted.remove(0);
                            wanted_from = None;
                            held = false;
                        }
                        let now = Instant::now();
                        wanted_since.retain(|id, _| wanted.contains(id));
                        for id in &wanted {
                            wanted_since.entry(id.clone()).or_insert(now);
                        }
                        // The song built next is the one after the song held now (the app stopped a
                        // song as it loaded, or lost it to an error, and holds it paused): it stays
                        // built, as the second, while the held song is built as the next.
                        if held
                            && second.is_none()
                            && track.is_none()
                            && pending.is_none()
                            && next.as_ref().is_some_and(|n| wanted.get(1).map(String::as_str) == Some(n.id()) && begins_at_start(n.begins_at()))
                        {
                            second = next.take();
                        }
                        // No longer first, or built at a place this Prefetch does not name (see
                        // [`keeps_build`]): torn down off this thread (a teardown can block). A song
                        // prepared at such a place goes below, before anything is built from it.
                        if next.as_ref().is_some_and(|n| wanted.first().map(String::as_str) != Some(n.id()) || !keeps_build(n.id(), n.begins_at(), &wanted, wanted_from.as_ref(), None)) {
                            if let Some(n) = next.take() {
                                media.retire(n);
                            }
                        }
                    }
                    // Radio is never warmed (as never prefetched): warming would license its
                    // stream and start it, muted, without the user asking.
                    Command::Warm { catalog_id } if crate::apple::radio::is_radio_id(&catalog_id) => {}
                    Command::Warm { catalog_id } => {
                        if warm {
                            out.emit(Event::Warmed { catalog_id, ms: 0 });
                        } else if warming.as_ref().is_some_and(|(id, _)| id == "seed") {
                            warm_asked = Some(catalog_id);
                        } else if warming.is_none() && track.is_none() && pending.is_none() {
                            // With no output a warm-up could not play, and its song is not licensed
                            // for nothing: the seed warms once one arrives.
                            if outputs.away || !media.output_available() {
                                outputs.went_away();
                            } else {
                                if !prepared.contains_key(&catalog_id) && !inflight.contains(&catalog_id) {
                                    inflight.insert(catalog_id.clone());
                                    media.prepare(catalog_id.clone(), 0.0);
                                }
                                warming = Some((catalog_id, Instant::now()));
                            }
                        }
                    }
                    Command::PersonBack => {
                        // The PC may have slept: the licences that ran out or came due meanwhile are
                        // renewed on this pass (the timers the loop slept on do not count the time the
                        // PC slept), a renewal that failed is tried again now (the network may be
                        // back), and a song whose licence ran out that fails as it plays on is joined
                        // again at its place.
                        let held = [&track, &next, &second].map(|t| t.as_ref().map(|t| t.serial()));
                        renewals.hurry_all(&held, Instant::now());
                        lapse_rescue = true;
                        // What it holds now is joined again at its place, once, should it fail (see
                        // `back`).
                        back = held.into_iter().flatten().collect();
                    }
                    Command::StayWarm { on } => {
                        // Settings' warm-up, changed while this engine runs: on, it never idles out;
                        // off, it exits after its limit with nothing playing, counted from now.
                        idle_limit = (!on).then_some(cold_limit);
                        if on {
                            eprintln!("staying warm: no idle exit");
                        } else {
                            eprintln!("no longer staying warm: exiting after {} s with nothing playing", cold_limit.as_secs());
                        }
                    }
                    Command::Shutdown => {
                        // Silence first: the app is gone (or quitting), and tearing a protected
                        // pipeline down can take a while. Muting is immediate.
                        for t in [&track, &next, &second, &warm_track].into_iter().flatten().chain(handoff.as_ref().map(|h| &h.track)) {
                            let _ = t.set_volume(0.0);
                        }
                        out.emit(Event::Exiting { reason: "shutdown".into() });
                        return Exit::Leave(tracks(track, next, second, warm_track, handoff));
                    }
                }
            }
            Some(Msg::Prepared(id, r)) => {
                inflight.remove(&id);
                match r {
                    Ok(p) => {
                        failed.remove(&id);
                        media.keep_as_seed(&p);
                        let (lookup_ms, license_ms, bytes_ms) = p.timings();
                        let lasts = p.licence_expires().map(|e| format!("; its licence runs out in {:.0} s", secs_until(e, Instant::now()))).unwrap_or_default();
                        eprintln!("prepared {id}: lookup {lookup_ms} ms, license {license_ms} ms, bytes {bytes_ms} ms{lasts}");
                        // A Play waits for it at a place before where it begins (it was prepared for a
                        // later place, and the Play came at an earlier one): prepared again at the Play's.
                        let again = pending.as_ref().filter(|q| q.catalog_id == id && !q.reprepared && !serves(p.begins_at(), q.position)).map(|q| q.position);
                        let waiting = pending.as_ref().map(|q| (q.catalog_id.as_str(), q.position));
                        if let Some(position) = again {
                            eprintln!("{id} was prepared from {:.1} s, after the {position:.1} s that is asked for: preparing it again there", p.begins_at());
                            if let Some(q) = pending.as_mut() {
                                q.reprepared = true;
                            }
                            inflight.insert(id.clone());
                            media.prepare(id, position);
                        } else if !keeps_build(&id, p.begins_at(), &wanted, wanted_from.as_ref(), waiting) {
                            // Prepared at a place, and its song is wanted from its start now: let go,
                            // and prepared again from its start below.
                            eprintln!("{id} was prepared from {:.1} s, and is wanted from its start now: letting it go", p.begins_at());
                        } else {
                            if !pending.as_ref().is_some_and(|q| q.catalog_id == id) {
                                out.emit(Event::Prefetched { catalog_id: id.clone() });
                            }
                            prepared.insert(id, p);
                        }
                    }
                    Err(e) => {
                        failed.insert(id.clone(), Instant::now());
                        // Whatever the song: no song can play now (a Play, a prefetch or a
                        // warm-up found it out alike).
                        if let Some(f) = fatal_of(&e).cloned() {
                            return Exit::Fatal { fatal: f, cause: e, tracks: tracks(track, next, second, warm_track, handoff) };
                        }
                        // A warm-up whose song cannot be prepared is over (it used to keep the
                        // engine from ever idling out).
                        if warming.as_ref().is_some_and(|(w, _)| *w == id) {
                            eprintln!("warm-up {id} failed: {e:#}");
                            warming = None;
                        }
                        if pending.as_ref().is_some_and(|q| q.catalog_id == id) {
                            pending = None;
                            out.emit(Event::Error { catalog_id: Some(id), message: format!("{e:#}"), fatal: false });
                        } else {
                            eprintln!("prefetch {id} failed: {e:#}");
                        }
                    }
                }
            }
            Some(Msg::Renewed(serial, r)) => {
                let now = Instant::now();
                // A sign-in Apple refuses (or any other cause no song can play with): the engine ends and
                // the app is told why, as from a preparation, rather than the song playing on to a
                // decrypt error once its licence runs out.
                if let Some(fatal) = r.as_ref().err().and_then(fatal_of).cloned() {
                    let cause = r.err().expect("checked above");
                    eprintln!("renewing a licence failed for good: {cause:#}");
                    return Exit::Fatal { fatal, cause, tracks: tracks(track, next, second, warm_track, handoff) };
                }
                match [track.as_mut(), next.as_mut(), second.as_mut(), warm_track.as_mut()].into_iter().flatten().find(|t| t.serial() == serial) {
                    // Its pipeline went meanwhile: the licence goes too, closed off this thread.
                    None => {
                        if let Ok(licence) = r {
                            media.let_go(licence);
                        }
                    }
                    Some(t) => match r {
                        Ok(licence) => {
                            t.keep_licence(licence);
                            renewals.answered(serial, true, now);
                            let left = t.licence_expires().map_or(0.0, |e| secs_until(e, now));
                            eprintln!("renewed the licence of {}: it runs out in {left:.0} s", t.id());
                        }
                        // Tried again shortly (see [`renew_due`]): until the licence runs out while
                        // it plays, on past that while it does not. The song plays on meanwhile.
                        Err(e) => {
                            let failures = renewals.answered(serial, false, now);
                            let left = t.licence_expires().map_or(0.0, |e| secs_until(e, now));
                            let again = renewals.due(t).map_or_else(
                                || "not tried again for now: it plays and runs out first, or it does not play and its tries past the end are over until the song is asked for or the person comes back".to_string(),
                                |at| format!("trying again in {:.1} s", secs_until(at, now)),
                            );
                            eprintln!("renewing the licence of {} failed ({failures} in a row, {left:.0} s left; {again}): {e:#}", t.id());
                        }
                    },
                }
                // A Resume that waited for this renewal (see [`Awaiting`]): the song plays now, with
                // the fresh licence. One that brought a licence that ran out already waits on.
                if let Some(t) = track.as_mut().filter(|t| t.serial() == serial && awaiting.as_ref().is_some_and(|a| a.serial == serial) && !lapsed(*t, now)) {
                    awaiting = None;
                    eprintln!("{} has a fresh licence: it plays", t.id());
                    if let Err(e) = t.resume() {
                        if back.contains(&t.serial()) {
                            // Held as the person came back: joined again at its place, playing.
                            again = Some((t.serial(), format!("resume: {e:#}"), true));
                        } else {
                            out.emit(Event::Error { catalog_id: Some(t.id().to_string()), message: format!("resume: {e:#}"), fatal: false });
                        }
                    }
                }
            }
            Some(Msg::Outputs) => {
                // Windows says the endpoints changed: what waits for an output is looked at again on
                // this pass (a Play waiting for speakers too), never on a timer.
                last_device_check = Instant::now() - DEVICE_RECHECK;
                // The chosen output came back, or went, or Windows names another default: what the
                // loop holds goes where songs are built now, below, once (a burst of words moves
                // nothing more, and a word that changes neither moves nothing).
                outputs.look_at_chosen(media);
                follow = true;
                let arrived = outputs.changed(media.default_output());
                outputs.aim(media);
                // No output at all now: a song held while its output went (see [`follow_output`]) can
                // be built nowhere until one arrives, which may be never. The hold ends: the song
                // stays paused at the place it holds, with its volume back, and the app hears it
                // paused there, as from a Pause (nothing plays without the person). The output that
                // arrives has it built again there paused (or it stays, should it be the one that
                // went), so Space resumes it at once, and with nothing playing the engine may idle out
                // as under any paused song, its idle time counted from here. A song whose output went
                // as Windows' first word names no output at all (it came before any hold) ends the
                // same way, paused at the place its pipeline holds, so the order Windows speaks in
                // changes nothing. Either way it sits on an output that went (`stranded`), and Space
                // puts it back in the hold (see [`hold_again`]), as it does a song paused there
                // before. One held so while the app has been told it waits for an output stays held:
                // it plays as soon as one arrives.
                if outputs.away && !outputs.told {
                    if let Some(t) = track.as_mut().filter(|t| holding == Some(t.serial()) || (t.movable() && t.output().is_some_and(|o| !media.output_active(o)))) {
                        let held = holding.take_if(|s| *s == t.serial()).is_some();
                        stranded = Some(t.serial());
                        if held || t.is_playing() {
                            let position = t.position();
                            if !held {
                                let _ = t.pause();
                            }
                            let _ = t.set_volume(volume);
                            eprintln!("no audio output is left: {} stays paused at {position:.1} s until the person plays it", t.id());
                            out.emit(Event::Paused { catalog_id: t.id().to_string(), position });
                            last_active = Instant::now();
                        }
                    }
                }
                if arrived {
                    eprintln!("an audio output arrived or became the default: preparing and building ahead again");
                    // The seed did not warm for want of an output (or failed for want of one): it
                    // warms now, still with no network and no license. A word that changed nothing
                    // (a microphone) starts nothing.
                    if !warm && warming.is_none() && warm_track.is_none() && track.is_none() && pending.is_none() {
                        if let Some(seed) = media.seed() {
                            match media.start(seed, 0.0, 0.0, true) {
                                Ok(t) => {
                                    warm_track = Some(t);
                                    warming = Some(("seed".to_string(), Instant::now()));
                                }
                                Err(e) => eprintln!("seed warm-up failed to start: {e:#}"),
                            }
                        }
                    }
                }
            }
            Some(Msg::Wake) | None => {}
        }

        // The hand-off under way (see [`Handoff`]): let go when its song no longer plays (a Pause, a
        // Stop, another song, its end), or when it waited too long or its old pipeline still waits
        // for data (the song stalled short of its place), and the song then moves below as any move
        // does (silenced and paused first, when it still waits); started as the song reaches its
        // place, the old pipeline let go at once. Its pipeline is read on each pass while it preloads,
        // paused: one that fails meanwhile (its download stalled, a media engine error) is let go
        // while the old one plays on, and the song is built again at its place instead, below, from
        // what the old one holds. Started, it would have let the old one go and only then failed, and
        // been joined again: a preparation and seconds of silence.
        if let Some(mut h) = handoff.take() {
            let failed = h.track.poll().into_iter().find_map(|e| match e {
                TrackEvent::Error(m) => Some(m),
                _ => None,
            });
            match (track.as_mut().filter(|t| t.serial() == h.track.serial() && t.is_playing()), failed) {
                (None, _) => {
                    media.retire(h.track);
                    follow = true;
                }
                (Some(t), Some(why)) => {
                    eprintln!("{} failed as it was built at {:.1} s to move there ({why}): building it again at its place instead", t.id(), h.at);
                    plain = Some((t.serial(), false));
                    media.retire(h.track);
                    follow = true;
                }
                (Some(t), None) if (h.stalled || Instant::now() >= h.give_up) && !h.reached(t) => {
                    if h.stalled {
                        eprintln!("{} stalled at {:.1} s, short of {:.1} s where it moves to another output: building it again there now", t.id(), t.position(), h.at);
                    } else {
                        eprintln!("{} did not reach {:.1} s in time to move there: building it again at its place instead", t.id(), h.at);
                    }
                    plain = Some((t.serial(), h.stalled));
                    media.retire(h.track);
                    follow = true;
                }
                (Some(t), None) if h.reached(t) => {
                    let Handoff { track: mut new, at, .. } = h;
                    // The licences go with it, and with them its renewals.
                    new.take_licences_from(t);
                    let _ = new.set_volume(volume);
                    match new.resume() {
                        Ok(()) => {
                            eprintln!("{} moved at {at:.1} s to the output songs are built on now", new.id());
                            rescue = Some(Rescue::Rebuilt(new.serial()));
                            if let Some(old) = track.replace(new) {
                                media.retire(old);
                            }
                        }
                        // The one that plays plays on, with its licences, and is built again at its
                        // place instead, below.
                        Err(e) => {
                            eprintln!("{} could not start at {at:.1} s on the output songs are built on now ({e:#}): building it again at its place instead", new.id());
                            t.take_licences_from(&mut new);
                            plain = Some((t.serial(), false));
                            media.retire(new);
                            follow = true;
                        }
                    }
                }
                (Some(_), None) => handoff = Some(h),
            }
        }

        // What the loop holds goes to the output songs are built on now (see [`follow_output`]). A
        // live station, or a song that could not be built again there, is joined again there, as a
        // Play of it does. With no output at all nothing could be built: what is held stays as it is
        // until Windows says one arrived, which follows again.
        if std::mem::take(&mut follow) && !outputs.away {
            let (songs, stations) = (outputs.songs(), outputs.stations());
            if let Some((catalog_id, position, paused)) = follow_output(
                media,
                songs.as_deref(),
                stations.as_deref(),
                volume,
                &mut track,
                &mut handoff,
                &mut plain,
                &mut rescue,
                &mut holding,
                &mut stranded,
                &mut next,
                &mut second,
                &mut warm_track,
                &mut warming,
            ) {
                eprintln!("{catalog_id} is joined again on the output songs are built on now");
                // The loop prepares a song again by itself once per ask of the app's at most.
                lapse_rescue = false;
                if let Some(t) = track.take() {
                    media.retire(t);
                }
                pending = Some(join_again(media, out, &mut prepared, &mut inflight, catalog_id, position, paused));
                play_asked = Instant::now();
                outputs.told = false;
                last_device_check = Instant::now() - DEVICE_RECHECK;
            }
        }

        // A sign-in Apple refused as the track licensed a key on a thread of its own (a live
        // station's streamer, see [`Pipeline::fatal`]; a station is never built ahead or warmed): the
        // engine ends, as from a preparation.
        if let Some((fatal, cause)) = track.as_mut().and_then(|t| t.fatal()) {
            return Exit::Fatal { fatal, cause, tracks: tracks(track, next, second, warm_track, handoff) };
        }

        // Warm-up: once its song is prepared, play it for a moment at volume 0, when there is an
        // output to play it on (looked at once: with none, it waits for one to arrive).
        if warm_track.is_none() && track.is_none() && pending.is_none() && !outputs.away {
            if let Some((id, _)) = warming.as_ref().filter(|(id, _)| prepared.contains_key(id)) {
                if media.output_available() {
                    let prep = prepared.remove(id).expect("checked above");
                    let at = prep.begins_at();
                    outputs.before_build(media);
                    match media.start(prep, 0.0, at, true) {
                        Ok(t) => warm_track = Some(t),
                        Err(e) => {
                            let why = format!("{e:#}");
                            eprintln!("warm-up failed to start: {why}");
                            warming = None;
                            if is_no_output(&why) && !media.output_available() {
                                outputs.went_away();
                            }
                        }
                    }
                } else {
                    outputs.went_away();
                }
            }
        }
        // A warm-up not done in time is given up, so it cannot keep the engine up for good.
        if warming.as_ref().is_some_and(|(_, asked)| asked.elapsed() >= WARM_LIMIT) {
            eprintln!("warm-up given up after {} s", WARM_LIMIT.as_secs());
            warming = None;
            warm_asked = None;
            if let Some(w) = warm_track.take() {
                media.retire(w);
            }
        }
        if let Some(w) = warm_track.as_mut() {
            for e in w.poll() {
                match e {
                    // The seed (no license by design) reaches PLAYING and then stops at
                    // decryption with 0x8004B896: either way the protected path is set up, and a
                    // Warm the app asked for meanwhile is answered under its own song.
                    TrackEvent::Playing { .. } => {
                        if !warm {
                            warm = true;
                            if let Some((id, asked)) = warming.take() {
                                let ms = asked.elapsed().as_millis() as u64;
                                if id == "seed" {
                                    eprintln!("seed warm-up done in {ms} ms");
                                    if let Some(app_id) = warm_asked.take() {
                                        out.emit(Event::Warmed { catalog_id: app_id, ms });
                                    }
                                } else {
                                    out.emit(Event::Warmed { catalog_id: id, ms });
                                }
                            }
                        }
                    }
                    TrackEvent::Error(m) if w.id() == "seed" && is_no_license(&m) => {
                        if !warm {
                            warm = true;
                            let ms = warming.take().map_or(0, |(_, at)| at.elapsed().as_millis() as u64);
                            eprintln!("seed warm-up done in {ms} ms");
                            if let Some(app_id) = warm_asked.take() {
                                out.emit(Event::Warmed { catalog_id: app_id, ms });
                            }
                        }
                        warming = None;
                    }
                    TrackEvent::Error(m) => {
                        eprintln!("warm-up failed: {m}");
                        warming = None;
                        warm_asked = None;
                        if is_no_output(&m) && !media.output_available() {
                            outputs.went_away();
                        }
                    }
                    _ => {}
                }
            }
            if warm || warming.is_none() {
                if let Some(w) = warm_track.take() {
                    media.retire(w);
                }
            }
        }

        // A Resume that waits for its licence's renewal (see [`Awaiting`]): it ends with the pipeline
        // it waits on (another song, a Stop), and after [`LAPSED_WAIT`] with no fresh licence the
        // pipeline is let go and the song prepared again at its place, as a Play there is (the app
        // heard it load already). A failure of that goes to the app.
        if let Some(a) = awaiting.take() {
            if track.as_ref().is_some_and(|t| t.serial() == a.serial && !t.is_playing()) {
                if Instant::now() >= a.give_up {
                    let t = track.take().expect("checked above");
                    let (catalog_id, at) = (t.id().to_string(), t.position().max(0.0));
                    eprintln!("no fresh licence for {catalog_id} within {:.0} s: preparing it again at {at:.1} s", lapsed_wait.as_secs_f64());
                    media.retire(t);
                    prepare_to_play(media, &mut prepared, &mut inflight, &catalog_id, at);
                    pending = Some(Pending { catalog_id, position: at, reprepared: false, paused: false });
                    outputs.told = false;
                    last_device_check = Instant::now() - DEVICE_RECHECK;
                } else {
                    awaiting = Some(a);
                }
            }
        }

        // Start a pending play once its track is prepared and there is somewhere to play it.
        if let Some(p) = pending.as_ref() {
            // A new Play backdates the check, so the first try is immediate; then once Windows says an
            // output arrived (every 2 s when it cannot say, see [`Start::notified`]).
            if prepared.contains_key(&p.catalog_id) && last_device_check.elapsed() >= DEVICE_RECHECK {
                last_device_check = Instant::now();
                if media.output_available() {
                    if outputs.away {
                        outputs.changed(media.default_output());
                        outputs.aim(media);
                    }
                    let p = pending.take().expect("checked above");
                    let prep = prepared.remove(&p.catalog_id).expect("checked above");
                    outputs.before_build(media);
                    // A song joined again after it lost its output is that pipeline's from here on.
                    let joining = rescue.take_if(|r| matches!(r, Rescue::Joining(id) if *id == p.catalog_id)).is_some();
                    match media.start(prep, volume, p.position, !p.paused) {
                        Ok(t) => {
                            built_paused = p.paused.then(|| t.serial());
                            if joining {
                                rescue = Some(Rescue::Joined(t.serial()));
                            }
                            track = Some(t);
                        }
                        Err(e) => out.emit(Event::Error { catalog_id: Some(p.catalog_id), message: format!("{e:#}"), fatal: false }),
                    }
                    last_active = Instant::now();
                } else if p.paused {
                    // A paused song waits for an output quietly: nothing waits to play it yet, and
                    // Resume tells the app that it waits.
                    outputs.went_away();
                } else {
                    outputs.play_waits(out);
                }
            }
        }

        // Pipeline events.
        let mut end: Option<TrackEnd> = None;
        // The song's pipeline lost its output while Windows has another (why, and whether it
        // played): it goes there below, at its place, before the app hears of any failure.
        let mut lost: Option<(String, bool)> = None;
        if let Some(t) = track.as_mut() {
            // A song held silent while its output went plays, for the app (see [`follow_output`]).
            let was_playing = t.is_playing() || holding == Some(t.serial());
            for e in t.poll() {
                if lost.is_some() {
                    // What a failed pipeline says after its failure: it is replaced below.
                    continue;
                }
                if again.is_some() {
                    continue;
                }
                match e {
                    TrackEvent::Playing { first } => {
                        warm = true;
                        if matches!(rescue, Some(Rescue::Rebuilt(s) | Rescue::Joined(s)) if s == t.serial()) {
                            rescue = None;
                        }
                        // Data came after it said it waits: a hand-off under way starts at its place.
                        if let Some(h) = handoff.as_mut().filter(|h| h.track.serial() == t.serial()) {
                            h.stalled = false;
                        }
                        let position = t.position();
                        place = Some((t.serial(), position));
                        out.emit(Event::Playing {
                            catalog_id: t.id().to_string(),
                            position,
                            duration: t.duration(),
                            first_audio_ms: first.then(|| play_asked.elapsed().as_millis() as u64),
                        })
                    }
                    TrackEvent::Paused => {}
                    TrackEvent::Ended => {
                        out.emit(Event::Ended { catalog_id: t.id().to_string() });
                        end.get_or_insert(TrackEnd::Ended);
                    }
                    TrackEvent::Waiting => {
                        eprintln!("{}: waiting for data", t.id());
                        // It stalled short of the place a hand-off under way starts at (see
                        // [`Handoff`]): what it plays meanwhile is silence. Unless it says it plays
                        // again first (below), the hand-off is given up on the next pass (its timer
                        // is due at once), rather than after HANDOFF_GRACE more of it, and the song
                        // is built again at the place it reached on the output songs go to, the old
                        // pipeline silenced and paused first. Started instead, the hand-off would
                        // skip the song from that place to its own, which it holds no audio before.
                        if let Some(h) = handoff.as_mut().filter(|h| h.track.serial() == t.serial() && !h.reached(t)) {
                            h.stalled = true;
                        }
                    }
                    TrackEvent::Error(m) => {
                        // Its output went as it played (before Windows said so, or a move of it
                        // failed), and there is another: it goes there below, unless it was joined
                        // again there already since it last played (see [`Rescue`]). So does a
                        // pipeline built again from what another held (a move) that fails in any
                        // way before it plays: an unchecked case costs a preparation, never an
                        // error. Anything else is the app's.
                        // A licence that ran out as it played on (the PC slept past its end, or its
                        // renewals failed while the network was gone) is joined again at its place,
                        // once per ask of the app's, unless that is what it was already. So is a
                        // pipeline held as the person came back that fails in any other way (sleep
                        // may have taken what it was built on), once (see `back`).
                        let moved = rescue == Some(Rescue::Rebuilt(t.serial()));
                        let rejoins = (lapse_rescue && is_licence_expired(&m)) || back.contains(&t.serial());
                        if end.is_none() && rescue != Some(Rescue::Joined(t.serial())) && (moved || (is_no_output(&m) && media.output_available())) {
                            lost = Some((m, was_playing));
                        } else if end.is_none() && rescue != Some(Rescue::Joined(t.serial())) && rejoins {
                            again = Some((t.serial(), m, was_playing));
                        } else {
                            out.emit(Event::Error { catalog_id: Some(t.id().to_string()), message: m, fatal: false });
                            end = Some(TrackEnd::Failed);
                        }
                    }
                }
            }
        }
        if let Some((why, was_playing)) = lost {
            let mut failed = track.take().expect("its pipeline failed above");
            let serial = failed.serial();
            holding = None;
            stranded = None;
            // A hand-off for it is let go with it: the song is built again at the place it holds.
            if let Some(h) = handoff.take() {
                media.retire(h.track);
            }
            // The output that went may be the one chosen, or the default, which Windows may not
            // have said yet: songs go where Windows has an output now, and what was built ahead
            // with them.
            outputs.look_at_chosen(media);
            outputs.changed(media.default_output());
            outputs.aim(media);
            let (songs, stations) = (outputs.songs(), outputs.stations());
            let _ = follow_output(
                media,
                songs.as_deref(),
                stations.as_deref(),
                volume,
                &mut None,
                &mut None,
                &mut None,
                &mut None,
                &mut None,
                &mut None,
                &mut next,
                &mut second,
                &mut warm_track,
                &mut warming,
            );
            // Its place: what the failed pipeline says, else what it said last.
            let at = Some(failed.position())
                .filter(|p| p.is_finite() && *p > 0.0)
                .or(place.filter(|(s, _)| *s == serial).map(|(_, p)| p))
                .unwrap_or(0.0);
            // Built again from what it holds, once until it plays: no preparation. A live station
            // cannot be, and a song whose build fails, or that fails again before it plays, is
            // joined again there instead, as a Play at its place is: one preparation, and the app
            // has nothing to do. Only a failure of that goes to the app.
            let rebuilt = if failed.movable() && rescue != Some(Rescue::Rebuilt(serial)) {
                media.rebuild(&mut failed, volume, at, was_playing).map_err(|e| eprintln!("building {} again after it lost its output failed: {e:#}", failed.id())).ok()
            } else {
                None
            };
            let catalog_id = failed.id().to_string();
            media.retire(failed);
            let what = if is_no_output(&why) { "lost its output" } else { "failed before it played after it was built again" };
            match rebuilt {
                Some(t) => {
                    eprintln!("{catalog_id} {what} ({why}): built again at {at:.1} s on the output songs are built on now");
                    rescue = Some(Rescue::Rebuilt(serial));
                    track = Some(t);
                }
                None => {
                    eprintln!("{catalog_id} {what} ({why}): joined again at {at:.1} s on the output songs are built on now");
                    // The loop prepares a song again by itself once per ask of the app's at most.
                    lapse_rescue = false;
                    rescue = Some(Rescue::Joining(catalog_id.clone()));
                    pending = Some(join_again(media, out, &mut prepared, &mut inflight, catalog_id, at, !was_playing));
                    play_asked = Instant::now();
                    outputs.told = false;
                    last_device_check = Instant::now() - DEVICE_RECHECK;
                }
            }
        }
        if let Some((serial, why, was_playing)) = again.take() {
            // The track it names may have gone meanwhile (a song that started by itself at the end of
            // another, then a Stop): nothing to join again then.
            if let Some(failed) = track.take_if(|t| t.serial() == serial) {
                // The loop prepares a song again by itself once per ask of the app's, and once per
                // pipeline held as the person came back, at most.
                lapse_rescue = false;
                back.remove(&serial);
                holding = None;
                stranded = None;
                awaiting = None;
                if let Some(h) = handoff.take() {
                    media.retire(h.track);
                }
                let at = Some(failed.position())
                    .filter(|p| p.is_finite() && *p > 0.0)
                    .or(place.filter(|(s, _)| *s == serial).map(|(_, p)| p))
                    .unwrap_or(0.0);
                let catalog_id = failed.id().to_string();
                media.retire(failed);
                if is_licence_expired(&why) {
                    eprintln!("the licence of {catalog_id} ran out as it played ({why}): joined again at {at:.1} s");
                } else {
                    eprintln!("{catalog_id} failed after the person came back ({why}): joined again at {at:.1} s");
                }
                rescue = Some(Rescue::Joining(catalog_id.clone()));
                pending = Some(join_again(media, out, &mut prepared, &mut inflight, catalog_id, at, !was_playing));
                play_asked = Instant::now();
                outputs.told = false;
                last_device_check = Instant::now() - DEVICE_RECHECK;
            }
        }
        // A pre-built track that fails (for want of an output, say) is not prepared again until an
        // output arrives (see [`Outputs::build_failed`]), nor for a while. One held as the person came
        // back that fails otherwise (sleep may have taken what it was built on) is prepared and built
        // again at once, where it was, once (see `back`).
        for slot in [&mut next, &mut second] {
            let failure = slot.as_mut().and_then(|t| {
                t.poll().into_iter().find_map(|e| match e {
                    TrackEvent::Error(m) => Some(m),
                    _ => None,
                })
            });
            if let (Some(m), Some(t)) = (failure, slot.as_ref()) {
                eprintln!("pre-built {} failed: {m}", t.id());
                let (id, serial) = (t.id().to_string(), t.serial());
                if let Some(t) = slot.take() {
                    media.retire(t);
                }
                if back.remove(&serial) && !is_no_output(&m) {
                    eprintln!("{id} was held as the person came back: building it again");
                } else {
                    outputs.build_failed(&id, &m, media);
                }
            }
        }
        if end.is_some() {
            if let Some(t) = track.take() {
                media.retire(t);
            }
            // Near-gapless: start the pre-built next track now, without waiting for the TUI (only
            // after a song played to its end: see hands_over).
            if hands_over(end, next.as_ref().map(|n| (n.id(), n.begins_at())), wanted.first().map(String::as_str)) {
                track = next.take();
                if let Some(t) = track.as_mut() {
                    play_asked = Instant::now();
                    auto_advanced = Some((t.id().to_string(), Instant::now()));
                    out.emit(Event::Loading { catalog_id: t.id().to_string() });
                    if lapsed(&*t, Instant::now()) {
                        // Its licence ran out (its renewals failed while the network was gone): it
                        // starts once one brings a fresh licence (see [`Awaiting`]).
                        awaiting = Some(await_renewal(&*t, &mut renewals, lapsed_wait));
                    } else if let Err(e) = t.resume() {
                        if back.contains(&t.serial()) {
                            // Held as the person came back: joined again at its place on the next
                            // pass, which waits for nothing.
                            again = Some((t.serial(), format!("{e:#}"), true));
                        } else {
                            out.emit(Event::Error { catalog_id: Some(t.id().to_string()), message: format!("{e:#}"), fatal: false });
                            track = None;
                        }
                    }
                }
            }
        }

        // Position, about four times a second while playing.
        if let Some(t) = track.as_ref().filter(|t| t.is_playing()) {
            last_active = Instant::now();
            if Instant::now() >= next_position {
                let position = t.position();
                place = Some((t.serial(), position));
                out.emit(Event::Position { catalog_id: t.id().to_string(), position, duration: t.duration() });
                next_position = Instant::now() + position_every;
            }
        }

        // The second song built ahead stays, becomes the next song (Space started the held one), or
        // goes (see [`second_fate`]).
        if let Some(s) = second.as_ref() {
            let playing = pending.as_ref().map(|q| q.catalog_id.as_str()).or(track.as_ref().map(|t| t.id()));
            match second_fate(s.id(), &wanted, held, next.as_ref().map(|n| n.id()), playing) {
                Second::Keep => {}
                Second::Next => {
                    // A song built next that is the one playing now is not needed any more.
                    if let Some(n) = next.take() {
                        media.retire(n);
                    }
                    next = second.take();
                }
                Second::LetGo => {
                    if let Some(s) = second.take() {
                        media.retire(s);
                    }
                }
            }
        }

        // Keep the wanted set warm, a few at a time, and drop stale preparations, and those made at a
        // place of a song that is wanted from its start now (see [`keeps_build`]): it is prepared
        // again from its start, and nothing is built ahead from the middle. While nothing plays or
        // waits to (a paused song, say, which the engine may hold for hours with Settings' warm-up
        // on), a wanted song whose preparation goes stale, or whose build ahead failed long enough
        // ago to be tried again, is held back until the app next asks for something (`went_stale`):
        // nobody may play it meanwhile, and it would be prepared again every ten minutes.
        let quiet = !track.as_ref().is_some_and(|t| t.is_playing() || holding == Some(t.serial())) && pending.is_none() && awaiting.is_none();
        let waiting = pending.as_ref().map(|q| (q.catalog_id.as_str(), q.position));
        prepared.retain(|id, p| {
            let fresh = p.prepared_at().elapsed() < PREPARED_TTL;
            if !fresh && quiet && wanted.contains(id) {
                went_stale.insert(id.clone());
            }
            fresh
                && keeps_build(id, p.begins_at(), &wanted, wanted_from.as_ref(), waiting)
                && (wanted.contains(id)
                    || pending.as_ref().is_some_and(|q| &q.catalog_id == id)
                    || p.prepared_at().elapsed() < KEEP_UNWANTED)
        });
        if prepared.len() > KEEP_PREPARED {
            let mut by_age: Vec<(String, Instant)> = prepared.iter().map(|(k, v)| (k.clone(), v.prepared_at())).collect();
            by_age.sort_by_key(|(_, at)| *at);
            for (id, _) in by_age.into_iter().take(prepared.len() - KEEP_PREPARED) {
                if !wanted.contains(&id) && pending.as_ref().is_none_or(|q| q.catalog_id != id) {
                    prepared.remove(&id);
                }
            }
        }
        // A Play still waiting for speakers (ten minutes on) whose preparation went stale is
        // prepared again once there are speakers, not before (see waits_for_speakers): it is looked
        // at again when Windows says an output arrived (or by the device check, when Windows cannot
        // say), so nothing goes to Apple while the speakers stay away.
        if let Some(q) = pending.as_ref() {
            let stale = !prepared.contains_key(&q.catalog_id) && !inflight.contains(&q.catalog_id);
            if stale && last_device_check.elapsed() >= DEVICE_RECHECK {
                last_device_check = Instant::now();
                if media.output_available() {
                    inflight.insert(q.catalog_id.clone());
                    media.prepare(q.catalog_id.clone(), q.position);
                    // Once prepared, it starts at once (as after a new Play).
                    last_device_check = Instant::now() - DEVICE_RECHECK;
                }
            }
        }
        failed.retain(|_, at| at.elapsed() < FAILED_BACKOFF);
        for id in outputs.forget_failures(Instant::now(), unbuildable_for) {
            if quiet {
                went_stale.insert(id);
            }
        }
        let live: Vec<&str> = track.iter().chain(next.iter()).chain(second.iter()).map(|t| t.id()).collect();
        // With no output (a Play waits for speakers, or a build or warm-up found none) nothing is
        // prepared ahead: no song could play before one arrives, and the wanted songs' preparations
        // go stale every ten minutes, so preparing them again would ask Apple for licenses all night.
        let start: Vec<String> = if outputs.away {
            Vec::new()
        } else {
            to_prefetch(
                &wanted,
                |id| wanted_since.get(id).is_none_or(|t| t.elapsed() >= DWELL),
                |id| prepared.contains_key(id),
                &inflight,
                &live,
                &failed,
                |id| outputs.cannot_build(id) || went_stale.contains(id),
                Instant::now(),
                MAX_PREFETCH_WORKERS,
            )
                .into_iter()
                .cloned()
                .collect()
        };
        for id in start {
            inflight.insert(id.clone());
            // The first song a new player takes over mid-song is prepared at its place.
            let place = prepare_place(wanted_from.as_ref(), &id);
            media.prepare(id, place);
        }

        // Pre-build the first wanted track paused: the next one while a track plays, or the song
        // under the cursor while idle (or the paused song at its place), so Play on it is just
        // "start". Only on an output that is there: with none it waits, prepared, for one to arrive.
        if next.is_none() && pending.is_none() && !outputs.away {
            if let Some(id) = wanted.first().filter(|id| prepared.contains_key(*id) && !outputs.cannot_build(id)) {
                if track.as_ref().is_none_or(|t| t.id() != id.as_str()) {
                    next = build_ahead(media, &mut prepared, id, volume, &mut outputs);
                }
            }
        }
        // The song after a held one is built too (see [`Second`]), once the held one is built or
        // cannot be: Next on it is then as fast as Space on the held song.
        if held && second.is_none() && track.is_none() && pending.is_none() && !outputs.away {
            let first = wanted.first();
            let first_done = next.is_some() || first.is_some_and(|f| failed.contains_key(f) || outputs.cannot_build(f));
            if let Some(id) = wanted.get(1).filter(|id| first_done && Some(*id) != first && prepared.contains_key(*id) && !outputs.cannot_build(id)) {
                second = build_ahead(media, &mut prepared, id, volume, &mut outputs);
            }
        }

        // Licences (see the module docs): every held pipeline, playing or paused, has its licence
        // renewed before it runs out, on a worker; the loop only keeps the books, and forgets those
        // of pipelines that went. Nothing is renewed for after the idle exit.
        let now = Instant::now();
        let busy = playing || held_song || pending.as_ref().is_some_and(|q| !q.paused) || awaiting.is_some() || !inflight.is_empty() || warming.is_some();
        let idle_at = if busy { None } else { idle_limit.and_then(|limit| last_active.checked_add(limit)) };
        for t in [&track, &next, &second, &warm_track].into_iter().flatten() {
            if renewals.due(t).is_some_and(|due| due <= now && idle_at.is_none_or(|idle| due < idle)) {
                let left = t.licence_expires().map_or(0.0, |e| secs_until(e, now));
                eprintln!("renewing the licence of {} ({left:.0} s left)", t.id());
                renewals.ask(media, t);
            }
        }
        renewals.keep_only(&[&track, &next, &second, &warm_track].map(|t| t.as_ref().map(|t| t.serial())));

        // Nothing playing for a while: exit, so the PlayReady watchdog goes with us.
        let busy = playing || held_song || pending.as_ref().is_some_and(|q| !q.paused) || awaiting.is_some() || !inflight.is_empty() || warming.is_some();
        if let Some(limit) = idle_limit.filter(|limit| !busy && last_active.elapsed() >= *limit) {
            out.emit(Event::Exiting { reason: format!("idle for {} s", limit.as_secs()) });
            return Exit::Leave(tracks(track, next, second, warm_track, handoff));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_play_starts_the_song_built_ahead_from_the_start_or_from_a_place_its_download_reaches() {
        // Not that song, or none built: never.
        assert!(!starts_built(Some(("a", 0.0)), "b", 0.0, || true));
        assert!(!starts_built(None, "a", 0.0, || true));
        assert!(!starts_built(None, "a", 42.0, || true));
        // From the start of a song built from its start, it is just started.
        assert!(starts_built(Some(("a", 0.0)), "a", 0.0, || false));
        assert!(starts_built(Some(("a", 0.0)), "a", 0.99, || false));
        // Further in (a new player taking over mid-song): by a seek, when the audio there is
        // downloaded or comes with the download's next request, which is less work than preparing
        // the song again. Else the song is prepared at that place, as it always was.
        assert!(starts_built(Some(("a", 0.0)), "a", 42.0, || true));
        assert!(!starts_built(Some(("a", 0.0)), "a", 42.0, || false));
        assert!(starts_built(Some(("a", 0.0)), "a", FROM_START, || true));
        assert!(!starts_built(Some(("a", 0.0)), "a", FROM_START, || false));
        // Built at a place (40 s, for a take-over): a Play there or after it that its download
        // reaches starts it.
        assert!(starts_built(Some(("a", 40.0)), "a", 42.0, || true));
        assert!(!starts_built(Some(("a", 40.0)), "a", 42.0, || false));
    }

    /// A song built at a place has nothing before it: a Play from the start never starts it as if it
    /// held the start (it would play from the place). Only its download could say so, and it never
    /// reaches a place before the one it was built at.
    #[test]
    fn a_song_built_mid_song_is_never_started_from_the_start() {
        assert!(!starts_built(Some(("a", 40.0)), "a", 0.0, || false));
        assert!(!starts_built(Some(("a", 40.0)), "a", 0.99, || false));
        // The download is asked, as for any place: a build at 40 s never reaches 0:00.
        let asked = std::cell::Cell::new(false);
        assert!(!starts_built(Some(("a", 40.0)), "a", 0.3, || {
            asked.set(true);
            false
        }));
        assert!(asked.get(), "a build that lacks the start is asked whether it reaches the place");
        assert!(begins_at_start(0.0));
        assert!(!begins_at_start(10.0) && !begins_at_start(40.0));
    }

    #[test]
    fn what_is_downloaded_is_asked_only_when_a_start_needs_to_know() {
        let asked = std::cell::Cell::new(0);
        let held = |yes: bool| {
            let asked = &asked;
            move || {
                asked.set(asked.get() + 1);
                yes
            }
        };
        assert!(starts_built(Some(("a", 0.0)), "a", 0.5, held(true)));
        assert!(!starts_built(Some(("a", 0.0)), "b", 42.0, held(true)));
        assert!(!starts_built(None, "a", 42.0, held(true)));
        assert_eq!(asked.get(), 0, "from the start, or another song, it is not asked");
        assert!(starts_built(Some(("a", 0.0)), "a", 42.0, held(true)));
        assert_eq!(asked.get(), 1);
    }

    /// What was built or prepared ahead stays while it can serve: from the song's start, always; at a
    /// place (for a take-over, or a Play at a place), until a Prefetch wants that song with no place
    /// it serves. Named at a place it serves, or asked for there by the Play that waits, or wanted by
    /// nothing, it stays (only a Play at or after its place starts from it then).
    #[test]
    fn a_song_built_at_a_place_is_let_go_once_it_is_wanted_from_its_start() {
        let named = |id: &str, place: f64| Some((id.to_string(), place));
        let (a, ab, b) = (ids(&["a"]), ids(&["b", "a"]), ids(&["b"]));
        // From the start: kept whatever is wanted.
        assert!(keeps_build("a", 0.0, &a, None, None));
        assert!(keeps_build("a", 0.0, &ab, named("b", 42.0).as_ref(), Some(("c", 5.0))));
        // At a place, named by the Prefetch at that place or a later one.
        assert!(keeps_build("a", 40.0, &a, named("a", 42.0).as_ref(), None));
        assert!(keeps_build("a", 40.0, &a, named("a", 40.0).as_ref(), None));
        assert!(keeps_build("a", 40.0, &a, named("a", 95.0).as_ref(), None));
        // Wanted with no place (the player plays another song now, and wants this one next, from its
        // start), or named only at an earlier place, or while another song is named: let go.
        assert!(!keeps_build("a", 40.0, &a, None, None));
        assert!(!keeps_build("a", 40.0, &ab, None, None));
        assert!(!keeps_build("a", 40.0, &a, named("a", 12.0).as_ref(), None));
        assert!(!keeps_build("a", 40.0, &ab, named("b", 42.0).as_ref(), None));
        // The Play that waits for it at a place it serves keeps it; one before it, or for another
        // song, does not.
        assert!(keeps_build("a", 40.0, &a, None, Some(("a", 42.0))));
        assert!(!keeps_build("a", 40.0, &a, None, Some(("a", 0.0))));
        assert!(!keeps_build("a", 40.0, &a, None, Some(("b", 42.0))));
        // Wanted by nothing: nothing is built ahead from it, and a Play at or after its place may
        // still start from it.
        assert!(keeps_build("a", 40.0, &b, None, None));
        assert!(keeps_build("a", 40.0, &[], None, Some(("b", 0.0))));
    }

    /// Only a SetOutput that moves the engine to another output builds again what was built ahead: the
    /// one it plays on already changes nothing.
    #[test]
    fn telling_the_engine_the_output_it_plays_on_changes_nothing() {
        assert!(!moves_output(None, None));
        assert!(!moves_output(Some("{a}"), Some("{a}")));
        assert!(moves_output(None, Some("{a}")));
        assert!(moves_output(Some("{a}"), None));
        assert!(moves_output(Some("{a}"), Some("{b}")));
    }

    #[test]
    fn a_prefetch_builds_its_first_song_at_the_place_a_new_player_names_and_no_other() {
        // No place, or one under a second in (the start), is nothing to say.
        assert_eq!(first_place(&ids(&["a", "b"]), None), None);
        assert_eq!(first_place(&ids(&["a"]), Some(0.0)), None);
        assert_eq!(first_place(&ids(&["a"]), Some(FROM_START - 0.01)), None);
        // A place that is no place.
        assert_eq!(first_place(&ids(&["a"]), Some(f64::NAN)), None);
        assert_eq!(first_place(&ids(&["a"]), Some(f64::INFINITY)), None);
        assert_eq!(first_place(&ids(&["a"]), Some(-5.0)), None);
        // No song to build.
        assert_eq!(first_place(&[], Some(42.0)), None);
        // A place in the first song, which is the only one built there.
        let at = first_place(&ids(&["a", "b"]), Some(42.0));
        assert_eq!(at, Some(("a".to_string(), 42.0)));
        assert_eq!(prepare_place(at.as_ref(), "a"), 42.0);
        assert_eq!(prepare_place(at.as_ref(), "b"), 0.0);
        assert_eq!(prepare_place(None, "a"), 0.0, "an ordinary prefetch prepares from the start");
    }

    #[test]
    fn a_preparation_serves_a_play_at_or_after_its_own_start_and_not_before_it() {
        // Prepared from the start (as every prefetch was): serves any place.
        assert!(serves(0.0, 0.0));
        assert!(serves(0.0, 250.0));
        // Prepared at a place (a new player taking over): serves that place and later ones, but a
        // Play before it would wait for audio the source never gets.
        assert!(serves(40.0, 40.0));
        assert!(serves(40.0, 95.0));
        assert!(!serves(40.0, 12.0));
        assert!(!serves(40.0, 0.0));
    }

    #[test]
    fn a_failed_id_is_not_retried_until_the_backoff_passes() {
        let wanted = ids(&["bad", "good"]);
        let now = Instant::now();
        let mut failed = HashMap::new();
        failed.insert("bad".to_string(), now);
        let none = HashSet::new();
        let pick = |at: Instant| -> Vec<String> {
            to_prefetch(&wanted, |_| true, |_| false, &none, &[], &failed, |_| false, at, 3).into_iter().cloned().collect()
        };
        assert_eq!(pick(now), ids(&["good"]));
        assert_eq!(pick(now + Duration::from_secs(59)), ids(&["good"]));
        assert_eq!(pick(now + FAILED_BACKOFF), ids(&["bad", "good"]));
    }

    #[test]
    fn a_song_is_prepared_only_after_it_stayed_wanted_for_the_dwell() {
        let wanted = ids(&["scrolled-past", "settled"]);
        let none = HashSet::new();
        let picked: Vec<String> = to_prefetch(&wanted, |id| id == "settled", |_| false, &none, &[], &HashMap::new(), |_| false, Instant::now(), 3)
            .into_iter()
            .cloned()
            .collect();
        assert_eq!(picked, ids(&["settled"]));
    }

    #[test]
    fn prepared_inflight_and_live_ids_are_skipped_and_the_worker_cap_holds() {
        let wanted = ids(&["a", "b", "c", "d", "e"]);
        let inflight: HashSet<String> = ["b".to_string()].into();
        let picked: Vec<String> = to_prefetch(
            &wanted,
            |_| true,
            |id| id == "a",
            &inflight,
            &["c"],
            &HashMap::new(),
            |_| false,
            Instant::now(),
            3,
        )
        .into_iter()
        .cloned()
        .collect();
        // 3 workers, 1 busy: two slots, filled in order with the ids that still need work.
        assert_eq!(picked, ids(&["d", "e"]));
        let full: HashSet<String> = ["x", "y", "z"].iter().map(|s| s.to_string()).collect();
        assert!(to_prefetch(&wanted, |_| true, |_| false, &full, &[], &HashMap::new(), |_| false, Instant::now(), 3).is_empty());
    }

    /// The loop's timers for a state with nothing but what the arguments say.
    fn quiet(now: Instant) -> Timers {
        Timers::at(now, false, now, None, now, std::iter::empty(), None, false, now + Duration::from_secs(600), std::iter::empty())
    }

    #[test]
    fn a_play_waiting_for_its_song_sets_no_timer_so_the_loop_cannot_spin() {
        let now = Instant::now();
        let long_ago = now - Duration::from_secs(30);
        // A Play backdates the device check so the first try is immediate; its song is still
        // being prepared, and the engine is busy: nothing to wait for but the preparation.
        let t = Timers::at(now, false, now, Some(false), long_ago, std::iter::empty(), None, true, long_ago, std::iter::empty());
        assert_eq!(t.earliest(), None, "{t:?}");
        // Prepared, waiting for speakers: the device check every 2 s.
        let t = Timers::at(now, false, now, Some(true), now, std::iter::empty(), None, true, long_ago, std::iter::empty());
        assert_eq!(t.earliest(), Some(now + DEVICE_RECHECK));
    }

    #[test]
    fn the_idle_exit_waits_only_while_nothing_keeps_the_engine_busy() {
        let now = Instant::now();
        let overdue = now - Duration::from_secs(1);
        // A prefetch or warm-up running long past the idle limit used to leave an idle deadline
        // in the past: a 100% CPU spin.
        let busy = Timers::at(now, false, now, None, now, std::iter::empty(), None, true, overdue, std::iter::empty());
        assert_eq!(busy.earliest(), None);
        let idle = Timers::at(now, false, now, None, now, std::iter::empty(), None, false, overdue, std::iter::empty());
        assert_eq!(idle.earliest(), Some(overdue), "due at once: the loop exits on this pass");
        assert_eq!(quiet(now).earliest(), Some(now + Duration::from_secs(600)));
    }

    #[test]
    fn playing_dwells_and_warm_ups_each_bring_their_own_timer() {
        let now = Instant::now();
        let ms = |n: u64| now + Duration::from_millis(n);
        let playing = Timers::at(now, true, ms(250), None, now, std::iter::empty(), None, true, now, std::iter::empty());
        assert_eq!(playing.earliest(), Some(ms(250)));
        // Only dwells still running count (one already over waits for a free worker instead).
        let dwells = Timers::at(now, false, now, None, now, [ms(390), ms(120), now - Duration::from_millis(5)].into_iter(), None, false, ms(600_000), std::iter::empty());
        assert_eq!(dwells.earliest(), Some(ms(120)));
        let since = now - Duration::from_secs(10);
        let warming = Timers::at(now, false, now, None, now, std::iter::empty(), Some(since), true, now, std::iter::empty());
        assert_eq!(warming.earliest(), Some(since + WARM_LIMIT), "a warm-up is never waited on for ever");
    }

    #[test]
    fn only_a_song_that_played_to_its_end_hands_over_to_the_next() {
        // Played to its end, the next is still first in line: it starts by itself.
        assert!(hands_over(Some(TrackEnd::Ended), Some(("b", 0.0)), Some("b")));
        // A failed song stops there: the app shows it stopped and decides what plays.
        assert!(!hands_over(Some(TrackEnd::Failed), Some(("b", 0.0)), Some("b")));
        // Nothing ended, nothing pre-built, or the next is no longer first.
        assert!(!hands_over(None, Some(("b", 0.0)), Some("b")));
        assert!(!hands_over(Some(TrackEnd::Ended), None, Some("b")));
        assert!(!hands_over(Some(TrackEnd::Ended), None, None));
        assert!(!hands_over(Some(TrackEnd::Ended), Some(("b", 0.0)), Some("c")));
    }

    /// The song built after a held one stays while the held one waits with nothing playing, is the
    /// next song once the held one plays (Space) or a Play waits for it, and goes otherwise.
    #[test]
    fn the_song_built_after_a_held_one_stays_becomes_the_next_or_goes() {
        let wanted = ids(&["a", "b", "c"]);
        // The held song waits (built, or not yet), nothing plays.
        assert_eq!(second_fate("b", &wanted, true, Some("a"), None), Second::Keep);
        assert_eq!(second_fate("b", &wanted, true, None, None), Second::Keep);
        // The held song plays, or a Play waits for it: the song after it is the next song.
        assert_eq!(second_fate("b", &wanted, true, None, Some("a")), Second::Next);
        assert_eq!(second_fate("b", &wanted, false, None, Some("a")), Second::Next);
        // The held song plays from the warm-up's pipeline, and its own build is still there: that
        // one is let go, and the song after it is the next song all the same.
        assert_eq!(second_fate("b", &wanted, false, Some("a"), Some("a")), Second::Next);
        // Something is built next already, or another song plays (Next started this one, which
        // left the held song as the second; or any other song).
        assert_eq!(second_fate("b", &wanted, true, Some("c"), Some("a")), Second::LetGo);
        assert_eq!(second_fate("a", &wanted, true, None, Some("b")), Second::LetGo);
        assert_eq!(second_fate("b", &wanted, true, None, Some("x")), Second::LetGo);
        // No song held any more, or the wanted set moved on.
        assert_eq!(second_fate("b", &wanted, false, Some("a"), None), Second::LetGo);
        assert_eq!(second_fate("b", &ids(&["a", "c"]), true, Some("a"), None), Second::LetGo);
        assert_eq!(second_fate("b", &ids(&["b"]), true, None, None), Second::LetGo);
    }

    /// A next song starts from 0:00: one built at a place (for a take-over) never starts by itself as
    /// a song ends, even while it is first in line.
    #[test]
    fn a_song_built_mid_song_never_starts_by_itself_as_the_one_before_ends() {
        assert!(!hands_over(Some(TrackEnd::Ended), Some(("b", 40.0)), Some("b")));
        assert!(!hands_over(Some(TrackEnd::Ended), Some(("b", 10.0)), Some("b")));
        assert!(hands_over(Some(TrackEnd::Ended), Some(("b", 0.0)), Some("b")));
    }

    #[test]
    fn a_play_whose_preparation_went_stale_waits_for_speakers_not_for_apple() {
        let now = Instant::now();
        // Being prepared: woken by the preparation, no timer.
        assert!(!waits_for_speakers(false, true));
        // Prepared, or its preparation gone stale (none running): the device check runs every
        // 2 s, and nothing else (preparing again waits for speakers).
        assert!(waits_for_speakers(true, false));
        assert!(waits_for_speakers(false, false));
        let t = Timers::at(now, false, now, Some(waits_for_speakers(false, false)), now, std::iter::empty(), None, true, now, std::iter::empty());
        assert_eq!(t.earliest(), Some(now + DEVICE_RECHECK));
    }


    #[test]
    fn budget_a_loop_pass_with_the_largest_wanted_set_is_cheap() {
        // Largest plausible input: 500 wanted songs (the longest queue an AI client lists), a
        // dwell running for each, half of them failed recently, computed as 10,000 loop passes.
        let now = Instant::now();
        let wanted: Vec<String> = (0..500).map(|i| format!("{}", 1_000_000_000u64 + i)).collect();
        let since: HashMap<String, Instant> = wanted.iter().map(|id| (id.clone(), now)).collect();
        let failed: HashMap<String, Instant> = wanted.iter().step_by(2).map(|id| (id.clone(), now)).collect();
        let inflight = HashSet::new();
        let t = Instant::now();
        let mut picked = 0;
        for _ in 0..10_000 {
            let timers = Timers::at(
                now,
                false,
                now,
                None,
                now,
                since.values().map(|s| *s + DWELL),
                None,
                false,
                now + Duration::from_secs(600),
                std::iter::empty(),
            );
            assert_eq!(timers.earliest(), Some(now + DWELL));
            picked += to_prefetch(&wanted, |_| true, |_| false, &inflight, &[], &failed, |_| false, now, MAX_PREFETCH_WORKERS).len();
        }
        let took = t.elapsed();
        assert_eq!(picked, 10_000 * MAX_PREFETCH_WORKERS);
        assert!(took < Duration::from_secs(1), "10,000 loop passes took {took:?}");
    }

    // ---- the loop itself, over a stand-in for Windows and Apple ----

    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;

    /// A song the stand-in prepared.
    struct Prep {
        id: String,
        begins_at: f64,
        at: Instant,
        /// When its licence runs out; None for the seed, which has none.
        expires: Option<Instant>,
    }

    impl Song for Prep {
        fn begins_at(&self) -> f64 {
            self.begins_at
        }

        fn prepared_at(&self) -> Instant {
            self.at
        }

        fn timings(&self) -> (u64, u64, u64) {
            (1, 1, 1)
        }

        fn licence_expires(&self) -> Option<Instant> {
            self.expires
        }
    }

    /// A licence a stand-in renewal brought. Each one let go is counted ([`Stand::released`]).
    struct Lic {
        expires: Instant,
        released: Rc<Cell<usize>>,
    }

    impl Drop for Lic {
        fn drop(&mut self) {
            self.released.set(self.released.get() + 1);
        }
    }

    /// What each built pipeline has to say, by song: the stand-in's own (it plays once started) and
    /// what a test makes one say (an error, say).
    type Said = Rc<RefCell<HashMap<String, VecDeque<TrackEvent>>>>;

    /// The songs whose pipelines report a sign-in Apple refused, once ([`Pipeline::fatal`]).
    type Refused = Rc<RefCell<HashSet<String>>>;

    /// Every seek a pipeline was asked: the song, where its audio begins, and the place.
    type Sought = Rc<RefCell<Vec<(String, f64, f64)>>>;

    /// Where a song's pipeline is now, by song, as a test moves it on ([`at_place`]).
    type Clock = Rc<RefCell<HashMap<String, f64>>>;

    /// The pipelines, by the name their events go under ([`Built::key`]), whose next start fails,
    /// once.
    type Stuck = Rc<RefCell<HashSet<String>>>;

    /// Every volume a pipeline was given, as it was built and after: the name its events go under
    /// ([`Built::key`]), and the volume.
    type Volumes = Rc<RefCell<Vec<(String, f64)>>>;

    /// A pipeline the stand-in built.
    struct Built {
        id: String,
        serial: u64,
        begins_at: f64,
        position: f64,
        playing: bool,
        started: bool,
        events: Said,
        refused: Refused,
        sought: Sought,
        /// When its newest licence runs out (None for the seed), and the licences renewals brought.
        expires: Option<Instant>,
        licences: Vec<Lic>,
        /// The output it plays on ([`Pipeline::output`]).
        output: Option<String>,
        /// It can be built again from what it holds ([`Pipeline::movable`]).
        movable: bool,
        /// Where each song's pipeline is now, when a test says so (playback moving on).
        clock: Clock,
        /// Where a song's pipeline has played on to as the loop next reads its events, by the name
        /// they go under ([`at_place_as_read`]).
        on_read: Clock,
        volumes: Volumes,
        /// The name its events go under ([`Stand::track_says`]): its song's, except for one built
        /// paused ahead to hand the song over ([`Handoff`]), `<song>#ahead` until it starts, so a test
        /// tells it apart from the one that plays.
        key: String,
        stuck: Stuck,
    }

    impl Built {
        fn say(&self, e: TrackEvent) {
            self.events.borrow_mut().entry(self.key.clone()).or_default().push_back(e);
        }
    }

    impl Pipeline for Built {
        type Licence = Lic;

        fn serial(&self) -> u64 {
            self.serial
        }

        fn output(&self) -> Option<&str> {
            self.output.as_deref()
        }

        fn output_went(&mut self) {
            self.output = None;
        }

        fn take_licences_from(&mut self, other: &mut Built) {
            self.expires = self.expires.max(other.expires.take());
            self.licences.append(&mut other.licences);
        }

        fn movable(&self) -> bool {
            self.movable
        }

        fn licence_expires(&self) -> Option<Instant> {
            self.expires
        }

        fn keep_licence(&mut self, licence: Lic) {
            self.expires = Some(licence.expires);
            self.licences.push(licence);
        }

        fn fatal(&mut self) -> Option<(Fatal, anyhow::Error)> {
            self.refused.borrow_mut().remove(&self.id).then(|| {
                let fatal = Fatal::TokenRefused { status: 403 };
                (fatal.clone(), anyhow::anyhow!("licensing the stream's next key: HTTP 403").context(fatal))
            })
        }

        fn id(&self) -> &str {
            &self.id
        }

        fn duration(&self) -> f64 {
            200.0
        }

        fn begins_at(&self) -> f64 {
            self.begins_at
        }

        fn reaches(&self, position: f64) -> bool {
            position >= self.begins_at
        }

        fn seek(&self, position: f64) -> Result<()> {
            self.sought.borrow_mut().push((self.id.clone(), self.begins_at, position));
            Ok(())
        }

        fn set_volume(&self, volume: f64) -> Result<()> {
            self.volumes.borrow_mut().push((self.key.clone(), volume));
            Ok(())
        }

        fn is_playing(&self) -> bool {
            self.playing
        }

        fn pause(&mut self) -> Result<()> {
            self.playing = false;
            Ok(())
        }

        fn resume(&mut self) -> Result<()> {
            if self.stuck.borrow_mut().remove(&self.key) {
                anyhow::bail!("the media engine would not start");
            }
            // Started, a pipeline built ahead is the song's.
            self.key = self.id.clone();
            self.playing = true;
            let first = !std::mem::replace(&mut self.started, true);
            self.say(TrackEvent::Playing { first });
            Ok(())
        }

        fn position(&self) -> f64 {
            self.clock.borrow().get(&self.id).copied().unwrap_or(self.position)
        }

        fn poll(&mut self) -> Vec<TrackEvent> {
            if let Some(place) = self.on_read.borrow_mut().remove(&self.key) {
                self.clock.borrow_mut().insert(self.id.clone(), place);
            }
            self.events.borrow_mut().get_mut(&self.key).map(|q| q.drain(..).collect()).unwrap_or_default()
        }
    }

    /// Windows and Apple, stood in for: an audio output that is there or not, preparations that
    /// finish on the next pass, and pipelines that build or fail as a test says. It counts what the
    /// loop asks.
    struct Stand {
        output: Cell<bool>,
        /// The default output's id, while there is an output.
        default: RefCell<String>,
        /// The outputs besides the default that Windows has active (by id): `{usb}` at first.
        active: RefCell<HashSet<String>>,
        /// Outputs that went, even one Windows still names the default (its word may come first).
        gone: RefCell<HashSet<String>>,
        /// The output songs are built on (its id; None for Windows' default stream), as the loop set it.
        on: RefCell<Option<String>>,
        /// The output live stations are built on, as the loop set it.
        stations_on: RefCell<Option<String>>,
        /// Every pipeline built: the song, and the output it was built on.
        built_on: RefCell<Vec<(String, Option<String>)>>,
        /// How many times the loop asked whether an output is active.
        looks: Cell<usize>,
        /// Every preparation asked for: the song, and the place.
        prepared: RefCell<Vec<(String, f64)>>,
        /// Every pipeline built: the song, the place, and whether it played at once.
        built: RefCell<Vec<(String, f64, bool)>>,
        /// Why the next builds fail, in turn (each one once); a build with none left succeeds.
        failing: RefCell<VecDeque<String>>,
        /// Finished preparations and answered renewals, delivered before the script goes on.
        finished: RefCell<VecDeque<Msg<Prep, Lic>>>,
        /// Preparations finish by themselves (on the next pass); without, a test finishes each in
        /// the order it wants ([`finish`]).
        delivers: Cell<bool>,
        said: Said,
        /// Until when the loop slept at each pass (None: until a message came).
        dues: RefCell<Vec<Option<Instant>>>,
        /// The seed is kept, so the loop can warm from it.
        has_seed: bool,
        /// A warm-up (a pipeline built playing at volume 0) says nothing until a test makes it, as
        /// one whose protected path takes seconds to set up; without, it plays at once.
        warms_quietly: Cell<bool>,
        /// How long a licence lasts from when it is taken, by a preparation or a renewal.
        lifetime: Cell<Duration>,
        /// The serial the next pipeline built gets.
        serials: Cell<u64>,
        /// Every renewal asked: the song, and its pipeline's serial.
        renewals: RefCell<Vec<(String, u64)>>,
        /// Renewals answer by themselves (on the next pass); without, a test answers each
        /// ([`Stand::answer`]).
        renew_delivers: Cell<bool>,
        /// Why the next renewals fail, in turn (each one once); a renewal with none left brings a
        /// licence that lasts [`Stand::lifetime`].
        renew_failing: RefCell<VecDeque<String>>,
        /// How many licences that renewals brought were dropped, by anyone.
        released: Rc<Cell<usize>>,
        /// The licences the loop let go of through [`Media::let_go`], kept here (so not dropped) to
        /// tell that apart from the loop dropping one itself on its own thread.
        let_gone: RefCell<Vec<Lic>>,
        /// The songs whose pipelines report a sign-in Apple refused, as a live station's streamer
        /// does ([`Pipeline::fatal`]).
        refused: Refused,
        sought: Sought,
        /// Songs whose pipelines cannot be built again from what they hold, as a live station's.
        immovable: RefCell<HashSet<String>>,
        /// Every pipeline built again from another's ([`Media::rebuild`]): the song, the place,
        /// whether it played at once, and the output.
        moves: RefCell<Vec<(String, f64, bool, Option<String>)>>,
        /// For each of those, whether the pipeline it was built from still played then.
        from_playing: RefCell<Vec<bool>>,
        /// A pipeline built again playing says nothing until a test makes it (its Playing has not
        /// come yet); without, it says it plays at once.
        rebuilds_quietly: Cell<bool>,
        clock: Clock,
        on_read: Clock,
        stuck: Stuck,
        volumes: Volumes,
    }

    impl Stand {
        fn new(output: bool) -> Stand {
            Stand {
                output: Cell::new(output),
                default: RefCell::new("{speakers}".into()),
                active: RefCell::new(HashSet::from(["{usb}".to_string()])),
                gone: RefCell::default(),
                on: RefCell::default(),
                stations_on: RefCell::default(),
                built_on: RefCell::default(),
                looks: Cell::new(0),
                prepared: RefCell::default(),
                built: RefCell::default(),
                failing: RefCell::default(),
                finished: RefCell::default(),
                delivers: Cell::new(true),
                said: Said::default(),
                dues: RefCell::default(),
                has_seed: false,
                warms_quietly: Cell::new(false),
                lifetime: Cell::new(LICENCE_LIFETIME),
                serials: Cell::new(1),
                renewals: RefCell::default(),
                renew_delivers: Cell::new(true),
                renew_failing: RefCell::default(),
                released: Rc::default(),
                let_gone: RefCell::default(),
                refused: Refused::default(),
                sought: Sought::default(),
                immovable: RefCell::default(),
                moves: RefCell::default(),
                from_playing: RefCell::default(),
                rebuilds_quietly: Cell::new(false),
                clock: Clock::default(),
                on_read: Clock::default(),
                stuck: Stuck::default(),
                volumes: Volumes::default(),
            }
        }

        fn renewals_of(&self, id: &str) -> usize {
            self.renewals.borrow().iter().filter(|(r, _)| r == id).count()
        }

        /// Answers the renewal of the pipeline `serial` now: with a fresh licence, or failing with `why`.
        fn answer(&self, serial: u64, why: Option<&str>) {
            let answer = match why {
                Some(why) => Err(anyhow::anyhow!("{why}")),
                None => Ok(Lic { expires: Instant::now() + self.lifetime.get(), released: self.released.clone() }),
            };
            self.finished.borrow_mut().push_back(Msg::Renewed(serial, answer));
        }

        fn preparations_of(&self, id: &str) -> usize {
            self.prepared.borrow().iter().filter(|(p, _)| p == id).count()
        }

        fn builds_of(&self, id: &str) -> usize {
            self.built.borrow().iter().filter(|(b, _, _)| b == id).count()
        }

        /// Makes the pipeline of `id` say `e` on its next poll.
        fn track_says(&self, id: &str, e: TrackEvent) {
            self.said.borrow_mut().entry(id.to_string()).or_default().push_back(e);
        }

        /// Whether Windows has the output with this id active: the default (while there is an
        /// output), or one of the others it has active, unless it went.
        fn usable(&self, id: &str) -> bool {
            self.output.get() && !self.gone.borrow().contains(id) && (*self.default.borrow() == id || self.active.borrow().contains(id))
        }

        /// Where a pipeline of `id` is built now: a live station's output, or a song's.
        fn output_for(&self, id: &str) -> Option<String> {
            if self.immovable.borrow().contains(id) { self.stations_on.borrow().clone() } else { self.on.borrow().clone() }
        }
    }

    impl Media for Stand {
        type Song = Prep;
        type Track = Built;

        fn output_available(&self) -> bool {
            self.output.get()
        }

        fn default_output(&self) -> Option<String> {
            self.output.get().then(|| self.default.borrow().clone())
        }

        fn output_active(&self, id: &str) -> bool {
            self.looks.set(self.looks.get() + 1);
            self.usable(id)
        }

        fn prepare(&self, id: String, position: f64) {
            self.prepared.borrow_mut().push((id.clone(), position));
            if self.delivers.get() {
                self.finished.borrow_mut().push_back(finished_lasting(&id, position, self.lifetime.get()));
            }
        }

        fn start(&self, song: Prep, volume: f64, position: f64, autoplay: bool) -> Result<Built> {
            // As Windows says it with no output: the Media Engine cannot make its audio sink.
            if !self.output.get() {
                anyhow::bail!("{NO_SINK}");
            }
            // As Windows says it of an output that is not active (unplugged, asleep, turned off):
            // the Media Engine takes its id, and cannot make the audio sink on it.
            let on = self.output_for(&song.id);
            if on.as_deref().is_some_and(|id| !self.usable(id)) {
                anyhow::bail!("{NO_SINK}");
            }
            if let Some(why) = self.failing.borrow_mut().pop_front() {
                // A build that fails for want of an output: the output went as it was built, and
                // Windows has none from then on.
                if is_no_output(&why) {
                    self.output.set(false);
                }
                anyhow::bail!("{why}");
            }
            self.built.borrow_mut().push((song.id.clone(), position, autoplay));
            self.built_on.borrow_mut().push((song.id.clone(), on.clone()));
            let serial = self.serials.replace(self.serials.get() + 1);
            let mut t = Built {
                serial,
                begins_at: song.begins_at,
                position,
                playing: false,
                started: false,
                events: self.said.clone(),
                refused: self.refused.clone(),
                sought: self.sought.clone(),
                expires: song.expires,
                licences: Vec::new(),
                output: on,
                movable: song.id != "seed" && !self.immovable.borrow().contains(&song.id),
                clock: self.clock.clone(),
                on_read: self.on_read.clone(),
                volumes: self.volumes.clone(),
                key: song.id.clone(),
                stuck: self.stuck.clone(),
                id: song.id,
            };
            self.volumes.borrow_mut().push((t.key.clone(), volume));
            if autoplay && self.warms_quietly.get() && volume == 0.0 {
                t.playing = true;
            } else if autoplay {
                t.resume()?;
            }
            Ok(t)
        }

        fn rebuild(&self, track: &mut Built, volume: f64, position: f64, autoplay: bool) -> Result<Built> {
            assert!(track.movable, "{} cannot be built again from what it holds", track.id);
            // As for any build: no output, or one that is not active, and the audio sink cannot be made.
            if !self.output.get() || self.on.borrow().as_deref().is_some_and(|id| !self.usable(id)) {
                anyhow::bail!("{NO_SINK}");
            }
            if let Some(why) = self.failing.borrow_mut().pop_front() {
                if is_no_output(&why) {
                    self.output.set(false);
                }
                anyhow::bail!("{why}");
            }
            let on = self.on.borrow().clone();
            self.built.borrow_mut().push((track.id.clone(), position, autoplay));
            self.built_on.borrow_mut().push((track.id.clone(), on.clone()));
            self.moves.borrow_mut().push((track.id.clone(), position, autoplay, on.clone()));
            self.from_playing.borrow_mut().push(track.playing);
            let mut t = Built {
                id: track.id.clone(),
                serial: track.serial,
                begins_at: track.begins_at,
                position,
                playing: false,
                started: track.started,
                events: self.said.clone(),
                refused: self.refused.clone(),
                sought: self.sought.clone(),
                // Taken with the licences, as crate::player::Track::rebuild takes them.
                expires: track.expires.take(),
                licences: std::mem::take(&mut track.licences),
                output: on,
                movable: true,
                clock: self.clock.clone(),
                on_read: self.on_read.clone(),
                volumes: self.volumes.clone(),
                // Built paused from one that plays: the pipeline of a hand-off.
                key: if !autoplay && track.playing { format!("{}#ahead", track.id) } else { track.id.clone() },
                stuck: self.stuck.clone(),
            };
            self.volumes.borrow_mut().push((t.key.clone(), volume));
            if autoplay && self.rebuilds_quietly.get() {
                t.playing = true;
            } else if autoplay {
                t.resume()?;
            }
            Ok(t)
        }

        fn retire(&self, _track: Built) {}

        fn keep_as_seed(&self, _song: &Prep) {}

        fn set_output(&self, songs: Option<String>, stations: Option<String>) -> Option<String> {
            self.stations_on.replace(stations);
            self.on.replace(songs)
        }

        fn seed(&self) -> Option<Prep> {
            self.has_seed.then(|| Prep { id: "seed".into(), begins_at: 0.0, at: Instant::now(), expires: None })
        }

        fn renew(&self, track: &Built) {
            self.renewals.borrow_mut().push((track.id.clone(), track.serial));
            if self.renew_delivers.get() {
                let why = self.renew_failing.borrow_mut().pop_front();
                self.answer(track.serial, why.as_deref());
            }
        }

        fn let_go(&self, licence: Lic) {
            self.let_gone.borrow_mut().push(licence);
        }
    }

    /// A preparation of `id` at `position` that finished, with a licence that lasts as long as
    /// Apple's.
    fn finished(id: &str, position: f64) -> Msg<Prep, Lic> {
        finished_lasting(id, position, LICENCE_LIFETIME)
    }

    /// A preparation of `id` at `position` that finished, with a licence that lasts `lifetime`.
    fn finished_lasting(id: &str, position: f64, lifetime: Duration) -> Msg<Prep, Lic> {
        let at = Instant::now();
        Msg::Prepared(id.to_string(), Ok(Prep { id: id.to_string(), begins_at: position, at, expires: Some(at + lifetime) }))
    }

    /// The preparation of `id` at `position` finishes now (see [`Stand::delivers`]): one pass.
    fn finish(id: &str, position: f64) -> Step {
        Step::Send(finished(id, position))
    }

    /// What a pipeline built with no output fails with, as the engine logs it.
    const NO_SINK: &str = r#"media engine error code 4 (Err(Error { code: HRESULT(0xC00D36FA), message: "Activate failed to create mediasink." }))"#;

    /// What the loop said, in order.
    #[derive(Default)]
    struct Heard(RefCell<Vec<Event>>);

    impl Say for Heard {
        fn emit(&self, ev: Event) {
            self.0.borrow_mut().push(ev);
        }
    }

    impl Heard {
        fn count(&self, what: impl Fn(&Event) -> bool) -> usize {
            self.0.borrow().iter().filter(|e| what(e)).count()
        }
    }

    /// One step of a test's script.
    enum Step {
        /// A message for the loop: one pass.
        Send(Msg<Prep, Lic>),
        /// Time passes (the loop wakes for its timers, as after a dwell): one pass.
        Wait(Duration),
        /// Changes the stand-in (an output arrives, say), with no pass of its own.
        Act(Box<dyn FnOnce(&Stand)>),
        /// Looks at what was asked and said so far, with no pass of its own.
        Check(Box<dyn FnOnce(&Stand, &Heard)>),
    }

    fn cmd(c: Command) -> Step {
        Step::Send(Msg::Cmd(c))
    }

    fn prefetch(ids: &[&str]) -> Step {
        cmd(Command::Prefetch { catalog_ids: ids.iter().map(|s| s.to_string()).collect(), from: None, held: false })
    }

    /// Long enough for every dwell to end.
    fn dwell() -> Step {
        Step::Wait(DWELL + Duration::from_millis(30))
    }

    /// `n` passes with nothing new (pipeline events that say nothing).
    fn passes(n: usize) -> Vec<Step> {
        (0..n).map(|_| Step::Send(Msg::Wake)).collect()
    }

    /// How the loop starts in a test: no seed warming, the output as the stand-in has it at the
    /// start, and Windows telling of outputs.
    fn start(stand: &Stand) -> Start<Built> {
        Start {
            seed: None,
            idle_limit: Some(Duration::from_secs(600)),
            cold_limit: Duration::from_secs(600),
            position_every: Duration::from_millis(250),
            output: stand.default_output(),
            notified: true,
            renew_margin: RENEW_MARGIN,
            lapsed_wait: LAPSED_WAIT,
            renew_past_end: RENEW_PAST_END,
            unbuildable_for: UNBUILDABLE_FOR,
        }
    }

    /// Runs the loop over `stand` through `script` (see [`drive_from`]), started as [`start`] says.
    fn drive(stand: &Stand, script: Vec<Step>) -> (Heard, Exit<Built>) {
        drive_from(stand, start(stand), script)
    }

    /// A loop that asks for its next message more often than this in one test spins (it asks the
    /// stand-in for work on every pass, which answers it at once): the test fails rather than hangs.
    const MOST_PASSES: usize = 10_000;

    /// Runs the loop over `stand` through `script`: finished preparations are delivered first, as
    /// soon as the loop asks for its next message, then the script's steps; once both are done the
    /// loop is told to shut down.
    fn drive_from(stand: &Stand, start: Start<Built>, script: Vec<Step>) -> (Heard, Exit<Built>) {
        let heard = Heard::default();
        let mut script: VecDeque<Step> = script.into();
        let next_msg = |due: Option<Instant>| {
            stand.dues.borrow_mut().push(due);
            assert!(stand.dues.borrow().len() <= MOST_PASSES, "the loop spun: {MOST_PASSES} passes");
            loop {
                if let Some(m) = stand.finished.borrow_mut().pop_front() {
                    return Some(m);
                }
                match script.pop_front() {
                    Some(Step::Send(m)) => return Some(m),
                    Some(Step::Wait(d)) => {
                        std::thread::sleep(d);
                        return None;
                    }
                    Some(Step::Act(act)) => act(stand),
                    Some(Step::Check(check)) => check(stand, &heard),
                    None => return Some(Msg::Cmd(Command::Shutdown)),
                }
            }
        };
        let exit = run(stand, &heard, next_msg, start);
        (heard, exit)
    }

    /// An output arrives, and Windows says so.
    fn output_arrives() -> Vec<Step> {
        vec![Step::Act(Box::new(|s| s.output.set(true))), Step::Send(Msg::Outputs)]
    }

    /// Another output becomes the default, and Windows says so.
    fn default_becomes(id: &'static str) -> Vec<Step> {
        vec![Step::Act(Box::new(move |s| *s.default.borrow_mut() = id.into())), Step::Send(Msg::Outputs)]
    }

    fn no_output_told(heard: &Heard) -> usize {
        heard.count(|e| matches!(e, Event::NoOutputDevice))
    }

    /// The loop as the engine runs it: the song under the cursor is prepared once it has stayed
    /// wanted for the dwell and built ahead, paused, and the Play of it just starts that pipeline,
    /// with no second preparation (no second license).
    #[test]
    fn a_play_of_the_song_built_ahead_starts_it_with_no_second_preparation() {
        let stand = Stand::new(true);
        let mut script = vec![
            prefetch(&["a"]),
            Step::Check(Box::new(|s, _| assert!(s.prepared.borrow().is_empty(), "nothing is prepared before the dwell"))),
            dwell(),
        ];
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(*s.prepared.borrow(), vec![("a".to_string(), 0.0)]);
            assert_eq!(*s.built.borrow(), vec![("a".to_string(), 0.0, false)], "built ahead, paused");
            assert_eq!(heard.count(|e| matches!(e, Event::Prefetched { catalog_id } if catalog_id == "a")), 1);
        })));
        script.push(cmd(Command::Play { catalog_id: "a".into(), position: None }));
        script.extend(passes(2));
        let (heard, exit) = drive(&stand, script);
        assert_eq!(stand.preparations_of("a"), 1, "no second preparation");
        assert_eq!(stand.builds_of("a"), 1, "no second pipeline");
        assert_eq!(heard.count(|e| matches!(e, Event::Loading { catalog_id } if catalog_id == "a")), 1);
        assert_eq!(heard.count(|e| matches!(e, Event::Playing { catalog_id, .. } if catalog_id == "a")), 1);
        assert!(matches!(heard.0.borrow().last(), Some(Event::Exiting { reason }) if reason == "shutdown"));
        match exit {
            Exit::Leave(tracks) => assert_eq!(tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["a"], "the song playing is torn down as the engine goes"),
            Exit::Fatal { .. } => panic!("no fatal error"),
        }
    }

    // ---- a song held paused with no engine track (issue #101) ----

    /// The app's Prefetch for a song it holds paused with no engine track, at `from`.
    fn held_prefetch(ids: &[&str], from: f64) -> Step {
        cmd(Command::Prefetch { catalog_ids: ids.iter().map(|s| s.to_string()).collect(), from: Some(from), held: true })
    }

    /// A new player's Prefetch as it takes over the song that plays at `from` elsewhere.
    fn take_over_prefetch(ids: &[&str], from: f64) -> Step {
        cmd(Command::Prefetch { catalog_ids: ids.iter().map(|s| s.to_string()).collect(), from: Some(from), held: false })
    }

    fn play_at(id: &str, position: Option<f64>) -> Step {
        cmd(Command::Play { catalog_id: id.into(), position })
    }

    fn played(heard: &Heard, id: &str) -> usize {
        heard.count(|e| matches!(e, Event::Playing { catalog_id, .. } if catalog_id == id))
    }

    /// A new engine for a paused song (the app holds it at 83 s, issue #101): the song is prepared at
    /// its place and built there, paused, and the next songs are prepared, and the one after it is
    /// built too. Space (a Play at the place) starts the built song, and Next then starts the next
    /// one: nothing is prepared or built again, so both are as fast as from a song built ahead.
    #[test]
    fn a_held_song_and_the_one_after_it_are_built_so_space_and_then_next_start_at_once() {
        let stand = Stand::new(true);
        let mut script = vec![held_prefetch(&["c0", "c1", "c2"], 83.0), dwell()];
        script.extend(passes(4));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(*s.prepared.borrow(), vec![("c0".to_string(), 83.0), ("c1".to_string(), 0.0), ("c2".to_string(), 0.0)]);
            assert_eq!(*s.built.borrow(), vec![("c0".to_string(), 83.0, false), ("c1".to_string(), 0.0, false)], "the held song at its place, and the next from its start");
            assert_eq!(heard.count(|e| matches!(e, Event::Prefetched { .. })), 3);
            assert_eq!(heard.count(|e| matches!(e, Event::Playing { .. })), 0);
        })));
        // Space: a Play at the place.
        script.push(play_at("c0", Some(83.0)));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(s.prepared.borrow().len(), 3, "no preparation for the Play");
            assert_eq!(s.built.borrow().len(), 2, "no pipeline built for the Play");
            assert_eq!(played(heard, "c0"), 1);
        })));
        // The app's Prefetch after the Play names the next songs; then Next.
        script.push(prefetch(&["c1", "c2"]));
        script.extend(passes(2));
        script.push(play_at("c1", None));
        script.extend(passes(2));
        let (heard, _) = drive(&stand, script);
        assert_eq!(stand.prepared.borrow().len(), 3, "nothing was prepared again");
        assert_eq!(*stand.built.borrow(), vec![("c0".to_string(), 83.0, false), ("c1".to_string(), 0.0, false)], "nothing was built again");
        assert_eq!(played(&heard, "c0"), 1);
        assert_eq!(played(&heard, "c1"), 1);
        assert_eq!(heard.count(|e| matches!(e, Event::Loading { .. })), 2);
    }

    /// Next while the song is held starts the song after it from what was built, and the held song is
    /// let go; the song after that is built next as the app names it.
    #[test]
    fn next_while_a_song_is_held_starts_the_one_built_after_it() {
        let stand = Stand::new(true);
        let mut script = vec![held_prefetch(&["c0", "c1", "c2"], 83.0), dwell()];
        script.extend(passes(4));
        script.push(play_at("c1", None));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(s.prepared.borrow().len(), 3, "no preparation for the Play");
            assert_eq!(s.built.borrow().len(), 2, "no pipeline built for the Play");
            assert_eq!(played(heard, "c1"), 1);
            assert_eq!(played(heard, "c0"), 0);
        })));
        script.push(prefetch(&["c2", "c3"]));
        script.extend(passes(2));
        let (heard, exit) = drive(&stand, script);
        assert_eq!(stand.builds_of("c2"), 1, "the song after it is built next from its preparation");
        assert_eq!(stand.preparations_of("c2"), 1);
        assert_eq!(stand.preparations_of("c0"), 1, "the held song, played past, is not prepared again");
        assert_eq!(played(&heard, "c1"), 1);
        match exit {
            Exit::Leave(tracks) => assert_eq!(tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["c1", "c2"], "the held song was let go"),
            Exit::Fatal { .. } => panic!("no fatal error"),
        }
    }

    /// A song stopped as it loaded (Space while loading) is held paused by the app, with the song
    /// after it built already: that one stays built, as the second, while the held song is prepared
    /// and built at its place. Space and then Next start them with nothing built twice.
    #[test]
    fn the_next_song_built_already_stays_built_when_the_song_before_it_is_held() {
        let stand = Stand::new(true);
        let mut script = vec![cmd(Command::Play { catalog_id: "c0".into(), position: None })];
        script.extend(passes(2));
        script.push(prefetch(&["c1", "c2"]));
        script.push(dwell());
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(*s.built.borrow(), vec![("c0".to_string(), 0.0, true), ("c1".to_string(), 0.0, false)]);
        })));
        script.push(cmd(Command::Stop));
        script.push(held_prefetch(&["c0", "c1", "c2"], 40.0));
        script.push(dwell());
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(*s.built.borrow(), vec![("c0".to_string(), 0.0, true), ("c1".to_string(), 0.0, false), ("c0".to_string(), 40.0, false)]);
        })));
        script.push(play_at("c0", Some(42.0)));
        script.push(prefetch(&["c1", "c2"]));
        script.push(play_at("c1", None));
        script.extend(passes(2));
        let (heard, _) = drive(&stand, script);
        assert_eq!(stand.builds_of("c1"), 1, "the next song was never built again");
        assert_eq!(stand.preparations_of("c1"), 1);
        assert_eq!(*stand.prepared.borrow(), vec![("c0".to_string(), 0.0), ("c1".to_string(), 0.0), ("c2".to_string(), 0.0), ("c0".to_string(), 40.0)]);
        assert_eq!(played(&heard, "c0"), 2, "from its start, and again from the place it was held at");
        assert_eq!(played(&heard, "c1"), 1);
    }

    /// The app takes a playing song for lost (it went quiet after an error) and, before the late
    /// report comes, names it held at its place with the songs after it (a key moved the cursor,
    /// say). This engine still plays it: the set is the songs after it, so the next song stays built,
    /// and starts by itself from that pipeline as the song ends, with nothing prepared or built again.
    #[test]
    fn a_held_set_for_the_song_still_playing_keeps_the_next_song_built_for_its_end() {
        let stand = Stand::new(true);
        let mut script = vec![play_at("c0", None)];
        script.extend(passes(2));
        script.push(prefetch(&["c1", "c2"]));
        script.push(dwell());
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(*s.built.borrow(), vec![("c0".to_string(), 0.0, true), ("c1".to_string(), 0.0, false)]);
        })));
        script.push(held_prefetch(&["c0", "c1", "c2"], 40.0));
        script.push(dwell());
        script.extend(passes(3));
        script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Ended))));
        script.extend(passes(2));
        let (heard, exit) = drive(&stand, script);
        assert_eq!(stand.builds_of("c1"), 1, "the next song started from the pipeline built for it");
        assert_eq!(stand.preparations_of("c1"), 1, "and was not prepared again");
        assert_eq!(stand.preparations_of("c0"), 1, "the song still playing is not prepared at the place");
        assert_eq!(heard.count(|e| matches!(e, Event::Loading { catalog_id } if catalog_id == "c1")), 1, "started by the engine as the song ended");
        assert_eq!(played(&heard, "c1"), 1);
        match exit {
            Exit::Leave(tracks) => assert_eq!(tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["c1"]),
            Exit::Fatal { .. } => panic!("no fatal error"),
        }
    }

    /// The engine starts the next song by itself as a song ends, on the output it was built for. The
    /// player's Play of that song a moment later is its word for the same start, and the song plays
    /// on. When the output moved in between (the chosen output came back), the engine moves the song
    /// there itself, built again from what it holds with no preparation and handed over as it reaches
    /// the place it was built at, and the late Play is still the word for that start: it neither
    /// stops the hand-off nor builds anything more.
    #[test]
    fn a_song_the_engine_just_started_moves_with_the_output_and_the_late_play_keeps_it() {
        for moved in [false, true] {
            let stand = Stand::new(true);
            let mut script = vec![play_at("c0", None)];
            script.extend(passes(2));
            script.push(prefetch(&["c1"]));
            script.push(dwell());
            script.extend(passes(3));
            script.push(Step::Check(Box::new(|s, _| {
                assert_eq!(*s.built.borrow(), vec![("c0".to_string(), 0.0, true), ("c1".to_string(), 0.0, false)]);
            })));
            script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Ended))));
            script.extend(passes(2));
            script.push(Step::Check(Box::new(|_, heard| {
                assert_eq!(heard.count(|e| matches!(e, Event::Loading { catalog_id } if catalog_id == "c1")), 1, "started by the engine as the song ended");
            })));
            if moved {
                script.push(cmd(Command::SetOutput { device: Some("{usb}".into()) }));
            }
            script.push(play_at("c1", Some(0.5)));
            script.extend(passes(3));
            if moved {
                script.extend(reaches("c1", 1.0));
            }
            let (heard, exit) = drive(&stand, script);
            let mut built = vec![("c0".to_string(), 0.0, true), ("c1".to_string(), 0.0, false)];
            if moved {
                built.push(("c1".to_string(), 1.0, false));
            }
            assert_eq!(*stand.built.borrow(), built, "moved: {moved}");
            assert_eq!(stand.moves.borrow().len(), usize::from(moved), "moved: {moved}");
            assert_eq!(stand.preparations_of("c1"), 1, "never prepared again; moved: {moved}");
            assert_eq!(heard.count(|e| matches!(e, Event::Loading { catalog_id } if catalog_id == "c1")), 1, "moved: {moved}");
            match exit {
                Exit::Leave(tracks) => {
                    assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.playing)).collect::<Vec<_>>(), [("c1", true)], "moved: {moved}");
                    assert_eq!(tracks[0].output.as_deref(), Some(if moved { "{usb}" } else { SPEAKERS }), "moved: {moved}");
                }
                Exit::Fatal { .. } => panic!("no fatal error"),
            }
        }
    }

    /// The engine starts the next song by itself as a song ends, and the default output it plays on
    /// goes while Windows still names it the default, so the song is held silent at its place. The
    /// player's late Play of that song is its word for the start the engine made: it leaves the song
    /// held rather than start it silent where Windows' late move could jump it on, and the song is
    /// built again playing at its place as Windows names another default. So it does when the song
    /// was paused in between, on the output that went: it goes back in the hold.
    #[test]
    fn the_late_play_of_a_song_the_engine_started_leaves_it_held() {
        for paused in [false, true] {
            let stand = Stand::new(true);
            let mut script = vec![play_at("c0", None)];
            script.extend(passes(2));
            script.extend([prefetch(&["c1"]), dwell()]);
            script.extend(passes(3));
            script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Ended))));
            script.extend(passes(2));
            script.extend([at_place("c1", 0.3), output_goes(SPEAKERS), windows_says()]);
            script.extend(passes(1));
            if paused {
                script.push(cmd(Command::Pause));
                script.extend(passes(1));
            }
            script.push(play_at("c1", Some(0.5)));
            script.extend(passes(1));
            script.push(Step::Check(Box::new(move |s, heard| {
                assert_eq!(played(heard, "c1"), 1, "not started again where it is: paused {paused}");
                assert_eq!(last_volume(s, "c1"), Some(0.0), "still silent: paused {paused}");
            })));
            script.extend(default_becomes("{headphones}"));
            script.extend(passes(2));
            let (heard, exit) = drive(&stand, script);
            assert_eq!(*stand.moves.borrow(), [("c1".to_string(), 0.3, true, Some("{headphones}".to_string()))], "paused {paused}");
            assert_eq!(*stand.from_playing.borrow(), [false], "held paused until then: paused {paused}");
            assert_eq!((stand.preparations_of("c1"), errors(&heard), played(&heard, "c1")), (1, 0, 2), "paused {paused}");
            let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
            assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [("c1", Some("{headphones}"), true)], "paused {paused}");
        }
    }

    // ---- the output chosen in Settings (issue #6) ----

    /// The stand-in's default output, by its id: where songs are built with no output chosen.
    const SPEAKERS: &str = "{speakers}";

    fn set_output(device: Option<&str>) -> Step {
        cmd(Command::SetOutput { device: device.map(str::to_owned) })
    }

    /// The pipeline of `id` plays on to `place` seconds, and the loop wakes for the hand-off it waits
    /// to start there: one pass.
    fn reaches(id: &'static str, place: f64) -> Vec<Step> {
        vec![at_place(id, place), Step::Send(Msg::Wake)]
    }

    /// The output `id` is unplugged (or asleep, or turned off): Windows has it, but not active. No
    /// word of it to the loop.
    fn unplugged(id: &'static str) -> Step {
        Step::Act(Box::new(move |s| {
            s.active.borrow_mut().remove(id);
        }))
    }

    /// The output `id` is plugged back in. No word of it to the loop.
    fn plugged(id: &'static str) -> Step {
        Step::Act(Box::new(move |s| {
            s.active.borrow_mut().insert(id.to_string());
        }))
    }

    /// Windows' word that the endpoints changed.
    fn windows_says() -> Step {
        Step::Send(Msg::Outputs)
    }

    /// The pipeline of `id` has played on to `place` seconds. No pass of its own.
    fn at_place(id: &'static str, place: f64) -> Step {
        Step::Act(Box::new(move |s| {
            s.clock.borrow_mut().insert(id.to_string(), place);
        }))
    }

    /// The pipeline whose events go under `key` (see [`Built::key`]) has played on to `place` seconds
    /// as the loop next reads its events: after the loop looked at it for a hand-off under way, and
    /// before its events. No pass of its own.
    fn at_place_as_read(key: &'static str, place: f64) -> Step {
        Step::Act(Box::new(move |s| {
            s.on_read.borrow_mut().insert(key.to_string(), place);
        }))
    }

    /// What a pipeline whose output went fails with, as the engine logs it.
    const DEVICE_GONE: &str = "media engine error code 4 (Err(Error { code: HRESULT(0x88890004), message: \"The audio endpoint device has been unplugged\" }))";

    fn on(id: &str, output: Option<&str>) -> (String, Option<String>) {
        (id.to_string(), output.map(str::to_owned))
    }

    fn errors(heard: &Heard) -> usize {
        heard.count(|e| matches!(e, Event::Error { .. }))
    }

    /// The output chosen is not there as a song is built (unplugged, a headset asleep, turned off):
    /// the song is built on the default output and plays, with no error. Before, the Media Engine
    /// was handed the missing output's id and failed as it made its audio sink, and the song did
    /// not play. A song built ahead goes to the default too, and its Play starts it.
    #[test]
    fn a_chosen_output_that_is_not_there_has_the_song_built_on_the_default_and_played() {
        for ahead in [false, true] {
            let stand = Stand::new(true);
            let mut script = vec![unplugged("{usb}"), set_output(Some("{usb}"))];
            if ahead {
                script.extend([prefetch(&["a"]), dwell()]);
                script.extend(passes(3));
            }
            script.push(play_at("a", None));
            script.extend(passes(3));
            let (heard, _) = drive(&stand, script);
            assert_eq!(*stand.built_on.borrow(), [on("a", Some(SPEAKERS))], "ahead: {ahead}");
            assert_eq!(played(&heard, "a"), 1, "ahead: {ahead}");
            assert_eq!((errors(&heard), no_output_told(&heard)), (0, 0), "ahead: {ahead}");
            assert_eq!(stand.looks.get(), 1, "looked at as the player named it, and not as songs were built");
        }
    }

    /// With no output chosen the chosen output is never looked at, whatever is built and whatever
    /// Windows says (songs go on the default output by its id, which the loop knows from Windows'
    /// word); with one chosen, it is looked at as the player names it and on Windows' word, and never
    /// as a song is built or played. On Windows' word the output the song that plays is on is looked
    /// at too, once: whether it is still there.
    #[test]
    fn the_chosen_output_is_looked_at_only_when_named_and_on_windows_word() {
        for chosen in [false, true] {
            let stand = Stand::new(true);
            let mut script = Vec::new();
            if chosen {
                script.push(set_output(Some("{usb}")));
            }
            // A song built ahead and played, then the next built ahead and played.
            for id in ["a", "b"] {
                script.extend([prefetch(&[id]), dwell()]);
                script.extend(passes(3));
                script.push(play_at(id, None));
                script.extend(passes(2));
            }
            script.push(Step::Check(Box::new(move |s, _| assert_eq!(s.looks.get(), usize::from(chosen), "chosen: {chosen}"))));
            script.push(windows_says());
            script.extend(passes(2));
            let (heard, _) = drive(&stand, script);
            assert_eq!(stand.looks.get(), 2 * usize::from(chosen) + 1, "chosen: {chosen}");
            let output = Some(if chosen { "{usb}" } else { SPEAKERS });
            assert_eq!(*stand.built_on.borrow(), [on("a", output), on("b", output)], "chosen: {chosen}");
            assert_eq!(errors(&heard), 0);
        }
    }

    /// Songs built ahead on the default while the chosen output was away (the held song and the one
    /// after it, as a new engine builds for a paused song) are built again on the chosen output once
    /// Windows says it is back, from what they hold (no preparation): once for a burst of words, and
    /// nothing more after it.
    #[test]
    fn songs_built_ahead_on_the_default_go_to_the_chosen_output_once_it_is_back() {
        let stand = Stand::new(true);
        let mut script = vec![unplugged("{usb}"), set_output(Some("{usb}")), held_prefetch(&["c0", "c1"], 83.0), dwell()];
        script.extend(passes(4));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(*s.built.borrow(), vec![("c0".to_string(), 83.0, false), ("c1".to_string(), 0.0, false)]);
            assert_eq!(*s.built_on.borrow(), [on("c0", Some(SPEAKERS)), on("c1", Some(SPEAKERS))], "on the default meanwhile");
        })));
        // Plugged back in: Windows says so several times over, as it does.
        script.push(plugged("{usb}"));
        script.extend((0..5).map(|_| windows_says()));
        script.extend(passes(4));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(*s.built_on.borrow(), [on("c0", Some(SPEAKERS)), on("c1", Some(SPEAKERS)), on("c0", Some("{usb}")), on("c1", Some("{usb}"))], "built again on it, once");
            assert_eq!(s.built.borrow()[2], ("c0".to_string(), 83.0, false), "the held song at its place again");
        })));
        // More words that change nothing build nothing.
        script.extend((0..3).map(|_| windows_says()));
        script.extend(passes(3));
        // Space on the held song starts the pipeline built on the chosen output.
        script.push(play_at("c0", Some(83.0)));
        script.extend(passes(2));
        let (heard, _) = drive(&stand, script);
        assert_eq!(stand.built_on.borrow().len(), 4, "nothing more was built: {:?}", stand.built_on.borrow());
        assert_eq!(*stand.moves.borrow(), [("c0".to_string(), 83.0, false, Some("{usb}".to_string())), ("c1".to_string(), 0.0, false, Some("{usb}".to_string()))]);
        assert_eq!((stand.preparations_of("c0"), stand.preparations_of("c1")), (1, 1), "moved with no preparation");
        assert_eq!(played(&heard, "c0"), 1);
        assert_eq!(errors(&heard), 0);
    }

    /// Windows' word that changes nothing for the output songs are built on builds nothing again: the
    /// chosen output still there, another endpoint (a microphone), or the player naming the output
    /// builds go to already.
    #[test]
    fn nothing_is_built_again_when_the_output_songs_are_built_on_stays() {
        let stand = Stand::new(true);
        let mut script = vec![set_output(Some("{usb}")), prefetch(&["a"]), dwell()];
        script.extend(passes(3));
        script.extend((0..3).map(|_| windows_says()));
        script.push(set_output(Some("{usb}")));
        script.extend(passes(3));
        let _ = drive(&stand, script);
        assert_eq!(*stand.built_on.borrow(), [on("a", Some("{usb}"))]);
        assert_eq!(stand.preparations_of("a"), 1);
    }

    /// The chosen output pulled out while a song plays on it and the next is built ahead there. The
    /// player lists the outputs and tells the engine the default (SetOutput, and nothing more), and
    /// the engine hears Windows too, whichever comes first. The song that plays is not left to
    /// Windows' own move (which skipped about 2 s of it): it is built again at once on the default,
    /// at 42 s, the place its pipeline holds, and the next song with it, paused. Plugged back in, the
    /// player names it again (it told the engine the default meanwhile), and the default it plays on
    /// is still there: the song is handed over, built on it paused a second ahead (51 s) while it
    /// plays on and started as it reaches that place, and the next song is built again there.
    /// Nothing is prepared again, and the app hears no Loading and no error.
    #[test]
    fn the_engine_moves_what_it_holds_when_the_chosen_output_goes_and_comes_back() {
        for engine_first in [true, false] {
            let stand = Stand::new(true);
            let mut script = vec![set_output(Some("{usb}")), prefetch(&["c0"]), dwell()];
            script.extend(passes(3));
            script.push(play_at("c0", None));
            script.extend([prefetch(&["c1"]), dwell()]);
            script.extend(passes(3));
            script.push(Step::Check(Box::new(|s, _| assert_eq!(*s.built_on.borrow(), [on("c0", Some("{usb}")), on("c1", Some("{usb}"))]))));
            for (change, output, place) in [(unplugged("{usb}"), None, 42.0), (plugged("{usb}"), Some("{usb}"), 50.0)] {
                script.push(at_place("c0", place));
                script.push(change);
                if engine_first {
                    script.push(windows_says());
                    script.extend(passes(3));
                    script.push(set_output(output));
                } else {
                    script.push(set_output(output));
                    script.extend(passes(3));
                    script.push(windows_says());
                }
                script.extend(passes(4));
            }
            script.push(Step::Check(Box::new(|s, _| assert_eq!(s.moves.borrow().len(), 4, "built ahead to hand over, not handed over yet"))));
            script.extend(reaches("c0", 51.0));
            script.extend(passes(2));
            let (heard, exit) = drive(&stand, script);
            let built = stand.built_on.borrow().clone();
            let of = |song: &str| built.iter().filter(|(id, _)| id == song).cloned().collect::<Vec<_>>();
            assert_eq!(of("c0"), [on("c0", Some("{usb}")), on("c0", Some(SPEAKERS)), on("c0", Some("{usb}"))], "built again as it went, and as it came back; engine first: {engine_first}");
            assert_eq!(of("c1"), [on("c1", Some("{usb}")), on("c1", Some(SPEAKERS)), on("c1", Some("{usb}"))], "engine first: {engine_first}");
            let moves = stand.moves.borrow().clone();
            let to = |id: &str| Some(id.to_string());
            assert_eq!(
                moves,
                [
                    ("c0".to_string(), 42.0, true, to(SPEAKERS)),
                    ("c1".to_string(), 0.0, false, to(SPEAKERS)),
                    ("c0".to_string(), 51.0, false, to("{usb}")),
                    ("c1".to_string(), 0.0, false, to("{usb}"))
                ],
                "engine first: {engine_first}"
            );
            assert_eq!((stand.preparations_of("c0"), stand.preparations_of("c1")), (1, 1), "nothing prepared again");
            assert_eq!(heard.count(|e| matches!(e, Event::Loading { .. })), 1, "only the Play's");
            assert_eq!(played(&heard, "c0"), 3, "played, and played on where it moved to, twice");
            assert_eq!(heard.count(|e| matches!(e, Event::Playing { first_audio_ms: Some(_), .. })), 1, "the song's first audio once");
            assert_eq!(errors(&heard), 0);
            let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
            assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [("c0", Some("{usb}"), true), ("c1", Some("{usb}"), false)]);
        }
    }

    /// Without Windows' word on the endpoints, the chosen output is looked at as each song is built:
    /// a song built after it was pulled out goes to the default.
    #[test]
    fn without_windows_word_the_chosen_output_is_looked_at_as_each_song_is_built() {
        let stand = Stand::new(true);
        let mut script = vec![set_output(Some("{usb}")), prefetch(&["a"]), dwell()];
        script.extend(passes(3));
        script.push(unplugged("{usb}"));
        script.extend([prefetch(&["b"]), dwell()]);
        script.extend(passes(3));
        script.push(play_at("b", None));
        script.extend(passes(2));
        let (heard, _) = drive_from(&stand, Start { notified: false, ..start(&stand) }, script);
        assert_eq!(*stand.built_on.borrow(), [on("a", Some("{usb}")), on("b", None)]);
        assert_eq!((played(&heard, "b"), errors(&heard)), (1, 0));
    }

    /// A warm-up of a song (no seed kept, so it is licensed) is still setting up when the output
    /// moves. A Play of that song would adopt it, on the old output: it is let go instead, and the
    /// song is built again for the Play on the new one. With no move, the Play adopts it.
    #[test]
    fn a_warm_up_on_the_old_output_is_not_adopted_once_the_output_moved() {
        for moved in [false, true] {
            let stand = Stand::new(true);
            stand.warms_quietly.set(true);
            let mut script = vec![cmd(Command::Warm { catalog_id: "a".into() })];
            script.extend(passes(2));
            script.push(Step::Check(Box::new(|s, _| assert_eq!(*s.built_on.borrow(), [on("a", Some(SPEAKERS))], "warming, silent, on the default"))));
            if moved {
                script.push(set_output(Some("{usb}")));
            }
            script.push(play_at("a", None));
            script.push(Step::Act(Box::new(|s| s.track_says("a", TrackEvent::Playing { first: true }))));
            script.extend(passes(3));
            let (heard, _) = drive(&stand, script);
            let mut built = vec![on("a", Some(SPEAKERS))];
            if moved {
                built.push(on("a", Some("{usb}")));
            }
            assert_eq!(*stand.built_on.borrow(), built, "moved: {moved}");
            assert_eq!(stand.preparations_of("a"), 1 + usize::from(moved), "moved: {moved}");
            assert!(played(&heard, "a") >= 1, "moved: {moved}");
        }
    }

    /// The player names another output while a song plays (Settings, or the chosen output listed
    /// again), and the one it plays on is still there: the engine hands the song over. It builds it
    /// there from what it holds, paused, a second ahead of its place (43 s), while it plays on, and
    /// starts that pipeline only as the old one reaches 43 s, letting the old one go at once: no part
    /// of the song is skipped or heard twice, and the silence is the start of a pipeline built paused.
    /// There is no preparation; the app hears no Loading, and the song's first audio is not told
    /// again. The system default named while the chosen output is still there moves it back the same
    /// way, and naming the output it plays on already moves nothing.
    #[test]
    fn the_song_that_plays_goes_where_the_player_names_at_its_place_with_no_preparation() {
        let stand = Stand::new(true);
        let mut script = vec![prefetch(&["c0"]), dwell()];
        script.extend(passes(3));
        script.push(play_at("c0", None));
        script.extend(passes(2));
        script.push(at_place("c0", 42.0));
        script.push(set_output(Some("{usb}")));
        script.extend(passes(2));
        script.extend(reaches("c0", 42.6));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(*s.moves.borrow(), [("c0".to_string(), 43.0, false, Some("{usb}".to_string()))], "built ahead, paused");
            assert_eq!(played(heard, "c0"), 1, "it plays on where it was until it reaches that place");
        })));
        script.extend(reaches("c0", 43.0));
        script.push(Step::Check(Box::new(|_, heard| assert_eq!(played(heard, "c0"), 2, "playing where it moved to"))));
        script.push(at_place("c0", 60.0));
        script.push(set_output(None));
        script.extend(passes(2));
        script.extend(reaches("c0", 61.0));
        script.push(set_output(None));
        script.extend(passes(2));
        let (heard, exit) = drive(&stand, script);
        assert_eq!(
            *stand.moves.borrow(),
            [("c0".to_string(), 43.0, false, Some("{usb}".to_string())), ("c0".to_string(), 61.0, false, Some(SPEAKERS.to_string()))],
            "moved there, and back, from a second past its place each time; then nothing"
        );
        assert_eq!(stand.preparations_of("c0"), 1, "no preparation for a move");
        assert_eq!(played(&heard, "c0"), 3);
        assert_eq!(heard.count(|e| matches!(e, Event::Loading { .. })), 1, "only the Play's");
        assert_eq!(heard.count(|e| matches!(e, Event::Playing { first_audio_ms: Some(_), .. })), 1, "the song's first audio once");
        assert_eq!(errors(&heard), 0);
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.serial, t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [("c0", 1, Some(SPEAKERS), true)], "one pipeline, the song's serial");
    }

    /// What a move of a song that plays costs, the two ways, in the stand-in's terms. Handed over
    /// ([`Handoff`]), the new pipeline starts at exactly the place the old one reached as it was let
    /// go: nothing skipped, nothing heard twice. Built again at its place (here, near the song's end,
    /// where there is no room to hand over), the new pipeline starts at the place read before its
    /// build, while the old one played on through the build and then went silent: on the PC that is
    /// about 0.1 s heard twice and 0.4 s of silence (a build of 112 ms, playing 548 ms after the
    /// call, measured). Neither prepares the song again.
    #[test]
    fn a_hand_off_starts_the_new_pipeline_at_the_place_the_old_one_reached() {
        for near_end in [false, true] {
            let stand = Stand::new(true);
            let mut script = vec![play_at("c0", None)];
            script.extend(passes(2));
            let at = if near_end { 198.5 } else { 42.0 };
            script.push(at_place("c0", at));
            script.push(set_output(Some("{usb}")));
            script.extend(passes(1));
            // The old pipeline plays on: where it is when the new one starts.
            script.extend(reaches("c0", at + 1.0));
            let (heard, exit) = drive(&stand, script);
            let moves = stand.moves.borrow().clone();
            let (_, built_at, playing_at_once, to) = moves.first().cloned().expect("moved");
            assert_eq!(moves.len(), 1, "near the end: {near_end}");
            assert_eq!(to.as_deref(), Some("{usb}"));
            if near_end {
                assert_eq!((built_at, playing_at_once), (at, true), "built again at the place read before its build, playing");
            } else {
                assert_eq!((built_at, playing_at_once), (at + 1.0, false), "built ahead, paused, and started as the old one reached that place");
            }
            assert_eq!(stand.preparations_of("c0"), 1, "near the end: {near_end}");
            assert_eq!((played(&heard, "c0"), errors(&heard)), (2, 0), "near the end: {near_end}");
            let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
            assert_eq!(tracks.iter().map(|t| (t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [(Some("{usb}"), true)], "near the end: {near_end}");
        }
    }

    /// A hand-off waits for the song to reach its place, and is let go when the song no longer plays
    /// there: a Pause (the paused song is built again paused at its place instead), a seek (it is
    /// handed over from the place sought), or a Stop. A hand-off whose song never reaches its place
    /// (it stalled) is given up, and the song is built again at its place. Nothing is prepared, and
    /// the licences stay with the pipeline that plays until the hand-off.
    #[test]
    fn a_hand_off_is_let_go_when_its_song_no_longer_plays_there() {
        for case in ["pause", "seek", "stop", "stalls"] {
            let stand = Stand::new(true);
            let mut script = vec![play_at("c0", None)];
            script.extend(passes(2));
            script.push(at_place("c0", 42.0));
            script.push(set_output(Some("{usb}")));
            script.extend(passes(1));
            script.push(Step::Check(Box::new(move |s, _| assert_eq!(s.moves.borrow().len(), 1, "built ahead: {case}"))));
            match case {
                "pause" => script.push(cmd(Command::Pause)),
                "seek" => {
                    script.push(at_place("c0", 100.0));
                    script.push(seek(100.0));
                }
                "stop" => script.push(cmd(Command::Stop)),
                _ => script.push(Step::Wait(HANDOFF_GRACE + Duration::from_secs_f64(HANDOFF_LEAD) + ms(50))),
            }
            script.extend(passes(2));
            if case == "seek" {
                script.extend(reaches("c0", 101.0));
            }
            let (heard, exit) = drive(&stand, script);
            let moves = stand.moves.borrow().clone();
            let to = Some("{usb}".to_string());
            let expected = match case {
                "pause" => vec![("c0".to_string(), 43.0, false, to.clone()), ("c0".to_string(), 42.0, false, to.clone())],
                "seek" => vec![("c0".to_string(), 43.0, false, to.clone()), ("c0".to_string(), 101.0, false, to.clone())],
                "stop" => vec![("c0".to_string(), 43.0, false, to.clone())],
                _ => vec![("c0".to_string(), 43.0, false, to.clone()), ("c0".to_string(), 42.0, true, to.clone())],
            };
            assert_eq!(moves, expected, "{case}");
            assert_eq!(stand.preparations_of("c0"), 1, "{case}");
            assert_eq!(errors(&heard), 0, "{case}");
            let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
            let left: Vec<_> = tracks.iter().map(|t| (t.output.as_deref(), t.playing, t.expires.is_some())).collect();
            match case {
                "stop" => assert!(left.is_empty(), "{case}: {left:?}"),
                "pause" => assert_eq!(left, [(Some("{usb}"), false, true)], "{case}"),
                _ => assert_eq!(left, [(Some("{usb}"), true, true)], "{case}"),
            }
        }
    }

    /// The old pipeline of a hand-off says it waits for data short of the hand-off's place (as when
    /// the output it was just moved to was plugged out and back in fast): what it plays is silence.
    /// The hand-off is given up on the next pass, not after [`HANDOFF_GRACE`] more of that silence, and
    /// the song is built again playing at the place the old one reached, so nothing is skipped. The
    /// old one is silenced and paused first, so the data that comes during the build is not heard
    /// twice. One that says it plays again in the same read (the underrun cleared at once) keeps the
    /// hand-off, which starts at its place; so does a word that it waits once it reached the place.
    #[test]
    fn a_hand_off_whose_old_pipeline_stalls_short_of_its_place_moves_the_song_there_at_once() {
        for case in ["stalls", "plays again", "reached"] {
            let stand = Stand::new(true);
            let started = Instant::now();
            let mut script = vec![play_at("c0", None)];
            script.extend(passes(2));
            script.push(at_place("c0", 42.0));
            script.push(set_output(Some("{usb}")));
            script.extend(passes(1));
            script.push(Step::Check(Box::new(move |s, _| assert_eq!(s.moves.borrow().len(), 1, "built ahead: {case}"))));
            script.push(at_place("c0", 42.5));
            if case == "reached" {
                // It reaches the place after the loop looked at the hand-off, before its word is read.
                script.push(at_place_as_read("c0", 43.0));
            }
            script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Waiting))));
            if case == "plays again" {
                script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Playing { first: false }))));
            }
            script.extend(passes(2));
            if case == "plays again" {
                script.push(Step::Check(Box::new(|s, _| assert_eq!(s.moves.borrow().len(), 1, "still waits for its place"))));
                script.extend(reaches("c0", 43.0));
            }
            script.push(Step::Check(Box::new(move |s, heard| {
                let to = Some("{usb}".to_string());
                let mut moves = vec![("c0".to_string(), 43.0, false, to.clone())];
                if case == "stalls" {
                    moves.push(("c0".to_string(), 42.5, true, to));
                }
                assert_eq!(*s.moves.borrow(), moves, "{case}");
                assert!(started.elapsed() < HANDOFF_GRACE, "at once, not after the grace");
                assert_eq!(played(heard, "c0"), 2 + usize::from(case == "plays again"), "{case}");
                let volumes: Vec<f64> = s.volumes.borrow().iter().filter(|(k, _)| k == "c0").map(|(_, v)| *v).collect();
                if case == "stalls" {
                    assert_eq!(*s.from_playing.borrow(), [true, false], "paused before it was built again");
                    assert_eq!(volumes, [1.0, 0.0, 1.0], "silenced before it was built again");
                } else {
                    assert_eq!(*s.from_playing.borrow(), [true], "{case}");
                    assert_eq!(volumes, [1.0], "{case}");
                }
            })));
            let (heard, exit) = drive(&stand, script);
            assert_eq!(stand.preparations_of("c0"), 1, "{case}");
            assert_eq!((errors(&heard), heard.count(|e| matches!(e, Event::Loading { .. }))), (0, 1), "{case}");
            let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
            assert_eq!(
                tracks.iter().map(|t| (t.output.as_deref(), t.playing, t.expires.is_some())).collect::<Vec<_>>(),
                [(Some("{usb}"), true, true)],
                "it plays on the output named, with a licence: {case}"
            );
        }
    }

    /// A hand-off that fails, three ways. Its pipeline fails as it preloads, paused (its download
    /// stalled, a media engine error): the loop reads it on each pass, lets it go while the old one
    /// plays on, and builds the song again at its place from what the old one holds. It will not
    /// start as the old one reaches its place: the old one plays on, with its licences, and the song
    /// is built again at its place too. It fails after it started, before it played: the song is
    /// joined again at its place, as a Play there is (one preparation, as every move cost before).
    /// The app hears no error, and the song plays on the output named.
    #[test]
    fn a_hand_off_that_fails_leaves_the_song_playing_and_moves_it_at_its_place() {
        for case in ["preloading", "starting", "after it started"] {
            let stand = Stand::new(true);
            let mut script = vec![play_at("c0", None)];
            script.extend(passes(2));
            script.push(at_place("c0", 42.0));
            script.push(set_output(Some("{usb}")));
            script.extend(passes(1));
            script.push(Step::Check(Box::new(move |s, _| assert_eq!(s.moves.borrow().len(), 1, "built ahead: {case}"))));
            match case {
                "preloading" => {
                    script.push(Step::Act(Box::new(|s| s.track_says("c0#ahead", TrackEvent::Error("the media engine failed as it preloaded".into())))));
                    script.extend(passes(1));
                    script.push(Step::Check(Box::new(|s, heard| {
                        assert_eq!(s.moves.borrow().len(), 2, "built again at its place at once, while the old one played on");
                        assert_eq!(played(heard, "c0"), 2);
                    })));
                }
                "starting" => script.push(Step::Act(Box::new(|s| {
                    s.stuck.borrow_mut().insert("c0#ahead".to_string());
                }))),
                // Its first word after it started is a failure.
                _ => script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error("the media engine failed as it started".into()))))),
            }
            script.extend(reaches("c0", 43.0));
            script.extend(passes(3));
            let (heard, exit) = drive(&stand, script);
            let usb = Some("{usb}".to_string());
            let ahead = ("c0".to_string(), 43.0, false, usb.clone());
            let (moves, preparations, loadings) = match case {
                "preloading" => (vec![ahead, ("c0".to_string(), 42.0, true, usb.clone())], 1, 1),
                "starting" => (vec![ahead, ("c0".to_string(), 43.0, true, usb.clone())], 1, 1),
                _ => (vec![ahead], 2, 2),
            };
            assert_eq!(*stand.moves.borrow(), moves, "{case}");
            if case != "after it started" {
                assert_eq!(*stand.from_playing.borrow(), [true, true], "the old one played on until it was built again: {case}");
            } else {
                assert_eq!(*stand.prepared.borrow(), [("c0".to_string(), 0.0), ("c0".to_string(), 43.0)], "joined again at its place");
                assert_eq!(stand.built.borrow().last(), Some(&("c0".to_string(), 43.0, true)));
            }
            assert_eq!(stand.preparations_of("c0"), preparations, "{case}");
            assert_eq!(heard.count(|e| matches!(e, Event::Loading { .. })), loadings, "{case}");
            assert_eq!((errors(&heard), played(&heard, "c0")), (0, 2), "{case}");
            let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
            assert_eq!(
                tracks.iter().map(|t| (t.output.as_deref(), t.playing, t.expires.is_some())).collect::<Vec<_>>(),
                [(Some("{usb}"), true, true)],
                "it plays on the output named, with a licence: {case}"
            );
        }
    }

    /// The player names another output while a song plays, or is paused, and its new pipeline there
    /// cannot be built from what the old one holds (neither ahead, to hand over, nor at its place):
    /// the song is not left on the output it played on (the player says it plays on the new one),
    /// but joined again there at its place, as a Play there is, which costs one preparation, as every
    /// move did before. A song that played plays on there, with one Loading for the move and no
    /// error; a paused one is built there paused, with no Loading, and Space resumes it.
    #[test]
    fn a_song_whose_move_cannot_be_built_from_what_it_holds_is_joined_again_on_the_new_output() {
        for paused in [false, true] {
            let stand = Stand::new(true);
            let mut script = vec![play_at("c0", None)];
            script.extend(passes(2));
            script.push(at_place("c0", 42.0));
            if paused {
                script.push(cmd(Command::Pause));
                script.extend(passes(1));
            }
            // A paused song is built again at its place only; one that plays is first built ahead.
            script.push(Step::Act(Box::new(move |s| {
                for _ in 0..2 - usize::from(paused) {
                    s.failing.borrow_mut().push_back("the protected path is busy".into());
                }
            })));
            script.push(set_output(Some("{usb}")));
            script.extend(passes(3));
            script.push(Step::Check(Box::new(move |s, heard| {
                assert!(s.moves.borrow().is_empty(), "its new pipeline could not be built: paused {paused}");
                assert_eq!(*s.prepared.borrow(), [("c0".to_string(), 0.0), ("c0".to_string(), 42.0)], "prepared again at its place: paused {paused}");
                assert_eq!(*s.built_on.borrow(), [on("c0", Some(SPEAKERS)), on("c0", Some("{usb}"))], "built on the output named: paused {paused}");
                assert_eq!(s.built.borrow().last(), Some(&("c0".to_string(), 42.0, !paused)), "paused {paused}");
                assert_eq!(heard.count(|e| matches!(e, Event::Loading { .. })), 2 - usize::from(paused), "the Play's, and the move's unless paused");
                assert_eq!(played(heard, "c0"), 2 - usize::from(paused), "paused {paused}");
            })));
            if paused {
                script.push(cmd(Command::Resume));
                script.extend(passes(2));
            }
            let (heard, exit) = drive(&stand, script);
            assert_eq!(errors(&heard), 0, "paused {paused}");
            assert_eq!(stand.preparations_of("c0"), 2, "paused {paused}");
            assert_eq!(played(&heard, "c0"), 2, "plays on the output named: paused {paused}");
            let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
            assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [("c0", Some("{usb}"), true)], "paused {paused}");
        }
    }

    /// Every licence the engine holds is renewed in place before it runs out (issue #106), a moved
    /// song's too. The pipeline built to hand the song over shares its serial, and the one that plays
    /// keeps the licences until the hand-off, then the new one takes them: a renewal under way as it
    /// moves is kept, not let go, and the next renewal comes by the same rule, for the same serial.
    #[test]
    fn a_moved_songs_licence_is_renewed_by_the_one_rule_a_renewal_under_way_included() {
        let stand = Stand::new(true);
        stand.lifetime.set(ms(700));
        stand.renew_delivers.set(false);
        let mut script = vec![play_at("a", None)];
        script.extend(passes(2));
        script.push(Step::Wait(ms(450)));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(*s.renewals.borrow(), [("a".to_string(), 1)], "a renewal under way"))));
        script.push(at_place("a", 5.0));
        script.push(set_output(Some("{usb}")));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(s.moves.borrow().len(), 1, "built to hand over while its renewal was under way"))));
        // The renewal's answer comes after the move began: the pipeline that plays keeps the licence.
        script.push(Step::Act(Box::new(|s| s.answer(1, None))));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| {
            assert!(s.let_gone.borrow().is_empty(), "the fresh licence was kept, not let go");
            let due = last_due(s).expect("the next renewal is one of the loop's timers");
            assert!(due > Instant::now() + ms(200) && due <= Instant::now() + ms(400), "the margin before the new licence runs out");
        })));
        // Handed over: the licences go with it.
        script.extend(reaches("a", 6.0));
        script.push(Step::Wait(ms(450)));
        script.extend(passes(2));
        let (heard, exit) = drive_from(&stand, renewing(&stand, ms(300)), script);
        assert_eq!(*stand.renewals.borrow(), [("a".to_string(), 1), ("a".to_string(), 1)], "renewed again, for the same serial, after the move");
        assert_eq!(stand.preparations_of("a"), 1);
        assert_eq!(errors(&heard), 0);
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!((tracks[0].output.as_deref(), tracks[0].licences.len()), (Some("{usb}"), 1), "the moved pipeline holds the renewal's licence");
    }

    /// A paused song (the app holds it paused, with the engine's pipeline) whose output moves, either
    /// way: it is built again paused at its place on the new output, from what it holds, so Space is
    /// still a warm resume there. Before, the player let it go, and Space prepared it from nothing.
    #[test]
    fn a_paused_song_is_built_again_paused_at_its_place_on_the_new_output() {
        for gone in [false, true] {
            let stand = Stand::new(true);
            let mut script = Vec::new();
            if gone {
                script.push(set_output(Some("{usb}")));
            }
            script.extend([prefetch(&["c0"]), dwell()]);
            script.extend(passes(3));
            script.push(play_at("c0", None));
            script.extend(passes(2));
            script.push(at_place("c0", 42.0));
            script.push(cmd(Command::Pause));
            script.extend(passes(1));
            if gone {
                // Pulled out: the player tells the engine the default.
                script.extend([unplugged("{usb}"), set_output(None)]);
            } else {
                script.push(set_output(Some("{usb}")));
            }
            script.extend(passes(2));
            script.push(Step::Check(Box::new(move |s, heard| {
                let to = Some(if gone { SPEAKERS } else { "{usb}" }.to_string());
                assert_eq!(*s.moves.borrow(), [("c0".to_string(), 42.0, false, to)], "gone: {gone}");
                assert_eq!(played(heard, "c0"), 1, "still paused; gone: {gone}");
            })));
            script.push(cmd(Command::Resume));
            script.extend(passes(2));
            let (heard, exit) = drive(&stand, script);
            assert_eq!(stand.preparations_of("c0"), 1, "nothing prepared for the move or the resume; gone: {gone}");
            assert_eq!(played(&heard, "c0"), 2, "Resume started the pipeline built for the move; gone: {gone}");
            assert_eq!(heard.count(|e| matches!(e, Event::Loading { .. })), 1, "gone: {gone}");
            let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
            assert!(tracks[0].playing, "gone: {gone}");
        }
    }

    /// A song plays on the chosen output, which goes, and its pipeline fails for want of it before
    /// Windows says so: the engine builds it again at its place on the default, from what it holds,
    /// before the app hears of any failure: no preparation, no error, and it plays on. Windows' word
    /// after that moves nothing more.
    #[test]
    fn a_song_whose_pipeline_fails_after_its_output_went_is_built_again_at_its_place() {
        let stand = Stand::new(true);
        let mut script = vec![set_output(Some("{usb}")), prefetch(&["c0"]), dwell()];
        script.extend(passes(3));
        script.push(play_at("c0", None));
        script.extend(passes(2));
        script.push(at_place("c0", 42.0));
        script.push(unplugged("{usb}"));
        script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error(DEVICE_GONE.into())))));
        script.extend(passes(3));
        script.extend([windows_says(), set_output(None)]);
        script.extend(passes(2));
        let (heard, exit) = drive(&stand, script);
        assert_eq!(*stand.moves.borrow(), [("c0".to_string(), 42.0, true, Some(SPEAKERS.to_string()))], "built again at its place, on the default, once");
        assert_eq!(stand.preparations_of("c0"), 1, "no preparation");
        assert_eq!(errors(&heard), 0, "the app heard of no failure");
        assert_eq!(played(&heard, "c0"), 2);
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.playing)).collect::<Vec<_>>(), [("c0", true)]);
    }

    /// The output a song plays on goes (the chosen one pulled out, whether the player's SetOutput or
    /// Windows' word comes first; or, with none chosen, the default, as Windows names another). The
    /// engine does not leave it to Windows' own move, which skipped 2 s and more of it: at Windows'
    /// word it reads the place the pipeline holds (42 s), silences and pauses that pipeline so a late
    /// move by Windows can neither be heard nor move it on, and builds the song again there at once
    /// on the output there is, playing, from what it holds: exactly that place, no preparation, no
    /// Loading, no error. A paused song is built again paused there, and the song built ahead with
    /// them.
    #[test]
    fn a_song_whose_output_goes_is_built_again_at_the_place_it_holds_at_windows_word() {
        for (case, paused) in [("chosen, Windows first", false), ("chosen, player first", false), ("the default", false), ("the default", true)] {
            let stand = Stand::new(true);
            let chosen = case.starts_with("chosen");
            let mut script = Vec::new();
            if chosen {
                script.push(set_output(Some("{usb}")));
            }
            script.extend([prefetch(&["c0"]), dwell()]);
            script.extend(passes(3));
            script.push(play_at("c0", None));
            script.extend([prefetch(&["c1"]), dwell()]);
            script.extend(passes(3));
            script.push(at_place("c0", 42.0));
            if paused {
                script.push(cmd(Command::Pause));
                script.extend(passes(1));
            }
            match case {
                "chosen, Windows first" => script.extend([unplugged("{usb}"), windows_says(), set_output(None)]),
                "chosen, player first" => script.extend([unplugged("{usb}"), set_output(None), windows_says()]),
                // The speakers go, and Windows names the headphones the default.
                _ => script.extend(default_becomes("{headphones}")),
            }
            script.extend(passes(3));
            // More of Windows' words move nothing more.
            script.extend((0..3).map(|_| windows_says()));
            script.extend(passes(2));
            let (heard, exit) = drive(&stand, script);
            let to = Some(if chosen { SPEAKERS } else { "{headphones}" }.to_string());
            assert_eq!(*stand.moves.borrow(), [("c0".to_string(), 42.0, !paused, to.clone()), ("c1".to_string(), 0.0, false, to.clone())], "{case}, paused {paused}");
            assert_eq!(*stand.from_playing.borrow(), [false, false], "the pipeline that played was paused before it was built again: {case}");
            assert_eq!((stand.preparations_of("c0"), stand.preparations_of("c1")), (1, 1), "no preparation: {case}");
            assert_eq!(heard.count(|e| matches!(e, Event::Loading { .. })), 1, "only the Play's: {case}");
            assert_eq!(played(&heard, "c0"), 2 - usize::from(paused), "{case}, paused {paused}");
            assert_eq!(errors(&heard), 0, "{case}");
            let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
            assert_eq!(
                tracks.iter().map(|t| (t.id.as_str(), t.output.clone(), t.playing)).collect::<Vec<_>>(),
                [("c0", to.clone(), !paused), ("c1", to.clone(), false)],
                "{case}, paused {paused}"
            );
        }
    }

    /// With no output chosen the default output a song plays on goes, and Windows' first word still
    /// names it the default (it names another a moment later): nothing can be built anywhere yet, so
    /// the song is silenced and paused, its clock holding the place, with nothing said to the app, and
    /// built again playing at that place as Windows names the new default. Should the output come
    /// back first, it plays on where it was. Should its pipeline fail meanwhile, it is built again
    /// playing too, on the default Windows names by then.
    #[test]
    fn a_song_whose_default_went_before_windows_names_another_is_held_at_its_place() {
        for (back, fails) in [(false, false), (true, false), (false, true)] {
            let stand = Stand::new(true);
            let mut script = vec![play_at("c0", None)];
            script.extend(passes(2));
            script.push(at_place("c0", 42.0));
            script.push(Step::Act(Box::new(|s| {
                s.gone.borrow_mut().insert(SPEAKERS.to_string());
            })));
            script.push(windows_says());
            script.extend(passes(2));
            script.push(Step::Check(Box::new(|s, heard| {
                assert!(s.moves.borrow().is_empty(), "nowhere to build it yet");
                assert_eq!(heard.count(|e| matches!(e, Event::Paused { .. } | Event::Error { .. })), 0, "nothing said to the app");
            })));
            if back {
                script.push(Step::Act(Box::new(|s| {
                    s.gone.borrow_mut().remove(SPEAKERS);
                })));
                script.push(windows_says());
            } else if fails {
                // Windows names the headphones, but its word has not come when the pipeline fails.
                script.push(Step::Act(Box::new(|s| {
                    *s.default.borrow_mut() = "{headphones}".into();
                    s.track_says("c0", TrackEvent::Error(DEVICE_GONE.into()));
                })));
            } else {
                script.extend(default_becomes("{headphones}"));
            }
            script.extend(passes(2));
            let (heard, exit) = drive(&stand, script);
            let to = if back { SPEAKERS } else { "{headphones}" };
            if back {
                assert!(stand.moves.borrow().is_empty(), "it played on where it was");
            } else {
                assert_eq!(*stand.moves.borrow(), [("c0".to_string(), 42.0, true, Some(to.to_string()))], "built again playing at the place it held: fails {fails}");
                assert_eq!(*stand.from_playing.borrow(), [false], "held paused meanwhile: fails {fails}");
            }
            assert_eq!(stand.preparations_of("c0"), 1, "back: {back}, fails: {fails}");
            assert_eq!((errors(&heard), heard.count(|e| matches!(e, Event::Loading { .. }))), (0, 1), "back: {back}, fails: {fails}");
            let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
            assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [("c0", Some(to), true)], "back: {back}, fails: {fails}");
        }
    }

    /// The output `id` goes, even while Windows still names it the default (its word may come
    /// first). No word of it to the loop.
    fn output_goes(id: &'static str) -> Step {
        Step::Act(Box::new(move |s| {
            s.gone.borrow_mut().insert(id.to_string());
        }))
    }

    /// The output `id` that went is back, with the same id (a headset, a USB device with its serial).
    /// No word of it to the loop.
    fn output_back(id: &'static str) -> Step {
        Step::Act(Box::new(move |s| {
            s.gone.borrow_mut().remove(id);
        }))
    }

    /// The last volume the pipeline whose events go under `key` was given (see [`Volumes`]).
    fn last_volume(s: &Stand, key: &str) -> Option<f64> {
        s.volumes.borrow().iter().rev().find(|(k, _)| k == key).map(|(_, v)| *v)
    }

    /// A song held silent while its output went (Windows' first word still names it the default),
    /// which the app shows playing with no sound, is paused by the person, and its output comes back
    /// with the same id before Windows names another default. Space then resumes it where it was, at
    /// the volume the person set, never at the hold's silence; nothing is built again or prepared.
    /// Before, the Pause left it silenced, and it played on at volume 0 until another song.
    #[test]
    fn a_held_song_that_is_paused_plays_at_its_volume_when_it_resumes() {
        let stand = Stand::new(true);
        let mut script = vec![cmd(Command::SetVolume { volume: 0.6 }), play_at("c0", None)];
        script.extend(passes(2));
        script.extend([at_place("c0", 42.0), output_goes(SPEAKERS), windows_says()]);
        script.extend(passes(1));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(last_volume(s, "c0"), Some(0.0), "silenced for the hold");
            assert_eq!(heard.count(|e| matches!(e, Event::Paused { .. })), 0, "held, with nothing said");
        })));
        script.push(cmd(Command::Pause));
        script.extend(passes(1));
        script.extend([output_back(SPEAKERS), windows_says()]);
        script.extend(passes(1));
        script.push(cmd(Command::Resume));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(last_volume(s, "c0"), Some(0.6), "it plays at the volume set, not the hold's 0"))));
        let (heard, exit) = drive(&stand, script);
        assert!(stand.moves.borrow().is_empty(), "it stayed where it was");
        assert_eq!(stand.preparations_of("c0"), 1);
        assert_eq!(errors(&heard), 0);
        assert_eq!(heard.count(|e| matches!(e, Event::Paused { catalog_id, position } if catalog_id == "c0" && *position == 42.0)), 1);
        assert_eq!(played(&heard, "c0"), 2, "played, and resumed");
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [("c0", Some(SPEAKERS), true)]);
    }

    /// A song held silent while its output went plays, for the app: a Resume (an AI client's, say)
    /// leaves it held, not started silent where Windows' late move could jump it on, and a volume
    /// change leaves it silent. As Windows names another default it is built again playing at its
    /// place, at the volume set last.
    #[test]
    fn a_held_song_stays_held_and_silent_through_a_resume_and_a_volume_change() {
        let stand = Stand::new(true);
        let mut script = vec![play_at("c0", None)];
        script.extend(passes(2));
        script.extend([at_place("c0", 42.0), output_goes(SPEAKERS), windows_says()]);
        script.extend(passes(1));
        script.extend([cmd(Command::Resume), cmd(Command::SetVolume { volume: 0.8 })]);
        script.extend(passes(1));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(played(heard, "c0"), 1, "not started where it is");
            assert_eq!(last_volume(s, "c0"), Some(0.0), "still silent");
        })));
        script.extend(default_becomes("{headphones}"));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(last_volume(s, "c0"), Some(0.8), "built again at the volume set last"))));
        let (heard, exit) = drive(&stand, script);
        assert_eq!(*stand.moves.borrow(), [("c0".to_string(), 42.0, true, Some("{headphones}".to_string()))]);
        assert_eq!(*stand.from_playing.borrow(), [false], "held paused until then");
        assert_eq!((stand.preparations_of("c0"), errors(&heard), played(&heard, "c0")), (1, 0, 2));
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [("c0", Some("{headphones}"), true)]);
    }

    /// A song held silent while its output went plays, for the app, so the engine does not idle out
    /// under it, however long Windows takes to name another default. Should Windows then name no
    /// output at all, the hold ends: the song stays paused at the place it holds, with its volume
    /// back, and the app hears it paused there (nothing plays without the person). The output that
    /// arrives has it built again there paused, from what it holds, and Space resumes it: nothing is
    /// prepared, and the app hears no error and no wait for an output.
    #[test]
    fn a_held_song_keeps_the_engine_up_and_is_paused_when_no_output_is_left() {
        let stand = Stand::new(true);
        let idle = ms(300);
        let mut script = vec![play_at("c0", None)];
        script.extend(passes(2));
        script.extend([at_place("c0", 42.0), output_goes(SPEAKERS), windows_says()]);
        script.extend(passes(1));
        // Held for longer than the idle limit.
        script.push(Step::Wait(idle + ms(100)));
        script.extend(passes(1));
        script.push(Step::Check(Box::new(|_, heard| {
            assert_eq!(heard.count(|e| matches!(e, Event::Exiting { .. })), 0, "no idle exit under a held song");
            assert_eq!(heard.count(|e| matches!(e, Event::Paused { .. })), 0, "held, with nothing said");
        })));
        // No output at all now.
        script.push(Step::Act(Box::new(|s| s.output.set(false))));
        script.push(windows_says());
        script.extend(passes(1));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(heard.count(|e| matches!(e, Event::Paused { catalog_id, position } if catalog_id == "c0" && *position == 42.0)), 1, "paused at the place it holds");
            assert_eq!(last_volume(s, "c0"), Some(1.0), "its volume back");
            assert!(s.moves.borrow().is_empty());
        })));
        // The headphones arrive, and Windows names them the default.
        script.push(Step::Act(Box::new(|s| {
            s.output.set(true);
            *s.default.borrow_mut() = "{headphones}".into();
        })));
        script.push(windows_says());
        script.extend(passes(1));
        script.push(cmd(Command::Resume));
        script.extend(passes(2));
        let (heard, exit) = drive_from(&stand, Start { idle_limit: Some(idle), ..start(&stand) }, script);
        assert_eq!(*stand.moves.borrow(), [("c0".to_string(), 42.0, false, Some("{headphones}".to_string()))], "built again paused at its place");
        assert_eq!(stand.preparations_of("c0"), 1);
        assert_eq!((errors(&heard), no_output_told(&heard)), (0, 0));
        assert_eq!(played(&heard, "c0"), 2, "played, and resumed on the headphones");
        assert_eq!(heard.count(|e| matches!(e, Event::Exiting { reason } if reason.starts_with("idle"))), 0);
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [("c0", Some("{headphones}"), true)]);
    }

    /// A song built at a place (40 s, a Play there) is held silent while its output went, and a seek
    /// before that place prepares it again there. The app shows it playing, so it is prepared to
    /// play: the app hears it load, and it plays once built, on the default Windows names by then.
    #[test]
    fn a_held_song_that_a_seek_prepares_again_plays_once_built() {
        let stand = Stand::new(true);
        stand.delivers.set(false);
        let mut script = vec![play_at("c0", Some(40.0)), finish("c0", 40.0)];
        script.extend(passes(2));
        script.extend([at_place("c0", 42.0), output_goes(SPEAKERS), windows_says()]);
        script.extend(passes(1));
        script.push(seek(10.0));
        script.extend(default_becomes("{headphones}"));
        script.push(finish("c0", 10.0));
        script.extend(passes(2));
        let (heard, exit) = drive(&stand, script);
        assert_eq!(*stand.prepared.borrow(), [("c0".to_string(), 40.0), ("c0".to_string(), 10.0)]);
        assert_eq!(stand.built.borrow().last(), Some(&("c0".to_string(), 10.0, true)), "built playing at the place sought");
        assert_eq!(stand.built_on.borrow().last(), Some(&on("c0", Some("{headphones}"))));
        assert_eq!(heard.count(|e| matches!(e, Event::Loading { .. })), 2, "the Play's, and the seek's");
        assert_eq!((errors(&heard), heard.count(|e| matches!(e, Event::Paused { .. }))), (0, 0));
        assert_eq!(played(&heard, "c0"), 2);
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.playing)).collect::<Vec<_>>(), [("c0", true)]);
    }

    /// The only output goes while a song plays on it, and Windows speaks in either order: its first
    /// word still names that output the default (the song is held silent at its place) and its next
    /// names no output at all, or its first word names no output at all. Either way the song ends
    /// paused at the place its pipeline holds, with its volume back and the app told, and nothing is
    /// built. Space then plays it on the output that came back (the same one, by its id): pressed
    /// once it is back, the song plays on there at once; pressed while there is none, it is held
    /// silent, the app hears it load and that it waits for an output (once, whatever Windows says
    /// meanwhile), and it plays as the output comes back. Nothing is prepared or built again.
    #[test]
    fn a_song_whose_only_output_goes_ends_paused_at_its_place_whichever_order_windows_speaks_in() {
        for held_first in [true, false] {
            for space_while_none in [false, true] {
                let case = format!("held first: {held_first}, Space while there is none: {space_while_none}");
                let stand = Stand::new(true);
                let mut script = vec![cmd(Command::SetVolume { volume: 0.6 }), play_at("c0", None)];
                script.extend(passes(2));
                script.extend([at_place("c0", 42.0), output_goes(SPEAKERS)]);
                if held_first {
                    script.push(windows_says());
                    script.extend(passes(1));
                }
                // No output at all now.
                script.push(Step::Act(Box::new(|s| s.output.set(false))));
                script.push(windows_says());
                script.extend(passes(1));
                let c = case.clone();
                script.push(Step::Check(Box::new(move |s, heard| {
                    assert_eq!(heard.count(|e| matches!(e, Event::Paused { catalog_id, position } if catalog_id == "c0" && *position == 42.0)), 1, "paused at its place: {c}");
                    assert_eq!(last_volume(s, "c0"), Some(0.6), "its volume back: {c}");
                    assert_eq!(played(heard, "c0"), 1, "{c}");
                })));
                if space_while_none {
                    script.push(cmd(Command::Resume));
                    script.extend(passes(1));
                    script.push(windows_says());
                    script.extend(passes(1));
                    let c = case.clone();
                    script.push(Step::Check(Box::new(move |s, heard| {
                        assert_eq!(played(heard, "c0"), 1, "not started on the output that went: {c}");
                        assert_eq!(last_volume(s, "c0"), Some(0.0), "held silent: {c}");
                        assert_eq!(no_output_told(heard), 1, "{c}");
                        assert_eq!(heard.count(|e| matches!(e, Event::Paused { .. })), 1, "still held through Windows' word: {c}");
                    })));
                }
                // The output comes back, with its id.
                script.push(Step::Act(Box::new(|s| {
                    s.output.set(true);
                    s.gone.borrow_mut().remove(SPEAKERS);
                })));
                script.push(windows_says());
                script.extend(passes(1));
                if !space_while_none {
                    script.push(cmd(Command::Resume));
                }
                script.extend(passes(2));
                let c = case.clone();
                script.push(Step::Check(Box::new(move |s, _| assert_eq!(last_volume(s, "c0"), Some(0.6), "it plays at the volume set: {c}"))));
                let (heard, exit) = drive(&stand, script);
                assert!(stand.moves.borrow().is_empty(), "nothing built again: {case}");
                assert_eq!(stand.preparations_of("c0"), 1, "{case}");
                assert_eq!(errors(&heard), 0, "{case}");
                assert_eq!(heard.count(|e| matches!(e, Event::Loading { .. })), 1 + usize::from(space_while_none), "{case}");
                assert_eq!(no_output_told(&heard), usize::from(space_while_none), "{case}");
                assert_eq!(heard.count(|e| matches!(e, Event::Paused { .. })), 1, "{case}");
                assert_eq!(played(&heard, "c0"), 2, "played, and resumed: {case}");
                let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
                assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [("c0", Some(SPEAKERS), true)], "{case}");
            }
        }
    }

    /// A song held silent while its output went (Windows' first word still names it the default) is
    /// paused and then resumed before Windows' next word; or the song was paused before its output
    /// went, and is resumed then. Its pipeline sits on the output that went, so it is never started
    /// there, where Windows' late move of it could be heard and jump its clock on: it goes back in the
    /// hold, silent, and the app hears it load. As Windows names another default it is built again
    /// playing at its place; should its output come back first, it plays on there. Either way at the
    /// volume set.
    #[test]
    fn a_song_paused_on_an_output_that_went_is_never_started_there() {
        for paused_first in [false, true] {
            for back in [false, true] {
                let case = format!("paused before its output went: {paused_first}, its output back: {back}");
                let stand = Stand::new(true);
                let mut script = vec![cmd(Command::SetVolume { volume: 0.6 }), play_at("c0", None)];
                script.extend(passes(2));
                script.push(at_place("c0", 42.0));
                if paused_first {
                    script.push(cmd(Command::Pause));
                    script.extend(passes(1));
                }
                script.extend([output_goes(SPEAKERS), windows_says()]);
                script.extend(passes(1));
                if !paused_first {
                    script.push(cmd(Command::Pause));
                    script.extend(passes(1));
                }
                script.push(cmd(Command::Resume));
                script.extend(passes(1));
                let c = case.clone();
                script.push(Step::Check(Box::new(move |s, heard| {
                    assert_eq!(played(heard, "c0"), 1, "the pipeline on the output that went was not started: {c}");
                    assert_eq!(last_volume(s, "c0"), Some(0.0), "held silent: {c}");
                    assert_eq!(heard.count(|e| matches!(e, Event::Loading { .. })), 2, "the Play's, and the Resume's: {c}");
                    assert!(s.moves.borrow().is_empty(), "{c}");
                })));
                if back {
                    script.extend([output_back(SPEAKERS), windows_says()]);
                } else {
                    script.extend(default_becomes("{headphones}"));
                }
                script.extend(passes(2));
                let c = case.clone();
                script.push(Step::Check(Box::new(move |s, _| assert_eq!(last_volume(s, "c0"), Some(0.6), "it plays at the volume set: {c}"))));
                let (heard, exit) = drive(&stand, script);
                let to = if back { SPEAKERS } else { "{headphones}" };
                if back {
                    assert!(stand.moves.borrow().is_empty(), "it plays on where it was: {case}");
                } else {
                    assert_eq!(*stand.moves.borrow(), [("c0".to_string(), 42.0, true, Some(to.to_string()))], "built again playing at its place: {case}");
                    assert_eq!(*stand.from_playing.borrow(), [false], "{case}");
                }
                assert_eq!(stand.preparations_of("c0"), 1, "{case}");
                assert_eq!((errors(&heard), no_output_told(&heard)), (0, 0), "{case}");
                assert_eq!(heard.count(|e| matches!(e, Event::Paused { catalog_id, position } if catalog_id == "c0" && *position == 42.0)), 1, "{case}");
                assert_eq!(played(&heard, "c0"), 2, "{case}");
                let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
                assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [("c0", Some(to), true)], "{case}");
            }
        }
    }

    /// The song that plays waits on an output that went: held silent (Windows' first word still names
    /// that output the default), paused there, or paused with no output left at all. The song built
    /// ahead sits on that output too, and Next is never started there, where Windows' late move of
    /// it could be heard and jump its clock on: it goes in the hold, silent, and the app hears it
    /// load (and that it waits for an output, with none). As Windows names another default it is
    /// built again playing at its start; should its own output come back first, it plays on there.
    /// Nothing is prepared again.
    #[test]
    fn next_is_never_started_on_an_output_that_went() {
        for (waits, back) in [("held", false), ("held", true), ("paused", false), ("paused", true), ("no output", true)] {
            let case = format!("{waits}, its output back: {back}");
            let stand = Stand::new(true);
            let mut script = vec![play_at("c0", None)];
            script.extend(passes(2));
            script.extend([prefetch(&["c1"]), dwell()]);
            script.extend(passes(3));
            script.extend([at_place("c0", 42.0), output_goes(SPEAKERS), windows_says()]);
            script.extend(passes(1));
            match waits {
                "paused" => script.push(cmd(Command::Pause)),
                "no output" => script.extend([Step::Act(Box::new(|s| s.output.set(false))), windows_says()]),
                _ => {}
            }
            script.extend(passes(1));
            script.push(play_at("c1", None));
            script.extend(passes(1));
            let c = case.clone();
            script.push(Step::Check(Box::new(move |s, heard| {
                assert_eq!(played(heard, "c1"), 0, "not started on the output that went: {c}");
                assert_eq!(last_volume(s, "c1"), Some(0.0), "held silent: {c}");
                assert_eq!(heard.count(|e| matches!(e, Event::Loading { catalog_id } if catalog_id == "c1")), 1, "{c}");
                assert!(s.moves.borrow().is_empty(), "{c}");
            })));
            if waits == "no output" {
                script.push(Step::Act(Box::new(|s| s.output.set(true))));
            }
            if back {
                script.extend([output_back(SPEAKERS), windows_says()]);
            } else {
                script.extend(default_becomes("{headphones}"));
            }
            script.extend(passes(2));
            let c = case.clone();
            script.push(Step::Check(Box::new(move |s, _| assert_eq!(last_volume(s, "c1"), Some(1.0), "it plays at the volume set: {c}"))));
            let (heard, exit) = drive(&stand, script);
            let to = if back { SPEAKERS } else { "{headphones}" };
            if back {
                assert!(stand.moves.borrow().is_empty(), "it plays on where it was: {case}");
            } else {
                assert_eq!(*stand.moves.borrow(), [("c1".to_string(), 0.0, true, Some(to.to_string()))], "built again playing at its start: {case}");
                assert_eq!(*stand.from_playing.borrow(), [false], "{case}");
            }
            assert_eq!((stand.preparations_of("c1"), stand.builds_of("c1")), (1, 1 + usize::from(!back)), "{case}");
            assert_eq!((errors(&heard), no_output_told(&heard)), (0, usize::from(waits == "no output")), "{case}");
            assert_eq!(played(&heard, "c1"), 1, "{case}");
            let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
            assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [("c1", Some(to), true)], "{case}");
        }
    }

    /// With no output chosen, songs are built on the default output named by its id, and a default
    /// Windows names while the old one is still there (headphones plugged in and made the default)
    /// moves the song that plays once, handed over at a second past its place, and the song built
    /// ahead with it. Windows' words that do not change the default (said several times over, a
    /// microphone) move nothing, and neither do those after the move.
    #[test]
    fn with_no_output_chosen_a_new_default_moves_the_song_once_and_nothing_else_does() {
        let stand = Stand::new(true);
        let mut script = vec![prefetch(&["c0"]), dwell()];
        script.extend(passes(3));
        script.push(play_at("c0", None));
        script.extend([prefetch(&["c1"]), dwell()]);
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(*s.built_on.borrow(), [on("c0", Some(SPEAKERS)), on("c1", Some(SPEAKERS))], "on the default, by its id"))));
        script.push(at_place("c0", 42.0));
        script.extend((0..4).map(|_| windows_says()));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| assert!(s.moves.borrow().is_empty(), "the default did not change: nothing moved"))));
        // The headphones are plugged in and made the default; the speakers stay.
        script.push(Step::Act(Box::new(|s| {
            s.active.borrow_mut().insert(SPEAKERS.to_string());
        })));
        script.extend(default_becomes("{headphones}"));
        script.extend((0..3).map(|_| windows_says()));
        script.extend(passes(2));
        script.extend(reaches("c0", 43.0));
        script.extend((0..3).map(|_| windows_says()));
        script.extend(passes(2));
        let (heard, exit) = drive(&stand, script);
        let to = Some("{headphones}".to_string());
        assert_eq!(*stand.moves.borrow(), [("c0".to_string(), 43.0, false, to.clone()), ("c1".to_string(), 0.0, false, to.clone())], "moved once");
        assert_eq!(*stand.from_playing.borrow(), [true, false], "the song played on while it was built ahead");
        assert_eq!((stand.preparations_of("c0"), stand.preparations_of("c1")), (1, 1));
        assert_eq!(played(&heard, "c0"), 2);
        assert_eq!((errors(&heard), heard.count(|e| matches!(e, Event::Loading { .. }))), (0, 1));
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.clone(), t.playing)).collect::<Vec<_>>(), [("c0", to.clone(), true), ("c1", to.clone(), false)]);
    }

    /// Without Windows' word on the endpoints the loop cannot know where the default is, so with no
    /// output chosen songs go on Windows' default stream, which Windows moves by itself, as before.
    #[test]
    fn without_windows_word_songs_go_on_the_default_stream() {
        let stand = Stand::new(true);
        let mut script = vec![prefetch(&["a"]), dwell()];
        script.extend(passes(3));
        script.push(play_at("a", None));
        script.extend(passes(2));
        let (heard, _) = drive_from(&stand, Start { notified: false, ..start(&stand) }, script);
        assert_eq!(*stand.built_on.borrow(), [on("a", None)]);
        assert_eq!((played(&heard, "a"), errors(&heard)), (1, 0));
    }

    /// A song built again from what its pipeline held (a move) whose new pipeline fails in any way
    /// before it plays (here, a licence its new pipeline would not take) is joined again at its
    /// place, as a Play there is: one preparation, and the app hears no error. A failure of the
    /// pipeline it was joined again on goes to the app, as every failure does.
    #[test]
    fn a_moved_song_whose_new_pipeline_fails_before_it_plays_is_joined_again() {
        for paused in [false, true] {
            let stand = Stand::new(true);
            let mut script = vec![play_at("c0", None)];
            script.extend(passes(2));
            script.push(at_place("c0", 198.5));
            if paused {
                script.push(cmd(Command::Pause));
                script.extend(passes(1));
            }
            // Near its end: built again at its place, not handed over. Its new pipeline fails before
            // it says it plays.
            script.push(Step::Act(Box::new(|s| s.rebuilds_quietly.set(true))));
            script.push(set_output(Some("{usb}")));
            script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error("media engine error code 6 (0x8004C009)".into())))));
            script.extend(passes(3));
            script.push(Step::Check(Box::new(move |s, heard| {
                assert_eq!(s.moves.borrow().len(), 1, "built again once: paused {paused}");
                assert_eq!(*s.prepared.borrow(), [("c0".to_string(), 0.0), ("c0".to_string(), 198.5)], "joined again at its place: paused {paused}");
                assert_eq!(s.built.borrow().last(), Some(&("c0".to_string(), 198.5, !paused)), "paused {paused}");
                assert_eq!(errors(heard), 0, "paused {paused}");
            })));
            script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error("media engine error code 6 (0x8004C009)".into())))));
            script.extend(passes(2));
            let (heard, _) = drive(&stand, script);
            assert_eq!(errors(&heard), 1, "the joined pipeline's failure is the app's: paused {paused}");
            assert_eq!(stand.preparations_of("c0"), 2, "paused {paused}");
        }
    }

    /// A song whose pipeline lost its output is built again from what it holds once until it plays.
    /// A second such failure before then (here, a paused song's), or a build that fails, joins it
    /// again at its place instead, as a Play there is: one preparation, built paused since it was
    /// paused, and the app hears no Loading and no error. Only a failure of that goes to the app, as
    /// every failure does, so nothing can loop. With no output at all, nothing is built.
    #[test]
    fn a_song_that_lost_its_output_is_built_again_then_joined_again_once_until_it_plays() {
        for case in ["twice", "build fails", "no output"] {
            let stand = Stand::new(true);
            let mut script = vec![play_at("c0", None)];
            script.extend(passes(3));
            script.push(cmd(Command::Pause));
            match case {
                "build fails" => script.push(Step::Act(Box::new(|s| s.failing.borrow_mut().push_back("the protected path is busy".into())))),
                "no output" => script.push(Step::Act(Box::new(|s| s.output.set(false)))),
                _ => {}
            }
            script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error(DEVICE_GONE.into())))));
            script.extend(passes(2));
            if case == "twice" {
                script.push(Step::Check(Box::new(|s, heard| {
                    assert_eq!(*s.moves.borrow(), [("c0".to_string(), 0.0, false, Some(SPEAKERS.to_string()))], "built again, paused");
                    assert_eq!((s.preparations_of("c0"), errors(heard)), (1, 0));
                })));
                script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error(DEVICE_GONE.into())))));
                script.extend(passes(2));
            }
            if case != "no output" {
                script.push(Step::Check(Box::new(move |s, heard| {
                    assert_eq!(s.preparations_of("c0"), 2, "joined again: {case}");
                    assert_eq!(s.built.borrow().last(), Some(&("c0".to_string(), 0.0, false)), "built paused at its place: {case}");
                    assert_eq!(errors(heard), 0, "{case}");
                    assert_eq!(heard.count(|e| matches!(e, Event::Loading { .. })), 1, "only the Play's: it stays paused; {case}");
                })));
                // A failure of the pipeline it was joined again on goes to the app.
                script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error(DEVICE_GONE.into())))));
                script.extend(passes(2));
            }
            let (heard, exit) = drive(&stand, script);
            assert_eq!(errors(&heard), 1, "{case}");
            assert_eq!(stand.moves.borrow().len(), usize::from(case == "twice"), "{case}");
            assert_eq!(stand.preparations_of("c0"), 1 + usize::from(case != "no output"), "{case}");
            let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
            assert!(tracks.is_empty(), "the failed song was let go: {case}");
        }
    }

    /// The chosen output pulled out while a live station plays on it: the station cannot be built
    /// again from what it holds (its stream goes on from the live edge), so it is left to Windows,
    /// which moves it to the default by itself, whether the player's list (SetOutput, the default) or
    /// Windows' word comes first. Then its pipeline fails for want of that output after all. It is
    /// joined again on the default at its place, as a Play there is, before the app hears of any
    /// failure: the app hears it load and play, and no error, so it has nothing to do (before, the
    /// app waited on an error that no list would answer, and showed that playback stopped). So is a
    /// song whose pipeline fails that way and cannot be built again (its build fails).
    #[test]
    fn a_song_that_cannot_be_built_again_after_its_output_went_is_joined_again_with_no_error() {
        for (id, player_first) in [("ra.1", false), ("ra.1", true), ("c0", false), ("c0", true)] {
            let stand = Stand::new(true);
            stand.immovable.borrow_mut().insert("ra.1".into());
            let mut script = vec![set_output(Some("{usb}")), play_at(id, None)];
            script.extend(passes(2));
            script.push(at_place(id, 42.0));
            let song = id == "c0";
            if song {
                // Its pipeline fails before Windows says anything, and its build there fails too.
                script.push(unplugged("{usb}"));
                script.push(Step::Act(Box::new(|s| s.failing.borrow_mut().push_back("the protected path is busy".into()))));
            } else {
                script.push(unplugged("{usb}"));
                if player_first {
                    script.extend([set_output(None), windows_says()]);
                } else {
                    script.extend([windows_says(), set_output(None)]);
                }
                script.extend(passes(2));
                script.push(Step::Check(Box::new(move |s, heard| {
                    assert_eq!(*s.built_on.borrow(), [on(id, Some("{usb}"))], "left to Windows: {id}, {player_first}");
                    assert_eq!(heard.count(|e| matches!(e, Event::Loading { .. })), 1, "only the Play's: {id}, {player_first}");
                })));
            }
            script.push(Step::Act(Box::new(move |s| s.track_says(id, TrackEvent::Error(DEVICE_GONE.into())))));
            script.extend(passes(3));
            let (heard, exit) = drive(&stand, script);
            // A station goes on Windows' default stream, a song on the default by its id.
            let joined_on = if song { Some(SPEAKERS) } else { None };
            assert_eq!(errors(&heard), 0, "the app heard of no failure: {id}, {player_first}");
            assert_eq!(*stand.built_on.borrow(), [on(id, Some("{usb}")), on(id, joined_on)], "joined again on the default: {id}, {player_first}");
            assert_eq!(*stand.prepared.borrow(), [(id.to_string(), 0.0), (id.to_string(), 42.0)], "prepared again at its place: {id}, {player_first}");
            assert!(stand.moves.borrow().is_empty(), "{id}, {player_first}");
            assert_eq!(heard.count(|e| matches!(e, Event::Loading { catalog_id } if catalog_id == id)), 2, "the Play's and the join's: {id}, {player_first}");
            assert_eq!(played(&heard, id), 2, "{id}, {player_first}");
            let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
            assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [(id, joined_on, true)], "{id}, {player_first}");
        }
    }

    /// The chosen output goes and no other is there: nothing can be built anywhere, so what the
    /// engine holds is not built again (each try would fail). The song that played is paused at the
    /// place its pipeline holds, and the app hears it, as when Windows' words come the other way
    /// round (`a_song_whose_only_output_goes_ends_paused_at_its_place_whichever_order_windows_speaks_in`).
    /// Once Windows says an output arrived, the song goes there paused at that place, and the song
    /// built ahead with it, from what they hold, and Space plays it there.
    #[test]
    fn with_no_output_at_all_nothing_is_built_again_until_one_arrives() {
        let stand = Stand::new(true);
        let mut script = vec![set_output(Some("{usb}")), play_at("c0", None)];
        script.extend(passes(2));
        script.extend([prefetch(&["c1"]), dwell()]);
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(*s.built_on.borrow(), [on("c0", Some("{usb}")), on("c1", Some("{usb}"))]))));
        script.push(at_place("c0", 42.0));
        script.push(unplugged("{usb}"));
        script.push(Step::Act(Box::new(|s| s.output.set(false))));
        script.push(windows_says());
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, heard| {
            assert!(s.moves.borrow().is_empty(), "nothing built with no output");
            assert_eq!(heard.count(|e| matches!(e, Event::Paused { catalog_id, position } if catalog_id == "c0" && *position == 42.0)), 1, "paused at its place");
        })));
        script.extend(output_arrives());
        script.extend(passes(2));
        script.push(cmd(Command::Resume));
        script.extend(passes(2));
        let (heard, exit) = drive(&stand, script);
        let to = Some(SPEAKERS.to_string());
        assert_eq!(*stand.moves.borrow(), [("c0".to_string(), 42.0, false, to.clone()), ("c1".to_string(), 0.0, false, to)], "they went to the output that arrived");
        assert_eq!((errors(&heard), no_output_told(&heard), played(&heard, "c0")), (0, 0, 2));
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [("c0", Some(SPEAKERS), true), ("c1", Some(SPEAKERS), false)]);
    }

    /// A live station cannot be built again from what it holds (its stream goes on from the live
    /// edge): when the output songs are built on moves, it is joined again there, as a Play of it
    /// does, and the app hears it load.
    #[test]
    fn a_live_station_is_joined_again_on_the_new_output() {
        let stand = Stand::new(true);
        stand.immovable.borrow_mut().insert("ra.1".into());
        let mut script = vec![play_at("ra.1", None)];
        script.extend(passes(2));
        script.push(set_output(Some("{usb}")));
        script.extend(passes(3));
        let (heard, _) = drive(&stand, script);
        assert_eq!(*stand.built_on.borrow(), [on("ra.1", None), on("ra.1", Some("{usb}"))]);
        assert_eq!(stand.preparations_of("ra.1"), 2);
        assert!(stand.moves.borrow().is_empty());
        assert_eq!(heard.count(|e| matches!(e, Event::Loading { catalog_id } if catalog_id == "ra.1")), 2);
        assert_eq!(played(&heard, "ra.1"), 2);
    }

    /// A paused live station whose output moves is joined again there paused: prepared afresh at its
    /// place and built paused, with no Loading, so it stays paused until Resume, which plays it.
    #[test]
    fn a_paused_live_station_is_joined_again_paused_on_the_new_output() {
        let stand = Stand::new(true);
        stand.immovable.borrow_mut().insert("ra.1".into());
        let mut script = vec![play_at("ra.1", None)];
        script.extend(passes(2));
        script.push(cmd(Command::Pause));
        script.extend(passes(1));
        script.push(set_output(Some("{usb}")));
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(s.preparations_of("ra.1"), 2, "joined again");
            assert_eq!(s.built_on.borrow().last(), Some(&on("ra.1", Some("{usb}"))));
            assert_eq!(s.built.borrow().last().map(|b| b.2), Some(false), "built paused");
            assert_eq!(heard.count(|e| matches!(e, Event::Loading { .. })), 1, "only the Play's");
            assert_eq!(played(heard, "ra.1"), 1, "still paused");
        })));
        script.push(cmd(Command::Resume));
        script.extend(passes(2));
        let (heard, exit) = drive(&stand, script);
        assert_eq!(played(&heard, "ra.1"), 2, "Resume plays it");
        assert_eq!(errors(&heard), 0);
        assert!(stand.moves.borrow().is_empty());
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.output.as_deref(), t.playing)).collect::<Vec<_>>(), [("ra.1", Some("{usb}"), true)]);
    }

    /// A new player that takes over names the song at its place and the song after it, and holds
    /// nothing: the engine builds only the song taken over, whichever preparation finishes first,
    /// and only prepares the next. The take-over's Play, which follows at once, starts that pipeline
    /// with nothing else built before it, so it never waits behind a second build. The next song is
    /// built once the app names it next, from its preparation.
    #[test]
    fn a_take_over_builds_only_its_song_so_its_play_never_waits_behind_a_second_build() {
        for next_first in [false, true] {
            let stand = Stand::new(true);
            stand.delivers.set(false);
            let mut script = vec![take_over_prefetch(&["c0", "c1"], 83.0), dwell()];
            let order = if next_first { [("c1", 0.0), ("c0", 83.0)] } else { [("c0", 83.0), ("c1", 0.0)] };
            script.extend(order.map(|(id, at)| finish(id, at)));
            script.extend(passes(3));
            script.push(Step::Check(Box::new(move |s, heard| {
                assert_eq!(*s.prepared.borrow(), vec![("c0".to_string(), 83.0), ("c1".to_string(), 0.0)], "next first: {next_first}");
                assert_eq!(*s.built.borrow(), vec![("c0".to_string(), 83.0, false)], "the song taken over, at its place, and nothing else (next first: {next_first})");
                assert_eq!(heard.count(|e| matches!(e, Event::Prefetched { .. })), 2);
            })));
            // The Play at the place the hand-over's answer gave, a little on.
            script.push(play_at("c0", Some(84.5)));
            script.push(Step::Check(Box::new(move |s, heard| {
                assert_eq!(s.built.borrow().len(), 1, "the Play started the built song, with nothing built before it (next first: {next_first})");
                assert_eq!(played(heard, "c0"), 1);
            })));
            // The app's Prefetch after the Play names the next song: built from its preparation.
            script.push(prefetch(&["c1", "c2"]));
            script.extend(passes(2));
            drive(&stand, script);
            assert_eq!(stand.builds_of("c1"), 1, "next first: {next_first}");
            assert_eq!(stand.preparations_of("c1"), 1, "not prepared again (next first: {next_first})");
        }
    }

    // ---- a seek before where a song was built (issue #81) ----

    /// A new player takes over the song that plays elsewhere at 83 s: the song is built at that place
    /// (its audio begins there), and the take-over's Play a little on starts it. The app then names
    /// the next songs, and the one after it is built.
    fn taken_over_at_83() -> Vec<Step> {
        let mut script = vec![take_over_prefetch(&["c0", "c1"], 83.0), dwell()];
        script.extend(passes(3));
        script.push(play_at("c0", Some(84.5)));
        script.push(prefetch(&["c1", "c2"]));
        script.extend(passes(2));
        script
    }

    fn seek(position: f64) -> Step {
        cmd(Command::Seek { position })
    }

    /// The places `id` was prepared at, in order.
    fn places_prepared(stand: &Stand, id: &str) -> Vec<f64> {
        stand.prepared.borrow().iter().filter(|(p, _)| p == id).map(|(_, at)| *at).collect()
    }

    /// The pipelines built for `id`: the place, and whether it played at once.
    fn builds(stand: &Stand, id: &str) -> Vec<(f64, bool)> {
        stand.built.borrow().iter().filter(|(b, _, _)| b == id).map(|(_, at, play)| (*at, *play)).collect()
    }

    /// No pipeline was asked to seek to a place before where its audio begins: it has nothing there.
    fn sought_only_what_was_built(stand: &Stand) {
        let sought = stand.sought.borrow();
        assert!(sought.iter().all(|(_, begins_at, to)| to >= begins_at), "a pipeline was sought before where its audio begins: {sought:?}");
    }

    /// The song playing when the loop ended: its id, where its audio begins, and whether it plays.
    fn playing_at_exit(exit: Exit<Built>) -> (String, f64, bool) {
        match exit {
            Exit::Leave(tracks) => tracks.first().map(|t| (t.id.clone(), t.begins_at, t.playing)).expect("a song is held"),
            Exit::Fatal { .. } => panic!("no fatal error"),
        }
    }

    /// The song taken over at 83 s has no audio before that place: its download goes forward from
    /// there. Previous (a seek to 0:00), or Left past the place, would wait for audio it never gets:
    /// the song is prepared again at the place asked for, as a Play there is, and plays from there.
    /// A seek at or after the place the song was built at is only a seek, and the next song stays
    /// built either way.
    #[test]
    fn a_seek_before_where_a_playing_song_was_built_plays_it_from_there() {
        for to in [0.0, 80.0] {
            let stand = Stand::new(true);
            let mut script = taken_over_at_83();
            script.push(seek(90.0));
            script.push(Step::Check(Box::new(|s, _| {
                assert_eq!(places_prepared(s, "c0"), [83.0], "a seek the build serves prepares nothing");
                assert_eq!(s.sought.borrow().last().cloned(), Some(("c0".to_string(), 83.0, 90.0)), "it seeks the song built");
            })));
            script.push(seek(to));
            script.extend(passes(2));
            let (heard, exit) = drive(&stand, script);
            assert_eq!(places_prepared(&stand, "c0"), [83.0, to], "prepared again at {to} s");
            assert_eq!(builds(&stand, "c0"), [(83.0, false), (to, true)], "built again at {to} s, playing");
            sought_only_what_was_built(&stand);
            assert_eq!(heard.count(|e| matches!(e, Event::Loading { catalog_id } if catalog_id == "c0")), 2, "the take-over's Play, and the seek's");
            assert_eq!(played(&heard, "c0"), 2);
            assert_eq!(stand.builds_of("c1"), 1, "the next song stays built");
            assert_eq!(playing_at_exit(exit), ("c0".to_string(), to, true));
        }
    }

    /// Previous while the song taken over at 83 s is paused: the song is prepared again at 0:00 and
    /// built there paused, so nothing plays and the app hears nothing load. Resume then plays it from
    /// 0:00 at once, with nothing prepared or built again.
    #[test]
    fn a_seek_before_where_a_paused_song_was_built_builds_it_there_paused_for_resume() {
        let stand = Stand::new(true);
        let mut script = taken_over_at_83();
        script.push(cmd(Command::Pause));
        script.push(seek(0.0));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(places_prepared(s, "c0"), [83.0, 0.0]);
            assert_eq!(builds(s, "c0"), [(83.0, false), (0.0, false)], "built again at 0:00, paused");
            assert_eq!(heard.count(|e| matches!(e, Event::Loading { catalog_id } if catalog_id == "c0")), 1, "nothing loads while paused");
            assert_eq!(played(heard, "c0"), 1);
            assert_eq!(no_output_told(heard), 0);
        })));
        script.push(cmd(Command::Resume));
        script.extend(passes(1));
        let (heard, exit) = drive(&stand, script);
        assert_eq!(places_prepared(&stand, "c0"), [83.0, 0.0], "Resume prepares nothing");
        assert_eq!(stand.builds_of("c0"), 2, "and builds nothing");
        sought_only_what_was_built(&stand);
        assert_eq!(played(&heard, "c0"), 2, "Resume plays it");
        assert_eq!(playing_at_exit(exit), ("c0".to_string(), 0.0, true));
    }

    /// While the paused song is prepared again for a seek, a second seek moves the place (Left past
    /// the place it was built at, then Previous), and the preparation that begins after it is prepared
    /// again there. Resume before it is built plays it once it is (the app hears it load), from the
    /// place last asked for.
    #[test]
    fn a_paused_song_prepared_again_for_a_seek_follows_later_seeks_and_resume() {
        let stand = Stand::new(true);
        let mut script = taken_over_at_83();
        script.push(Step::Act(Box::new(|s| s.delivers.set(false))));
        script.push(cmd(Command::Pause));
        script.push(seek(78.0));
        script.push(seek(0.0));
        script.push(finish("c0", 78.0));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(places_prepared(s, "c0"), [83.0, 78.0, 0.0], "prepared again at the place last asked for");
            assert_eq!(s.builds_of("c0"), 1, "nothing is built from a preparation that begins after the place");
        })));
        script.push(cmd(Command::Resume));
        script.push(Step::Check(Box::new(|_, heard| {
            assert_eq!(heard.count(|e| matches!(e, Event::Loading { catalog_id } if catalog_id == "c0")), 2, "Resume loads it");
            assert_eq!(played(heard, "c0"), 1);
        })));
        script.push(finish("c0", 0.0));
        script.extend(passes(1));
        let (heard, exit) = drive(&stand, script);
        assert_eq!(builds(&stand, "c0"), [(83.0, false), (0.0, true)], "built at 0:00, playing");
        assert_eq!(played(&heard, "c0"), 2);
        sought_only_what_was_built(&stand);
        assert_eq!(playing_at_exit(exit), ("c0".to_string(), 0.0, true));
    }

    /// With no output, the paused song prepared again for a seek waits for one quietly: no Play
    /// waits, so the app is told nothing until Resume asks for it to play. It plays once an output
    /// arrives.
    #[test]
    fn a_paused_song_prepared_again_for_a_seek_tells_of_no_output_only_once_resumed() {
        let stand = Stand::new(true);
        let mut script = taken_over_at_83();
        script.push(cmd(Command::Pause));
        script.push(Step::Act(Box::new(|s| s.output.set(false))));
        script.push(seek(0.0));
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(places_prepared(s, "c0"), [83.0, 0.0]);
            assert_eq!(s.builds_of("c0"), 1, "nothing is built with no output");
            assert_eq!(no_output_told(heard), 0, "nothing waits to play");
        })));
        script.push(cmd(Command::Resume));
        script.push(Step::Check(Box::new(|_, heard| assert_eq!(no_output_told(heard), 1, "Resume waits for an output"))));
        script.extend(output_arrives());
        script.extend(passes(2));
        let (heard, exit) = drive(&stand, script);
        assert_eq!(builds(&stand, "c0"), [(83.0, false), (0.0, true)]);
        assert_eq!(no_output_told(&heard), 1);
        assert_eq!(played(&heard, "c0"), 2);
        assert_eq!(playing_at_exit(exit), ("c0".to_string(), 0.0, true));
    }

    /// With no idle limit (the player's engine with Settings' warm-up on) the engine never idles out:
    /// with a song paused the loop sets no idle timer, and after a pause longer than an idle limit of
    /// 300 ms would allow the song is still built at its place, and its Resume plays it at once, with
    /// no new preparation (issue #116). The same script with that limit exits.
    #[test]
    fn with_no_idle_limit_a_paused_song_stays_built_and_resumes_at_once() {
        for limit in [None, Some(ms(300))] {
            let stand = Stand::new(true);
            // Its licence lasts a day: its renewal is no timer to mistake for the idle exit.
            stand.lifetime.set(secs(86_400));
            let mut begin = start(&stand);
            begin.idle_limit = limit;
            let mut script = vec![play_at("c0", None)];
            script.extend(passes(2));
            script.push(cmd(Command::Pause));
            script.push(Step::Check(Box::new(move |s, _| {
                let due = last_due(s);
                match limit {
                    None => assert!(due.is_none_or(|d| d > Instant::now() + secs(3_600)), "no idle timer with no limit: {due:?}"),
                    Some(limit) => assert!(due.is_some_and(|d| d <= Instant::now() + limit), "the idle exit is the loop's timer: {due:?}"),
                }
            })));
            script.extend(passes(1));
            script.push(Step::Wait(ms(600)));
            script.extend(passes(1));
            script.push(cmd(Command::Resume));
            script.extend(passes(2));
            let (heard, _) = drive_from(&stand, begin, script);
            let idled = heard.count(|e| matches!(e, Event::Exiting { reason } if reason.starts_with("idle")));
            if limit.is_some() {
                assert_eq!(idled, 1, "with the limit, the same pause idles out");
                continue;
            }
            assert_eq!(idled, 0, "it never idles out");
            assert_eq!(stand.preparations_of("c0"), 1, "the paused song was never prepared again");
            assert_eq!(stand.builds_of("c0"), 1, "nor built again");
            assert_eq!(played(&heard, "c0"), 2, "played, and resumed");
        }
    }

    /// An engine told to stay warm no longer (Settings' warm-up turned off while it runs) exits after
    /// its cold limit with nothing playing, counted from the command; one told to stay warm never
    /// idles out, whatever limit it was started with.
    #[test]
    fn the_warm_up_switch_reaches_an_engine_that_runs() {
        let stand = Stand::new(true);
        let begin = Start { idle_limit: None, cold_limit: ms(300), ..start(&stand) };
        let mut script = vec![cmd(Command::StayWarm { on: false })];
        script.push(Step::Check(Box::new(|s, _| assert!(last_due(s).is_some_and(|d| d <= Instant::now() + ms(300)), "its idle exit is a timer now"))));
        script.push(Step::Wait(ms(350)));
        script.extend(passes(2));
        let (heard, exit) = drive_from(&stand, begin, script);
        assert_eq!(heard.count(|e| matches!(e, Event::Exiting { reason } if reason.starts_with("idle"))), 1);
        assert!(matches!(exit, Exit::Leave(_)));

        let stand = Stand::new(true);
        let begin = Start { idle_limit: Some(ms(300)), ..start(&stand) };
        let mut script = vec![cmd(Command::StayWarm { on: true })];
        script.push(Step::Check(Box::new(|s, _| assert!(last_due(s).is_none(), "no timer at all"))));
        script.push(Step::Wait(ms(400)));
        script.extend(passes(2));
        let (heard, _) = drive_from(&stand, begin, script);
        assert_eq!(heard.count(|e| matches!(e, Event::Exiting { reason } if reason.starts_with("idle"))), 0);
    }

    /// The person coming back asks nothing of the engine: it does not hold off the idle exit of an
    /// engine that has a limit (Settings' warm-up off).
    #[test]
    fn the_person_coming_back_does_not_hold_off_the_idle_exit() {
        let stand = Stand::new(true);
        let begin = Start { idle_limit: Some(ms(400)), ..start(&stand) };
        let mut script = vec![Step::Wait(ms(250)), cmd(Command::PersonBack)];
        script.push(Step::Check(Box::new(|s, _| assert!(last_due(s).is_some_and(|d| d <= Instant::now() + ms(200)), "still due 400 ms after the start"))));
        script.push(Step::Wait(ms(200)));
        script.extend(passes(1));
        let (heard, _) = drive_from(&stand, begin, script);
        assert_eq!(heard.count(|e| matches!(e, Event::Exiting { reason } if reason.starts_with("idle"))), 1);
    }

    /// An idle limit too long to add to the clock is none: nothing panics, and the engine does not
    /// idle out.
    #[test]
    fn an_idle_limit_too_long_for_the_clock_is_none() {
        let stand = Stand::new(true);
        stand.lifetime.set(secs(86_400));
        let begin = Start { idle_limit: Some(Duration::MAX), ..start(&stand) };
        let mut script = vec![play_at("c0", None)];
        script.extend(passes(2));
        script.push(cmd(Command::Pause));
        script.push(Step::Check(Box::new(|s, _| assert!(last_due(s).is_none_or(|d| d > Instant::now() + secs(3_600))))));
        script.extend(passes(2));
        let (heard, _) = drive_from(&stand, begin, script);
        assert_eq!(heard.count(|e| matches!(e, Event::Exiting { reason } if reason.starts_with("idle"))), 0);
    }

    /// A paused song prepared again for a seek that waits for an output is a paused song: nothing
    /// waits to play it, so it keeps the engine up no longer than one with its track would, and the
    /// engine idles out as it would then.
    #[test]
    fn a_paused_song_prepared_again_for_a_seek_lets_the_engine_idle_out() {
        let stand = Stand::new(true);
        let mut begin = start(&stand);
        begin.idle_limit = Some(Duration::from_millis(300));
        let mut script = vec![play_at("c0", Some(83.0))];
        script.extend(passes(2));
        script.push(cmd(Command::Pause));
        script.push(Step::Act(Box::new(|s| s.output.set(false))));
        script.push(seek(0.0));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(places_prepared(s, "c0"), [83.0, 0.0]))));
        script.push(Step::Wait(Duration::from_millis(400)));
        let (heard, exit) = drive_from(&stand, begin, script);
        assert!(heard.0.borrow().iter().any(|e| matches!(e, Event::Exiting { reason } if reason.starts_with("idle"))), "the engine idles out");
        assert!(matches!(exit, Exit::Leave(tracks) if tracks.is_empty()));
    }

    /// Without Windows' word on outputs, the paused song prepared again for a seek that waits for an
    /// output sets no device timer: nothing waits to play it, so the loop sleeps until its idle exit
    /// (or a message). Resume then looks at once, tells the app there is no output, and looks every
    /// [`DEVICE_RECHECK`] from then on, as a Play does.
    #[test]
    fn without_windows_word_a_paused_song_prepared_again_for_a_seek_sets_no_device_timer() {
        let stand = Stand::new(true);
        let from_seek = Rc::new(Cell::new(0));
        let mut script = taken_over_at_83();
        // Every dwell ends, so none of them wakes the loop either.
        script.push(dwell());
        script.extend(passes(2));
        script.push(cmd(Command::Pause));
        script.push(Step::Act(Box::new(|s| s.output.set(false))));
        let mark = from_seek.clone();
        script.push(Step::Check(Box::new(move |s, _| mark.set(s.dues.borrow().len()))));
        script.push(seek(0.0));
        script.extend(passes(3));
        let mark = from_seek.clone();
        script.push(Step::Check(Box::new(move |s, heard| {
            assert_eq!(places_prepared(s, "c0"), [83.0, 0.0]);
            assert_eq!(s.builds_of("c0"), 1, "nothing is built with no output");
            assert_eq!(no_output_told(heard), 0, "nothing waits to play");
            let dues = s.dues.borrow();
            let later = Instant::now() + Duration::from_secs(60);
            assert!(dues[mark.get()..].iter().all(|due| due.is_none_or(|d| d > later)), "no device timer: {:?}", &dues[mark.get()..]);
        })));
        script.push(cmd(Command::Resume));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(no_output_told(heard), 1, "Resume looks at once");
            let due = s.dues.borrow().last().copied().flatten();
            assert!(due.is_some_and(|d| d <= Instant::now() + DEVICE_RECHECK), "and every two seconds from then on: {due:?}");
        })));
        drive_from(&stand, Start { notified: false, ..start(&stand) }, script);
    }

    /// The `first_audio_ms` of each Playing for `id`, in order.
    fn first_audio(heard: &Heard, id: &str) -> Vec<Option<u64>> {
        heard.0.borrow().iter().filter_map(|e| match e {
            Event::Playing { catalog_id, first_audio_ms, .. } if catalog_id == id => Some(*first_audio_ms),
            _ => None,
        }).collect()
    }

    /// A Pause can come before the playing song a seek prepares again is built: the app had not heard
    /// it load, so it took the song as playing. The song is built paused at the place sought, with no
    /// sound, and the app hears it paused there. Resume plays it, its first audio timed from the
    /// Resume.
    #[test]
    fn a_pause_before_a_song_prepared_again_for_a_seek_is_built_builds_it_paused() {
        let stand = Stand::new(true);
        let mut script = taken_over_at_83();
        script.push(Step::Act(Box::new(|s| s.delivers.set(false))));
        script.push(seek(0.0));
        script.push(cmd(Command::Pause));
        script.push(finish("c0", 0.0));
        script.extend(passes(1));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(builds(s, "c0"), [(83.0, false), (0.0, false)], "built at 0:00, paused");
            assert_eq!(played(heard, "c0"), 1, "only the take-over's Play plays it");
            assert_eq!(heard.count(|e| matches!(e, Event::Paused { catalog_id, position } if catalog_id == "c0" && *position == 0.0)), 1);
        })));
        script.push(Step::Wait(Duration::from_millis(300)));
        script.push(cmd(Command::Resume));
        script.extend(passes(1));
        let (heard, exit) = drive(&stand, script);
        assert_eq!(places_prepared(&stand, "c0"), [83.0, 0.0]);
        assert_eq!(stand.builds_of("c0"), 2, "Resume builds nothing");
        sought_only_what_was_built(&stand);
        let firsts = first_audio(&heard, "c0");
        assert_eq!(firsts.len(), 2, "Resume plays it");
        assert!(firsts[1].is_some_and(|ms| ms < 300), "timed from the Resume: {firsts:?}");
        assert_eq!(playing_at_exit(exit), ("c0".to_string(), 0.0, true));
    }

    /// A Pause before a Play's song is built has it built paused too, and the app hears it paused at
    /// the Play's place. A Resume before it is built plays it once it is (the app hears it load), its
    /// first audio timed from that Resume. A Pause while it waits for an output ends the wait: the
    /// Resume is told again that it waits.
    #[test]
    fn a_pause_before_a_plays_song_is_built_builds_it_paused_for_resume() {
        let stand = Stand::new(true);
        stand.delivers.set(false);
        let mut script = vec![play_at("a", Some(40.0)), cmd(Command::Pause), finish("a", 40.0)];
        script.extend(passes(1));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(*s.built.borrow(), vec![("a".to_string(), 40.0, false)], "built at its place, paused");
            assert_eq!(played(heard, "a"), 0);
            assert_eq!(heard.count(|e| matches!(e, Event::Paused { catalog_id, position } if catalog_id == "a" && *position == 40.0)), 1);
        })));
        script.push(cmd(Command::Resume));
        script.push(Step::Check(Box::new(|_, heard| assert_eq!(played(heard, "a"), 1, "Resume plays it at once"))));
        // A second Play waits for an output; a Pause ends the wait, and a Resume before it is built
        // waits again, told so again.
        script.push(Step::Act(Box::new(|s| s.output.set(false))));
        script.push(play_at("b", None));
        script.push(finish("b", 0.0));
        script.extend(passes(1));
        script.push(Step::Check(Box::new(|_, heard| assert_eq!(no_output_told(heard), 1, "the Play waits"))));
        script.push(cmd(Command::Pause));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(no_output_told(heard), 1);
            assert_eq!(heard.count(|e| matches!(e, Event::Paused { catalog_id, .. } if catalog_id == "b")), 1);
            assert_eq!(s.builds_of("b"), 0);
        })));
        script.push(Step::Wait(Duration::from_millis(300)));
        script.push(cmd(Command::Resume));
        script.push(Step::Check(Box::new(|_, heard| {
            assert_eq!(heard.count(|e| matches!(e, Event::Loading { catalog_id } if catalog_id == "b")), 2, "the Play's, and the Resume's");
            assert_eq!(no_output_told(heard), 2, "the Resume waits, and is told so");
        })));
        script.extend(output_arrives());
        script.extend(passes(2));
        let (heard, exit) = drive(&stand, script);
        assert_eq!(*stand.built.borrow(), vec![("a".to_string(), 40.0, false), ("b".to_string(), 0.0, true)]);
        assert!(first_audio(&heard, "a")[0].is_some(), "the Resume starts its first audio");
        let firsts = first_audio(&heard, "b");
        assert_eq!(firsts.len(), 1);
        assert!(firsts[0].is_some_and(|ms| ms < 300), "timed from the Resume, not the Play: {firsts:?}");
        assert_eq!(playing_at_exit(exit), ("b".to_string(), 0.0, true));
    }

    /// A Resume that changes nothing (it comes while the playing song a seek prepares again is still
    /// preparing, so nothing is paused) does not move the time the first audio is timed from: that
    /// is the seek, which started the pipeline.
    #[test]
    fn a_resume_that_changes_nothing_leaves_the_first_audio_timed_from_the_seek() {
        let stand = Stand::new(true);
        let mut script = taken_over_at_83();
        script.push(Step::Act(Box::new(|s| s.delivers.set(false))));
        script.push(seek(0.0));
        script.push(Step::Wait(Duration::from_millis(200)));
        script.push(cmd(Command::Resume));
        script.push(finish("c0", 0.0));
        script.extend(passes(1));
        let (heard, _) = drive(&stand, script);
        assert_eq!(builds(&stand, "c0"), [(83.0, false), (0.0, true)]);
        let firsts = first_audio(&heard, "c0");
        assert_eq!(firsts.len(), 2);
        assert!(firsts[1].is_some_and(|ms| ms >= 200), "timed from the seek: {firsts:?}");
        assert_eq!(heard.count(|e| matches!(e, Event::Loading { catalog_id } if catalog_id == "c0")), 2, "the take-over's Play, and the seek's");
    }

    // ---- with no audio output (issue #102) ----

    /// The output goes while the song under the cursor dwells: it is prepared once (one license) and
    /// then waits, prepared, however many passes run and whatever else is wanted. Nothing is built,
    /// nothing more is prepared, and the app is told nothing, since no Play waits. When Windows says
    /// an output arrived, the song is built, and what else is wanted is prepared, once each.
    #[test]
    fn with_no_output_a_song_is_prepared_once_and_built_when_one_arrives() {
        let stand = Stand::new(true);
        let mut script = vec![prefetch(&["a"]), Step::Act(Box::new(|s| s.output.set(false))), dwell()];
        script.extend(passes(5));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(s.preparations_of("a"), 1);
            assert!(s.built.borrow().is_empty(), "nothing is built with no output");
            assert_eq!(no_output_told(heard), 0, "no Play waits");
        })));
        // More is wanted, the dwell passes again, and many passes run: nothing more goes to Apple.
        script.push(prefetch(&["a", "b"]));
        script.push(dwell());
        script.extend(passes(50));
        script.push(dwell());
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(*s.prepared.borrow(), vec![("a".to_string(), 0.0)], "no preparation while there is no output");
            assert!(s.built.borrow().is_empty());
            assert_eq!(no_output_told(heard), 0);
        })));
        script.extend(output_arrives());
        script.extend(passes(3));
        let (heard, _) = drive(&stand, script);
        assert_eq!(stand.preparations_of("a"), 1, "the song prepared while there was no output is the one built");
        assert_eq!(*stand.built.borrow(), vec![("a".to_string(), 0.0, false)], "built ahead once the output arrived");
        assert_eq!(stand.preparations_of("b"), 1, "the rest is prepared again too, once");
        assert_eq!(no_output_told(&heard), 0);
    }

    /// The output goes as the song is built (Windows had one when the loop looked): the build fails
    /// for want of it, and the song is not prepared again, however many passes and dwells go by,
    /// until Windows says an output arrived. Then it is prepared and built once more.
    #[test]
    fn a_build_that_finds_no_output_is_not_prepared_again_until_one_arrives() {
        let stand = Stand::new(true);
        stand.failing.borrow_mut().push_back(NO_SINK.into());
        let mut script = vec![prefetch(&["a"]), dwell()];
        script.extend(passes(30));
        script.push(dwell());
        script.extend(passes(30));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(s.preparations_of("a"), 1, "no new license request while there is no output");
            assert!(s.built.borrow().is_empty());
            assert_eq!(no_output_told(heard), 0, "no Play waits");
        })));
        script.extend(output_arrives());
        script.extend(passes(3));
        script.push(dwell());
        script.extend(passes(10));
        let (heard, _) = drive(&stand, script);
        assert_eq!(stand.preparations_of("a"), 2, "prepared once more when the output arrived, and no more");
        assert_eq!(stand.builds_of("a"), 1);
        assert_eq!(no_output_told(&heard), 0);
    }

    /// A pipeline built ahead that fails for want of an output (it went after the build) is not
    /// prepared again until one arrives, as one that cannot be built at all.
    #[test]
    fn a_pre_built_track_that_loses_its_output_is_not_prepared_again_until_one_arrives() {
        let stand = Stand::new(true);
        let mut script = vec![prefetch(&["a"]), dwell()];
        script.extend(passes(3));
        script.push(Step::Act(Box::new(|s| {
            assert_eq!(s.builds_of("a"), 1);
            s.output.set(false);
            s.track_says("a", TrackEvent::Error(NO_SINK.into()));
        })));
        script.extend(passes(30));
        script.push(dwell());
        script.extend(passes(30));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(s.preparations_of("a"), 1, "no new license request while there is no output");
            assert_eq!(no_output_told(heard), 0, "no Play waits");
        })));
        script.extend(output_arrives());
        script.extend(passes(3));
        let (heard, _) = drive(&stand, script);
        assert_eq!(stand.preparations_of("a"), 2);
        assert_eq!(stand.builds_of("a"), 2, "built again once the output arrived");
        assert_eq!(no_output_told(&heard), 0);
    }

    /// A pipeline built ahead that loses its output while another output is there (headphones went
    /// and the speakers are the default now), before Windows says so, is built again on that one,
    /// once: the loop asks Windows where the default is now. Failing so again, it is not prepared
    /// again until Windows says an output arrived or the default changed. (Had Windows said so first,
    /// it would have been built again there from what it holds.)
    #[test]
    fn a_pre_built_track_that_loses_its_output_to_another_one_is_built_again_once() {
        const INVALIDATED: &str = "render failed: HRESULT(0x88890004)";
        let stand = Stand::new(true);
        *stand.default.borrow_mut() = "{headphones}".into();
        let mut script = vec![prefetch(&["a"]), dwell()];
        script.extend(passes(3));
        // The headphones go, the speakers are the default now, and the pipeline built on the
        // headphones fails before Windows says anything.
        script.push(Step::Act(Box::new(|s| {
            assert_eq!(s.builds_of("a"), 1);
            *s.default.borrow_mut() = SPEAKERS.into();
            s.track_says("a", TrackEvent::Error(INVALIDATED.into()));
        })));
        script.extend(passes(5));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(s.preparations_of("a"), 2, "prepared again for the output there is");
            assert_eq!(s.builds_of("a"), 2, "and built again on it");
            assert_eq!(s.built_on.borrow().last(), Some(&on("a", Some(SPEAKERS))));
        })));
        // It fails the same way again: once more is all.
        script.push(Step::Act(Box::new(|s| s.track_says("a", TrackEvent::Error(INVALIDATED.into())))));
        script.extend(passes(30));
        script.push(dwell());
        script.extend(passes(30));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(s.preparations_of("a"), 2, "not prepared in a loop");
            assert_eq!(s.builds_of("a"), 2);
            assert_eq!(no_output_told(heard), 0);
        })));
        // The headphones are back.
        script.extend(default_becomes("{headphones}"));
        script.extend(passes(3));
        drive(&stand, script);
        assert_eq!(stand.preparations_of("a"), 3, "built again once the default output changed");
        assert_eq!(stand.builds_of("a"), 3);
    }

    /// A build that fails any other way (no audio track in what Apple sent, say) is not prepared
    /// again either, so no failure loops; the app is not told of a missing output, and the songs
    /// after it are prepared as ever.
    #[test]
    fn a_build_that_fails_any_other_way_is_not_prepared_again() {
        let stand = Stand::new(true);
        stand.failing.borrow_mut().push_back("no audio track in the init segment".into());
        let mut script = vec![prefetch(&["a", "b"]), dwell()];
        script.extend(passes(30));
        script.push(dwell());
        script.extend(passes(30));
        let (heard, _) = drive(&stand, script);
        assert_eq!(stand.preparations_of("a"), 1, "one license request, not one per pass");
        assert!(stand.built.borrow().is_empty());
        assert_eq!(stand.preparations_of("b"), 1);
        assert_eq!(no_output_told(&heard), 0, "there is an output");
    }

    /// Windows' word on endpoints that leave the default output as it was (a webcam's microphone
    /// coming and going, an output that is not the default) prepares nothing again: a song whose
    /// build failed stays as it is. Only the default output changing does.
    #[test]
    fn an_endpoint_change_that_leaves_the_default_output_as_it_was_prepares_nothing_again() {
        let stand = Stand::new(true);
        stand.failing.borrow_mut().push_back("no audio track in the init segment".into());
        let mut script = vec![prefetch(&["a"]), dwell()];
        script.extend(passes(3));
        for _ in 0..5 {
            script.push(Step::Send(Msg::Outputs));
            script.extend(passes(2));
        }
        script.push(dwell());
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(s.preparations_of("a"), 1, "no license request for a microphone");
            assert!(s.built.borrow().is_empty());
        })));
        script.extend(default_becomes("{headphones}"));
        script.extend(passes(3));
        let (heard, _) = drive(&stand, script);
        assert_eq!(stand.preparations_of("a"), 2, "prepared again once the default output changed");
        assert_eq!(stand.builds_of("a"), 1);
        assert_eq!(no_output_told(&heard), 0);
    }

    /// Windows says the last output went (the default output changed to none): from then on nothing
    /// is prepared ahead, before any build has found out. Once one arrives, the songs are prepared
    /// and built.
    #[test]
    fn the_last_output_going_stops_preparing_ahead_at_once() {
        let stand = Stand::new(true);
        let mut script = vec![prefetch(&["a", "b"])];
        script.push(Step::Act(Box::new(|s| s.output.set(false))));
        script.push(Step::Send(Msg::Outputs));
        script.push(dwell());
        script.extend(passes(10));
        script.push(dwell());
        script.push(Step::Check(Box::new(|s, _| {
            assert!(s.prepared.borrow().is_empty(), "no license request with no output");
            assert!(s.built.borrow().is_empty());
        })));
        script.extend(output_arrives());
        script.extend(passes(4));
        let (heard, _) = drive(&stand, script);
        assert_eq!(stand.preparations_of("a"), 1);
        assert_eq!(stand.preparations_of("b"), 1);
        assert_eq!(*stand.built.borrow(), vec![("a".to_string(), 0.0, false)]);
        assert_eq!(no_output_told(&heard), 0);
    }

    /// A Play that waits for an output sets no timer while Windows tells of outputs: it starts when
    /// Windows says one arrived, with the song prepared once.
    #[test]
    fn a_play_waiting_for_an_output_starts_when_windows_says_one_arrived_with_no_timer() {
        let stand = Stand::new(false);
        let mut script = vec![cmd(Command::Play { catalog_id: "a".into(), position: Some(83.0) })];
        script.extend(passes(10));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(*s.prepared.borrow(), vec![("a".to_string(), 83.0)]);
            assert!(s.built.borrow().is_empty());
            assert_eq!(no_output_told(heard), 1, "the Play hears once that it waits for an output");
            assert_eq!(s.dues.borrow().last(), Some(&None), "asleep until a message: no device timer");
        })));
        script.extend(output_arrives());
        script.extend(passes(2));
        let (heard, _) = drive(&stand, script);
        assert_eq!(*stand.built.borrow(), vec![("a".to_string(), 83.0, true)], "started at its place");
        assert_eq!(stand.preparations_of("a"), 1);
        assert_eq!(heard.count(|e| matches!(e, Event::Playing { catalog_id, .. } if catalog_id == "a")), 1);
    }

    /// Only a Play that waits for an output is told there is none, once for that Play: a warm-up, a
    /// prefetch or a build ahead that finds none says nothing, since the app could not take the
    /// warning back when an output arrives with nothing playing. The Play plays when one arrives (its
    /// Playing ends the warning in the app), and the next Play that waits is told again.
    #[test]
    fn only_a_play_that_waits_for_an_output_is_told_there_is_none_once_for_each_play() {
        let stand = Stand::new(false);
        let mut script = vec![cmd(Command::Warm { catalog_id: "a".into() }), prefetch(&["a", "b"]), dwell()];
        script.extend(passes(5));
        script.push(Step::Check(Box::new(|_, heard| assert_eq!(no_output_told(heard), 0, "no Play waits"))));
        script.push(play_at("a", None));
        script.extend(passes(10));
        script.push(Step::Check(Box::new(|_, heard| assert_eq!(no_output_told(heard), 1, "the Play waits: told once"))));
        script.extend(output_arrives());
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|_, heard| {
            assert_eq!(played(heard, "a"), 1);
            assert_eq!(no_output_told(heard), 1);
        })));
        // The output goes again, and the next Play waits for one: it is told too.
        script.push(Step::Act(Box::new(|s| s.output.set(false))));
        script.push(play_at("b", None));
        script.extend(passes(10));
        let (heard, _) = drive(&stand, script);
        assert_eq!(no_output_told(&heard), 2);
        assert_eq!(played(&heard, "b"), 0);
    }

    /// Without Windows' word on outputs, a Play waiting for one still looks every
    /// [`DEVICE_RECHECK`], as it always did.
    #[test]
    fn without_windows_word_a_play_waiting_for_an_output_looks_every_two_seconds() {
        let stand = Stand::new(false);
        let script = vec![
            cmd(Command::Play { catalog_id: "a".into(), position: None }),
            Step::Send(Msg::Wake),
            Step::Check(Box::new(|s, _| {
                let due = s.dues.borrow().last().copied().flatten();
                assert!(due.is_some_and(|d| d <= Instant::now() + DEVICE_RECHECK), "{due:?}");
            })),
        ];
        let start = Start { notified: false, ..start(&stand) };
        drive_from(&stand, start, script);
    }

    /// With no output as the engine starts, nothing warms (no seed, and a Warm asks Apple for
    /// nothing), and the app is told nothing (no Play waits). When Windows says an output arrived, the
    /// seed warms.
    #[test]
    fn with_no_output_nothing_warms_until_one_arrives_and_then_the_seed_does() {
        let mut stand = Stand::new(false);
        stand.has_seed = true;
        let mut script = vec![cmd(Command::Warm { catalog_id: "a".into() })];
        script.extend(passes(5));
        script.push(Step::Check(Box::new(|s, heard| {
            assert!(s.prepared.borrow().is_empty(), "a warm-up with no output asks Apple for nothing");
            assert!(s.built.borrow().is_empty(), "the seed does not warm with no output");
            assert_eq!(no_output_told(heard), 0, "no Play waits");
        })));
        script.extend(output_arrives());
        script.extend(passes(2));
        let (heard, _) = drive(&stand, script);
        assert_eq!(*stand.built.borrow(), vec![("seed".to_string(), 0.0, true)], "the seed warms once an output arrives");
        assert!(stand.prepared.borrow().is_empty());
        assert_eq!(no_output_told(&heard), 0);
    }

    /// A song whose build ahead failed is not among those prepared ahead; the rest are.
    #[test]
    fn a_song_whose_build_failed_is_not_prepared_ahead() {
        let wanted = ids(&["a", "b"]);
        let unbuildable: HashSet<String> = ["a".to_string()].into();
        let picked: Vec<String> = to_prefetch(&wanted, |_| true, |_| false, &HashSet::new(), &[], &HashMap::new(), |id| unbuildable.contains(id), Instant::now(), 3)
            .into_iter()
            .cloned()
            .collect();
        assert_eq!(picked, ids(&["b"]));
    }

    // ---- licences that run out (issue #106) ----

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    /// How the loop starts in a licence case: licences renewed `margin` before they run out, and no
    /// position report to wake it meanwhile.
    fn renewing(stand: &Stand, margin: Duration) -> Start<Built> {
        Start { renew_margin: margin, position_every: secs(60), ..start(stand) }
    }

    /// Apple's licences run out 15 minutes after they are taken, as Windows reports or, when it
    /// reports nothing, as measured.
    #[test]
    fn a_licence_runs_out_when_windows_says_or_15_minutes_after_it_was_asked_for() {
        let now = Instant::now();
        let asked = now - secs(2);
        let unix = 1_798_000_000_000.0;
        assert_eq!(licence_runs_out(asked, Some(unix + 900_000.0), now, unix), now + secs(900));
        assert_eq!(licence_runs_out(asked, Some(unix + 1_500.0), now, unix), now + ms(1_500));
        // Windows says nothing (NaN, or 0), or a time not after now: the 15 minutes measured.
        for said in [None, Some(f64::NAN), Some(0.0), Some(f64::INFINITY), Some(f64::NEG_INFINITY), Some(unix), Some(unix - 60_000.0)] {
            assert_eq!(licence_runs_out(asked, said, now, unix), asked + LICENCE_LIFETIME, "{said:?}");
        }
        // A licence for years, or for longer than any Duration holds, runs out after a day, and
        // nothing panics on the way.
        for said in [unix + 1e15, 1e30, f64::MAX] {
            assert_eq!(licence_runs_out(asked, Some(said), now, unix), now + LICENCE_LONGEST, "{said:e}");
        }
    }

    #[test]
    fn a_failed_renewal_is_tried_again_quickly_first_then_every_30_seconds_at_most() {
        let pauses: Vec<u64> = (1..=9).map(|n| renew_retry(n).as_millis() as u64).collect();
        assert_eq!(pauses, vec![500, 1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]);
        assert_eq!(renew_retry(u32::MAX), RENEW_RETRY_MAX);
    }

    /// A licence is renewed the margin before it runs out; while a renewal is under way, never; after
    /// one that failed, at the next try; and never sooner than halfway through a licence a renewal
    /// just brought: alike whether its pipeline plays or not. Once its time would be at or after the
    /// licence's end, one that plays is not tried any more, and one that does not is tried on.
    #[test]
    fn a_licence_is_renewed_the_margin_before_it_runs_out_and_never_on_every_pass() {
        let now = Instant::now();
        let margin = secs(90);
        let expires = now + secs(900);
        for playing in [true, false] {
            assert_eq!(renew_due(expires, margin, None, playing), Some(now + secs(810)));
            assert_eq!(renew_due(expires, margin, Some(&Renewal::default()), playing), Some(now + secs(810)));
            assert_eq!(renew_due(expires, margin, Some(&Renewal { asked: true, ..Renewal::default() }), playing), None, "one under way");
            // Failed 60 s before the end: tried again 0.5 s on.
            let soon = now + secs(840);
            let failed = Renewal { failures: 1, retry_at: Some(soon + ms(500)), ..Renewal::default() };
            assert_eq!(renew_due(expires, margin, Some(&failed), playing), Some(soon + ms(500)));
            // A renewal brought a licence of 60 s, less than the margin: renewed halfway through it,
            // not at once (and so not on every pass).
            let renewed = Renewal { renewed_at: Some(now), ..Renewal::default() };
            assert_eq!(renew_due(now + secs(60), margin, Some(&renewed), playing), Some(now + secs(30)));
            // One of Apple's 15 minutes, renewed: the margin before its end, as the first.
            assert_eq!(renew_due(expires, margin, Some(&renewed), playing), Some(now + secs(810)));
            // Run out before any renewal was tried: renewed at once.
            assert_eq!(renew_due(now - secs(5), margin, None, playing), Some(now - secs(95)));
        }
        // The next try would come as it runs out, or after: no more tries for a pipeline that plays,
        // and that try, and the ones after it, for one that does not.
        let late = Renewal { failures: 7, retry_at: Some(expires), ..Renewal::default() };
        assert_eq!(renew_due(expires, margin, Some(&late), true), None);
        assert_eq!(renew_due(expires, margin, Some(&late), false), Some(expires));
        let later = Renewal { failures: 9, retry_at: Some(expires + secs(60)), ..Renewal::default() };
        assert_eq!(renew_due(expires, margin, Some(&later), true), None);
        assert_eq!(renew_due(expires, margin, Some(&later), false), Some(expires + secs(60)));
        // A renewal brought a licence that had run out as it came: never renewed again when it plays,
        // and only after the longest pause when it does not, so it cannot loop.
        let renewed = Renewal { renewed_at: Some(now), ..Renewal::default() };
        assert_eq!(renew_due(now, margin, Some(&renewed), true), None);
        assert_eq!(renew_due(now, margin, Some(&renewed), false), Some(now + RENEW_RETRY_MAX));
    }

    /// A track takes in each fresh licence and gives up those that ran out (to be closed off the
    /// loop's thread); one that has not, or whose end is not known, stays.
    #[test]
    fn a_track_keeps_fresh_licences_and_gives_up_those_that_ran_out() {
        let now = Instant::now();
        let mut held = vec![Some(now - secs(1)), Some(now + secs(60)), Some(now), None];
        let spent = keep_fresh(&mut held, [Some(now + secs(900))], |l| *l, now);
        assert_eq!(spent, [Some(now - secs(1)), Some(now)]);
        assert_eq!(held, [Some(now + secs(60)), None, Some(now + secs(900))]);
        let spent = keep_fresh(&mut held, [], |l| *l, now);
        assert!(spent.is_empty());
        assert_eq!(held.len(), 3);
    }

    /// The loop's next sleep, as the last pass set it.
    fn last_due(s: &Stand) -> Option<Instant> {
        s.dues.borrow().last().copied().flatten()
    }

    /// The song playing has its licence renewed the margin before it runs out (the loop sleeps until
    /// then), once, and again the margin before the new licence runs out. The pipeline keeps every
    /// licence it was given while it lives, and they go with it.
    #[test]
    fn a_playing_songs_licence_is_renewed_before_it_runs_out_and_again_for_each_new_one() {
        let stand = Stand::new(true);
        stand.lifetime.set(ms(700));
        let before = Instant::now();
        let mut script = vec![play_at("a", None)];
        script.extend(passes(2));
        script.push(Step::Check(Box::new(move |s, heard| {
            assert_eq!(played(heard, "a"), 1);
            assert_eq!(s.renewals_of("a"), 0, "not renewed before its time");
            let due = last_due(s).expect("a timer while a licence is held");
            assert!(due >= before + ms(400) && due <= Instant::now() + ms(400), "asleep until the margin before it runs out");
        })));
        script.push(Step::Wait(ms(450)));
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(s.renewals_of("a"), 1, "renewed once");
            let due = last_due(s).expect("a timer for the new licence");
            assert!(due > Instant::now() + ms(300) && due <= Instant::now() + ms(400), "the margin before the new licence runs out");
        })));
        script.push(Step::Wait(ms(450)));
        script.extend(passes(2));
        let (heard, exit) = drive_from(&stand, renewing(&stand, ms(300)), script);
        assert_eq!(stand.renewals_of("a"), 2, "renewed again for the new licence");
        assert_eq!(*stand.renewals.borrow(), vec![("a".to_string(), 1), ("a".to_string(), 1)], "each time for the same pipeline");
        assert_eq!(played(&heard, "a"), 1);
        assert_eq!(stand.preparations_of("a"), 1, "never prepared again");
        assert_eq!(heard.count(|e| matches!(e, Event::Error { .. })), 0);
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks[0].licences.len(), 2, "kept for as long as it lives");
        assert_eq!(stand.released.get(), 0);
        drop(tracks);
        assert_eq!(stand.released.get(), 2, "and gone with it");
    }

    /// The song built ahead, paused, has its licence renewed in place just as the song playing does:
    /// the margin before it runs out (the loop sleeps until then), and again for each new licence,
    /// with nothing prepared or built again. Its Play starts that same pipeline at once, with no
    /// look at what licence it has left, and a renewal still under way then comes to it as the song
    /// playing.
    #[test]
    fn a_song_built_ahead_has_its_licence_renewed_in_place_and_its_play_starts_it_at_once() {
        let stand = Stand::new(true);
        stand.lifetime.set(ms(700));
        let mut script = vec![prefetch(&["b"]), dwell()];
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(*s.built.borrow(), vec![("b".to_string(), 0.0, false)], "built ahead, paused");
            assert_eq!(s.renewals_of("b"), 0, "not renewed before its time");
            let due = last_due(s).expect("a timer while a song built ahead holds a licence");
            assert!(due > Instant::now() && due <= Instant::now() + ms(400), "asleep until the margin before it runs out");
        })));
        script.push(Step::Wait(ms(450)));
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(s.renewals_of("b"), 1, "renewed while it waits, paused");
            assert_eq!(played(heard, "b"), 0);
            let due = last_due(s).expect("a timer for the new licence");
            assert!(due > Instant::now() + ms(300) && due <= Instant::now() + ms(400), "the margin before the new licence runs out");
        })));
        // The next renewal is still out when the Play comes.
        script.push(Step::Act(Box::new(|s| s.renew_delivers.set(false))));
        script.push(Step::Wait(ms(450)));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(s.renewals_of("b"), 2, "renewed again for the new licence"))));
        script.push(play_at("b", None));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|_, heard| assert_eq!(played(heard, "b"), 1, "started at once, the renewal still out"))));
        script.push(Step::Act(Box::new(|s| {
            let serial = s.renewals.borrow()[1].1;
            s.answer(serial, None);
        })));
        script.extend(passes(2));
        let (heard, exit) = drive_from(&stand, renewing(&stand, ms(300)), script);
        assert_eq!(*stand.renewals.borrow(), vec![("b".to_string(), 1), ("b".to_string(), 1)], "each time for the pipeline built ahead");
        assert_eq!(stand.preparations_of("b"), 1, "never prepared again");
        assert_eq!(stand.builds_of("b"), 1, "never built again");
        assert_eq!(heard.count(|e| matches!(e, Event::Error { .. })), 0);
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.serial, t.playing, t.licences.len())).collect::<Vec<_>>(), [("b", 1, true, 2)], "the pipeline built ahead plays, with both renewals");
    }

    /// Both songs of a held set (the held song at its place, and the song after it) have their
    /// licences renewed in place, each the margin before it runs out and again for each new
    /// licence. Space and then Next start those very pipelines, with nothing prepared or built again.
    #[test]
    fn both_songs_of_a_held_set_have_their_licences_renewed_in_place() {
        let stand = Stand::new(true);
        stand.lifetime.set(ms(700));
        let mut script = vec![held_prefetch(&["c0", "c1"], 83.0), dwell()];
        script.extend(passes(4));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(*s.built.borrow(), vec![("c0".to_string(), 83.0, false), ("c1".to_string(), 0.0, false)]);
            assert!(s.renewals.borrow().is_empty());
        })));
        script.push(Step::Wait(ms(450)));
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(s.renewals_of("c0"), 1, "the held song, renewed");
            assert_eq!(s.renewals_of("c1"), 1, "the second song of the set, renewed");
        })));
        script.push(Step::Wait(ms(450)));
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(s.renewals_of("c0"), 2, "again for its new licence");
            assert_eq!(s.renewals_of("c1"), 2, "again for its new licence");
        })));
        script.push(play_at("c0", Some(83.0)));
        script.push(prefetch(&["c1"]));
        script.extend(passes(2));
        script.push(play_at("c1", None));
        script.extend(passes(2));
        let (heard, _) = drive_from(&stand, renewing(&stand, ms(300)), script);
        assert_eq!(*stand.built.borrow(), vec![("c0".to_string(), 83.0, false), ("c1".to_string(), 0.0, false)], "nothing built again");
        assert_eq!(stand.prepared.borrow().len(), 2, "nothing prepared again");
        assert_eq!(played(&heard, "c0"), 1);
        assert_eq!(played(&heard, "c1"), 1);
        assert_eq!(heard.count(|e| matches!(e, Event::Error { .. })), 0);
        let serials = |id: &str| stand.renewals.borrow().iter().filter(|(r, _)| r == id).map(|(_, s)| *s).collect::<HashSet<_>>().len();
        assert_eq!((serials("c0"), serials("c1")), (1, 1), "each song's renewals were for its one pipeline");
    }

    /// A prepared song that is not built holds a licence nobody renews (it is dropped after its time
    /// instead), so with nothing built the loop has no licence timer. Nor once the song that played
    /// is stopped. A renewal that answers after its pipeline went is handed to the [`Media`] to let go
    /// of off the loop's thread, and nothing is asked again.
    #[test]
    fn nothing_is_renewed_while_no_pipeline_holds_a_licence_nor_after_it_goes() {
        // Prepared, never built (no output).
        let stand = Stand::new(true);
        stand.lifetime.set(ms(600));
        let mut script = vec![prefetch(&["a"]), Step::Act(Box::new(|s| s.output.set(false))), dwell()];
        script.extend(passes(3));
        script.push(Step::Wait(ms(400)));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(s.preparations_of("a"), 1);
            assert!(s.built.borrow().is_empty());
            assert!(last_due(s).is_none_or(|d| d > Instant::now() + secs(60)), "no timer but the idle exit");
        })));
        drive_from(&stand, renewing(&stand, ms(300)), script);
        assert_eq!(stand.renewals.borrow().len(), 0);
        assert_eq!(stand.preparations_of("a"), 1);

        // Played, then stopped.
        let stand = Stand::new(true);
        stand.lifetime.set(ms(600));
        let mut script = vec![play_at("a", None)];
        script.extend(passes(2));
        script.push(cmd(Command::Stop));
        script.push(Step::Check(Box::new(|s, _| {
            assert!(last_due(s).is_none_or(|d| d > Instant::now() + secs(60)), "no timer but the idle exit");
        })));
        script.push(Step::Wait(ms(400)));
        script.extend(passes(3));
        drive_from(&stand, renewing(&stand, ms(300)), script);
        assert_eq!(stand.renewals.borrow().len(), 0, "nothing renewed after the track went");

        // A renewal under way as the track goes: its licence is handed to the Media to let go of
        // when it comes, not dropped by the loop.
        let stand = Stand::new(true);
        stand.lifetime.set(ms(600));
        stand.renew_delivers.set(false);
        let mut script = vec![play_at("a", None)];
        script.extend(passes(2));
        script.push(Step::Wait(ms(350)));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(s.renewals_of("a"), 1))));
        script.push(cmd(Command::Stop));
        script.push(Step::Act(Box::new(|s| {
            let serial = s.renewals.borrow()[0].1;
            s.answer(serial, None);
        })));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(s.let_gone.borrow().len(), 1, "handed to Media::let_go as it came");
            assert_eq!(s.released.get(), 0, "and not dropped on the loop's thread");
        })));
        script.push(Step::Wait(ms(400)));
        let (heard, exit) = drive_from(&stand, renewing(&stand, ms(300)), script);
        assert_eq!(stand.renewals_of("a"), 1, "and never asked again");
        assert_eq!(heard.count(|e| matches!(e, Event::Error { .. })), 0);
        assert!(matches!(exit, Exit::Leave(tracks) if tracks.is_empty()));
    }

    /// While nothing keeps the engine busy, nothing is renewed for after its idle exit: neither a
    /// paused song's licence nor a song built ahead's, which last past the exit.
    #[test]
    fn an_idle_engine_renews_nothing_for_after_its_idle_exit() {
        // A paused song, due for renewal 1.2 s in, and an engine that idles out 0.7 s after the Pause.
        let stand = Stand::new(true);
        stand.lifetime.set(ms(1_500));
        let mut script = vec![play_at("a", None)];
        script.extend(passes(2));
        script.push(cmd(Command::Pause));
        script.push(Step::Check(Box::new(|s, _| {
            let due = last_due(s).expect("the idle exit");
            assert!(due <= Instant::now() + ms(700), "asleep until the idle exit, not the renewal after it");
        })));
        script.push(Step::Wait(ms(800)));
        script.extend(passes(2));
        let (heard, exit) = drive_from(&stand, Start { idle_limit: Some(ms(700)), ..renewing(&stand, ms(300)) }, script);
        assert_eq!(stand.renewals.borrow().len(), 0);
        assert_eq!(heard.count(|e| matches!(e, Event::Exiting { reason } if reason.starts_with("idle"))), 1);
        assert!(matches!(exit, Exit::Leave(_)));

        // A song built ahead with nothing playing, due for renewal 1.2 s after it was prepared, and an
        // engine that idles out 0.7 s after the Prefetch.
        let stand = Stand::new(true);
        stand.lifetime.set(ms(1_500));
        let mut script = vec![prefetch(&["b"]), dwell()];
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(s.builds_of("b"), 1);
            let due = last_due(s).expect("the idle exit");
            assert!(due <= Instant::now() + ms(300), "asleep until the idle exit, not the renewal after it");
        })));
        script.push(Step::Wait(ms(400)));
        script.extend(passes(2));
        let (heard, _) = drive_from(&stand, Start { idle_limit: Some(ms(700)), ..renewing(&stand, ms(300)) }, script);
        assert_eq!(stand.renewals.borrow().len(), 0, "not renewed for after the exit");
        assert_eq!(heard.count(|e| matches!(e, Event::Exiting { reason } if reason.starts_with("idle"))), 1);
    }

    /// With no idle limit (Settings' warm-up on, issue #116) the paused song and the song built ahead
    /// of the cases above have their licences renewed in place where an engine with a limit idles out
    /// first: nothing ends the engine, and the loop sleeps until each renewal.
    #[test]
    fn with_no_idle_limit_a_paused_song_and_a_song_built_ahead_are_renewed_in_place() {
        // The paused song, due for renewal 1.2 s in.
        let stand = Stand::new(true);
        stand.lifetime.set(ms(1_500));
        let mut script = vec![play_at("a", None)];
        script.extend(passes(2));
        script.push(cmd(Command::Pause));
        script.push(Step::Check(Box::new(|s, _| {
            let due = last_due(s).expect("the renewal's timer");
            assert!(due > Instant::now() + ms(700), "asleep until the renewal, with no idle exit before it");
        })));
        script.push(Step::Wait(ms(800)));
        script.extend(passes(2));
        script.push(Step::Wait(ms(500)));
        script.extend(passes(2));
        let (heard, exit) = drive_from(&stand, Start { idle_limit: None, ..renewing(&stand, ms(300)) }, script);
        assert_eq!(stand.renewals_of("a"), 1, "renewed where an engine with a limit idled out");
        assert_eq!(heard.count(|e| matches!(e, Event::Exiting { reason } if reason.starts_with("idle"))), 0);
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.playing, t.licences.len())).collect::<Vec<_>>(), [("a", false, 1)], "still paused, with the fresh licence");

        // The song built ahead with nothing playing, due for renewal 1.2 s after it was prepared.
        let stand = Stand::new(true);
        stand.lifetime.set(ms(1_500));
        let mut script = vec![prefetch(&["b"]), dwell()];
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(s.builds_of("b"), 1))));
        script.push(Step::Wait(ms(400)));
        script.extend(passes(2));
        script.push(Step::Wait(ms(900)));
        script.extend(passes(2));
        let (heard, _) = drive_from(&stand, Start { idle_limit: None, ..renewing(&stand, ms(300)) }, script);
        assert_eq!(stand.renewals_of("b"), 1, "renewed where an engine with a limit idled out");
        assert_eq!(heard.count(|e| matches!(e, Event::Exiting { reason } if reason.starts_with("idle"))), 0);
    }

    /// A renewal that fails (the network, say) is tried again shortly, and the song plays on
    /// meanwhile: nothing is said to the app, nothing is stopped or prepared again.
    #[test]
    fn a_renewal_that_fails_is_tried_again_and_the_song_plays_on() {
        let stand = Stand::new(true);
        stand.lifetime.set(secs(2));
        stand.renew_failing.borrow_mut().push_back("no route to host".into());
        let mut script = vec![play_at("a", None)];
        script.extend(passes(2));
        script.push(Step::Wait(ms(850)));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(s.renewals_of("a"), 1);
            assert_eq!(heard.count(|e| matches!(e, Event::Error { .. })), 0, "the song plays on");
            let due = last_due(s).expect("a timer for the next try");
            assert!(due <= Instant::now() + ms(500), "tried again within half a second");
        })));
        script.push(Step::Wait(ms(550)));
        script.extend(passes(2));
        let (heard, exit) = drive_from(&stand, renewing(&stand, ms(1_200)), script);
        assert_eq!(stand.renewals_of("a"), 2, "the second try brought a licence");
        assert_eq!(played(&heard, "a"), 1);
        assert_eq!(heard.count(|e| matches!(e, Event::Error { .. } | Event::Ended { .. })), 0);
        assert_eq!(stand.preparations_of("a"), 1);
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.licences.len(), t.playing)).collect::<Vec<_>>(), [("a", 1, true)]);
    }

    /// The song playing has renewals that keep failing tried until its licence runs out and then no
    /// more: the loop sets no renewal timer from then on, however many passes run. The pipeline then
    /// fails as it decrypts on, as before (the stand-in's does not).
    #[test]
    fn renewals_that_keep_failing_stop_when_the_licence_runs_out_and_never_spin() {
        let stand = Stand::new(true);
        stand.lifetime.set(ms(1_600));
        stand.renew_failing.borrow_mut().extend((0..20).map(|_| "no route to host".to_string()));
        let mut script = vec![play_at("a", None)];
        script.extend(passes(2));
        // Due 0.4 s in, then 0.5 s after it fails; the try after that (1 s on) would come after the end.
        script.push(Step::Wait(ms(450)));
        script.extend(passes(2));
        script.push(Step::Wait(ms(650)));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(s.renewals_of("a"), 2);
            assert!(last_due(s).is_some_and(|d| d > Instant::now() + secs(30)), "no renewal timer");
        })));
        script.extend(passes(30));
        script.push(Step::Wait(ms(800)));
        script.extend(passes(30));
        let (heard, _) = drive_from(&stand, renewing(&stand, ms(1_200)), script);
        assert_eq!(stand.renewals_of("a"), 2, "no tries once it would run out first");
        assert_eq!(heard.count(|e| matches!(e, Event::Error { .. })), 0);
    }

    /// The song built ahead, paused, decrypts nothing until it starts, so renewals of its licence that
    /// keep failing (the network gone as it came within the margin of its end) are tried on past its
    /// end, a timer set for each, and the first that works serves it. Its Play then starts that very
    /// pipeline with the fresh licence, with nothing prepared or built again and no error.
    #[test]
    fn a_song_built_ahead_has_its_licence_renewed_past_its_end_and_its_play_starts_it() {
        let stand = Stand::new(true);
        stand.lifetime.set(ms(1_600));
        stand.renew_failing.borrow_mut().extend(["no route to host".to_string(), "no route to host".to_string()]);
        // By when it was built: its licence runs out no later than its lifetime after that.
        let built = Rc::new(Cell::new(Instant::now()));
        let mut script = vec![prefetch(&["b"]), dwell()];
        script.extend(passes(3));
        let at = built.clone();
        script.push(Step::Check(Box::new(move |s, _| {
            assert_eq!(*s.built.borrow(), vec![("b".to_string(), 0.0, false)], "built ahead, paused");
            assert_eq!(s.renewals_of("b"), 0);
            at.set(Instant::now());
        })));
        // Due 0.4 s in, then 0.5 s after it fails, within its licence; the try after that (1 s on)
        // comes after the end.
        script.push(Step::Wait(ms(450)));
        script.extend(passes(2));
        script.push(Step::Wait(ms(650)));
        script.extend(passes(2));
        let at = built.clone();
        script.push(Step::Check(Box::new(move |s, heard| {
            assert_eq!(s.renewals_of("b"), 2, "both failed");
            let due = last_due(s).expect("a timer for the next try");
            assert!(due > at.get() + ms(1_600), "the next try comes after its licence ran out");
            assert!(due <= Instant::now() + secs(1), "and is the loop's timer");
            assert_eq!(heard.count(|e| matches!(e, Event::Error { .. })), 0);
        })));
        script.push(Step::Wait(ms(1_100)));
        script.extend(passes(2));
        let at = built.clone();
        script.push(Step::Check(Box::new(move |s, _| {
            assert!(Instant::now() > at.get() + ms(1_600), "past its first licence's end");
            assert_eq!(s.renewals_of("b"), 3, "tried again past the end, and that one worked");
        })));
        script.push(play_at("b", None));
        script.extend(passes(2));
        let (heard, exit) = drive_from(&stand, renewing(&stand, ms(1_200)), script);
        assert_eq!(played(&heard, "b"), 1);
        assert_eq!(heard.count(|e| matches!(e, Event::Error { .. })), 0);
        assert_eq!(stand.preparations_of("b"), 1, "never prepared again");
        assert_eq!(stand.builds_of("b"), 1, "never built again");
        assert_eq!(*stand.renewals.borrow(), vec![("b".to_string(), 1); 3], "each time for the pipeline built ahead");
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.serial, t.playing, t.licences.len())).collect::<Vec<_>>(), [("b", 1, true, 1)], "that pipeline plays, with the fresh licence");
        assert!(tracks[0].expires.is_some_and(|e| e > built.get() + ms(2_000)), "which runs out well after the first");
    }

    /// A sign-in Apple refuses as a licence is renewed ends the engine at once with that cause, as it
    /// does from a preparation, so the app asks the person to sign in again rather than hearing of a
    /// decrypt error once the licence runs out.
    #[test]
    fn a_sign_in_apple_refuses_as_a_licence_is_renewed_ends_the_engine_as_from_a_preparation() {
        let stand = Stand::new(true);
        stand.lifetime.set(ms(700));
        stand.renew_delivers.set(false);
        let mut script = vec![play_at("a", None)];
        script.extend(passes(2));
        script.push(Step::Wait(ms(450)));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(s.renewals_of("a"), 1))));
        script.push(Step::Act(Box::new(|s| {
            let serial = s.renewals.borrow()[0].1;
            let refused = anyhow::anyhow!("license: HTTP 403").context(Fatal::TokenRefused { status: 403 });
            s.finished.borrow_mut().push_back(Msg::Renewed(serial, Err(refused)));
        })));
        script.extend(passes(2));
        let (heard, exit) = drive_from(&stand, renewing(&stand, ms(300)), script);
        let Exit::Fatal { fatal, tracks, .. } = exit else { panic!("the engine ends with the cause") };
        assert_eq!(fatal, Fatal::TokenRefused { status: 403 });
        assert_eq!(tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["a"], "the song's pipeline goes with the engine");
        assert_eq!(heard.count(|e| matches!(e, Event::Error { .. } | Event::Exiting { .. })), 0, "the caller tells the app (crate::serve::exit_fatal)");
    }

    /// A live station whose streamer met a sign-in Apple refused as it licensed a key (crate::player)
    /// ends the engine with that cause as soon as it wakes the loop, as a song's renewal does; the
    /// song built ahead goes with it.
    #[test]
    fn a_sign_in_apple_refuses_as_a_live_station_licenses_a_key_ends_the_engine_too() {
        let stand = Stand::new(true);
        let mut script = vec![play_at("ra.s", None), prefetch(&["b"]), dwell()];
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(played(heard, "ra.s"), 1);
            assert_eq!(s.builds_of("b"), 1, "the next song is built ahead");
        })));
        script.push(Step::Act(Box::new(|s| {
            s.refused.borrow_mut().insert("ra.s".into());
        })));
        script.extend(passes(1));
        let (heard, exit) = drive(&stand, script);
        let Exit::Fatal { fatal, cause, tracks } = exit else { panic!("the engine ends with the cause") };
        assert_eq!(fatal, Fatal::TokenRefused { status: 403 });
        assert_eq!(fatal_of(&cause), Some(&Fatal::TokenRefused { status: 403 }));
        assert_eq!(tracks.iter().map(|t| t.id.as_str()).collect::<HashSet<_>>(), HashSet::from(["ra.s", "b"]), "every pipeline goes with the engine");
        assert_eq!(heard.count(|e| matches!(e, Event::Error { .. } | Event::Exiting { .. })), 0, "the caller tells the app (crate::serve::exit_fatal)");
    }

    // ---- an engine that stays up for days (issue #116) ----

    /// What a pipeline whose licence ran out fails with as it decrypts on, as the engine logs it.
    const LICENCE_RAN_OUT: &str = r#"media engine error code 6 (Err(Error { code: HRESULT(0x8004C009), message: "" }))"#;

    /// Answers the first renewal asked for `id` now, with a fresh licence.
    fn answer_renewal(id: &'static str) -> Step {
        Step::Act(Box::new(move |s| {
            let serial = s.renewals.borrow().iter().find(|(r, _)| r == id).expect("a renewal was asked").1;
            s.answer(serial, None);
        }))
    }

    fn loadings(heard: &Heard, id: &str) -> usize {
        heard.count(|e| matches!(e, Event::Loading { catalog_id } if catalog_id == id))
    }

    /// A song paused while the PC slept past its licence's end (its renewal went out and never came
    /// back): its Resume does not start a pipeline whose licence ran out. The app hears it load, and
    /// it plays as the renewal brings a fresh licence, with nothing prepared or built again and no
    /// error.
    #[test]
    fn a_resume_of_a_song_whose_licence_ran_out_waits_for_its_renewal_and_plays_with_it() {
        let stand = Stand::new(true);
        stand.lifetime.set(ms(500));
        stand.renew_delivers.set(false);
        let mut script = vec![play_at("c0", None)];
        script.extend(passes(2));
        script.push(at_place("c0", 42.0));
        script.push(cmd(Command::Pause));
        script.extend(passes(1));
        script.push(Step::Wait(ms(600)));
        script.extend(passes(1));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(s.renewals_of("c0"), 1, "its renewal went out, and no answer came"))));
        script.push(cmd(Command::Resume));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(played(heard, "c0"), 1, "not started with a licence that ran out");
            assert_eq!(loadings(heard, "c0"), 2, "the app hears it load");
            assert_eq!(s.renewals_of("c0"), 1, "the renewal under way is waited for");
            assert!(last_due(s).is_some_and(|d| d <= Instant::now() + LAPSED_WAIT), "the wait has a limit");
        })));
        script.push(answer_renewal("c0"));
        script.extend(passes(2));
        let (heard, exit) = drive_from(&stand, renewing(&stand, ms(100)), script);
        assert_eq!(played(&heard, "c0"), 2, "it plays with the fresh licence");
        assert_eq!(errors(&heard), 0);
        assert_eq!((stand.preparations_of("c0"), stand.builds_of("c0")), (1, 1), "nothing prepared or built again");
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.serial, t.playing)).collect::<Vec<_>>(), [("c0", 1, true)]);
    }

    /// The network is not back yet as the person resumes after a wake: the renewal the Resume asks
    /// for at once fails, and is tried again shortly, and the song plays as one works. The pauses
    /// of the renewals that failed before it start again from the shortest.
    #[test]
    fn a_resume_after_a_wake_rides_out_a_renewal_that_fails_at_first() {
        let stand = Stand::new(true);
        stand.lifetime.set(ms(500));
        stand.renew_failing.borrow_mut().extend(["no route to host".to_string(), "no route to host".to_string()]);
        let mut script = vec![play_at("c0", None)];
        script.extend(passes(2));
        script.push(cmd(Command::Pause));
        script.extend(passes(1));
        script.push(Step::Wait(ms(1_000)));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(s.renewals_of("c0"), 1, "one failed");
            assert_eq!(played(heard, "c0"), 1);
        })));
        script.push(cmd(Command::Resume));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(s.renewals_of("c0"), 2, "asked again at once, and failed again");
            assert_eq!(played(heard, "c0"), 1, "not started meanwhile");
        })));
        script.push(Step::Wait(ms(600)));
        script.extend(passes(3));
        let (heard, _) = drive_from(&stand, renewing(&stand, ms(100)), script);
        assert_eq!(stand.renewals_of("c0"), 3, "the third worked");
        assert_eq!(played(&heard, "c0"), 2);
        assert_eq!(errors(&heard), 0);
        assert_eq!(stand.preparations_of("c0"), 1);
    }

    /// No fresh licence comes within the wait: the pipeline is let go and the song prepared again
    /// at its place, as a Play there is, and it plays from there; the app hears no error.
    #[test]
    fn a_resume_whose_renewal_does_not_come_prepares_the_song_again_at_its_place() {
        let stand = Stand::new(true);
        stand.lifetime.set(ms(500));
        stand.renew_delivers.set(false);
        let mut script = vec![play_at("c0", None)];
        script.extend(passes(2));
        script.push(at_place("c0", 42.0));
        script.push(cmd(Command::Pause));
        script.extend(passes(1));
        script.push(Step::Wait(ms(600)));
        script.extend(passes(1));
        script.push(cmd(Command::Resume));
        script.extend(passes(1));
        script.push(Step::Wait(ms(350)));
        script.extend(passes(3));
        let (heard, _) = drive_from(&stand, Start { lapsed_wait: ms(300), ..renewing(&stand, ms(100)) }, script);
        assert_eq!(*stand.prepared.borrow(), [("c0".to_string(), 0.0), ("c0".to_string(), 42.0)], "prepared again at its place");
        assert_eq!(stand.built.borrow().last(), Some(&("c0".to_string(), 42.0, true)), "and it plays from there");
        assert_eq!(played(&heard, "c0"), 2);
        assert_eq!(loadings(&heard, "c0"), 2, "the Resume's Loading is the one the app hears");
        assert_eq!(errors(&heard), 0);
    }

    /// The held song's Play (Space on a song the app holds paused with no track) does not start the
    /// pipeline built for it when its licence ran out: it plays as the renewal brings a fresh one.
    #[test]
    fn the_held_songs_play_waits_for_its_renewal_when_its_licence_ran_out() {
        let stand = Stand::new(true);
        stand.lifetime.set(ms(700));
        stand.renew_delivers.set(false);
        let mut script = vec![held_prefetch(&["c0", "c1"], 83.0), dwell()];
        script.extend(passes(4));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(s.builds_of("c0"), 1))));
        script.push(Step::Wait(ms(800)));
        script.extend(passes(1));
        script.push(play_at("c0", Some(83.0)));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|_, heard| {
            assert_eq!(played(heard, "c0"), 0, "not started with a licence that ran out");
            assert_eq!(loadings(heard, "c0"), 1);
        })));
        script.push(answer_renewal("c0"));
        script.extend(passes(2));
        let (heard, _) = drive_from(&stand, renewing(&stand, ms(100)), script);
        assert_eq!(played(&heard, "c0"), 1);
        assert_eq!(errors(&heard), 0);
        assert_eq!((stand.preparations_of("c0"), stand.builds_of("c0")), (1, 1));
    }

    /// A song that fails as it plays on for a licence that ran out (the engine could not know: the
    /// clock it slept on did not count the PC's sleep) is joined again at its place, once per ask
    /// of the app's (a Play, a Resume, or the person coming back), and the app hears no error. A
    /// failure with no ask since goes to the app, so a licence that runs out at once cannot loop.
    #[test]
    fn a_song_whose_licence_ran_out_as_it_played_is_joined_again_once_per_ask() {
        let stand = Stand::new(true);
        let mut script = vec![play_at("c0", None)];
        script.extend(passes(2));
        script.push(at_place("c0", 42.0));
        script.push(cmd(Command::Pause));
        script.extend(passes(1));
        script.push(cmd(Command::Resume));
        script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error(LICENCE_RAN_OUT.into())))));
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(*s.prepared.borrow(), [("c0".to_string(), 0.0), ("c0".to_string(), 42.0)], "joined again at its place");
            assert_eq!(s.built.borrow().last(), Some(&("c0".to_string(), 42.0, true)));
            assert_eq!(errors(heard), 0);
        })));
        // The person comes back: one more.
        script.push(cmd(Command::PersonBack));
        script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error(LICENCE_RAN_OUT.into())))));
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, heard| {
            assert_eq!(s.preparations_of("c0"), 3, "joined again once more");
            assert_eq!(errors(heard), 0);
        })));
        // No ask since: the app's.
        script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error(LICENCE_RAN_OUT.into())))));
        script.extend(passes(3));
        let (heard, _) = drive(&stand, script);
        assert_eq!(stand.preparations_of("c0"), 3, "not joined again with no ask");
        assert_eq!(errors(&heard), 1);
    }

    /// The person coming back to the PC has a renewal that failed tried again at once (the network
    /// may be back), not after the pause its failure set.
    #[test]
    fn the_person_coming_back_tries_a_failed_renewal_again_at_once() {
        let stand = Stand::new(true);
        stand.lifetime.set(secs(3));
        stand.renew_failing.borrow_mut().extend((0..4).map(|_| "no route to host".to_string()));
        let mut script = vec![play_at("a", None)];
        script.extend(passes(2));
        script.push(cmd(Command::Pause));
        script.push(Step::Wait(ms(900)));
        script.extend(passes(2));
        script.push(Step::Wait(ms(600)));
        script.extend(passes(2));
        script.push(Step::Wait(ms(1_100)));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(s.renewals_of("a"), 3, "three failed");
            assert!(last_due(s).is_some_and(|d| d > Instant::now() + ms(1_500)), "the next try is 2 s off");
        })));
        script.push(cmd(Command::PersonBack));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(s.renewals_of("a"), 4, "tried again at once"))));
        let (heard, _) = drive_from(&stand, renewing(&stand, ms(2_200)), script);
        assert_eq!(errors(&heard), 0);
    }

    /// While nothing plays or waits (a song paused, held for hours with Settings' warm-up on), a
    /// wanted song that is only prepared, not built (the queue's second next song, the song under
    /// the cursor), is not prepared again as its preparation goes stale: the next Prefetch, Play or
    /// Resume prepares it again. While a song plays it is prepared again at once, as before.
    #[test]
    fn a_wanted_song_gone_stale_while_nothing_plays_is_prepared_again_only_when_asked() {
        /// A preparation of `id` from its start, done `ago`.
        fn prepared_ago(id: &'static str, ago: Duration) -> Step {
            Step::Act(Box::new(move |s| {
                let at = Instant::now().checked_sub(ago).expect("the clock goes back that far");
                s.finished.borrow_mut().push_back(Msg::Prepared(id.to_string(), Ok(Prep { id: id.to_string(), begins_at: 0.0, at, expires: Some(at + LICENCE_LIFETIME) })));
            }))
        }
        for paused in [true, false] {
            let stand = Stand::new(true);
            stand.delivers.set(false);
            let mut script = vec![play_at("c0", None), finish("c0", 0.0)];
            script.extend(passes(2));
            if paused {
                script.push(cmd(Command::Pause));
                script.extend(passes(1));
            }
            script.push(prefetch(&["c1", "c2"]));
            script.push(dwell());
            script.extend(passes(1));
            script.push(finish("c1", 0.0));
            script.push(prepared_ago("c2", PREPARED_TTL - ms(300)));
            script.extend(passes(2));
            script.push(Step::Check(Box::new(move |s, _| {
                assert_eq!(s.builds_of("c1"), 1, "the next song is built ahead: paused {paused}");
                assert_eq!(s.preparations_of("c2"), 1, "paused {paused}");
            })));
            script.push(Step::Wait(ms(400)));
            script.extend(passes(3));
            script.push(Step::Wait(ms(100)));
            script.extend(passes(3));
            script.push(Step::Check(Box::new(move |s, _| {
                let want = if paused { 1 } else { 2 };
                assert_eq!(s.preparations_of("c2"), want, "stale: prepared again only while a song plays: paused {paused}");
            })));
            if paused {
                script.push(cmd(Command::Resume));
                script.extend(passes(2));
            }
            let (_, _) = drive(&stand, script);
            assert_eq!(stand.preparations_of("c2"), 2, "the Resume prepares it again: paused {paused}");
            assert_eq!(stand.preparations_of("c1"), 1, "the song built ahead is renewed in place, never prepared again");
        }
    }

    /// A song whose build ahead failed is not tried again until [`UNBUILDABLE_FOR`] has passed (or an
    /// output arrives), then it may be.
    #[test]
    fn a_failed_build_ahead_is_tried_again_after_a_while() {
        let mut outputs = Outputs::default();
        let now = Instant::now();
        let long_ago = now.checked_sub(UNBUILDABLE_FOR + secs(1)).expect("the clock goes back that far");
        outputs.unbuildable.insert("old".into(), long_ago);
        outputs.unbuildable.insert("new".into(), now.checked_sub(secs(5)).unwrap());
        outputs.rebuilt.insert("old".into());
        assert_eq!(outputs.forget_failures(now, UNBUILDABLE_FOR), ["old"]);
        assert!(!outputs.cannot_build("old") && outputs.cannot_build("new"));
        assert!(outputs.rebuilt.is_empty(), "built once more on another output, once more from now");
        assert!(outputs.forget_failures(now, UNBUILDABLE_FOR).is_empty());
        assert_eq!(outputs.forget_failures(now + UNBUILDABLE_FOR, UNBUILDABLE_FOR), ["new"]);
    }


    /// An engine with no idle limit (Settings' warm-up on) under a paused song whose renewals keep
    /// failing (the PC went offline, or Apple no longer serves the song): they go on past the
    /// licence's end for [`RENEW_PAST_END`] at most (1 s here), then stop, and the loop sets no timer
    /// for them however long it waits. The person coming back tries again at once, and for that long
    /// again, and no more. Nothing is said to the app, and the song stays built at its place.
    #[test]
    fn renewals_that_keep_failing_past_the_end_stop_after_a_while_with_no_idle_limit() {
        let stand = Stand::new(true);
        stand.lifetime.set(ms(500));
        stand.renew_failing.borrow_mut().extend((0..50).map(|_| "no route to host".to_string()));
        let mut script = vec![play_at("a", None)];
        script.extend(passes(2));
        script.push(cmd(Command::Pause));
        script.extend(passes(1));
        // Due 0.4 s in (the margin is 0.1 s), then 0.5 s after it fails: 0.4 s past the end. The try
        // after that, 1 s on, would be more than 1 s past it.
        script.push(Step::Wait(ms(450)));
        script.extend(passes(2));
        script.push(Step::Wait(ms(550)));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(s.renewals_of("a"), 2);
            assert_eq!(last_due(s), None, "no timer at all: no idle exit, and no more renewals");
        })));
        script.push(Step::Wait(ms(1_500)));
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(s.renewals_of("a"), 2, "none while nobody asks"))));
        // The person comes back: at once, then 0.5 s after it fails; the try 1 s after that would
        // be more than 1 s after they came back.
        script.push(cmd(Command::PersonBack));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(s.renewals_of("a"), 3, "tried again at once"))));
        script.push(Step::Wait(ms(600)));
        script.extend(passes(2));
        script.push(Step::Wait(ms(1_200)));
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| {
            assert_eq!(s.renewals_of("a"), 4);
            assert_eq!(last_due(s), None);
        })));
        let (heard, exit) = drive_from(&stand, Start { idle_limit: None, renew_past_end: secs(1), ..renewing(&stand, ms(100)) }, script);
        assert_eq!(stand.renewals_of("a"), 4, "bounded");
        assert_eq!(errors(&heard), 0);
        assert_eq!(heard.count(|e| matches!(e, Event::Exiting { reason } if reason.starts_with("idle"))), 0);
        let Exit::Leave(tracks) = exit else { panic!("no fatal error") };
        assert_eq!(tracks.iter().map(|t| (t.id.as_str(), t.playing)).collect::<Vec<_>>(), [("a", false)], "still built, paused");
    }

    /// What a pipeline fails with for a cause the loop has no rescue of its own for, as sleep or
    /// hibernation may cause by taking the protected media path it was built on.
    const MEDIA_FAILED: &str = r#"media engine error code 1 (Err(Error { code: HRESULT(0x80004005), message: "Unspecified error" }))"#;

    /// A paused song the engine held as the person came back that fails as it is resumed, as it
    /// starts or once started, for any cause, is joined again at its place, playing, with no error:
    /// once, so a second failure is the app's. With no return of the person since, a failure is the
    /// app's at once, as before.
    #[test]
    fn a_song_held_as_the_person_came_back_that_fails_as_it_resumes_is_joined_again_at_its_place() {
        for (back, at_start) in [(true, false), (true, true), (false, false), (false, true)] {
            let case = format!("back {back}, failing at its start {at_start}");
            let stand = Stand::new(true);
            let mut script = vec![play_at("c0", None)];
            script.extend(passes(2));
            script.push(at_place("c0", 42.0));
            script.push(cmd(Command::Pause));
            script.extend(passes(1));
            if back {
                script.push(cmd(Command::PersonBack));
            }
            if at_start {
                script.push(Step::Act(Box::new(|s| {
                    s.stuck.borrow_mut().insert("c0".to_string());
                })));
                script.push(cmd(Command::Resume));
            } else {
                script.push(cmd(Command::Resume));
                script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error(MEDIA_FAILED.into())))));
            }
            script.extend(passes(3));
            let c = case.clone();
            script.push(Step::Check(Box::new(move |s, heard| {
                if back {
                    assert_eq!(*s.prepared.borrow(), [("c0".to_string(), 0.0), ("c0".to_string(), 42.0)], "joined again at its place: {c}");
                    assert_eq!(s.built.borrow().last(), Some(&("c0".to_string(), 42.0, true)), "playing: {c}");
                    assert_eq!(errors(heard), 0, "{c}");
                } else {
                    assert_eq!(s.preparations_of("c0"), 1, "{c}");
                    assert_eq!(errors(heard), 1, "the app's: {c}");
                }
            })));
            // The pipeline joined again fails too: the app's.
            if back {
                script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error(MEDIA_FAILED.into())))));
                script.extend(passes(2));
            }
            let (heard, _) = drive(&stand, script);
            assert_eq!(stand.preparations_of("c0"), if back { 2 } else { 1 }, "once: {case}");
            assert_eq!(errors(&heard), 1, "{case}");
        }
    }

    /// The held song, built ahead at its place, that fails after the person came back (sleep took
    /// what it was built on) is prepared and built again there at once, once, so Space is still a
    /// warm start. With no return of the person it is held back for a while, as any build ahead
    /// that fails. Neither is the app's.
    #[test]
    fn a_held_song_built_ahead_that_fails_after_the_person_came_back_is_built_again_at_once() {
        for back in [true, false] {
            let stand = Stand::new(true);
            let mut script = vec![held_prefetch(&["c0", "c1"], 83.0), dwell()];
            script.extend(passes(4));
            script.push(Step::Check(Box::new(|s, _| assert_eq!((s.builds_of("c0"), s.builds_of("c1")), (1, 1), "both built ahead"))));
            if back {
                script.push(cmd(Command::PersonBack));
            }
            script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error(MEDIA_FAILED.into())))));
            script.extend(passes(4));
            // A second failure is held back for a while.
            script.push(Step::Act(Box::new(|s| s.track_says("c0", TrackEvent::Error(MEDIA_FAILED.into())))));
            script.extend(passes(4));
            let (heard, _) = drive(&stand, script);
            assert_eq!(errors(&heard), 0, "back {back}");
            let c0: Vec<(String, f64, bool)> = stand.built.borrow().iter().filter(|(id, _, _)| id == "c0").cloned().collect();
            if back {
                assert_eq!(stand.preparations_of("c0"), 2);
                assert_eq!(c0, [("c0".to_string(), 83.0, false), ("c0".to_string(), 83.0, false)], "built again at its place, paused, once");
            } else {
                assert_eq!((stand.preparations_of("c0"), c0.len()), (1, 1), "held back for a while");
            }
        }
    }

    /// At the end of a song the engine starts the song built ahead by itself, and one whose licence
    /// ran out waits for its renewal instead. The app's own Play of it, as it hears the song before
    /// end, does not start it meanwhile: it plays once the renewal brings a fresh licence.
    #[test]
    fn a_song_that_started_by_itself_onto_a_licence_that_ran_out_waits_for_it_through_the_apps_play() {
        let stand = Stand::new(true);
        stand.lifetime.set(ms(500));
        stand.renew_delivers.set(false);
        let mut script = vec![play_at("a", None)];
        script.extend(passes(2));
        script.push(prefetch(&["b"]));
        script.push(dwell());
        script.extend(passes(3));
        script.push(Step::Check(Box::new(|s, _| assert_eq!(s.builds_of("b"), 1, "built ahead"))));
        script.push(Step::Wait(ms(600)));
        script.extend(passes(1));
        script.push(Step::Act(Box::new(|s| s.track_says("a", TrackEvent::Ended))));
        script.extend(passes(1));
        script.push(Step::Check(Box::new(|_, heard| {
            assert_eq!(loadings(heard, "b"), 1, "it started by itself, for the app");
            assert_eq!(played(heard, "b"), 0, "and waits for its renewal");
        })));
        script.push(play_at("b", None));
        script.extend(passes(2));
        script.push(Step::Check(Box::new(|_, heard| assert_eq!(played(heard, "b"), 0, "not started on a licence that ran out"))));
        script.push(answer_renewal("b"));
        script.extend(passes(2));
        let (heard, _) = drive_from(&stand, renewing(&stand, ms(100)), script);
        assert_eq!(played(&heard, "b"), 1, "it plays with the fresh licence");
        assert_eq!(errors(&heard), 0);
        assert_eq!((stand.preparations_of("b"), stand.builds_of("b")), (1, 1), "nothing prepared or built again");
    }

    /// A song whose build ahead failed is built ahead again once [`UNBUILDABLE_FOR`] has passed (0.3 s
    /// here) while a song plays. While nothing plays (a song paused) it is held back until the app
    /// next asks for something, here the Resume.
    #[test]
    fn a_failed_build_ahead_is_built_again_after_a_while_while_a_song_plays_and_when_asked_while_quiet() {
        for paused in [false, true] {
            let stand = Stand::new(true);
            let mut script = vec![play_at("a", None)];
            script.extend(passes(2));
            if paused {
                script.push(cmd(Command::Pause));
                script.extend(passes(1));
            }
            script.push(Step::Act(Box::new(|s| s.failing.borrow_mut().push_back(MEDIA_FAILED.into()))));
            script.push(prefetch(&["b"]));
            script.push(dwell());
            script.extend(passes(3));
            script.push(Step::Check(Box::new(move |s, _| assert_eq!((s.preparations_of("b"), s.builds_of("b")), (1, 0), "its build ahead failed: paused {paused}"))));
            script.push(Step::Wait(ms(350)));
            script.extend(passes(3));
            script.push(Step::Check(Box::new(move |s, _| {
                let want = if paused { (1, 0) } else { (2, 1) };
                assert_eq!((s.preparations_of("b"), s.builds_of("b")), want, "paused {paused}");
            })));
            if paused {
                script.push(cmd(Command::Resume));
                script.extend(passes(3));
            }
            let (heard, _) = drive_from(&stand, Start { unbuildable_for: ms(300), ..start(&stand) }, script);
            assert_eq!((stand.preparations_of("b"), stand.builds_of("b")), (2, 1), "paused {paused}");
            assert_eq!(errors(&heard), 0);
        }
    }
}
