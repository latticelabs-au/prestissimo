//! Where the audio goes: the [`AudioOutput`] trait, and [`NullOutput`], an output without a
//! device for tests and benchmarks.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::Error;
use crate::win::Wake;
use crate::Format;

/// An audio output the player's render thread writes to. All methods are called on the render
/// thread only, in this order: [`AudioOutput::open`] before anything else (and again when a track
/// comes in another format, after what was queued has played), then writes, starts and stops,
/// and [`AudioOutput::close`] when the player closes.
///
/// Frames are interleaved 32-bit floats in the format given to `open`. The output plays them at
/// that rate; converting to what the device wants is the output's job.
pub trait AudioOutput: Send {
    /// Opens the device for `format`, replacing any stream already open. Stopped until
    /// [`AudioOutput::start`]. Fails with [`crate::ErrorKind::NoOutput`] when there is no device.
    fn open(&mut self, format: Format) -> Result<(), Error>;

    /// Frames that can be written now.
    fn writable(&mut self) -> Result<usize, Error>;

    /// Frames written but not yet played.
    fn queued(&mut self) -> Result<usize, Error>;

    /// Writes interleaved frames, at most [`AudioOutput::writable`] of them.
    fn write(&mut self, samples: &[f32]) -> Result<(), Error>;

    /// Starts (or resumes) playing what is queued.
    fn start(&mut self) -> Result<(), Error>;

    /// Stops playing, keeping what is queued for the next start.
    fn stop(&mut self) -> Result<(), Error>;

    /// Drops what is queued. Called while stopped.
    fn reset(&mut self) -> Result<(), Error>;

    /// Blocks until the output can take more frames, `wake` is set, `timeout` passes, or the
    /// output has news to look at ([`AudioOutput::moved`], [`AudioOutput::outputs_changed`]).
    /// Must return when `wake` is set: control calls (pause, seek, volume, close) arrive that way.
    /// Also called with no stream open, while an output that was lost waits to be opened again.
    fn wait(&mut self, wake: &Wake, timeout: Duration);

    /// What the output heard while it waited, looked at before each round of writing while a
    /// stream is open and playing. Ok(true) when it moved to another device by itself: Windows'
    /// default output moved under an output that follows it, and a stream there took the old
    /// one's place, stopped and empty as after [`AudioOutput::open`] (what the old one held is
    /// gone). The new stream is made while the old one plays on, so an output that cannot open the
    /// new default stays where it is and says Ok(false). An error when its stream is lost (the
    /// device went), as its next call would say; Ok(false) otherwise, and always for an output
    /// that hears nothing. Asked every round, so it must cost next to nothing when there is no
    /// news.
    fn moved(&mut self) -> Result<bool, Error> {
        Ok(false)
    }

    /// Whether Windows said the outputs changed since the latest open, or since this was last
    /// asked (it is forgotten as it is asked). The player asks it after each wait while an output
    /// that was lost waits to be opened again, and opens it again only on such word (and once
    /// more as that wait runs out), never on a control call. False for an output that hears
    /// nothing, which is then opened again only as the wait runs out.
    fn outputs_changed(&mut self) -> bool {
        false
    }

    /// Releases the device. `open` may be called again afterwards.
    fn close(&mut self);

    /// Whether the latest `open` landed on the system default output rather than on the device
    /// chosen for this output. An output with no choice to make is always on it.
    fn on_default(&self) -> bool {
        true
    }
}

impl<T: AudioOutput + ?Sized> AudioOutput for Box<T> {
    fn open(&mut self, format: Format) -> Result<(), Error> {
        (**self).open(format)
    }
    fn writable(&mut self) -> Result<usize, Error> {
        (**self).writable()
    }
    fn queued(&mut self) -> Result<usize, Error> {
        (**self).queued()
    }
    fn write(&mut self, samples: &[f32]) -> Result<(), Error> {
        (**self).write(samples)
    }
    fn start(&mut self) -> Result<(), Error> {
        (**self).start()
    }
    fn stop(&mut self) -> Result<(), Error> {
        (**self).stop()
    }
    fn reset(&mut self) -> Result<(), Error> {
        (**self).reset()
    }
    fn wait(&mut self, wake: &Wake, timeout: Duration) {
        (**self).wait(wake, timeout)
    }
    fn moved(&mut self) -> Result<bool, Error> {
        (**self).moved()
    }
    fn outputs_changed(&mut self) -> bool {
        (**self).outputs_changed()
    }
    fn close(&mut self) {
        (**self).close()
    }
    fn on_default(&self) -> bool {
        (**self).on_default()
    }
}

/// What a [`NullOutput`] has been given, readable from any thread while the player runs.
#[derive(Debug, Default)]
pub struct NullStats {
    frames_written: AtomicU64,
    opens: AtomicU32,
    running: AtomicBool,
    format: Mutex<Option<Format>>,
    recorded: Mutex<Vec<f32>>,
}

