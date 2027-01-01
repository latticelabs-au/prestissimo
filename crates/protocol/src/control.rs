//! Remote control of a running player (`prestissimo --headless`, which a window shows) over a local named pipe,
//! one JSON object per line: a [`ControlRequest`] in, a [`ControlResponse`] out. `prestissimo-mcp` uses it
//! to let AI clients (Claude Code, Codex, Claude Desktop) drive playback. The claude.ai relay runs
//! inside the player and hands the same requests to the player's loop without the pipe.
//!
//! Only player and queue operations go through the player: library search (SQLite, read
//! concurrently), catalogue search and other Apple queries are done by the client itself, so the
//! player's UI thread never waits on the network. Lyrics are never part of this protocol.

use serde::{Deserialize, Serialize};

/// The pipe name for the current Windows user.
pub fn pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    let safe: String = user.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    format!(r"\\.\pipe\prestissimo-control-{safe}")
}

/// The most songs a [`ControlRequest::Queue`] asks for: prestissimo-mcp and plugins ask for no
/// more, so a queue of a whole library never holds the player's loop.
pub const QUEUE_MAX: usize = 500;

/// What Apple's content rating says of a song, when it says something: the queue marks an
/// explicit song, and a hand-over keeps the mark. A song with no rating carries none at all (see
/// [`SongInfo::rating`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SongRating {
    Explicit,
    /// An edited version of something that has an explicit one.
    Clean,
}

