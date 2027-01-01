//! The engine protocol: the `prestissimo` TUI drives `prestissimo-engine serve` over its stdin/stdout, one JSON
//! object per line. Commands go in, events come out. stderr is free-form logging.
//!
//! The engine is a separate process because Windows' PlayReady stack starts a display-polling
//! watchdog thread that lives until its process exits. With Settings' warm-up on (the default) the
//! player's engine stays up while the player runs ([`Command::StayWarm`]); with it off the engine
//! exits after its idle limit with nothing playing.

use serde::{Deserialize, Serialize};

pub mod control;
/// The words for why Prestissimo could not start or stopped, written once for every part that
/// reports it.
pub mod failure;
/// Starting the player detached, and a window in a console of its own, with the process handle
/// from the spawn.
pub mod spawn;
pub mod window;

/// The fatal [`Event::Error`] message when Apple refuses the user's sign-in (expired, signed out).
/// The player answers it by opening Apple's sign-in window.
pub const SIGN_IN_REFUSED: &str = "Apple Music did not accept your sign-in";
/// The fatal [`Event::Error`] message when there is no sign-in at all yet.
pub const SIGN_IN_MISSING: &str = "You are not signed in to Apple Music";

/// Whether a fatal error message means "sign in" (as opposed to, say, PlayReady being unavailable).
pub fn needs_sign_in(message: &str) -> bool {
    message == SIGN_IN_REFUSED || message == SIGN_IN_MISSING
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    /// Play a catalogue song from `position` seconds (0 if absent), replacing what is playing.
    Play { catalog_id: String, position: Option<f64> },
    /// Answered by Paused. A song not built yet (its Play, or a Seek or Resume that prepares it again,
    /// is still under way) is built paused at its place, with no sound, and Resume plays it.
    Pause,
    /// Plays the paused song on. One not built yet (paused before it was built, or a paused song a
    /// Seek prepares again) is answered like a Play: Loading, then Playing once it is built (or
    /// NoOutputDevice while it waits for an output). One already built paused that way plays at once.
    Resume,
    /// Moves to `position` seconds in the song. A song built at a place (a take-over's, or a Play's at
    /// a place) has no audio before it, so a seek before that place prepares the song again there.
    /// For a playing song that is answered like a Play (Loading, then Playing); a paused one is built
    /// there paused with nothing said, and Resume plays it.
    Seek { position: f64 },
    /// 0.0..=1.0
    SetVolume { volume: f64 },
    /// Play on this audio endpoint (Windows' endpoint id) from the next song's start, or on the
    /// default output for None. It is kept for the engine's life, and a process that starts later
    /// is told it first. The player starts the song playing again on the new output, from its
    /// place, so a change is heard at once. An endpoint that cannot be opened plays on the default
    /// output instead. The output the engine plays on already changes nothing: the song it built
    /// ahead stays built.
    SetOutput { device: Option<String> },
    /// Stop playback; the engine stays up for its idle grace period.
    Stop,
    /// Warm these songs (stream lookup, license, first audio bytes) so playing them is instant.
    /// Replaces the previous prefetch set.
    ///
    /// `from` is the place in the first song, in seconds, to build it at (None, or under a second:
    /// from its start). A new player that takes over from one that plays a song sends it, so the
    /// engine has that song ready at that place, and the Play that follows only moves on a little.
    /// The app sends it too for a paused song the engine holds no track for (it exited under the
    /// song, say). Engines from before it ignore it and build the song from its start; lines from
    /// players that predate it read as None.
    ///
    /// `held` says the app holds the first song paused, with nothing playing: the engine then builds
    /// the second song too, paused from its start, so a Play of either one (Space, or Next) starts a
    /// built pipeline. A new player that takes over does not say it: its Play follows at once and
    /// must never wait behind a second pipeline being built, so the engine builds only the first
    /// song and prepares the second. An engine that still plays the first song (the app took it for
    /// lost, and the report that it plays is late) takes the set as the songs after it, and keeps
    /// the next song built for the first one's end. Lines from players that predate it read as false.
    Prefetch {
        catalog_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<f64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        held: bool,
    },
    /// Get ready without a sound: prepare this song and run its protected pipeline for a moment
    /// at volume 0, so Windows' one-time protected-path warm-up (seconds, once per engine
    /// process) is paid before the first real Play. A Play that arrives meanwhile takes over.
    Warm { catalog_id: String },
    /// The person came back to the PC: it woke from sleep, the session was unlocked or connected
    /// to, the display came on, or the window gained focus. An engine that lived through a sleep
    /// holds licences that ran out meanwhile, and the timers it slept on do not count the time the
    /// PC slept: it renews at once every licence it holds that ran out or is due, tries at once a
    /// renewal that failed, and a song whose licence ran out that fails as it plays on is joined
    /// again at its place, once, rather than told as an error. Nothing is answered. Engines from
    /// before it log the line as one they do not know and go on.
    PersonBack,
    /// Whether the engine stays up with nothing playing (Settings' warm-up, changed while the
    /// engine runs; an engine started later is told by its environment,
    /// `PRESTISSIMO_ENGINE_IDLE_SECS`). On: it never exits on idle. Off: it exits after its idle
    /// limit with nothing playing, counted from this command (the limit it was started with, or
    /// 600 s when it was started to stay warm). Nothing is answered. Engines from before it log the
    /// line as one they do not know and go on.
    StayWarm { on: bool },
    /// Exit now.
    Shutdown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// The engine is up; `startup_ms` covers client and PlayReady module start.
    Ready { startup_ms: u64 },
    /// A song is on its way to playing: the answer to a Play, and to a Seek or Resume that prepares
    /// the song again (see them). The engine also says it as it starts the next song by itself at the
    /// end of one.
    Loading { catalog_id: String },
    /// Playback started (or resumed). `first_audio_ms` is set on a fresh start: ms to the first audio
    /// from what started the pipeline, that is the Play, a Seek that prepared a playing song again,
    /// the Resume of a song built paused or not built yet, or the engine's own start of the next song.
    Playing { catalog_id: String, position: f64, duration: f64, first_audio_ms: Option<u64> },
    /// The answer to a Pause, at the place the song is paused at.
    Paused { catalog_id: String, position: f64 },
    /// Sent about four times a second while playing.
    Position { catalog_id: String, position: f64, duration: f64 },
    Ended { catalog_id: String },
    Prefetched { catalog_id: String },
    /// No speakers or headphones are active, and a Play waits for one: playback starts when one
    /// arrives, and its Playing ends the wait. Sent once for each Play that waits, and never while
    /// none does (a warm-up or a prefetch that finds no output only stops preparing ahead). A Seek or
    /// Resume answered like a Play (see them) waits as a Play does. The wait also ends when the Play
    /// fails (its Error), when the song is paused (its Paused), when the app sends Stop (the engine
    /// says nothing then) and when the engine exits, and the app takes its warning down for each.
    /// Another Play takes the place of the one that waits, and is told again if it waits too.
    NoOutputDevice,
    /// Something failed: about the song `catalog_id`, or the engine itself when None.
    Error {
        catalog_id: Option<String>,
        message: String,
        /// The engine cannot play any song until the user acts: Apple refused the sign-in token,
        /// none is set up, or Windows' PlayReady is not available. The engine exits right after
        /// (a later Play starts a fresh one), and the app sends nothing more by itself. Lines
        /// from engines that predate the field read as false: an error about one song.
        #[serde(default)]
        fatal: bool,
    },
    /// The engine is exiting (idle timeout, Shutdown, a fatal error, or a start-up that failed).
    /// Its process ends within seconds; the link kills one that does not.
    Exiting { reason: String },
    /// Warm-up done: the next Play needs no protected-path warm-up. `ms` since the Warm command.
    Warmed { catalog_id: String, ms: u64 },
}

