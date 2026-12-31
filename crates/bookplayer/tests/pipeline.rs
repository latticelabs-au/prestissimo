//! The whole player with a null output: track changes, pause, seek, speed, replaced sources,
//! errors, outputs lost and moved, and a 10-minute book at 3x against the clock.

mod common;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{budget_lock, longest_quiet_run, sine, write_wav, Scratch};
use prestissimo_bookplayer::{after_device_word, AfterWord, AudioOutput, EndpointReads, Error, ErrorKind, Event, Format, NullOutput, Player, StreamAnswer, Track, Wake};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::WaitForMultipleObjects;

const RATE: u32 = 44_100;

/// Writes one mono WAV per (frequency, seconds) and returns the book's tracks.
fn book(dir: &Scratch, parts: &[(f64, f64)]) -> Vec<Track> {
    let mut start = 0.0;
    let mut tracks = Vec::new();
    for (i, &(freq, secs)) in parts.iter().enumerate() {
        let path = dir.path(&format!("part {i}.wav"));
        write_wav(&path, RATE, 1, (secs * RATE as f64) as usize, sine(freq, RATE, 0.5)).unwrap();
        tracks.push(Track { source: path.to_string_lossy().into_owned(), start_offset: start, duration: secs });
        start += secs;
    }
    tracks
}

/// Events as they arrive, with when.
struct Events {
    rx: Receiver<Event>,
    log: Vec<(Instant, Event)>,
}

impl Events {
    fn new(rx: Receiver<Event>) -> Events {
        Events { rx, log: Vec::new() }
    }

    /// Waits for the first event (from now) that matches.
    fn wait_for(&mut self, timeout: Duration, mut matches: impl FnMut(&Event) -> bool) -> Event {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(e) => {
                    self.log.push((Instant::now(), e.clone()));
                    if let Event::Error { message, .. } = &e {
                        println!("error event: {message}");
                    }
                    if matches(&e) {
                        return e;
                    }
                }
                Err(_) => panic!("timed out; events so far: {:#?}", self.log.iter().map(|(_, e)| e).collect::<Vec<_>>()),
            }
        }
    }

    /// Everything that arrives within `d`.
    fn drain_for(&mut self, d: Duration) -> Vec<Event> {
        let deadline = Instant::now() + d;
        let mut got = Vec::new();
        while let Ok(e) = self.rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            self.log.push((Instant::now(), e.clone()));
            got.push(e);
        }
        got
    }

    fn events(&self) -> Vec<Event> {
        self.log.iter().map(|(_, e)| e.clone()).collect()
    }
}

/// CPU time (all threads of this process, user and kernel) spent while `f` runs.
fn cpu_during<T>(f: impl FnOnce() -> T) -> Duration {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    fn now() -> u64 {
        let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: the current process pseudo-handle and four valid out pointers.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u) }.expect("process times");
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        t(k) + t(u)
    }
    let before = now();
    f();
    Duration::from_nanos((now() - before) * 100)
}

fn index_of(events: &[Event], want: &Event) -> usize {
    events.iter().position(|e| e == want).unwrap_or_else(|| panic!("no {want:?} in {events:#?}"))
}

fn positions(events: &[Event]) -> Vec<f64> {
    events.iter().filter_map(|e| if let Event::Position { book_time } = e { Some(*book_time) } else { None }).collect()
}