impl NullStats {
    /// Frames written since the output was made, across every open.
    pub fn frames_written(&self) -> u64 {
        self.frames_written.load(Ordering::Acquire)
    }

    /// How many times the output was opened.
    pub fn opens(&self) -> u32 {
        self.opens.load(Ordering::Acquire)
    }

    /// True between a start and the next stop.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// The format of the latest open.
    pub fn format(&self) -> Option<Format> {
        *self.format.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every sample written, for an output made with [`NullOutput::recording`].
    pub fn recorded(&self) -> Vec<f32> {
        self.recorded.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// An output with no device. Paced, it plays frames at a multiple of real time from a 100 ms
/// buffer, as a sound card would; unpaced, it takes everything at once, so the player runs as
/// fast as it can decode and change speed.
pub struct NullOutput {
    pace: Option<f64>,
    format: Option<Format>,
    buffer_frames: usize,
    written: u64,
    played: f64,
    running: bool,
    tick: Instant,
    record: bool,
    stats: Arc<NullStats>,
}

impl NullOutput {
    /// Plays at `pace` times real time (1.0 is a real sound card). A pace that is not a positive
    /// number counts as 1.0.
    pub fn paced(pace: f64) -> NullOutput {
        let pace = if pace.is_finite() && pace > 0.0 { pace } else { 1.0 };
        NullOutput::new(Some(pace))
    }

    /// Takes every frame as soon as it is written.
    pub fn unpaced() -> NullOutput {
        NullOutput::new(None)
    }

    fn new(pace: Option<f64>) -> NullOutput {
        NullOutput {
            pace,
            format: None,
            buffer_frames: 0,
            written: 0,
            played: 0.0,
            running: false,
            tick: Instant::now(),
            record: false,
            stats: Arc::new(NullStats::default()),
        }
    }

    /// Also keeps every sample written (see [`NullStats::recorded`]). For short tests only.
    pub fn recording(mut self) -> NullOutput {
        self.record = true;
        self
    }

    /// Counters shared with this output.
    pub fn stats(&self) -> Arc<NullStats> {
        self.stats.clone()
    }

    fn advance(&mut self) {
        let now = Instant::now();
        match self.pace {
            None => self.played = self.written as f64,
            Some(pace) => {
                if self.running {
                    let rate = self.format.map_or(0, |f| f.sample_rate) as f64;
                    let elapsed = now.duration_since(self.tick).as_secs_f64();
                    self.played = (self.played + elapsed * rate * pace).min(self.written as f64);
                }
            }
        }
        self.tick = now;
    }

    fn queued_now(&mut self) -> usize {
        self.advance();
        (self.written - self.played.floor() as u64) as usize
    }
}

impl AudioOutput for NullOutput {
    fn open(&mut self, format: Format) -> Result<(), Error> {
        self.format = Some(format);
        self.buffer_frames = (format.sample_rate as usize / 10).max(1);
        self.played = self.written as f64;
        self.running = false;
        self.tick = Instant::now();
        self.stats.opens.fetch_add(1, Ordering::AcqRel);
        self.stats.running.store(false, Ordering::Release);
        *self.stats.format.lock().unwrap_or_else(|e| e.into_inner()) = Some(format);
        Ok(())
    }

    fn writable(&mut self) -> Result<usize, Error> {
        let queued = self.queued_now();
        Ok(self.buffer_frames.saturating_sub(queued))
    }

    fn queued(&mut self) -> Result<usize, Error> {
        Ok(self.queued_now())
    }

    fn write(&mut self, samples: &[f32]) -> Result<(), Error> {
        let ch = self.format.map_or(1, |f| f.channels.max(1)) as usize;
        let frames = (samples.len() / ch) as u64;
        self.advance();
        self.written += frames;
        if self.pace.is_none() {
            self.played = self.written as f64;
        }
        self.stats.frames_written.fetch_add(frames, Ordering::AcqRel);
        if self.record {
            self.stats.recorded.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(samples);
        }
        Ok(())
    }

    fn start(&mut self) -> Result<(), Error> {
        self.advance();
        self.running = true;
        self.stats.running.store(true, Ordering::Release);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Error> {
        self.advance();
        self.running = false;
        self.stats.running.store(false, Ordering::Release);
        Ok(())
    }

    fn reset(&mut self) -> Result<(), Error> {
        self.advance();
        self.played = self.written as f64;
        Ok(())
    }

    fn wait(&mut self, wake: &Wake, timeout: Duration) {
        let Some(pace) = self.pace else { return };
        let rate = self.format.map_or(0, |f| f.sample_rate) as f64;
        if !self.running || rate == 0.0 {
            wake.wait(Some(timeout));
            return;
        }
        // About one 10 ms device period, at the pace.
        let period = Duration::from_secs_f64(0.010 / pace).max(Duration::from_millis(1));
        wake.wait(Some(period.min(timeout)));
    }

    fn close(&mut self) {
        self.advance();
        self.running = false;
        self.format = None;
        self.stats.running.store(false, Ordering::Release);
    }
}
