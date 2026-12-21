//! The player service: playing, pausing, resuming, seeking, speed and volume, the usual rules for
//! chapters and skips, the speakers going to whichever plugin played last, a long pause letting
//! go of the device, and a book of 500 local files starting within its budget.
//!
//! Silent outputs stand in for the sound card: `NullOutput::paced(1.0)` plays in real time, and
//! `unpaced()` takes everything at once (so the book player never reports it playing). The WAV
//! files are silence, written by each test.

use prestissimo_bookplayer::{AudioOutput, Error, ErrorKind, Format, NullOutput, Wake};
use prestissimo_plugin::{ChapterSpec, PlayRequest, PlayerCommand, PlayerEvent, TrackSpec, TransportCommand};
use prestissimo_pluginhost::{PlayerService, RELEASE_AFTER};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A WAV file of silence at 8 kHz, mono, 16-bit.
fn wav(seconds: u32) -> Vec<u8> {
    let rate = 8000u32;
    let data = rate * 2 * seconds;
    let mut v = Vec::new();
    v.extend(b"RIFF");
    v.extend((36 + data).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(rate.to_le_bytes());
    v.extend((rate * 2).to_le_bytes());
    v.extend(2u16.to_le_bytes());
    v.extend(16u16.to_le_bytes());
    v.extend(b"data");
    v.extend(data.to_le_bytes());
    v.extend(std::iter::repeat_n(0u8, data as usize));
    v
}

/// A folder of its own for one test, under cargo's target folder.
fn folder(name: &str) -> PathBuf {
    let dir = std::path::absolute(env!("CARGO_TARGET_TMPDIR")).expect("an absolute temp folder").join("pluginhost-player").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `count` WAV files of `seconds` each in `dir`, as one timeline.
fn tracks(dir: &Path, count: usize, seconds: u32) -> Vec<TrackSpec> {
    let audio = wav(seconds);
    (0..count)
        .map(|i| {
            let path = dir.join(format!("part {i:03}.wav"));
            std::fs::write(&path, &audio).unwrap();
            TrackSpec { source: path.to_string_lossy().into_owned(), start: i as f64 * seconds as f64, length: seconds as f64 }
        })
        .collect()
}

fn request(tracks: Vec<TrackSpec>, title: &str) -> PlayRequest {
    PlayRequest { tracks, title: title.into(), author: "An Author".into(), ..PlayRequest::default() }
}

/// What the service told each plugin, in order.
struct Heard(Receiver<(usize, PlayerEvent)>, Vec<(usize, PlayerEvent)>);

impl Heard {
    /// Waits for plugin `plugin` to hear an event that matches.
    fn until(&mut self, plugin: usize, within: Duration, what: impl Fn(&PlayerEvent) -> bool) -> PlayerEvent {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.0.recv_timeout(left) {
                Ok((p, event)) => {
                    self.1.push((p, event.clone()));
                    if p == plugin && what(&event) {
                        return event;
                    }
                }
                Err(_) => panic!("plugin {plugin} never heard it; heard so far: {:?}", self.1),
            }
        }
    }

    /// Everything heard within `d`.
    fn for_a_while(&mut self, d: Duration) -> Vec<(usize, PlayerEvent)> {
        let deadline = Instant::now() + d;
        let mut got = Vec::new();
        while let Ok(e) = self.0.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            self.1.push(e.clone());
            got.push(e);
        }
        got
    }
}

type Outputs = Arc<dyn Fn(Option<&str>) -> Box<dyn AudioOutput> + Send + Sync>;

fn service(output: Outputs) -> (PlayerService, Heard) {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let service = PlayerService::new(output, move |plugin, event| {
        let _ = tx.lock().unwrap().send((plugin, event));
    });
    (service, Heard(rx, Vec::new()))
}

fn paced() -> Outputs {
    Arc::new(|_| Box::new(NullOutput::paced(1.0)) as Box<dyn AudioOutput>)
}

fn unpaced() -> Outputs {
    Arc::new(|_| Box::new(NullOutput::unpaced()) as Box<dyn AudioOutput>)
}