/// A song as the control protocol carries it (enough to queue, show and play it).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SongInfo {
    /// The catalogue id playback uses; songs without one cannot be played.
    pub catalog_id: Option<String>,
    pub name: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u32,
    /// Apple's content rating, when the song has one. Left out of what is written when there is
    /// none, so an answer about unrated songs is the same bytes as before the field existed, and
    /// missing from an older player's answer (read as no rating). An older player reading one
    /// that has it skips it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<SongRating>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NowPlaying {
    pub song: SongInfo,
    /// "playing", "paused", "loading" or "stopped".
    pub state: String,
    pub position: f64,
    pub duration: f64,
    pub volume_percent: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ControlRequest {
    NowPlaying,
    /// Replace the queue with `songs` and play `songs[start]`.
    Play { songs: Vec<SongInfo>, start: usize },
    /// Add songs after the current one (`next`) or at the end of the queue.
    Enqueue { songs: Vec<SongInfo>, next: bool },
    Pause,
    Resume,
    TogglePause,
    Next,
    Previous,
    Seek { seconds: f64 },
    SetVolume { percent: u8 },
    /// The queue from the current song on, at most `limit` songs.
    Queue { limit: usize },
    /// A player that starts asks the player serving the pipe to hand over: one player per user
    /// runs plugins, the one that serves the pipe. A player of another build answers
    /// [`ControlResponse::HandedOver`], goes quiet, lets its plugins quit and exits, and the
    /// asking player takes the pipe and plays on. A player with a window of its own (a release
    /// from before the window became a view of the player) refuses with an error, and a player
    /// too old to know the request answers that it could not read it. A player too busy to come
    /// to the request within its server's wait answers that it did not hand over, drops the
    /// request and plays on.
    ///
    /// `build` is the asker's build (see [`ControlRequest::Attach`]), when it has one. A player
    /// hands over only to a player of another build, so an asker with none, or of the same build,
    /// is refused. A player from before `build` existed ignores it and hands over as it did.
    HandOver {
        #[serde(default)]
        build: Option<String>,
    },
    /// A window asks the player serving the pipe to show its screen in it. The player answers
    /// [`ControlResponse::Ok`], or an error that says why not, and after an `Ok` the connection
    /// carries the screen and no more requests: the window sends [`crate::window::WindowInput`]
    /// lines and the player sends [`crate::window::WindowOutput`] frames. The connection closing
    /// ends the window.
    ///
    /// `build` is the window's build. A window and a player of different builds never pair, so
    /// the input format may change between releases. `width` and `height` are the window's size
    /// in cells, and the player draws the whole screen at that size. `open` is the id of the
    /// plugin whose mode to open (`prestissimo <plugin id>`), when the window was asked for one.
    /// One window has the screen at a time: a new `Attach` takes it, and the window that had it
    /// is sent [`crate::window::Bye::OpenedElsewhere`].
    ///
    /// `session` is the Windows session the window runs in, when it can tell. Each session has a
    /// clipboard of its own, so a player that finds the window in another session than its own asks
    /// the window's terminal to set the clipboard (OSC 52) instead of putting the text on its own.
    /// A window from before it existed sends none, and the player takes its session for its own.
    Attach {
        build: String,
        width: u16,
        height: u16,
        #[serde(default)]
        open: Option<String>,
        #[serde(default)]
        session: Option<u32>,
    },
    /// claude.ai was just connected on this PC (`prestissimo connect claude-web` saved
    /// relay.json): the player starts its claude.ai relay, which runs on threads of its own inside
    /// the player while claude.ai is connected. A relay that runs already reads the new relay.json
    /// by itself. The player answers [`ControlResponse::Ok`], or an error when it runs no relay (the
    /// demo). A player too old to know the request answers that it could not read it.
    StartRelay,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlResponse {
    Ok,
    /// What plays, if anything. `build` is the answering player's own build (the one it says in
    /// [`ControlRequest::Attach`]): a player that means to take over from it looks first, and
    /// prepares the song that plays only for a player of another build, which hands over. Missing
    /// from a player from before it existed (or a window of its own, which refuses): nothing is
    /// prepared for it.
    NowPlaying {
        now: Option<NowPlaying>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        build: Option<String>,
    },
    /// `current` indexes `songs` (the queue from the current song on starts at 0).
    Queue { current: Option<usize>, songs: Vec<SongInfo> },
    Error { message: String },
    /// What a player played as it handed over ([`ControlRequest::HandOver`]): its queue in the
    /// order it plays, the current song's index in `songs`, the place in that song in seconds,
    /// whether it was playing (a song still loading counts), and the volume in percent.
    HandedOver {
        songs: Vec<SongInfo>,
        current: Option<usize>,
        position: f64,
        playing: bool,
        volume: u8,
        /// The id of the plugin that was playing instead of Apple Music, when one was: the player
        /// that took over tells that plugin to play on. Missing from an older player's answer.
        #[serde(default)]
        plugin: Option<String>,
        /// The player that handed over keeps its queue in a file, and wrote its last state there
        /// before this answer: the whole of it, with the station, the shuffle order, repeat and the
        /// Autoplay songs that `songs` leaves out. The player that took over then leaves that file
        /// as it is until its own queue changes. Missing from an older player's answer (it keeps
        /// none): false, and the player that took over keeps what it was handed.
        #[serde(default)]
        queue_kept: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_responses_round_trip() {
        let r = ControlRequest::Play { songs: vec![SongInfo { catalog_id: Some("1".into()), name: "A".into(), ..Default::default() }], start: 0 };
        let line = serde_json::to_string(&r).unwrap();
        assert!(line.starts_with(r#"{"op":"play""#), "{line}");
        assert_eq!(serde_json::from_str::<ControlRequest>(&line).unwrap(), r);
        let e = ControlResponse::Error { message: "x".into() };
        assert_eq!(serde_json::from_str::<ControlResponse>(&serde_json::to_string(&e).unwrap()).unwrap(), e);
        assert!(pipe_name().starts_with(r"\\.\pipe\prestissimo-control-"));
        // A player taking over from a headless player of another build.
        let line = serde_json::to_string(&ControlRequest::HandOver { build: None }).unwrap();
        assert_eq!(line, r#"{"op":"hand_over","build":null}"#);
        assert_eq!(serde_json::from_str::<ControlRequest>(&line).unwrap(), ControlRequest::HandOver { build: None });
        let songs = vec![SongInfo { catalog_id: Some("1".into()), name: "A".into(), duration_ms: 200_000, ..Default::default() }, SongInfo::default()];
        let h = ControlResponse::HandedOver { songs, current: Some(1), position: 42.5, playing: true, volume: 35, plugin: None, queue_kept: false };
        let line = serde_json::to_string(&h).unwrap();
        assert!(line.starts_with(r#"{"kind":"handed_over""#), "{line}");
        assert_eq!(serde_json::from_str::<ControlResponse>(&line).unwrap(), h);
        // A plugin was playing rather than Apple Music: the answer names it.
        let h = ControlResponse::HandedOver { songs: Vec::new(), current: None, position: 0.0, playing: false, volume: 50, plugin: Some("books".into()), queue_kept: false };
        let line = serde_json::to_string(&h).unwrap();
        assert!(line.contains(r#""plugin":"books""#), "{line}");
        assert_eq!(serde_json::from_str::<ControlResponse>(&line).unwrap(), h);
        // An older player's answer has no plugin in it, and says nothing of a kept queue.
        let older = r#"{"kind":"handed_over","songs":[],"current":null,"position":0.0,"playing":false,"volume":50}"#;
        let h = ControlResponse::HandedOver { songs: Vec::new(), current: None, position: 0.0, playing: false, volume: 50, plugin: None, queue_kept: false };
        assert_eq!(serde_json::from_str::<ControlResponse>(older).unwrap(), h);
        // A player that kept its queue in a file before it answered says so, and reads back so.
        let h = ControlResponse::HandedOver { songs: Vec::new(), current: None, position: 0.0, playing: false, volume: 50, plugin: None, queue_kept: true };
        let line = serde_json::to_string(&h).unwrap();
        assert!(line.contains(r#""queue_kept":true"#), "{line}");
        assert_eq!(serde_json::from_str::<ControlResponse>(&line).unwrap(), h);
    }

    #[test]
    fn a_song_carries_its_rating_only_when_it_has_one() {
        let song = |rating| SongInfo { catalog_id: Some("1".into()), name: "A".into(), artist: "B".into(), album: "C".into(), duration_ms: 5, rating };
        // No rating: the bytes are what they were before the field existed.
        let plain = r#"{"catalog_id":"1","name":"A","artist":"B","album":"C","duration_ms":5}"#;
        assert_eq!(serde_json::to_string(&song(None)).unwrap(), plain);
        assert_eq!(serde_json::from_str::<SongInfo>(plain).unwrap(), song(None), "an older answer has no rating");
        assert_eq!(serde_json::to_string(&SongInfo::default()).unwrap(), r#"{"catalog_id":null,"name":"","artist":"","album":"","duration_ms":0}"#);
        // A rating goes over as the word and reads back.
        for (rating, word) in [(SongRating::Explicit, "explicit"), (SongRating::Clean, "clean")] {
            let line = serde_json::to_string(&song(Some(rating))).unwrap();
            assert_eq!(line, format!(r#"{{"catalog_id":"1","name":"A","artist":"B","album":"C","duration_ms":5,"rating":"{word}"}}"#));
            assert_eq!(serde_json::from_str::<SongInfo>(&line).unwrap(), song(Some(rating)));
        }
        // An older player reads a song that carries one: it skips the word.
        #[derive(serde::Deserialize, Debug, PartialEq)]
        struct Old {
            catalog_id: Option<String>,
            name: String,
        }
        let line = serde_json::to_string(&song(Some(SongRating::Explicit))).unwrap();
        assert_eq!(serde_json::from_str::<Old>(&line).unwrap(), Old { catalog_id: Some("1".into()), name: "A".into() });
        // In a hand-over's queue, which is where it matters.
        let h = ControlResponse::HandedOver { songs: vec![song(Some(SongRating::Explicit)), song(None)], current: Some(0), position: 1.0, playing: true, volume: 50, plugin: None, queue_kept: false };
        assert_eq!(serde_json::from_str::<ControlResponse>(&serde_json::to_string(&h).unwrap()).unwrap(), h);
    }

    #[test]
    fn a_hand_over_without_a_build_still_reads() {
        assert_eq!(serde_json::from_str::<ControlRequest>(r#"{"op":"hand_over"}"#).unwrap(), ControlRequest::HandOver { build: None });
    }

    #[test]
    fn an_older_player_reads_a_hand_over_that_carries_a_build() {
        #[derive(serde::Deserialize, Debug, PartialEq)]
        #[serde(tag = "op", rename_all = "snake_case")]
        enum Old {
            HandOver,
        }
        assert_eq!(serde_json::from_str::<Old>(r#"{"op":"hand_over","build":"0.2.2+1-2"}"#).unwrap(), Old::HandOver);
        // A hand-over with no build says `null` for it, which an older player reads the same way.
        let line = serde_json::to_string(&ControlRequest::HandOver { build: None }).unwrap();
        assert_eq!(serde_json::from_str::<Old>(&line).unwrap(), Old::HandOver);
    }

    #[test]
    fn a_hand_over_with_a_build_round_trips() {
        let h = ControlRequest::HandOver { build: Some("0.2.2+1-2".into()) };
        let line = serde_json::to_string(&h).unwrap();
        assert_eq!(line, r#"{"op":"hand_over","build":"0.2.2+1-2"}"#);
        assert_eq!(serde_json::from_str::<ControlRequest>(&line).unwrap(), h);
    }

    #[test]
    fn a_now_playing_answer_says_the_players_build_and_an_older_answer_says_none() {
        let line = serde_json::to_string(&ControlResponse::NowPlaying { now: None, build: Some("0.2.2+1-2".into()) }).unwrap();
        assert_eq!(line, r#"{"kind":"now_playing","now":null,"build":"0.2.2+1-2"}"#);
        assert_eq!(serde_json::from_str::<ControlResponse>(&line).unwrap(), ControlResponse::NowPlaying { now: None, build: Some("0.2.2+1-2".into()) });
        // From a player from before it existed: no build in the answer, and none is written for a
        // player that has none.
        let older = r#"{"kind":"now_playing","now":null}"#;
        assert_eq!(serde_json::from_str::<ControlResponse>(older).unwrap(), ControlResponse::NowPlaying { now: None, build: None });
        assert_eq!(serde_json::to_string(&ControlResponse::NowPlaying { now: None, build: None }).unwrap(), older);
    }

    #[test]
    fn an_older_asker_reads_a_now_playing_answer_that_carries_a_build() {
        #[derive(serde::Deserialize, Debug, PartialEq)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum Old {
            NowPlaying { now: Option<NowPlaying> },
        }
        let line = serde_json::to_string(&ControlResponse::NowPlaying { now: None, build: Some("0.2.2+1-2".into()) }).unwrap();
        assert_eq!(serde_json::from_str::<Old>(&line).unwrap(), Old::NowPlaying { now: None });
    }

    #[test]
    fn attach_round_trips_and_open_and_session_are_optional() {
        let a = ControlRequest::Attach { build: "b".into(), width: 120, height: 40, open: Some("audiobooks".into()), session: Some(2) };
        assert_eq!(serde_json::from_str::<ControlRequest>(&serde_json::to_string(&a).unwrap()).unwrap(), a);
        assert!(matches!(serde_json::from_str::<ControlRequest>(r#"{"op":"attach","build":"b","width":1,"height":1}"#).unwrap(), ControlRequest::Attach { open: None, session: None, .. }));
        assert!(matches!(serde_json::from_str::<ControlRequest>(r#"{"op":"attach","build":"b","width":1,"height":1,"session":3}"#).unwrap(), ControlRequest::Attach { session: Some(3), .. }));
    }

    #[test]
    fn start_relay_round_trips_as_one_word() {
        let line = serde_json::to_string(&ControlRequest::StartRelay).unwrap();
        assert_eq!(line, r#"{"op":"start_relay"}"#);
        assert_eq!(serde_json::from_str::<ControlRequest>(&line).unwrap(), ControlRequest::StartRelay);
    }

    #[test]
    fn attach_needs_a_build_and_a_size() {
        for line in [r#"{"op":"attach","width":1,"height":1}"#, r#"{"op":"attach","build":"b","height":1}"#, r#"{"op":"attach","build":"b","width":1}"#] {
            assert!(serde_json::from_str::<ControlRequest>(line).is_err(), "{line}");
        }
    }
}