/// One protocol line (no trailing newline).
pub fn encode<T: Serialize>(msg: &T) -> String {
    serde_json::to_string(msg).expect("protocol messages always serialize")
}

pub fn decode<'a, T: Deserialize<'a>>(line: &'a str) -> serde_json::Result<T> {
    serde_json::from_str(line.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_round_trip_and_are_tagged() {
        let c = Command::Play { catalog_id: "1097863108".into(), position: None };
        let line = encode(&c);
        assert_eq!(line, r#"{"cmd":"play","catalog_id":"1097863108","position":null}"#);
        assert_eq!(decode::<Command>(&line).unwrap(), c);
        let e = Event::Position { catalog_id: "1".into(), position: 1.5, duration: 200.0 };
        assert_eq!(decode::<Event>(&encode(&e)).unwrap(), e);
        assert!(decode::<Command>(r#"{"cmd":"explode"}"#).is_err());
        let w = Command::Warm { catalog_id: "7".into() };
        assert_eq!(encode(&w), r#"{"cmd":"warm","catalog_id":"7"}"#);
        let o = Command::SetOutput { device: Some("{0.0.0.00000000}.{abc}".into()) };
        assert_eq!(encode(&o), r#"{"cmd":"set_output","device":"{0.0.0.00000000}.{abc}"}"#);
        assert_eq!(decode::<Command>(&encode(&o)).unwrap(), o);
        let default = Command::SetOutput { device: None };
        assert_eq!(encode(&default), r#"{"cmd":"set_output","device":null}"#);
        assert_eq!(decode::<Command>(&encode(&default)).unwrap(), default);
        let d = Event::Warmed { catalog_id: "7".into(), ms: 3100 };
        assert_eq!(decode::<Event>(&encode(&d)).unwrap(), d);
    }

    #[test]
    fn the_person_coming_back_and_the_warm_up_switch_are_lines_of_their_own() {
        assert_eq!(encode(&Command::PersonBack), r#"{"cmd":"person_back"}"#);
        assert_eq!(decode::<Command>(r#"{"cmd":"person_back"}"#).unwrap(), Command::PersonBack);
        let on = Command::StayWarm { on: true };
        assert_eq!(encode(&on), r#"{"cmd":"stay_warm","on":true}"#);
        assert_eq!(decode::<Command>(&encode(&on)).unwrap(), on);
        assert_eq!(decode::<Command>(r#"{"cmd":"stay_warm","on":false}"#).unwrap(), Command::StayWarm { on: false });
        assert!(decode::<Command>(r#"{"cmd":"stay_warm"}"#).is_err(), "it says which way");
    }

    #[test]
    fn a_prefetch_line_says_the_place_of_its_first_song_only_when_it_has_one() {
        // An ordinary prefetch reads and writes as it always did.
        let plain = Command::Prefetch { catalog_ids: vec!["7".into(), "8".into()], from: None, held: false };
        assert_eq!(encode(&plain), r#"{"cmd":"prefetch","catalog_ids":["7","8"]}"#);
        assert_eq!(decode::<Command>(&encode(&plain)).unwrap(), plain);
        // A new player taking over from one that plays the song names the place, and holds nothing.
        let taking_over = Command::Prefetch { catalog_ids: vec!["7".into()], from: Some(42.5), held: false };
        assert_eq!(encode(&taking_over), r#"{"cmd":"prefetch","catalog_ids":["7"],"from":42.5}"#);
        assert_eq!(decode::<Command>(&encode(&taking_over)).unwrap(), taking_over);
        // A line from a player that predates the field has none, and one that says null has none.
        assert_eq!(decode::<Command>(r#"{"cmd":"prefetch","catalog_ids":["7"]}"#).unwrap(), Command::Prefetch { catalog_ids: vec!["7".into()], from: None, held: false });
        assert_eq!(decode::<Command>(r#"{"cmd":"prefetch","catalog_ids":["7"],"from":null}"#).unwrap(), Command::Prefetch { catalog_ids: vec!["7".into()], from: None, held: false });
    }

    #[test]
    fn a_prefetch_line_says_its_first_song_is_held_only_when_it_is() {
        // A paused song the engine holds no track for: its place, and that it is held.
        let held = Command::Prefetch { catalog_ids: vec!["7".into(), "8".into()], from: Some(83.0), held: true };
        assert_eq!(encode(&held), r#"{"cmd":"prefetch","catalog_ids":["7","8"],"from":83.0,"held":true}"#);
        assert_eq!(decode::<Command>(&encode(&held)).unwrap(), held);
        // A line from a player that predates the field holds nothing, whatever place it names.
        assert_eq!(
            decode::<Command>(r#"{"cmd":"prefetch","catalog_ids":["7","8"],"from":83.0}"#).unwrap(),
            Command::Prefetch { catalog_ids: vec!["7".into(), "8".into()], from: Some(83.0), held: false }
        );
    }

    #[test]
    fn an_error_line_without_the_fatal_field_is_about_one_song() {
        // As engines before the field wrote it.
        let old = r#"{"event":"error","catalog_id":"5","message":"license HTTP 500: busy"}"#;
        assert_eq!(
            decode::<Event>(old).unwrap(),
            Event::Error { catalog_id: Some("5".into()), message: "license HTTP 500: busy".into(), fatal: false }
        );
        let fatal = Event::Error { catalog_id: None, message: "no sign-in".into(), fatal: true };
        let line = encode(&fatal);
        assert_eq!(line, r#"{"event":"error","catalog_id":null,"message":"no sign-in","fatal":true}"#);
        assert_eq!(decode::<Event>(&line).unwrap(), fatal);
        assert!(decode::<Event>(r#"{"event":"error","catalog_id":null,"message":"x","fatal":"yes"}"#).is_err());
    }

    #[test]
    fn budget_a_long_session_of_error_lines_decodes_quickly() {
        // Largest plausible input: an error per second for four hours, half of them in the old
        // form without `fatal`, each with a 2 KB message.
        let msg = "x".repeat(2048);
        let lines: Vec<String> = (0..4 * 3600)
            .map(|i| {
                if i % 2 == 0 {
                    format!(r#"{{"event":"error","catalog_id":"{i}","message":"{msg}"}}"#)
                } else {
                    encode(&Event::Error { catalog_id: None, message: msg.clone(), fatal: i % 3 == 0 })
                }
            })
            .collect();
        let t = std::time::Instant::now();
        let fatal = lines
            .iter()
            .filter(|l| matches!(decode::<Event>(l), Ok(Event::Error { fatal: true, .. })))
            .count();
        let took = t.elapsed();
        assert_eq!(fatal, (0..4 * 3600).filter(|i| i % 2 == 1 && i % 3 == 0).count());
        assert!(took < std::time::Duration::from_millis(500), "decoding {} error lines took {took:?}", lines.len());
    }
}
