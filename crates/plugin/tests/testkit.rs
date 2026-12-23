//! The SDK's test kit: answering only some calls, waiting for a call a plugin's thread makes, and
//! checking a plugin against the rules (`check_rules`), with plugins written here that keep or
//! break each one.

use prestissimo_plugin::serde_json::json;
use prestissimo_plugin::testkit::{check_rules, TestHost};
use prestissimo_plugin::{Body, Event, Host, HostAnswer, HostCall, List, PlayRequest, PlaybackState, Playing, Plugin, Screen, TransportCommand};
use std::time::{Duration, Instant};

#[test]
fn an_answer_for_some_calls_keeps_the_defaults_for_the_rest() {
    let test = TestHost::new();
    test.answer_some(|call| match call {
        HostCall::Play(_) => Some(HostAnswer::Refused("Not now.".into())),
        _ => None,
    });
    let host = test.host();
    assert_eq!(host.play(PlayRequest::default()), Err("Not now.".to_string()));
    // Everything else is answered as by default: settings and secrets are kept.
    host.set_secret("token", Some("kept"));
    assert_eq!(host.secret("token").as_deref(), Some("kept"));
    host.set_setting("speed", json!(1.5));
    assert_eq!(host.setting("speed"), Some(json!(1.5)));
    assert_eq!(host.position(), None);
    assert_eq!(host.player(prestissimo_plugin::PlayerCommand::Pause), Ok(()));
    assert_eq!(test.calls().len(), 7, "every call is recorded, answered either way");
}

#[test]
fn a_call_is_seen_only_once_answered() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let test = TestHost::new();
    let answered = Arc::new(AtomicBool::new(false));
    let flag = answered.clone();
    test.answer_some(move |call| match call {
        HostCall::Play(_) => {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, Ordering::SeqCst);
            None
        }
        _ => None,
    });
    let host = test.host();
    let thread = std::thread::spawn(move || {
        let _ = host.play(PlayRequest::default());
    });
    let seen = test.wait_until(Duration::from_secs(5), |calls| calls.iter().any(|c| matches!(c, HostCall::Play(_))));
    assert!(seen, "the play call is seen");
    assert!(answered.load(Ordering::SeqCst), "what the answer did is done when the wait sees the call");
    thread.join().unwrap();
}

#[test]
fn waiting_wakes_on_the_call_and_gives_up_at_its_limit() {
    let test = TestHost::new();
    let host = test.host();
    let started = Instant::now();
    let thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        host.notice("Hello");
    });
    let seen = test.wait_until(Duration::from_millis(200), |calls| calls.iter().any(|c| matches!(c, HostCall::Notice { text } if text == "Hello")));
    let took = started.elapsed();
    eprintln!("the notice was seen after {took:?}");
    assert!(seen, "the notice was seen");
    assert!(took >= Duration::from_millis(50) && took < Duration::from_millis(200), "{took:?}");
    thread.join().unwrap();

    let started = Instant::now();
    assert!(!test.wait_until(Duration::from_millis(100), |_| false), "a condition never met is false");
    let took = started.elapsed();
    eprintln!("gave up after {took:?}");
    assert!(took >= Duration::from_millis(100) && took < Duration::from_millis(150), "{took:?}");
}

// The rules every plugin keeps (`check_rules`), against plugins written here.

/// What a plugin that plays its own audio reports.
fn report(state: PlaybackState) -> Playing {
    Playing { source: String::new(), title: "Song".into(), artist: String::new(), album: String::new(), length: 0.0, position: 0.0, state, at_ms: 0, speed: 1.0 }
}

/// Keeps every rule: a screen as its mode opens, paused at once on a Pause, a quick quit.
struct Keeper(Host);

impl Plugin for Keeper {
    fn new(host: Host) -> Self {
        Keeper(host)
    }
    fn event(&mut self, event: Event) {
        match event {
            Event::ModeOpened => self.0.show(Screen { body: Body::List(List { id: "rows".into(), ..List::default() }), ..Screen::default() }),
            Event::Transport(TransportCommand::Play) => self.0.report_playing(Some(report(PlaybackState::Playing))),
            Event::Transport(TransportCommand::Pause) => self.0.report_playing(Some(report(PlaybackState::Paused))),
            _ => {}
        }
    }
}

