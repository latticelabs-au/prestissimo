//! The example plugin, through the SDK's test kit: `TestHost` stands in for Prestissimo, and
//! `drive` builds the plugin through the same C boundary Prestissimo uses. `check_rules` holds it
//! to the rules every plugin keeps.
//!
//! Run with `cargo test --release`.

use example::{RecentlyPlayed, KEEP, LIST};
use prestissimo_plugin::testkit::{check_rules, drive, TestHost, EVENT_LIMIT};
use prestissimo_plugin::{Body, Event, HostCall, PlaybackState, Playing, Plugin, Screen, Search};
use std::time::{Duration, Instant};

/// A song starting to play on Apple Music.
fn playing(title: &str, artist: &str) -> Playing {
    Playing {
        source: "apple-music".into(),
        title: title.into(),
        artist: artist.into(),
        album: "Album".into(),
        length: 200.0,
        position: 0.0,
        state: PlaybackState::Playing,
        at_ms: 0,
        speed: 1.0,
    }
}

/// The latest screen the plugin showed.
fn last_screen(test: &TestHost) -> Screen {
    test.calls().into_iter().rev().find_map(|c| if let HostCall::Show(s) = c { Some(s) } else { None }).expect("a screen was shown")
}

/// The texts of the rows on a screen, top to bottom.
fn rows(screen: &Screen) -> Vec<String> {
    let Body::List(list) = &screen.body else { panic!("not a list: {screen:?}") };
    list.sections.iter().flat_map(|s| s.rows.iter().map(|r| r.text.clone())).collect()
}

#[test]
fn started_turns_watching_on() {
    let test = TestHost::new();
    let mut plugin: RecentlyPlayed = drive(&test);
    plugin.event(Event::Started);
    assert_eq!(test.calls(), vec![HostCall::Watch { on: true }]);
}

#[test]
fn three_things_heard_show_newest_first() {
    let test = TestHost::new();
    let mut plugin: RecentlyPlayed = drive(&test);
    plugin.event(Event::Started);
    for (title, artist) in [("One", "First"), ("Two", "Second"), ("Three", "Third")] {
        plugin.event(Event::Watch(playing(title, artist)));
    }
    // A pause, and the same song playing on, are not new things heard.
    plugin.event(Event::Watch(Playing { state: PlaybackState::Paused, ..playing("Three", "Third") }));
    plugin.event(Event::Watch(playing("Three", "Third")));
    assert!(!test.calls().iter().any(|c| matches!(c, HostCall::Show(_))), "nothing is shown before the mode opens");

    plugin.event(Event::ModeOpened);
    let screen = last_screen(&test);
    assert_eq!(rows(&screen), ["Three", "Two", "One"]);
    let Body::List(list) = &screen.body else { unreachable!() };
    assert_eq!((list.id.as_str(), list.search), (LIST, Search::Local));
    assert_eq!(list.sections[0].rows[0].detail.as_deref(), Some("Third"));
    assert_eq!(screen.header.as_deref(), Some("3 things played, newest first"));

    // While the mode is open, a new song shows at once.
    plugin.event(Event::Watch(playing("Four", "Fourth")));
    assert_eq!(rows(&last_screen(&test)), ["Four", "Three", "Two", "One"]);
}

#[test]
fn c_clears_the_list() {
    let test = TestHost::new();
    let mut plugin: RecentlyPlayed = drive(&test);
    plugin.event(Event::Started);
    plugin.event(Event::Watch(playing("One", "First")));
    plugin.event(Event::ModeOpened);
    assert_eq!(rows(&last_screen(&test)).len(), 1);

    plugin.event(Event::Action { key: 'c', row: None });
    let screen = last_screen(&test);
    assert!(rows(&screen).is_empty());
    assert_eq!(screen.header.as_deref(), Some("Nothing played yet. Play something, and it shows here."));
    assert!(plugin.heard().is_empty());
}

#[test]
fn it_keeps_the_rules() {
    assert_eq!(check_rules::<RecentlyPlayed>(&TestHost::new(), true), Ok(()));
}

/// The most it can be asked to hold: a long day's listening, ten thousand songs, of which it
/// keeps the newest 50. Each event stays inside the 50 ms rule, and all of them take a moment.
#[test]
fn ten_thousand_songs_keep_the_newest_50_within_budget() {
    let test = TestHost::new();
    let mut plugin: RecentlyPlayed = drive(&test);
    plugin.event(Event::Started);
    let songs: Vec<Playing> = (0..10_000).map(|n| playing(&format!("Song {n}"), "Artist")).collect();
    let started = Instant::now();
    let mut worst = Duration::ZERO;
    for song in songs {
        let one = Instant::now();
        plugin.event(Event::Watch(song));
        worst = worst.max(one.elapsed());
    }
    plugin.event(Event::ModeOpened);
    let took = started.elapsed();
    println!("10,000 songs heard and the list shown in {took:?}, the slowest event {worst:?}");
    let shown = rows(&last_screen(&test));
    assert_eq!(shown.len(), KEEP);
    assert_eq!((shown[0].as_str(), shown[KEEP - 1].as_str()), ("Song 9999", "Song 9950"));
    assert!(took < Duration::from_millis(500), "{took:?}");
    assert!(worst < EVENT_LIMIT, "{worst:?}");
}