#[test]
fn two_tracks_play_across_the_boundary_then_end() {
    let _lock = budget_lock();
    let dir = Scratch::new("boundary");
    let tracks = book(&dir, &[(330.0, 1.5), (550.0, 1.5)]);
    let out = NullOutput::paced(2.0).recording();
    let stats = out.stats();
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let started = Instant::now();
    let player = Player::start_with_output(tracks, 0.0, 1.0, 100, tx, Box::new(out)).unwrap();
    ev.wait_for(Duration::from_secs(15), |e| *e == Event::Ended);
    let elapsed = started.elapsed().as_secs_f64();
    let events = ev.events();
    println!("{events:?}");

    let first = index_of(&events, &Event::TrackChanged { index: 0 });
    let second = index_of(&events, &Event::TrackChanged { index: 1 });
    let ended = index_of(&events, &Event::Ended);
    let playing = events.iter().position(|e| matches!(e, Event::Playing { .. })).expect("Playing");
    assert!(first < second && second < ended && playing < second, "order: {events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::Error { .. })), "{events:?}");

    // Position reports: no more than four a second, always moving forward.
    let pos = positions(&events);
    assert!(pos.len() as f64 <= 4.0 * elapsed + 1.0, "{} reports in {elapsed:.2} s", pos.len());
    assert!(pos.windows(2).all(|w| w[1] >= w[0]), "{pos:?}");

    // Every frame of both tracks came out once, with no gap at the boundary.
    let audio = stats.recorded();
    let secs = audio.len() as f64 / RATE as f64;
    assert!((secs - 3.0).abs() < 0.01, "{secs} s of audio");
    let quiet = longest_quiet_run(&audio, 1, 0.01);
    assert!(quiet < (RATE / 1000) as usize, "a {quiet}-frame gap");
    assert!((player.position() - 3.0).abs() < 0.05, "position {}", player.position());
    assert!(player.is_paused());
    player.close();
}

#[test]
fn pause_stops_progress_and_resume_goes_on() {
    let _lock = budget_lock();
    let dir = Scratch::new("pause");
    let tracks = book(&dir, &[(330.0, 3.0), (550.0, 3.0)]);
    let out = NullOutput::paced(1.0);
    let stats = out.stats();
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let player = Player::start_with_output(tracks, 0.0, 1.0, 100, tx, Box::new(out)).unwrap();
    ev.wait_for(Duration::from_secs(5), |e| matches!(e, Event::Position { book_time } if *book_time >= 0.5));

    player.pause();
    let Event::Paused { book_time } = ev.wait_for(Duration::from_secs(2), |e| matches!(e, Event::Paused { .. })) else {
        unreachable!()
    };
    let p1 = player.position();
    let w1 = stats.frames_written();
    assert!((book_time - p1).abs() < 0.01, "paused at {book_time}, position {p1}");
    assert!(!stats.is_running());
    let during = ev.drain_for(Duration::from_millis(700));
    assert!(positions(&during).is_empty(), "progress while paused: {during:?}");
    assert_eq!(player.position(), p1);
    assert_eq!(stats.frames_written(), w1, "audio written while paused");

    player.resume();
    let Event::Playing { book_time } = ev.wait_for(Duration::from_secs(2), |e| matches!(e, Event::Playing { .. })) else {
        unreachable!()
    };
    assert!((book_time - p1).abs() < 0.01, "resumed at {book_time}, paused at {p1}");
    std::thread::sleep(Duration::from_millis(600));
    let p2 = player.position();
    assert!(p2 > p1 + 0.35 && p2 < p1 + 0.9, "{p1} then {p2}");
    player.close();
}

#[test]
fn seek_lands_where_asked() {
    let _lock = budget_lock();
    let dir = Scratch::new("seek");
    let tracks = book(&dir, &[(330.0, 3.0), (550.0, 3.0)]);
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let player = Player::start_with_output(tracks, 0.0, 1.0, 100, tx, Box::new(NullOutput::paced(1.0))).unwrap();
    ev.wait_for(Duration::from_secs(5), |e| matches!(e, Event::Playing { .. }));

    // Playing: into the second track.
    player.seek(4.2);
    assert_eq!(player.position(), 4.2);
    ev.wait_for(Duration::from_secs(3), |e| *e == Event::TrackChanged { index: 1 });
    let Event::Position { book_time } = ev.wait_for(Duration::from_secs(3), |e| matches!(e, Event::Position { .. })) else {
        unreachable!()
    };
    assert!((4.2..4.2 + 0.6).contains(&book_time), "after a seek to 4.2: {book_time}");

    // Paused: one Position report, then still.
    player.pause();
    ev.wait_for(Duration::from_secs(2), |e| matches!(e, Event::Paused { .. }));
    player.seek(1.0);
    let Event::Position { book_time } = ev.wait_for(Duration::from_secs(2), |e| matches!(e, Event::Position { .. })) else {
        unreachable!()
    };
    assert_eq!(book_time, 1.0);
    assert_eq!(player.position(), 1.0);
    assert!(player.is_paused());

    // Resuming plays from there, back in the first track (the track change and Playing come
    // together, in either order).
    player.resume();
    let (mut playing, mut changed) = (None, false);
    while playing.is_none() || !changed {
        match ev.wait_for(Duration::from_secs(2), |e| matches!(e, Event::Playing { .. } | Event::TrackChanged { .. })) {
            Event::Playing { book_time } => playing = Some(book_time),
            e => changed |= e == Event::TrackChanged { index: 0 },
        }
    }
    let book_time = playing.unwrap();
    assert!((book_time - 1.0).abs() < 0.05, "{book_time}");
    std::thread::sleep(Duration::from_millis(400));
    let p = player.position();
    assert!(p > 1.2 && p < 1.8, "{p}");

    // Seeking past the end ends the book.
    player.seek(100.0);
    assert_eq!(player.position(), 6.0);
    ev.wait_for(Duration::from_secs(3), |e| *e == Event::Ended);
    player.close();
}

#[test]
fn speed_changes_how_fast_the_book_goes() {
    let _lock = budget_lock();
    let dir = Scratch::new("speed");
    let tracks = book(&dir, &[(220.0, 8.0)]);
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let player = Player::start_with_output(tracks, 0.0, 2.0, 100, tx, Box::new(NullOutput::paced(1.0))).unwrap();
    ev.wait_for(Duration::from_secs(5), |e| matches!(e, Event::Playing { .. }));
    std::thread::sleep(Duration::from_millis(300));

    let (t0, p0) = (Instant::now(), player.position());
    std::thread::sleep(Duration::from_millis(1000));
    let rate = (player.position() - p0) / t0.elapsed().as_secs_f64();
    assert!((rate - 2.0).abs() < 0.25, "at 2x the book moved {rate:.2} s per second");

    player.set_speed(1.0);
    std::thread::sleep(Duration::from_millis(300));
    let (t0, p0) = (Instant::now(), player.position());
    std::thread::sleep(Duration::from_millis(1000));
    let rate = (player.position() - p0) / t0.elapsed().as_secs_f64();
    assert!((rate - 1.0).abs() < 0.2, "at 1x the book moved {rate:.2} s per second");
    assert_eq!(player.speed(), 1.0);
    player.set_speed(9.0);
    assert_eq!(player.speed(), 3.0);
    player.close();
}

#[test]
fn volume_scales_the_audio() {
    let _lock = budget_lock();
    let dir = Scratch::new("volume");
    let tracks = book(&dir, &[(220.0, 1.0)]);
    let out = NullOutput::unpaced().recording();
    let stats = out.stats();
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let player = Player::start_with_output(tracks, 0.0, 1.0, 50, tx, Box::new(out)).unwrap();
    ev.wait_for(Duration::from_secs(5), |e| *e == Event::Ended);
    let peak = stats.recorded().iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!((peak - 0.25).abs() < 0.01, "peak {peak} at volume 50 of a 0.5 sine");
    player.close();
}

#[test]
fn replace_source_reopens_at_the_same_point() {
    let _lock = budget_lock();
    let dir = Scratch::new("replace");
    let tracks = book(&dir, &[(330.0, 3.0)]);
    // The same audio under another name: a fresh link to the same file.
    let copy = dir.path("fresh link.wav");
    std::fs::copy(&tracks[0].source, &copy).unwrap();
    let out = NullOutput::paced(2.0).recording();
    let stats = out.stats();
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let player = Player::start_with_output(tracks, 0.0, 1.0, 100, tx, Box::new(out)).unwrap();
    ev.wait_for(Duration::from_secs(5), |e| matches!(e, Event::Position { book_time } if *book_time >= 0.3));
    player.replace_source(0, copy.to_string_lossy().into_owned()).unwrap();
    assert!(player.replace_source(5, "x".into()).is_err());
    ev.wait_for(Duration::from_secs(10), |e| *e == Event::Ended);
    assert!(!ev.events().iter().any(|e| matches!(e, Event::Error { .. })), "{:?}", ev.events());
    let audio = stats.recorded();
    let secs = audio.len() as f64 / RATE as f64;
    assert!((secs - 3.0).abs() < 0.01, "{secs} s: nothing lost or repeated");
    assert!(longest_quiet_run(&audio, 1, 0.01) < (RATE / 1000) as usize);
    player.close();
}

#[test]
fn a_missing_track_stops_playback_with_a_plain_message() {
    let _lock = budget_lock();
    let dir = Scratch::new("missing");
    let mut tracks = book(&dir, &[(330.0, 1.0), (550.0, 1.0)]);
    let good = tracks[1].source.clone();
    tracks[1].source = dir.path("gone.wav").to_string_lossy().into_owned();
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let player = Player::start_with_output(tracks, 0.0, 1.0, 100, tx, Box::new(NullOutput::paced(2.0))).unwrap();
    let fatal = ev.wait_for(Duration::from_secs(10), |e| matches!(e, Event::Error { fatal: true, .. }));
    assert_eq!(fatal, Event::Error { message: "Track 2 could not be found.".into(), fatal: true });
    let Event::Paused { book_time } = ev.wait_for(Duration::from_secs(2), |e| matches!(e, Event::Paused { .. })) else {
        unreachable!()
    };
    // All of the first track was heard before stopping.
    assert!((book_time - 1.0).abs() < 0.05, "stopped at {book_time}");
    assert!(player.is_paused());

    // A fixed source and resume: the book plays on to the end.
    player.replace_source(1, good).unwrap();
    player.resume();
    ev.wait_for(Duration::from_secs(5), |e| *e == Event::TrackChanged { index: 1 });
    ev.wait_for(Duration::from_secs(5), |e| *e == Event::Ended);
    player.close();
}

#[test]
fn a_file_windows_cannot_decode_says_so() {
    let _lock = budget_lock();
    let dir = Scratch::new("junk");
    let junk = dir.path("junk.mp3");
    std::fs::write(&junk, vec![0x5Au8; 64 * 1024]).unwrap();
    let tracks = vec![Track { source: junk.to_string_lossy().into_owned(), start_offset: 0.0, duration: 10.0 }];
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let player = Player::start_with_output(tracks, 0.0, 1.0, 100, tx, Box::new(NullOutput::paced(1.0))).unwrap();
    let e = ev.wait_for(Duration::from_secs(5), |e| matches!(e, Event::Error { .. }));
    assert_eq!(e, Event::Error { message: "Windows cannot decode track 1.".into(), fatal: true });
    player.close();
}

#[test]
fn a_format_change_between_tracks_reopens_the_output() {
    let _lock = budget_lock();
    let dir = Scratch::new("formats");
    let first = dir.path("mono 44k.wav");
    let second = dir.path("stereo 22k.wav");
    write_wav(&first, RATE, 1, RATE as usize, sine(330.0, RATE, 0.5)).unwrap();
    write_wav(&second, 22_050, 2, 22_050, sine(550.0, 22_050, 0.5)).unwrap();
    let tracks = vec![
        Track { source: first.to_string_lossy().into_owned(), start_offset: 0.0, duration: 1.0 },
        Track { source: second.to_string_lossy().into_owned(), start_offset: 1.0, duration: 1.0 },
    ];
    let out = NullOutput::paced(2.0).recording();
    let stats = out.stats();
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let player = Player::start_with_output(tracks, 0.0, 1.5, 100, tx, Box::new(out)).unwrap();
    ev.wait_for(Duration::from_secs(5), |e| *e == Event::TrackChanged { index: 1 });
    ev.wait_for(Duration::from_secs(5), |e| *e == Event::Ended);
    assert!(!ev.events().iter().any(|e| matches!(e, Event::Error { .. })), "{:?}", ev.events());
    assert_eq!(stats.opens(), 2);
    assert_eq!(stats.format(), Some(Format { sample_rate: 22_050, channels: 2 }));
    // One second of each at 1.5x: 44100 / 1.5 mono samples, then 22050 / 1.5 stereo frames.
    let want = (RATE as f64 / 1.5) + 2.0 * (22_050.0 / 1.5);
    let got = stats.recorded().len() as f64;
    assert!((got - want).abs() / want < 0.02, "{got} samples, want {want}");
    assert!((player.position() - 2.0).abs() < 0.05, "{}", player.position());
    player.close();
}

#[test]
fn bad_arguments_are_refused() {
    let (tx, _rx) = channel();
    assert!(Player::start_with_output(vec![], 0.0, 1.0, 100, tx.clone(), Box::new(NullOutput::unpaced())).is_err());
    let t = |start: f64| Track { source: "a.wav".into(), start_offset: start, duration: 1.0 };
    assert!(Player::start_with_output(vec![t(1.0), t(0.0)], 0.0, 1.0, 100, tx.clone(), Box::new(NullOutput::unpaced())).is_err());
    assert!(Player::start_with_output(vec![t(0.0)], f64::NAN, 1.0, 100, tx, Box::new(NullOutput::unpaced())).is_err());
    let shown = format!("{:?}", Track { source: "https://x.test/a.m4b?token=secret".into(), start_offset: 0.0, duration: 1.0 });
    assert!(!shown.contains("secret"), "{shown}");
}

#[test]
fn close_returns_promptly_and_paused_threads_rest() {
    let _lock = budget_lock();
    let dir = Scratch::new("close");
    let tracks = book(&dir, &[(330.0, 30.0)]);
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let player = Player::start_with_output(tracks, 0.0, 1.0, 100, tx, Box::new(NullOutput::paced(1.0))).unwrap();
    ev.wait_for(Duration::from_secs(5), |e| matches!(e, Event::Playing { .. }));

    // Playing at real time costs little: no busy loop while the output is full.
    let playing_cpu = cpu_during(|| ev.drain_for(Duration::from_secs(1)));
    println!("cpu: {} ms in 1 s while playing", playing_cpu.as_millis());
    assert!(playing_cpu < Duration::from_millis(250), "{playing_cpu:?} of CPU in 1 s while playing");

    player.pause();
    ev.wait_for(Duration::from_secs(2), |e| matches!(e, Event::Paused { .. }));
    std::thread::sleep(Duration::from_millis(200));
    // Paused: no events, and the threads sleep (the clock behind this counts in 15.6 ms steps).
    let mut quiet = Vec::new();
    let paused_cpu = cpu_during(|| quiet = ev.drain_for(Duration::from_secs(1)));
    println!("cpu: {} ms in 1 s while paused", paused_cpu.as_millis());
    assert!(quiet.is_empty(), "{quiet:?}");
    assert!(paused_cpu < Duration::from_millis(40), "{paused_cpu:?} of CPU in 1 s while paused");
    let start = Instant::now();
    player.close();
    player.close();
    assert!(start.elapsed() < Duration::from_millis(500), "close took {:?}", start.elapsed());
}

/// A 10-minute 48 kHz stereo book at 3x into an output that takes audio as fast as it comes:
/// decoding plus speed change must run at least 20 times faster than real time (under 30 s for
/// the 600 s of audio). The file is the largest plausible single audiobook part in samples.
#[test]
fn ten_minute_book_at_triple_speed_beats_twenty_times_real_time() {
    let _lock = budget_lock();
    let dir = Scratch::new("budget");
    let rate = 48_000u32;
    let path = dir.path("long.wav");
    write_wav(&path, rate, 2, 600 * rate as usize, common::voice(rate)).unwrap();
    let tracks = vec![Track { source: path.to_string_lossy().into_owned(), start_offset: 0.0, duration: 600.0 }];
    let out = NullOutput::unpaced();
    let stats = out.stats();
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let start = Instant::now();
    let player = Player::start_with_output(tracks, 0.0, 3.0, 100, tx, Box::new(out)).unwrap();
    ev.wait_for(Duration::from_secs(60), |e| *e == Event::Ended);
    let took = start.elapsed();
    let factor = 600.0 / took.as_secs_f64();
    println!("budget: 10 min book at 3x through the player in {:.2} s ({factor:.0}x real time)", took.as_secs_f64());
    let frames = stats.frames_written() as f64;
    let want = 600.0 * rate as f64 / 3.0;
    assert!((frames - want).abs() / want < 0.02, "{frames} frames, want {want}");
    assert!((player.position() - 600.0).abs() < 0.5, "ended at {}", player.position());
    assert!(took < Duration::from_secs(30), "took {took:?}: under 20x real time");
    player.close();
}

/// An output that loses its device on one write (headphones unplugged), then opens again fine.
struct Unplugged {
    inner: NullOutput,
    writes: u32,
    /// Where it lands when opened again after the failure.
    on_default: bool,
}

impl AudioOutput for Unplugged {
    fn open(&mut self, format: Format) -> Result<(), Error> {
        self.inner.open(format)
    }
    fn writable(&mut self) -> Result<usize, Error> {
        self.inner.writable()
    }
    fn queued(&mut self) -> Result<usize, Error> {
        self.inner.queued()
    }
    fn write(&mut self, samples: &[f32]) -> Result<(), Error> {
        self.writes += 1;
        if self.writes == 3 {
            return Err(Error::new(ErrorKind::Output, "The audio device was disconnected."));
        }
        self.inner.write(samples)
    }
    fn start(&mut self) -> Result<(), Error> {
        self.inner.start()
    }
    fn stop(&mut self) -> Result<(), Error> {
        self.inner.stop()
    }
    fn reset(&mut self) -> Result<(), Error> {
        self.inner.reset()
    }
    fn wait(&mut self, wake: &Wake, timeout: Duration) {
        self.inner.wait(wake, timeout)
    }
    fn close(&mut self) {
        self.inner.close()
    }
    fn on_default(&self) -> bool {
        self.on_default
    }
}

#[test]
fn moving_to_another_output_by_itself_is_reported() {
    let _lock = budget_lock();
    let dir = Scratch::new("fellback");
    let tracks = book(&dir, &[(330.0, 3.0)]);
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let out = Unplugged { inner: NullOutput::paced(4.0), writes: 0, on_default: true };
    let player = Player::start_with_output(tracks, 0.0, 1.0, 100, tx, Box::new(out)).unwrap();
    ev.wait_for(Duration::from_secs(5), |e| *e == Event::OutputFellBack { on_default: true });
    // It played on: no error, and the book is heard to its end.
    ev.wait_for(Duration::from_secs(10), |e| *e == Event::Ended);
    assert!(!ev.events().iter().any(|e| matches!(e, Event::Error { .. })), "{:?}", ev.events());
    player.close();
}

/// A stream that failed while its device is still there opens again on that device: the event
/// says it did not move to the default output.
#[test]
fn reopening_on_the_chosen_device_says_it_is_not_on_the_default() {
    let _lock = budget_lock();
    let dir = Scratch::new("fellback-same");
    let tracks = book(&dir, &[(330.0, 3.0)]);
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let out = Unplugged { inner: NullOutput::paced(4.0), writes: 0, on_default: false };
    let player = Player::start_with_output(tracks, 0.0, 1.0, 100, tx, Box::new(out)).unwrap();
    ev.wait_for(Duration::from_secs(5), |e| matches!(e, Event::OutputFellBack { .. }));
    assert!(ev.events().contains(&Event::OutputFellBack { on_default: false }), "{:?}", ev.events());
    player.close();
}

/// What a test does to a [`Wired`] output's device, as Windows would to a WasapiOutput's.
struct Wiring {
    /// Windows' word, waited on beside the player's wake, as a WasapiOutput waits on it.
    word: Wake,
    /// The device went: it never signals again and every call on its stream fails, until the
    /// output opens again (on another device).
    pulled: AtomicBool,
    /// The device goes at the end of its current period, with no word from Windows.
    pulling: AtomicBool,
    /// Windows has a default output to open in place of a device that went.
    default_named: AtomicBool,
    /// That default will not open: another app holds it alone.
    default_refuses: AtomicBool,
    /// Windows said a device changed, since the output last looked.
    heard_device: AtomicBool,
    /// Windows said the default output changed, since the output last looked ...
    heard_default: AtomicBool,
    /// ... and it really is another one now.
    default_moved: AtomicBool,
    /// The stream's own client fails once, the next time it is asked after a word, in a way that may
    /// pass (as an endpoint comes up).
    passing_failure: AtomicBool,
    /// What the state of the stream's endpoint reads (see [`Wiring::endpoint`]), while it is not
    /// pulled.
    endpoint: AtomicU8,
    /// A stream made now opens on the same endpoint: it is there after all, whatever its state read.
    endpoint_there: AtomicBool,
    /// Streams made, while the old one played on, for a stream in doubt.
    doubts: AtomicU32,
    opens: AtomicU32,
    stops: AtomicU32,
    resets: AtomicU32,
}

impl Wiring {
    fn new() -> Arc<Wiring> {
        Arc::new(Wiring {
            word: Wake::new().unwrap(),
            pulled: AtomicBool::new(false),
            pulling: AtomicBool::new(false),
            default_named: AtomicBool::new(true),
            default_refuses: AtomicBool::new(false),
            heard_device: AtomicBool::new(false),
            heard_default: AtomicBool::new(false),
            default_moved: AtomicBool::new(false),
            passing_failure: AtomicBool::new(false),
            endpoint: AtomicU8::new(0),
            endpoint_there: AtomicBool::new(true),
            doubts: AtomicU32::new(0),
            opens: AtomicU32::new(0),
            stops: AtomicU32::new(0),
            resets: AtomicU32::new(0),
        })
    }

    /// The device goes (surprise removal), and Windows says so.
    fn pull(&self) {
        self.pulled.store(true, Ordering::SeqCst);
        self.device_changed();
    }

    /// The device goes with no word from Windows: its signal stops after the period it is in.
    fn pull_quietly(&self) {
        self.pulling.store(true, Ordering::SeqCst);
    }

    /// Windows says a device changed: this one, or any other.
    fn device_changed(&self) {
        self.heard_device.store(true, Ordering::SeqCst);
        self.word.set();
    }

    /// Windows says the default output changed; `really`: another one is the default now.
    fn default_changed(&self, really: bool) {
        if really {
            self.default_moved.store(true, Ordering::SeqCst);
        }
        self.heard_default.store(true, Ordering::SeqCst);
        self.word.set();
    }

    fn opens(&self) -> u32 {
        self.opens.load(Ordering::SeqCst)
    }

    /// What the state of the stream's endpoint reads now.
    fn endpoint(&self) -> EndpointReads {
        match self.endpoint.load(Ordering::SeqCst) {
            0 => EndpointReads::Active,
            1 => EndpointReads::NotActive,
            _ => EndpointReads::Unknown,
        }
    }

    /// The state of the stream's endpoint reads `reads` from now on.
    fn endpoint_reads(&self, reads: EndpointReads) {
        let n = match reads {
            EndpointReads::Active => 0,
            EndpointReads::NotActive => 1,
            EndpointReads::Unknown => 2,
        };
        self.endpoint.store(n, Ordering::SeqCst);
    }

    /// Opens, stops and resets so far.
    fn calls(&self) -> (u32, u32, u32) {
        (self.opens(), self.stops.load(Ordering::SeqCst), self.resets.load(Ordering::SeqCst))
    }
}

/// A paced silent output on a device the test pulls out or moves, through its [`Wiring`]. It
/// signals once a device period (10 ms) while it plays, as a sound card does, and not at all once
/// its device went. Its opens fail as a WasapiOutput's do: with no output found while Windows has
/// named no default, and as in use when another app holds the default alone. On Windows' word that a
/// device changed it judges its stream as a WasapiOutput does ([`after_device_word`]), from what its
/// client answers and what its endpoint reads.
struct Wired {
    inner: NullOutput,
    wiring: Arc<Wiring>,
    running: bool,
    /// The format of the latest open, which a stream on the next default takes on.
    format: Option<Format>,
    /// It plays on Windows' default output, not on a device chosen for it.
    on_default: bool,
}

fn gone() -> Error {
    Error::new(ErrorKind::Output, "The audio output was disconnected.")
}

fn none_found() -> Error {
    Error::new(ErrorKind::NoOutput, "No audio output is available.")
}

fn in_use() -> Error {
    Error::new(ErrorKind::Output, "The audio output is in use by another app.")
}

impl Wired {
    fn check(&self) -> Result<(), Error> {
        if self.wiring.pulled.load(Ordering::SeqCst) {
            return Err(gone());
        }
        Ok(())
    }
}

/// Waits on the player's wake and Windows' word; true when either was set.
fn wait_either(wake: &Wake, word: &Wake, timeout: Duration) -> bool {
    use windows::Win32::Foundation::WAIT_TIMEOUT;
    let handles = [HANDLE(wake.raw()), HANDLE(word.raw())];
    let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
    // SAFETY: both events outlive the wait.
    unsafe { WaitForMultipleObjects(&handles, false, ms) != WAIT_TIMEOUT }
}

impl AudioOutput for Wired {
    fn open(&mut self, format: Format) -> Result<(), Error> {
        let w = &self.wiring;
        w.opens.fetch_add(1, Ordering::SeqCst);
        self.running = false;
        // What was heard before an open is settled by it, as in a WasapiOutput.
        w.heard_device.store(false, Ordering::SeqCst);
        w.heard_default.store(false, Ordering::SeqCst);
        w.default_moved.store(false, Ordering::SeqCst);
        if w.pulled.load(Ordering::SeqCst) {
            if !w.default_named.load(Ordering::SeqCst) {
                return Err(none_found());
            }
            if w.default_refuses.load(Ordering::SeqCst) {
                return Err(in_use());
            }
            // On another device now.
            w.pulled.store(false, Ordering::SeqCst);
        }
        self.format = Some(format);
        self.inner.open(format)
    }
    fn writable(&mut self) -> Result<usize, Error> {
        self.check()?;
        self.inner.writable()
    }
    fn queued(&mut self) -> Result<usize, Error> {
        self.check()?;
        self.inner.queued()
    }
    fn write(&mut self, samples: &[f32]) -> Result<(), Error> {
        self.check()?;
        self.inner.write(samples)
    }
    fn start(&mut self) -> Result<(), Error> {
        self.check()?;
        self.running = true;
        self.inner.start()
    }
    fn stop(&mut self) -> Result<(), Error> {
        self.wiring.stops.fetch_add(1, Ordering::SeqCst);
        self.running = false;
        self.inner.stop()
    }
    fn reset(&mut self) -> Result<(), Error> {
        self.wiring.resets.fetch_add(1, Ordering::SeqCst);
        self.inner.reset()
    }
    fn wait(&mut self, wake: &Wake, timeout: Duration) {
        let w = &self.wiring;
        let deadline = Instant::now() + timeout;
        if self.running && !w.pulled.load(Ordering::SeqCst) {
            if wait_either(wake, &w.word, timeout.min(Duration::from_millis(10))) {
                return;
            }
            // The period passed: the device signals, unless it went meanwhile.
            if w.pulling.swap(false, Ordering::SeqCst) {
                w.pulled.store(true, Ordering::SeqCst);
            }
            if !w.pulled.load(Ordering::SeqCst) {
                return;
            }
        }
        // Stopped, or the device went and never signals: only the wake, Windows' word or the
        // time running out end the wait.
        wait_either(wake, &w.word, deadline.saturating_duration_since(Instant::now()));
    }
    fn moved(&mut self) -> Result<bool, Error> {
        let w = Arc::clone(&self.wiring);
        let device = w.heard_device.swap(false, Ordering::SeqCst);
        let default = w.heard_default.swap(false, Ordering::SeqCst);
        if device {
            let pulled = w.pulled.load(Ordering::SeqCst);
            let stream = if pulled {
                StreamAnswer::DeviceGone
            } else if w.passing_failure.swap(false, Ordering::SeqCst) {
                StreamAnswer::Failed
            } else {
                StreamAnswer::Answers
            };
            let endpoint = if pulled { EndpointReads::NotActive } else { w.endpoint() };
            match after_device_word(stream, endpoint) {
                AfterWord::Lost => return Err(gone()),
                AfterWord::InDoubt => {
                    // A stream is made where the output opens now, while this one plays on.
                    w.doubts.fetch_add(1, Ordering::SeqCst);
                    if !w.endpoint_there.load(Ordering::SeqCst) {
                        // It opens elsewhere, on the default, and takes this one's place.
                        let format = self.format.expect("a stream is open");
                        self.open(format)?;
                        self.on_default = true;
                        return Ok(true);
                    }
                    // On the same endpoint: there after all, and this one plays on.
                }
                AfterWord::PlaysOn => {}
            }
        }
        if default && w.default_moved.swap(false, Ordering::SeqCst) {
            // A stream on the new default takes the old one's place: stopped and empty.
            let format = self.format.expect("a stream is open");
            self.open(format)?;
            return Ok(true);
        }
        Ok(false)
    }
    fn outputs_changed(&mut self) -> bool {
        let w = &self.wiring;
        let device = w.heard_device.swap(false, Ordering::SeqCst);
        w.heard_default.swap(false, Ordering::SeqCst) || device
    }
    fn close(&mut self) {
        self.running = false;
        self.inner.close()
    }
    fn on_default(&self) -> bool {
        self.on_default
    }
}

/// Starts a book of `seconds` on a [`Wired`] output on Windows' default output at real time, and
/// waits until it has played a moment.
fn wired(dir: &Scratch, seconds: f64) -> (Player, Events, Arc<Wiring>) {
    wired_on(dir, seconds, true)
}

/// [`wired`] on the default output, or on a device chosen for it (`on_default` false).
fn wired_on(dir: &Scratch, seconds: f64, on_default: bool) -> (Player, Events, Arc<Wiring>) {
    let tracks = book(dir, &[(330.0, seconds)]);
    let wiring = Wiring::new();
    let out = Wired { inner: NullOutput::paced(1.0), wiring: Arc::clone(&wiring), running: false, format: None, on_default };
    let (tx, rx) = channel();
    let mut ev = Events::new(rx);
    let player = Player::start_with_output(tracks, 0.0, 1.0, 100, tx, Box::new(out)).unwrap();
    ev.wait_for(Duration::from_secs(5), |e| matches!(e, Event::Playing { .. }));
    ev.drain_for(Duration::from_millis(300));
    (player, ev, wiring)
}

/// Waits until the book is heard past `book_time`: it plays on.
fn plays_past(ev: &mut Events, book_time: f64) {
    ev.wait_for(Duration::from_secs(5), |e| matches!(e, Event::Position { book_time: t } if *t > book_time));
}

fn no_errors(ev: &Events) {
    assert!(!ev.events().iter().any(|e| matches!(e, Event::Error { .. } | Event::Paused { .. })), "{:#?}", ev.events());
}

/// A device that goes never signals its stream again. Windows says it went, and that wakes the
/// player: it falls back on the default output then, not when its wait on the output (2 s) runs
/// out, and plays on.
#[test]
fn a_device_that_goes_is_fallen_back_from_as_windows_says_so() {
    let _lock = budget_lock();
    let dir = Scratch::new("pulled");
    let (player, mut ev, wiring) = wired(&dir, 8.0);
    let pulled = Instant::now();
    wiring.pull();
    ev.wait_for(Duration::from_secs(5), |e| *e == Event::OutputFellBack { on_default: true });
    let took = pulled.elapsed();
    println!("budget: a device that went, to playing on the default, in {took:?}");
    assert!(took < Duration::from_millis(250), "fell back after {took:?}");
    assert_eq!(wiring.opens(), 2, "opened once more");
    plays_past(&mut ev, player.position() + 0.3);
    no_errors(&ev);
    player.close();
}

/// With no word from Windows, the wait on the output is still a safety net: the loss is noticed
/// when it runs out.
#[test]
fn a_device_that_goes_with_no_word_is_noticed_when_the_wait_runs_out() {
    let _lock = budget_lock();
    let dir = Scratch::new("pulled-quietly");
    let (player, mut ev, wiring) = wired(&dir, 8.0);
    let pulled = Instant::now();
    wiring.pull_quietly();
    ev.wait_for(Duration::from_secs(6), |e| *e == Event::OutputFellBack { on_default: true });
    let took = pulled.elapsed();
    assert!(took > Duration::from_millis(1500) && took < Duration::from_secs(4), "fell back after {took:?}");
    plays_past(&mut ev, player.position() + 0.3);
    no_errors(&ev);
    player.close();
}

/// Windows' word of a change that is not about the stream (another device, the default named
/// again as the same one, said several times over) costs the player a look: it plays on with no
/// reopen, no stop and nothing said.
#[test]
fn a_word_about_another_change_keeps_playing_with_no_reopen() {
    let _lock = budget_lock();
    let dir = Scratch::new("other-change");
    let (player, mut ev, wiring) = wired(&dir, 8.0);
    let before = wiring.calls();
    let at = player.position();
    for _ in 0..5 {
        wiring.device_changed();
        wiring.default_changed(false);
        std::thread::sleep(Duration::from_millis(20));
    }
    plays_past(&mut ev, at + 0.5);
    assert_eq!(wiring.calls(), before, "(opens, stops, resets) changed");
    assert!(!ev.events().iter().any(|e| matches!(e, Event::OutputFellBack { .. })), "{:#?}", ev.events());
    no_errors(&ev);
    let pos = positions(&ev.events());
    assert!(pos.windows(2).all(|w| w[1] >= w[0]), "{pos:?}");
    player.close();
}

/// A book with no output chosen follows Windows' default: when Windows makes another output the
/// default, the player opens again there at once, at the same place, says nothing (nothing
/// failed) and plays on.
#[test]
fn a_default_that_moves_takes_the_book_along_at_once() {
    let _lock = budget_lock();
    let dir = Scratch::new("default-moved");
    let (player, mut ev, wiring) = wired(&dir, 8.0);
    assert_eq!(wiring.opens(), 1);
    let at = player.position();
    let moved = Instant::now();
    wiring.default_changed(true);
    while wiring.opens() < 2 {
        assert!(moved.elapsed() < Duration::from_secs(2), "never opened again");
        std::thread::sleep(Duration::from_millis(1));
    }
    let took = moved.elapsed();
    println!("budget: the default moved, to opening it, in {took:?}");
    assert!(took < Duration::from_millis(100), "opened again after {took:?}");
    plays_past(&mut ev, at + 0.5);
    assert_eq!(wiring.opens(), 2, "opened once");
    assert!((player.position() - at) < 2.0, "it skipped ahead: {at} to {}", player.position());
    assert!(!ev.events().iter().any(|e| matches!(e, Event::OutputFellBack { .. })), "{:#?}", ev.events());
    no_errors(&ev);
    player.close();
}

/// A device that went may leave Windows a moment behind in naming the next default: the open
/// that fails then is tried again on Windows' next word, and the book plays on, with no error.
#[test]
fn a_lost_output_opens_again_as_windows_names_the_next_default() {
    let _lock = budget_lock();
    let dir = Scratch::new("named-later");
    let (player, mut ev, wiring) = wired(&dir, 8.0);
    wiring.default_named.store(false, Ordering::SeqCst);
    wiring.pull();
    // The open failed, and nothing came of it yet: no fall back, and no error either.
    let meanwhile = ev.drain_for(Duration::from_millis(200));
    assert!(!meanwhile.iter().any(|e| matches!(e, Event::OutputFellBack { .. } | Event::Error { .. })), "{meanwhile:#?}");
    assert!(wiring.opens() >= 2, "not tried at once");
    let named = Instant::now();
    wiring.default_named.store(true, Ordering::SeqCst);
    wiring.default_changed(true);
    ev.wait_for(Duration::from_secs(5), |e| *e == Event::OutputFellBack { on_default: true });
    let took = named.elapsed();
    assert!(took < Duration::from_millis(100), "opened {took:?} after Windows named the default");
    plays_past(&mut ev, player.position() + 0.3);
    no_errors(&ev);
    player.close();
}

/// A lost output Windows names nothing for is tried until the wait runs out, then the book
/// stops on the error, as before.
#[test]
fn a_lost_output_with_nothing_to_open_stops_the_book_when_the_wait_runs_out() {
    let _lock = budget_lock();
    let dir = Scratch::new("nothing-named");
    let (player, mut ev, wiring) = wired(&dir, 8.0);
    wiring.default_named.store(false, Ordering::SeqCst);
    let pulled = Instant::now();
    wiring.pull();
    ev.wait_for(Duration::from_secs(6), |e| matches!(e, Event::Error { fatal: true, .. }));
    let took = pulled.elapsed();
    assert!(took > Duration::from_millis(1500) && took < Duration::from_secs(4), "stopped after {took:?}");
    ev.wait_for(Duration::from_secs(1), |e| matches!(e, Event::Paused { .. }));
    assert!(player.is_paused());
    assert!(!ev.events().iter().any(|e| matches!(e, Event::OutputFellBack { .. })), "{:#?}", ev.events());
    player.close();
}

/// Waits until the output was opened `n` times in all: a lost one is tried at once.
fn opened(wiring: &Wiring, n: u32) {
    let since = Instant::now();
    while wiring.opens() < n {
        assert!(since.elapsed() < Duration::from_millis(500), "opened {} times, not {n}", wiring.opens());
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// While a lost output waits for Windows to name another, a control call wakes the player and
/// opens nothing, and each word from Windows costs one open, whatever it was about. However many
/// come, the book lands on the default once Windows names it within the wait, with no error.
#[test]
fn a_lost_output_waits_out_control_calls_and_words_and_lands_once_the_default_is_named() {
    let _lock = budget_lock();
    let dir = Scratch::new("calls-while-lost");
    let (player, mut ev, wiring) = wired(&dir, 8.0);
    wiring.default_named.store(false, Ordering::SeqCst);
    let pulled = Instant::now();
    wiring.pull();
    // Opened again at once, which failed: Windows has named no default yet.
    opened(&wiring, 2);
    let tried = wiring.opens();
    // Many control calls, each waking the player: none opens the output.
    for i in 0..12 {
        player.set_volume(if i % 2 == 0 { 80 } else { 90 });
        player.set_speed(if i % 2 == 0 { 1.25 } else { 1.0 });
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(wiring.opens(), tried, "a control call opened the output");
    // Words from Windows about other devices: a look each, and an open that fails. Words close
    // together may be one look.
    for _ in 0..4 {
        wiring.device_changed();
        std::thread::sleep(Duration::from_millis(30));
    }
    let looked = wiring.opens() - tried;
    assert!((1..=4).contains(&looked), "{looked} opens for 4 words");
    ev.drain_for(Duration::from_millis(10));
    let said = ev.events();
    assert!(!said.iter().any(|e| matches!(e, Event::OutputFellBack { .. } | Event::Error { .. } | Event::Paused { .. })), "{said:#?}");
    // Windows names the default, well within the wait.
    assert!(pulled.elapsed() < Duration::from_millis(1500), "the calls took {:?}: past the wait", pulled.elapsed());
    let named = Instant::now();
    wiring.default_named.store(true, Ordering::SeqCst);
    wiring.default_changed(true);
    ev.wait_for(Duration::from_secs(5), |e| *e == Event::OutputFellBack { on_default: true });
    let took = named.elapsed();
    assert!(took < Duration::from_millis(100), "opened {took:?} after Windows named the default");
    plays_past(&mut ev, player.position() + 0.3);
    no_errors(&ev);
    assert_eq!((player.volume(), player.speed()), (90, 1.0));
    player.close();
}

/// Windows may name the next default with no word the player hears: the open as the wait runs
/// out finds it, and the book plays on with no error.
#[test]
fn a_default_named_with_no_word_is_found_as_the_wait_runs_out() {
    let _lock = budget_lock();
    let dir = Scratch::new("named-quietly");
    let (player, mut ev, wiring) = wired(&dir, 8.0);
    wiring.default_named.store(false, Ordering::SeqCst);
    let pulled = Instant::now();
    wiring.pull();
    std::thread::sleep(Duration::from_millis(300));
    wiring.default_named.store(true, Ordering::SeqCst);
    let meanwhile = ev.drain_for(Duration::from_millis(900));
    assert!(!meanwhile.iter().any(|e| matches!(e, Event::OutputFellBack { .. } | Event::Error { .. })), "{meanwhile:#?}");
    ev.wait_for(Duration::from_secs(5), |e| *e == Event::OutputFellBack { on_default: true });
    let took = pulled.elapsed();
    assert!(took > Duration::from_millis(1500) && took < Duration::from_secs(4), "opened after {took:?}");
    plays_past(&mut ev, player.position() + 0.3);
    no_errors(&ev);
    player.close();
}

/// A pause while a lost output waits for Windows pauses at once, not when the wait runs out, and
/// says nothing of the output: no error comes, then or later. The resume opens it, says where it
/// landed, and plays on.
#[test]
fn a_pause_while_a_lost_output_waits_pauses_at_once_and_the_resume_opens_it() {
    let _lock = budget_lock();
    let dir = Scratch::new("paused-while-lost");
    let (player, mut ev, wiring) = wired(&dir, 8.0);
    wiring.default_named.store(false, Ordering::SeqCst);
    wiring.pull();
    opened(&wiring, 2);
    let paused = Instant::now();
    player.pause();
    ev.wait_for(Duration::from_secs(3), |e| matches!(e, Event::Paused { .. }));
    let took = paused.elapsed();
    println!("budget: a pause while the output is lost, to Paused, in {took:?}");
    assert!(took < Duration::from_millis(250), "paused after {took:?}");
    assert!(player.is_paused());
    // It stays paused past the wait, and nothing is said: the output is the resume's to open.
    let later = ev.drain_for(Duration::from_millis(2200));
    assert!(later.is_empty(), "{later:#?}");
    let opens = wiring.opens();
    // Windows names a default meanwhile.
    wiring.default_named.store(true, Ordering::SeqCst);
    let resumed = Instant::now();
    player.resume();
    ev.wait_for(Duration::from_secs(2), |e| *e == Event::OutputFellBack { on_default: true });
    ev.wait_for(Duration::from_secs(2), |e| matches!(e, Event::Playing { .. }));
    let took = resumed.elapsed();
    assert!(took < Duration::from_millis(250), "playing {took:?} after the resume");
    assert_eq!(wiring.opens(), opens + 1, "opened once, on the resume");
    plays_past(&mut ev, player.position() + 0.3);
    assert!(!ev.events().iter().any(|e| matches!(e, Event::Error { .. })), "{:#?}", ev.events());
    player.close();
}

/// An open no word from Windows can fix (another app holds the default alone) stops the book at
/// once with the error, not when the wait runs out.
#[test]
fn a_lost_output_whose_default_another_app_holds_stops_the_book_at_once() {
    let _lock = budget_lock();
    let dir = Scratch::new("default-held");
    let (player, mut ev, wiring) = wired(&dir, 8.0);
    wiring.default_refuses.store(true, Ordering::SeqCst);
    let pulled = Instant::now();
    wiring.pull();
    ev.wait_for(Duration::from_secs(3), |e| matches!(e, Event::Error { fatal: true, .. }));
    let took = pulled.elapsed();
    assert!(took < Duration::from_millis(250), "stopped after {took:?}");
    ev.wait_for(Duration::from_secs(1), |e| matches!(e, Event::Paused { .. }));
    assert!(player.is_paused());
    assert_eq!(wiring.opens(), 2, "tried once, at once");
    assert!(!ev.events().iter().any(|e| matches!(e, Event::OutputFellBack { .. })), "{:#?}", ev.events());
    player.close();
}

/// Windows says several words as an endpoint comes up (the chosen device back, or turned on again,
/// as the book moves to it). A stream that plays there is never judged lost on one of them while its
/// endpoint is active: its client failing once in a way that may pass, or its endpoint's state not
/// read, leaves it playing, with no reopen, nothing said and no wait. Before, such a word had the
/// stream opened again, and an open that met the endpoint still coming up waited up to the
/// output's whole wait (2 s) for a word that never came: about 2 s of the book went unheard.
#[test]
fn a_word_as_the_endpoint_comes_up_never_judges_a_healthy_stream_lost() {
    let _lock = budget_lock();
    for case in ["a failure that may pass", "its endpoint not read", "both, said over"] {
        let dir = Scratch::new("endpoint-comes-up");
        let (player, mut ev, wiring) = wired_on(&dir, 8.0, false);
        let before = wiring.calls();
        let at = player.position();
        let said = Instant::now();
        match case {
            "a failure that may pass" => {
                wiring.passing_failure.store(true, Ordering::SeqCst);
                wiring.device_changed();
            }
            "its endpoint not read" => {
                wiring.endpoint_reads(EndpointReads::Unknown);
                wiring.device_changed();
            }
            _ => {
                wiring.endpoint_reads(EndpointReads::Unknown);
                for _ in 0..3 {
                    wiring.passing_failure.store(true, Ordering::SeqCst);
                    wiring.device_changed();
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
        plays_past(&mut ev, at + 0.5);
        let took = said.elapsed();
        println!("budget: {case}: half a second of the book heard {took:?} after the word");
        assert!(took < Duration::from_millis(1200), "{case}: it stalled ({took:?} to play half a second)");
        assert_eq!(wiring.calls(), before, "{case}: (opens, stops, resets) changed");
        assert!(!ev.events().iter().any(|e| matches!(e, Event::OutputFellBack { .. })), "{case}: {:#?}", ev.events());
        no_errors(&ev);
        let pos = positions(&ev.events());
        assert!(pos.windows(2).all(|w| w[1] >= w[0]), "{case}: {pos:?}");
        player.close();
    }
}

/// A stream on a chosen device whose endpoint reads as gone while the stream still answers: a stream
/// is made where the output opens now, while it plays on. Opened on the same endpoint (it is there
/// after all), the old stream plays on, with nothing said. Opened elsewhere (the device went, and
/// Windows said so before the stream was cut off), the book falls back on the default at once and
/// says so, with no error.
#[test]
fn a_stream_whose_endpoint_reads_gone_while_it_answers_moves_only_to_one_that_opens_elsewhere() {
    let _lock = budget_lock();
    for there in [true, false] {
        let dir = Scratch::new("endpoint-in-doubt");
        let (player, mut ev, wiring) = wired_on(&dir, 8.0, false);
        let opens = wiring.opens();
        wiring.endpoint_there.store(there, Ordering::SeqCst);
        wiring.endpoint_reads(EndpointReads::NotActive);
        let said = Instant::now();
        wiring.device_changed();
        if there {
            plays_past(&mut ev, player.position() + 0.5);
            assert_eq!(wiring.opens(), opens, "the old stream plays on");
            assert!(!ev.events().iter().any(|e| matches!(e, Event::OutputFellBack { .. })), "{:#?}", ev.events());
        } else {
            ev.wait_for(Duration::from_secs(3), |e| *e == Event::OutputFellBack { on_default: true });
            let took = said.elapsed();
            assert!(took < Duration::from_millis(250), "fell back after {took:?}");
            assert_eq!(wiring.opens(), opens + 1, "opened once, on the default");
            plays_past(&mut ev, player.position() + 0.3);
        }
        assert_eq!(wiring.doubts.load(Ordering::SeqCst), 1, "there: {there}");
        no_errors(&ev);
        player.close();
    }
}