/// Held by the tests that measure time, so none of them shares the CPU with another.
fn budget_lock() -> std::sync::MutexGuard<'static, ()> {
    static BUDGET: Mutex<()> = Mutex::new(());
    BUDGET.lock().unwrap_or_else(|e| e.into_inner())
}

fn near(a: f64, b: f64, by: f64) -> bool {
    (a - b).abs() <= by
}

#[test]
fn play_pause_resume_seek_speed_and_volume_send_their_events() {
    let dir = folder("controls");
    let (player, mut heard) = service(paced());
    player.play(0, request(tracks(&dir, 1, 10), "A Book")).unwrap();
    assert_eq!(player.holder(), Some(0));
    assert_eq!(heard.until(0, Duration::from_secs(5), |e| matches!(e, PlayerEvent::Track { .. })), PlayerEvent::Track { index: 0 });
    let PlayerEvent::Playing { at } = heard.until(0, Duration::from_secs(5), |e| matches!(e, PlayerEvent::Playing { .. })) else { unreachable!() };
    assert!(near(at, 0.0, 0.5), "{at}");
    let (_, now) = player.now().unwrap();
    assert!(now.playing && now.title == "A Book" && now.author == "An Author", "{now:?}");

    player.command(0, PlayerCommand::Pause).unwrap();
    assert!(!player.now().unwrap().1.playing, "paused as soon as Pause returns");
    heard.until(0, Duration::from_secs(2), |e| matches!(e, PlayerEvent::Paused { .. }));
    player.command(0, PlayerCommand::Resume).unwrap();
    assert!(player.now().unwrap().1.playing);
    heard.until(0, Duration::from_secs(2), |e| matches!(e, PlayerEvent::Playing { .. }));

    player.command(0, PlayerCommand::Seek(5.0)).unwrap();
    assert!(near(player.position(0).unwrap(), 5.0, 0.5), "{:?}", player.position(0));
    let PlayerEvent::Position { at } = heard.until(0, Duration::from_secs(2), |e| matches!(e, PlayerEvent::Position { at } if *at >= 4.9)) else { unreachable!() };
    assert!(near(at, 5.0, 1.0), "{at}");

    // The speed is in the state as soon as the command returns (its event is below). The volume
    // is the player's: a plugin's own command sets nothing.
    player.command(0, PlayerCommand::Speed(1.5)).unwrap();
    player.command(0, PlayerCommand::Volume(40)).unwrap();
    let (_, now) = player.now().unwrap();
    assert_eq!((now.speed, now.volume), (1.5, 100));
    player.command(0, PlayerCommand::Speed(9.0)).unwrap();
    assert_eq!(player.now().unwrap().1.speed, 3.0, "the fastest speed");

    // Another plugin's commands are refused; this one's position is its own.
    assert!(player.command(1, PlayerCommand::Pause).is_err());
    assert_eq!(player.position(1), None);

    player.command(0, PlayerCommand::Stop).unwrap();
    heard.until(0, Duration::from_secs(2), |e| matches!(e, PlayerEvent::Stopped { .. }));
    assert_eq!(player.holder(), None);
    assert!(player.now().is_none());
    assert!(player.command(0, PlayerCommand::Resume).is_err(), "nothing to resume");
}

