//! Live: plays through the real default audio output, so it is ignored and run by hand:
//!
//! ```text
//! .\build.ps1 test --release -p prestissimo-bookplayer --test live '--' --ignored --nocapture
//! ```
//!
//! `PRESTISSIMO_BOOKPLAYER_VOLUME` (0 to 100, default 30) sets how loud. At 0 the whole WASAPI
//! path still runs (device, event-driven writes, start, stop, close), silently.

mod common;

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use common::{write_wav, Scratch};
use prestissimo_bookplayer::{Event, Player, Track};

#[test]
#[ignore = "plays sound through the default audio output"]
fn plays_five_seconds_through_wasapi_then_closes() {
    let dir = Scratch::new("live");
    let path = dir.path("live.wav");
    let rate = 44_100;
    write_wav(&path, rate, 2, 8 * rate as usize, common::voice(rate)).unwrap();
    let volume = std::env::var("PRESTISSIMO_BOOKPLAYER_VOLUME").ok().and_then(|v| v.parse().ok()).unwrap_or(30u8);
    let tracks = vec![Track { source: path.to_string_lossy().into_owned(), start_offset: 0.0, duration: 8.0 }];

    let (tx, rx) = channel();
    let started = Instant::now();
    let player = Player::start(tracks, 0.0, 1.0, volume, tx).expect("start");
    let mut events = Vec::new();
    let playing_after = loop {
        match rx.recv_timeout(Duration::from_secs(5)).expect("no Playing within 5 s") {
            e @ Event::Error { .. } => panic!("{e:?}"),
            Event::Playing { .. } => break started.elapsed(),
            e => events.push(e),
        }
    };
    let play_start = Instant::now();
    while let Some(left) = Duration::from_secs(5).checked_sub(play_start.elapsed()) {
        if let Ok(e) = rx.recv_timeout(left) {
            assert!(!matches!(e, Event::Error { .. }), "{e:?}");
            events.push(e);
        }
    }
    let heard = player.position();
    let close_start = Instant::now();
    player.close();
    let close_took = close_start.elapsed();

    let reports = events.iter().filter(|e| matches!(e, Event::Position { .. })).count();
    println!(
        "live: WASAPI played {heard:.2} s of book in 5 s at volume {volume}; Playing after {:.0} ms; \
         {reports} position reports; close took {:.0} ms",
        playing_after.as_secs_f64() * 1000.0,
        close_took.as_secs_f64() * 1000.0
    );
    assert!((heard - 5.0).abs() < 0.4, "the device clock and the position disagree: {heard}");
    assert!((15..=21).contains(&reports), "{reports} position reports in 5 s");
    assert!(close_took < Duration::from_millis(500));
}
