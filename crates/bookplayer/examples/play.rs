//! Plays a file or URL on the default audio output through a scripted run, to hear the player:
//! play, pause, resume, faster with the pitch kept, a seek, quieter, then close. Prints each step
//! and every event with a timestamp, never the source.
//!
//! ```text
//! .\build.ps1 run --release -p prestissimo-bookplayer --example play '--' <path or URL> [start seconds]
//! ```

use prestissimo_bookplayer::{Event, Player, Track};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn main() {
    let mut args = std::env::args().skip(1);
    let source = args.next().expect("give a path or URL");
    let start: f64 = args.next().map(|s| s.parse().expect("start seconds")).unwrap_or(0.0);
    let length = prestissimo_bookplayer::Decoder::open(&source).ok().and_then(|d| d.duration()).unwrap_or(3600.0);
    let began = Instant::now();
    let say = move |what: &str| println!("[{:>6.2} s] {what}", began.elapsed().as_secs_f64());
    let (tx, rx) = mpsc::channel();
    let tracks = vec![Track { source, start_offset: 0.0, duration: length }];
    let player = Player::start(tracks, start, 1.0, 80, tx).expect("start");
    let wait = |d: f64| {
        let end = Instant::now() + Duration::from_secs_f64(d);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(Event::Position { .. }) => {}
                Ok(e) => say(&format!("event {e:?}")),
                Err(_) => {}
            }
        }
    };
    say(&format!("start at {start:.0} s, 1.0x, volume 80 (book {length:.0} s long)"));
    wait(8.0);
    say(&format!("pause at {:.1} s", player.position()));
    player.pause();
    wait(2.0);
    say("resume");
    player.resume();
    wait(5.0);
    say("speed 1.5x");
    player.set_speed(1.5);
    wait(6.0);
    say("speed 1.0x");
    player.set_speed(1.0);
    let to = player.position() + 60.0;
    say(&format!("seek forward a minute, to {to:.1} s"));
    player.seek(to);
    wait(5.0);
    say("volume 40");
    player.set_volume(40);
    wait(4.0);
    say(&format!("close at {:.1} s", player.position()));
    player.close();
}