/// The plugin hears each change of speed once, clamped, whether it asked for it or the transport
/// made it, and each change of the player's volume once, whoever changed it.
#[test]
fn speed_and_volume_changes_send_their_events_whoever_made_them() {
    let dir = folder("speed_volume_events");
    let (player, mut heard) = service(paced());
    player.play(0, request(tracks(&dir, 1, 10), "A Book")).unwrap();
    heard.until(0, Duration::from_secs(5), |e| matches!(e, PlayerEvent::Playing { .. }));
    player.command(0, PlayerCommand::Pause).unwrap();
    heard.until(0, Duration::from_secs(2), |e| matches!(e, PlayerEvent::Paused { .. }));

    player.command(0, PlayerCommand::Speed(1.5)).unwrap();
    player.set_volume(40);
    // No change: nothing to tell. The plugin's own volume commands set nothing.
    player.command(0, PlayerCommand::Speed(1.5)).unwrap();
    player.set_volume(40);
    player.command(0, PlayerCommand::Volume(90)).unwrap();
    player.transport(TransportCommand::Volume(90)).unwrap();
    // Past the fastest: told as the fastest.
    player.command(0, PlayerCommand::Speed(9.0)).unwrap();
    player.command(0, PlayerCommand::Speed(3.0)).unwrap();
    player.set_volume(100);
    player.set_volume(250);
    let told: Vec<PlayerEvent> = heard.for_a_while(Duration::from_millis(300)).into_iter().map(|(_, e)| e).filter(|e| matches!(e, PlayerEvent::Speed { .. } | PlayerEvent::Volume { .. })).collect();
    assert_eq!(
        told,
        [PlayerEvent::Speed { speed: 1.5 }, PlayerEvent::Volume { volume: 40 }, PlayerEvent::Speed { speed: 3.0 }, PlayerEvent::Volume { volume: 100 }],
        "each change once, clamped"
    );
    assert!(heard.1.iter().all(|(p, _)| *p == 0));
    player.command(0, PlayerCommand::Stop).unwrap();
}

#[test]
fn a_request_that_cannot_play_is_refused_at_once_without_naming_its_source() {
    let dir = folder("refused");
    let (player, _heard) = service(unpaced());
    assert!(player.play(0, request(Vec::new(), "Nothing")).is_err());
    let missing = TrackSpec { source: dir.join("not here.wav").to_string_lossy().into_owned(), start: 0.0, length: 1.0 };
    let why = player.play(0, request(vec![missing], "Missing")).unwrap_err();
    assert!(why.contains("Track 1") && !why.contains("not here"), "{why}");
    let relative = TrackSpec { source: "book.wav".into(), start: 0.0, length: 1.0 };
    assert!(player.play(0, request(vec![relative], "Relative")).is_err());
    let mut out_of_order = tracks(&dir, 2, 1);
    out_of_order.swap(0, 1);
    assert!(player.play(0, request(out_of_order, "Out of order")).is_err());
    assert_eq!(player.holder(), None);
}

/// Four chapters of 100 seconds, one file each, paused so each move lands exactly.
fn chaptered(player: &PlayerService, heard: &mut Heard, dir: &Path) {
    let chapters = (0..4).map(|i| ChapterSpec { title: format!("Chapter {}", i + 1), start: i as f64 * 100.0, end: (i + 1) as f64 * 100.0 }).collect();
    let request = PlayRequest { chapters, back_secs: 10.0, forward_secs: 30.0, ..request(tracks(dir, 4, 100), "Chapters") };
    player.play(0, request).unwrap();
    heard.until(0, Duration::from_secs(5), |e| matches!(e, PlayerEvent::Playing { .. }));
    player.command(0, PlayerCommand::Pause).unwrap();
}

