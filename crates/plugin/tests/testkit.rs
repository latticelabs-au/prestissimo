//! The SDK's test kit: answering only some calls, and waiting for a call a plugin's thread makes.

use prestissimo_plugin::serde_json::json;
use prestissimo_plugin::testkit::TestHost;
use prestissimo_plugin::{HostAnswer, HostCall, PlayRequest};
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
