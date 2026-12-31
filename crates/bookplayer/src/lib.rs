//! An audiobook player engine for Windows. It plays a book made of one or more tracks (https
//! URLs or local file paths) as one timeline, at 0.5x to 3x speed with the pitch kept.
//!
//! ```no_run
//! use std::sync::mpsc::channel;
//! use prestissimo_bookplayer::{Event, Player, Track};
//!
//! let tracks = vec![
//!     Track { source: r"C:\Books\Part 1.mp3".into(), start_offset: 0.0, duration: 1800.0 },
//!     Track { source: r"C:\Books\Part 2.mp3".into(), start_offset: 1800.0, duration: 1750.0 },
//! ];
//! let (tx, rx) = channel();
//! let player = Player::start(tracks, 0.0, 1.5, 80, tx)?;
//! for event in rx {
//!     match event {
//!         Event::Position { book_time } => println!("at {book_time:.1} s"),
//!         Event::Ended => break,
//!         Event::Error { message, fatal } => eprintln!("{message} (fatal: {fatal})"),
//!         _ => {}
//!     }
//! }
//! player.close();
//! # Ok::<(), prestissimo_bookplayer::Error>(())
//! ```
//!
//! The parts, each usable on its own:
//!
//! - [`Player`]: the engine. Two threads: one decodes ahead into a bounded buffer (about 10
//!   seconds of the book) and opens the next track before the current one ends; the other changes
//!   the speed, applies the volume and feeds the output. Paused, both sleep: no polling, no timers.
//! - [`Decoder`]: one track through a Media Foundation source reader, as 32-bit float PCM at the
//!   track's own rate and channel count, with exact seeking.
//! - [`Sonic`]: a Rust port of Bill Cox's Sonic speech speed change (Apache-2.0, see NOTICE.md).
//! - [`AudioOutput`]: where the audio goes. [`WasapiOutput`] is the chosen device (or the default
//!   one) in shared, event-driven mode, [`devices`] lists them and [`watch_devices`] hears Windows
//!   say they changed; [`NullOutput`] has no device, for tests. A [`WasapiOutput`] hears Windows too
//!   while it is open, so a device that goes is fallen back from at once, and one with no device
//!   chosen follows Windows' default output as it changes. What a word means for a stream that
//!   plays is [`after_device_word`]: a healthy stream on an active endpoint is never judged lost.
//!
//! Threads: every [`Player`] method returns at once except [`Player::close`] (and drop), which
//! waits for the player's threads, at most about two seconds. [`Decoder`] methods block on the
//! network and the disk; call them from a worker thread. Nothing here needs a UI thread.
//!
//! Privacy: a track's source may carry an auth token, so it never appears in messages, in
//! `Debug` output or in events.

#[cfg(not(windows))]
compile_error!("prestissimo-bookplayer is Windows only: Media Foundation and WASAPI.");

mod decode;
mod error;
mod output;
mod player;
pub mod sonic;
mod wasapi;
mod win;

pub use decode::{Block, Decoder};
pub use error::{Error, ErrorKind};
pub use output::{after_device_word, AfterWord, AudioOutput, EndpointReads, NullOutput, NullStats, StreamAnswer};
pub use player::{Player, MAX_SPEED, MIN_SPEED};
pub use sonic::Sonic;
pub use wasapi::{devices, watch_devices, Device, DeviceWatch, WasapiOutput};
pub use win::Wake;

/// An audio format: interleaved 32-bit float frames at this rate and channel count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Format {
    /// Frames per second.
    pub sample_rate: u32,
    pub channels: u16,
}

/// One track of a book.
#[derive(Clone, PartialEq)]
pub struct Track {
    /// An https URL (the caller puts any auth token in its query string) or a local file path.
    pub source: String,
    /// Where the track starts on the book's timeline, in seconds.
    pub start_offset: f64,
    /// The track's length in seconds as the caller knows it. Used to find the track a book time
    /// falls in and to open the next track in time; where the track really ends is up to its audio.
    pub duration: f64,
}

impl std::fmt::Debug for Track {
    /// Shows only the scheme and host of a URL, or the file name of a path: a URL's path or query
    /// may be all it takes to open the audio (a session id, a token).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let shown = match self.source.split_once("://") {
            Some((scheme, rest)) => format!("{scheme}://{}/...", rest.split(['/', '?']).next().unwrap_or("")),
            None => std::path::Path::new(&self.source).file_name().map_or_else(|| "...".to_owned(), |n| n.to_string_lossy().into_owned()),
        };
        f.debug_struct("Track")
            .field("source", &shown)
            .field("start_offset", &self.start_offset)
            .field("duration", &self.duration)
            .finish()
    }
}

/// What a [`Player`] reports, in the order it happens. Book times are seconds on the book's
/// timeline, as heard.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Audio is playing: after start, after resume, after recovering from an error.
    Playing { book_time: f64 },
    /// Playback stopped: after pause, and after a fatal error (right after its [`Event::Error`]).
    Paused { book_time: f64 },
    /// Progress while playing, at most four times a second, for a progress bar. Also once after
    /// a seek while paused.
    Position { book_time: f64 },
    /// The track being heard changed, by playing on or by a seek. The first comes at the start.
    TrackChanged { index: usize },
    /// The end of the book was heard. The player is paused at the end; seek to play again.
    Ended,
    /// Something went wrong. The message is plain language, fit to show as it is, and never
    /// contains a source. `fatal: false` means audio still plays (what was buffered) while the
    /// problem stands: a good moment for [`Player::replace_source`]. `fatal: true` means playback
    /// stopped and [`Event::Paused`] follows; [`Player::resume`] tries again.
    Error { message: String, fatal: bool },
    /// The output in use failed and playback went on after opening it again. Nothing stopped:
    /// this is news for whoever chose the output. `on_default` says where it landed: on the
    /// system default output (the chosen device was gone, as headphones were unplugged), or on
    /// the chosen device again (the stream failed but the device is still there). An output with
    /// no device chosen that moves with Windows' default output says nothing: nothing failed. A
    /// pause that came while the output waited to be opened again pauses at once, and this comes
    /// after the resume opens it.
    OutputFellBack { on_default: bool },
}