#[test]
fn chapters_follow_the_usual_rules_for_next_previous_back_and_forward() {
    let dir = folder("chapters");
    let (player, mut heard) = service(paced());
    chaptered(&player, &mut heard, &dir);
    let at = |to: f64| {
        player.command(0, PlayerCommand::Seek(to)).unwrap();
    };
    let position = || player.position(0).unwrap();
    let transport = |c: TransportCommand| player.transport(c).unwrap();

    // The cases of the Audiobooks worker's own rules.
    at(150.0);
    transport(TransportCommand::Next);
    assert!(near(position(), 200.0, 0.01), "the next chapter's start: {}", position());
    at(399.0);
    transport(TransportCommand::Next);
    assert!(near(position(), 399.0, 0.01), "no chapter after the last: {}", position());
    at(150.0);
    transport(TransportCommand::Previous);
    assert!(near(position(), 100.0, 0.01), "back to the start of this chapter: {}", position());
    at(101.0);
    transport(TransportCommand::Previous);
    assert!(near(position(), 0.0, 0.01), "within its first seconds: the one before: {}", position());
    at(1.0);
    transport(TransportCommand::Previous);
    assert!(near(position(), 0.0, 0.01), "{}", position());

    // Back and Forward skip what the request says.
    at(150.0);
    transport(TransportCommand::Back);
    assert!(near(position(), 140.0, 0.01), "{}", position());
    transport(TransportCommand::Forward);
    assert!(near(position(), 170.0, 0.01), "{}", position());
    at(5.0);
    transport(TransportCommand::Back);
    assert!(near(position(), 0.0, 0.01), "never before the start: {}", position());

    // Seek is into the chapter heard, as the now-playing line counts it.
    at(250.0);
    transport(TransportCommand::Seek(20.0));
    assert!(near(position(), 220.0, 0.01), "{}", position());
    let (_, now) = player.now().unwrap();
    assert_eq!(now.chapter.as_deref(), Some("Chapter 3"));
    assert!(near(now.chapter_start, 200.0, 0.01) && near(now.chapter_length, 100.0, 0.01) && near(now.length, 400.0, 0.01), "{now:?}");

    // Play, Pause and PlayPause; Volume.
    transport(TransportCommand::PlayPause);
    assert!(player.now().unwrap().1.playing);
    transport(TransportCommand::Pause);
    assert!(!player.now().unwrap().1.playing);
    transport(TransportCommand::Play);
    assert!(player.now().unwrap().1.playing);
    // The transport's volume sets nothing: the volume is the player's.
    transport(TransportCommand::Volume(25));
    assert_eq!(player.now().unwrap().1.volume, 100);
    player.set_volume(25);
    assert_eq!(player.now().unwrap().1.volume, 25);
    player.command(0, PlayerCommand::Stop).unwrap();
    assert!(player.transport(TransportCommand::Play).is_err(), "nothing plays");
}

#[test]
fn a_second_plugin_playing_stops_the_first_with_a_stopped_event() {
    let dir = folder("second");
    let (player, mut heard) = service(paced());
    let book = tracks(&dir, 1, 10);
    player.play(1, request(book.clone(), "First")).unwrap();
    heard.until(1, Duration::from_secs(5), |e| matches!(e, PlayerEvent::Playing { .. }));
    player.play(2, request(book, "Second")).unwrap();
    assert_eq!(player.holder(), Some(2));
    heard.until(1, Duration::from_secs(2), |e| matches!(e, PlayerEvent::Stopped { .. }));
    heard.until(2, Duration::from_secs(5), |e| matches!(e, PlayerEvent::Playing { .. }));
    assert_eq!(player.now().map(|(p, n)| (p, n.title)), Some((2, "Second".into())));
    assert!(player.command(1, PlayerCommand::Resume).is_err(), "the first has nothing to play now");
    assert_eq!(player.position(1), None);
    // The first hears nothing more from the player it had.
    let later = heard.for_a_while(Duration::from_millis(400));
    assert!(later.iter().all(|(p, _)| *p == 2), "{later:?}");
    player.command(2, PlayerCommand::Stop).unwrap();
}

/// An output that counts how often it is made and closed.
struct Counted {
    inner: NullOutput,
    closes: Arc<AtomicUsize>,
}

impl AudioOutput for Counted {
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
        self.closes.fetch_add(1, Ordering::SeqCst);
        self.inner.close()
    }
}