#[test]
fn a_plugin_that_keeps_the_rules_passes_them() {
    let test = TestHost::new();
    assert_eq!(check_rules::<Keeper>(&test, true), Ok(()));
    let calls = test.calls();
    assert!(calls.iter().any(|c| matches!(c, HostCall::Show(_))), "its mode opened: {calls:?}");
    assert!(calls.iter().any(|c| matches!(c, HostCall::ReportPlaying(Some(p)) if p.state == PlaybackState::Paused)), "it heard the Pause: {calls:?}");

    // Without a mode, its mode never opens, as in Prestissimo.
    let test = TestHost::new();
    assert_eq!(check_rules::<Keeper>(&test, false), Ok(()));
    assert!(!test.calls().iter().any(|c| matches!(c, HostCall::Show(_))));
}

/// Waits in every event, as a plugin that reads the network in `event` would.
struct Blocks;

impl Plugin for Blocks {
    fn new(_host: Host) -> Self {
        Blocks
    }
    fn event(&mut self, _event: Event) {
        std::thread::sleep(Duration::from_millis(120));
    }
}

#[test]
fn a_plugin_that_blocks_in_event_fails_saying_so() {
    let e = check_rules::<Blocks>(&TestHost::new(), false).unwrap_err();
    eprintln!("{e}");
    assert!(e.starts_with("The plugin took ") && e.contains(" ms to handle Started.") && e.contains("within 50 ms"), "{e}");
    assert!(e.ends_with('.') && !e.contains('\n'), "{e}");
}

/// Has a mode, but shows nothing when it opens.
struct Blank;

impl Plugin for Blank {
    fn new(_host: Host) -> Self {
        Blank
    }
    fn event(&mut self, _event: Event) {}
}

#[test]
fn a_mode_that_shows_nothing_fails_saying_so() {
    let started = Instant::now();
    let e = check_rules::<Blank>(&TestHost::new(), true).unwrap_err();
    eprintln!("{e} ({:?})", started.elapsed());
    assert_eq!(e, "The plugin showed no screen within 1 second of its mode opening. Call Host::show when it hears ModeOpened.");
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    // Without a mode, showing nothing is right.
    assert_eq!(check_rules::<Blank>(&TestHost::new(), false), Ok(()));
}

/// Says it plays on after a Pause, from a thread of its own.
struct PlaysOn(Host);

impl Plugin for PlaysOn {
    fn new(host: Host) -> Self {
        PlaysOn(host)
    }
    fn event(&mut self, event: Event) {
        if event == Event::Transport(TransportCommand::Pause) {
            let host = self.0.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                host.report_playing(Some(report(PlaybackState::Playing)));
            });
        }
    }
}

#[test]
fn a_plugin_that_plays_on_after_a_pause_fails_saying_so() {
    let e = check_rules::<PlaysOn>(&TestHost::new(), false).unwrap_err();
    assert_eq!(e, "The plugin reported playing after Transport(Pause). Reflect a Pause at once: report paused, or nothing.");
}

/// Takes too long to quit.
struct SlowQuit;

impl Plugin for SlowQuit {
    fn new(_host: Host) -> Self {
        SlowQuit
    }
    fn event(&mut self, event: Event) {
        if event == Event::Quit {
            std::thread::sleep(Duration::from_millis(2_100));
        }
    }
}

#[test]
fn a_plugin_slow_to_quit_fails_saying_so() {
    let e = check_rules::<SlowQuit>(&TestHost::new(), false).unwrap_err();
    eprintln!("{e}");
    assert!(e.starts_with("The plugin took 2.") && e.ends_with(" s to quit. Finish within 2 seconds of Quit: note your place and stop your threads."), "{e}");
}

/// Panics as its mode opens.
struct Panics;

impl Plugin for Panics {
    fn new(_host: Host) -> Self {
        Panics
    }
    fn event(&mut self, event: Event) {
        if event == Event::ModeOpened {
            panic!("a test panic");
        }
    }
}

#[test]
fn a_plugin_that_panics_fails_saying_so() {
    assert_eq!(check_rules::<Panics>(&TestHost::new(), true), Err("The plugin panicked while handling ModeOpened.".to_string()));
}