#[test]
fn a_paused_book_closes_its_stream_after_ten_minutes_and_plays_on() {
    assert_eq!(RELEASE_AFTER, Duration::from_secs(10 * 60));
    let dir = folder("release");
    let (made, closes) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let output: Outputs = {
        let (made, closes) = (Arc::clone(&made), Arc::clone(&closes));
        Arc::new(move |_| {
            made.fetch_add(1, Ordering::SeqCst);
            Box::new(Counted { inner: NullOutput::paced(1.0), closes: Arc::clone(&closes) }) as Box<dyn AudioOutput>
        })
    };
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let limit = Duration::from_millis(300);
    let player = PlayerService::new(output, move |plugin, event| {
        let _ = tx.lock().unwrap().send((plugin, event));
    })
    .release_after(limit);
    let mut heard = Heard(rx, Vec::new());

    player.play(0, request(tracks(&dir, 1, 10), "Paused long")).unwrap();
    heard.until(0, Duration::from_secs(5), |e| matches!(e, PlayerEvent::Playing { .. }));
    player.command(0, PlayerCommand::Seek(4.0)).unwrap();
    player.command(0, PlayerCommand::Pause).unwrap();
    heard.until(0, Duration::from_secs(2), |e| matches!(e, PlayerEvent::Paused { .. }));
    let paused_at = player.position(0).unwrap();

    // The limit passes: the device stream closes, and the plugin hears nothing of it.
    let deadline = Instant::now() + Duration::from_secs(3);
    while closes.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "the stream never closed");
        std::thread::sleep(Duration::from_millis(10));
    }
    let quiet = heard.for_a_while(limit);
    assert!(quiet.iter().all(|(_, e)| matches!(e, PlayerEvent::Position { .. })), "{quiet:?}");
    assert_eq!(player.holder(), Some(0), "the book is still the plugin's");
    let (_, now) = player.now().unwrap();
    assert!(!now.playing && near(now.position, paused_at, 0.01), "{now:?}");
    assert!(near(player.position(0).unwrap(), paused_at, 0.01));

    // Resume opens a new stream and plays on from the same place.
    player.command(0, PlayerCommand::Resume).unwrap();
    let PlayerEvent::Playing { at } = heard.until(0, Duration::from_secs(5), |e| matches!(e, PlayerEvent::Playing { .. })) else { unreachable!() };
    assert!(near(at, paused_at, 0.5), "{at} against {paused_at}");
    assert_eq!(made.load(Ordering::SeqCst), 2);
    let after = heard.for_a_while(Duration::from_millis(300));
    assert!(!after.iter().any(|(_, e)| matches!(e, PlayerEvent::Track { .. })), "the same track is not announced again: {after:?}");
    player.command(0, PlayerCommand::Stop).unwrap();
}

#[test]
fn a_request_of_500_local_tracks_starts_within_budget() {
    let dir = folder("five_hundred");
    let book = tracks(&dir, 500, 1);
    let _budget = budget_lock();
    // Paced: an unpaced output plays each write at once, so nothing is ever heard as playing.
    let (player, mut heard) = service(paced());
    let started = Instant::now();
    player.play(0, request(book, "Five hundred")).unwrap();
    let resolved = started.elapsed();
    heard.until(0, Duration::from_secs(5), |e| matches!(e, PlayerEvent::Playing { .. }));
    let playing = started.elapsed();
    println!("500 local tracks: resolved and handed to the player in {:.2} ms, the first Playing after {:.1} ms", resolved.as_secs_f64() * 1000.0, playing.as_secs_f64() * 1000.0);
    assert!(resolved < Duration::from_millis(50), "{resolved:?}");
    assert_eq!(player.now().unwrap().1.length, 500.0);
    player.command(0, PlayerCommand::Stop).unwrap();
}

/// One file with two chapters, played on from the first into the second: the place moving into
/// the second is news, told to watchers and to `changed_by` as it happens (no other event comes:
/// there is one track and it plays on), not at the end.
#[test]
fn moving_into_the_next_chapter_is_told_as_it_happens() {
    let dir = folder("chapter_moves");
    let (tx, log) = channel::<String>();
    let tx = Arc::new(Mutex::new(tx));
    let say = move |line: String| {
        let _ = tx.lock().unwrap().send(line);
    };
    let (on_event, on_change, on_watch) = (say.clone(), say.clone(), say);
    let player = PlayerService::new(paced(), move |_, event| {
        let kind = match event {
            PlayerEvent::Position { .. } => "position",
            PlayerEvent::Playing { .. } => "playing",
            _ => "other",
        };
        on_event(format!("event {kind}"));
    })
    .changed_by(move |_| on_change("changed".into()))
    .watched_by(move |_, now, state| on_watch(format!("watched {} {state:?} at {:.2}", now.chapter.unwrap_or_default(), now.position)));
    let chapters = vec![ChapterSpec { title: "One".into(), start: 0.0, end: 1.0 }, ChapterSpec { title: "Two".into(), start: 1.0, end: 4.0 }];
    let started = Instant::now();
    player.play(0, PlayRequest { chapters, at: 0.5, ..request(tracks(&dir, 1, 4), "Chapters") }).unwrap();
    let mut lines = Vec::new();
    let deadline = started + Duration::from_secs(5);
    while !lines.last().is_some_and(|l: &String| l.starts_with("watched Two")) {
        let left = deadline.saturating_duration_since(Instant::now());
        lines.push(log.recv_timeout(left).unwrap_or_else(|_| panic!("never told of chapter Two: {lines:?}")));
    }
    let took = started.elapsed();
    let n = lines.len();
    assert!(lines[n - 1].starts_with("watched Two Playing"), "told as it plays on: {lines:?}");
    assert_eq!(lines[n - 3..n - 1], ["event position", "changed"], "a place in the new chapter carried it: {lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("watched One Playing")), "{lines:?}");
    assert!(took < Duration::from_millis(2_500), "told at the crossing, not at the end: {took:?}");
    // Within a chapter, the place as it moves is no news.
    std::thread::sleep(Duration::from_millis(600));
    let later: Vec<String> = log.try_iter().collect();
    assert!(later.iter().all(|l| l == "event position"), "{later:?}");
    player.command(0, PlayerCommand::Stop).unwrap();
}

/// A track without a length plays from its start, but nothing can place it elsewhere: a request
/// starting partway, or of several tracks, without lengths is refused, and a skip or a seek
/// leaves the place as it is rather than starting the track again.
#[test]
fn a_track_without_a_length_plays_from_its_start_and_a_skip_never_starts_it_again() {
    let dir = folder("no_length");
    let (player, mut heard) = service(paced());
    let mut track = tracks(&dir, 1, 10).remove(0);
    track.length = 0.0;
    let why = player.play(0, PlayRequest { at: 5400.0, ..request(vec![track.clone()], "Resumed") }).unwrap_err();
    assert!(why.contains("length"), "{why}");
    let mut two = tracks(&dir, 2, 10);
    two[1].length = 0.0;
    let why = player.play(0, request(two, "Two")).unwrap_err();
    assert!(why.contains("Track 2") && why.contains("length"), "{why}");
    assert_eq!(player.holder(), None);

    player.play(0, request(vec![track], "From the start")).unwrap();
    heard.until(0, Duration::from_secs(5), |e| matches!(e, PlayerEvent::Playing { .. }));
    std::thread::sleep(Duration::from_millis(400));
    player.command(0, PlayerCommand::Pause).unwrap();
    let at = player.position(0).unwrap();
    assert!(at > 0.2, "{at}");
    player.transport(TransportCommand::Forward).unwrap();
    player.command(0, PlayerCommand::Seek(100.0)).unwrap();
    let after = player.position(0).unwrap();
    assert!(near(after, at, 0.05), "a seek it cannot make leaves the place: {after} against {at}");
    player.transport(TransportCommand::Previous).unwrap();
    assert!(near(player.position(0).unwrap(), 0.0, 0.01), "back to the start still works: {:?}", player.position(0));
    player.command(0, PlayerCommand::Stop).unwrap();
}

/// The volume is one for every source: set before a book starts, it starts at it, and a request's
/// own volume is ignored.
#[test]
fn the_players_volume_applies_to_every_book_and_a_requests_own_is_ignored() {
    let dir = folder("master_volume");
    let (player, _heard) = service(paced());
    player.set_volume(30);
    let mut req = request(tracks(&dir, 1, 10), "A Book");
    req.volume = 90;
    player.play(0, req).unwrap();
    assert_eq!(player.now().unwrap().1.volume, 30);
    player.set_volume(0);
    assert_eq!(player.now().unwrap().1.volume, 0, "mute is volume 0");
    player.set_volume(55);
    // Another plugin's book plays at it too.
    player.play(1, request(tracks(&dir, 1, 10), "Another")).unwrap();
    assert_eq!(player.now().unwrap().1.volume, 55);
    player.command(1, PlayerCommand::Stop).unwrap();
}

/// The output chosen is the one every new player opens, and a book playing moves to it at once,
/// at the same place.
#[test]
fn a_chosen_output_is_opened_by_each_player_and_a_playing_book_moves_to_it() {
    let dir = folder("output_choice");
    let asked: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let output: Outputs = {
        let asked = Arc::clone(&asked);
        Arc::new(move |device| {
            asked.lock().unwrap().push(device.map(str::to_owned));
            Box::new(NullOutput::paced(1.0)) as Box<dyn AudioOutput>
        })
    };
    let (player, _heard) = service(output);
    player.play(0, request(tracks(&dir, 1, 20), "A Book")).unwrap();
    player.command(0, PlayerCommand::Seek(8.0)).unwrap();
    assert_eq!(asked.lock().unwrap().clone(), [None], "the default first");
    player.set_output(Some("{endpoint-1}".into())).unwrap();
    assert_eq!(asked.lock().unwrap().last().cloned(), Some(Some("{endpoint-1}".to_string())), "a new player on the chosen output");
    assert!(player.now().unwrap().1.playing, "it plays on");
    assert!(player.position(0).unwrap() >= 7.0, "from the same place: {:?}", player.position(0));
    // The same output again is no change.
    let n = asked.lock().unwrap().len();
    player.set_output(Some("{endpoint-1}".into())).unwrap();
    assert_eq!(asked.lock().unwrap().len(), n);
    // A paused book opens the output when it resumes.
    player.command(0, PlayerCommand::Pause).unwrap();
    player.set_output(None).unwrap();
    assert_eq!(asked.lock().unwrap().len(), n, "nothing opens while paused");
    player.command(0, PlayerCommand::Resume).unwrap();
    assert_eq!(asked.lock().unwrap().last().cloned(), Some(None), "back on the default");
    assert!(player.now().unwrap().1.playing);
    player.command(0, PlayerCommand::Stop).unwrap();
}

/// An output that loses its device on its third write, then plays on (as the default one).
struct Unplugged {
    inner: NullOutput,
    writes: u32,
    /// Where it lands when opened again after the failure: on the default output, or on the
    /// chosen device (which is still there).
    on_default: bool,
    /// How many times it was opened.
    opens: Arc<AtomicUsize>,
}

impl AudioOutput for Unplugged {
    fn open(&mut self, format: Format) -> Result<(), Error> {
        self.opens.fetch_add(1, Ordering::SeqCst);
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

/// A book that moves to another output by itself is reported to the harness (through the change
/// hook, then once through `take_output_fallback`), so it can look at the outputs and say so.
#[test]
fn a_book_that_moves_to_another_output_by_itself_is_reported_once() {
    let dir = folder("fell_back");
    let (tx, changes) = channel::<usize>();
    let tx = Mutex::new(tx);
    let output: Outputs = Arc::new(|_| Box::new(Unplugged { inner: NullOutput::paced(2.0), writes: 0, on_default: true, opens: Arc::default() }) as Box<dyn AudioOutput>);
    let player = PlayerService::new(output, |_, _| {}).changed_by(move |plugin| {
        let _ = tx.lock().unwrap().send(plugin);
    });
    assert!(!player.take_output_fallback());
    player.play(0, request(tracks(&dir, 1, 4), "Moved")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !player.take_output_fallback() {
        assert!(Instant::now() < deadline, "never reported");
        let _ = changes.recv_timeout(Duration::from_millis(100));
    }
    assert!(!player.take_output_fallback(), "asking clears it");
    player.command(0, PlayerCommand::Stop).unwrap();
}

/// A book that fell back to the default output by itself is on it already: the harness then
/// choosing the default for it opens no second player (a second gap).
#[test]
fn a_book_that_fell_back_by_itself_is_not_restarted_when_the_default_is_chosen() {
    let dir = folder("fell_back_no_restart");
    let opened = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&opened);
    let output: Outputs = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Box::new(Unplugged { inner: NullOutput::paced(2.0), writes: 0, on_default: true, opens: Arc::default() }) as Box<dyn AudioOutput>
    });
    let player = PlayerService::new(output, |_, _| {});
    player.set_output(Some("{headphones}".into())).unwrap();
    player.play(0, request(tracks(&dir, 1, 4), "Moved")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !player.take_output_fallback() {
        assert!(Instant::now() < deadline, "never reported");
        std::thread::sleep(Duration::from_millis(20));
    }
    let n = opened.load(Ordering::SeqCst);
    player.set_output(None).unwrap();
    assert_eq!(opened.load(Ordering::SeqCst), n, "the player was started again");
    player.command(0, PlayerCommand::Stop).unwrap();
}

/// Waits until the service has opened `n` outputs.
fn wait_opened(opened: &AtomicUsize, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while opened.load(Ordering::SeqCst) < n {
        assert!(Instant::now() < deadline, "only {} outputs opened", opened.load(Ordering::SeqCst));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A stream that failed and opened the chosen device again is where it was: nothing is reported,
/// and choosing the default afterwards moves the book to it.
#[test]
fn a_book_reopened_on_the_chosen_device_is_not_marked_as_on_the_default() {
    let dir = folder("reopened_same");
    let opened = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&opened);
    let reopens = Arc::new(AtomicUsize::new(0));
    let heard = Arc::clone(&reopens);
    let output: Outputs = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Box::new(Unplugged { inner: NullOutput::paced(2.0), writes: 0, on_default: false, opens: Arc::clone(&heard) }) as Box<dyn AudioOutput>
    });
    let player = PlayerService::new(output, |_, _| {});
    player.set_output(Some("{headphones}".into())).unwrap();
    player.play(0, request(tracks(&dir, 1, 4), "Same")).unwrap();
    // The third write failed and the device opened again (a second open of the same output):
    // nothing says it moved.
    wait_opened(&reopens, 2);
    assert!(!player.take_output_fallback(), "it did not move to the default");
    let n = opened.load(Ordering::SeqCst);
    player.set_output(None).unwrap();
    wait_opened(&opened, n + 1);
    player.command(0, PlayerCommand::Stop).unwrap();
}

/// A book that really fell to the default, with the chosen device listed again, goes back to it:
/// the service opens the chosen device, once.
#[test]
fn a_book_on_the_default_goes_back_to_the_chosen_device_when_it_is_listed_again() {
    let dir = folder("back_to_chosen");
    let asked: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let seen = Arc::clone(&asked);
    let output: Outputs = Arc::new(move |device| {
        seen.lock().unwrap().push(device.map(str::to_owned));
        // Only the first player fails, as an unplugged device does.
        let writes = if seen.lock().unwrap().len() == 1 { 0 } else { 1_000 };
        Box::new(Unplugged { inner: NullOutput::paced(2.0), writes, on_default: true, opens: Arc::default() }) as Box<dyn AudioOutput>
    });
    let player = PlayerService::new(output, |_, _| {});
    // Nothing plays yet: nothing to move.
    player.return_to_chosen_output().unwrap();
    player.set_output(Some("{headphones}".into())).unwrap();
    player.play(0, request(tracks(&dir, 1, 4), "Moved")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !player.take_output_fallback() {
        assert!(Instant::now() < deadline, "never reported");
        std::thread::sleep(Duration::from_millis(20));
    }
    let before = asked.lock().unwrap().len();
    player.return_to_chosen_output().unwrap();
    assert_eq!(asked.lock().unwrap().len(), before + 1, "a player started again");
    assert_eq!(asked.lock().unwrap().last().cloned(), Some(Some("{headphones}".to_string())), "on the chosen device");
    // Now it is on the chosen device: asking again changes nothing.
    player.return_to_chosen_output().unwrap();
    assert_eq!(asked.lock().unwrap().len(), before + 1, "no second restart");
    let now = player.now().unwrap().1;
    assert!(now.playing, "still playing");
    player.command(0, PlayerCommand::Stop).unwrap();
}
