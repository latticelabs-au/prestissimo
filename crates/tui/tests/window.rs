//! The window: a view of the player (see [`prestissimo_tui::window`]). It attaches to the player
//! serving the control pipe, and starts one when none runs.
//!
//! The player here is the real one's loop ([`player::run`]) on a thread of the test, with a
//! `FakeCatalog` and a `RecordingEngine`, served on a pipe name of the test's own through
//! [`control::start_player`], as `prestissimo --headless` serves it. A player the window starts is
//! such a loop too: `start` gives the window an event of its own that the stand-in sets once it
//! serves the pipe, and a process handle to wait on, which is an event nothing sets (a player that
//! runs) or a real process that has exited with the code a player that found another would give.

use crossterm::event::{Event as TermEvent, KeyCode as TermKeyCode, KeyEvent, KeyEventKind, KeyModifiers, MediaKeyCode};
use prestissimo_protocol::control::{ControlRequest, ControlResponse};
use prestissimo_protocol::failure::{
    spawn_sentence, ACCESS_DENIED, CRASHED, DAMAGED_FILE, ERROR_ACCESS_DENIED, ERROR_ACCESS_DISABLED_BY_POLICY, ERROR_BAD_EXE_FORMAT, ERROR_EXE_MACHINE_TYPE_MISMATCH,
    ERROR_INVALID_IMAGE_HASH, ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION, ERROR_SYSTEM_INTEGRITY_REPUTATION_DANGEROUS_EXT, ERROR_SYSTEM_INTEGRITY_REPUTATION_EXPLICIT_DENY_FILE,
    ERROR_SYSTEM_INTEGRITY_REPUTATION_MALICIOUS, ERROR_SYSTEM_INTEGRITY_REPUTATION_OFFLINE, ERROR_SYSTEM_INTEGRITY_REPUTATION_PUA, ERROR_SYSTEM_INTEGRITY_REPUTATION_UNATTAINABLE,
    ERROR_SYSTEM_INTEGRITY_REPUTATION_UNFRIENDLY_FILE, ERROR_VIRUS_DELETED, ERROR_VIRUS_INFECTED, MISSING_DLL, NOT_STARTED, OTHER_EXIT, PLAYER_FAILED, POLICY_BLOCKED, STATUS_ACCESS_DENIED,
    STATUS_ACCESS_VIOLATION, STATUS_DLL_INIT_FAILED, STATUS_DLL_NOT_FOUND, STATUS_ENTRYPOINT_NOT_FOUND, STATUS_INVALID_IMAGE_FORMAT, WRONG_DLL,
};
use prestissimo_protocol::window::{osc52, read_output, write_output, Bye, Key, KeyCode, KeyKind, WindowInput, WindowOutput};
use prestissimo_tui::control::{self, PlayerStart, BUSY_MESSAGE, EXIT_OLDER_WINDOW, EXIT_SAME_BUILD, NO_SCREEN, SHUTTING_DOWN};
use prestissimo_tui::player::{self, Parts};
use prestissimo_tui::screen::{WindowBackend, WindowLink};
use prestissimo_tui::window::{
    connect, run_on, to_input, Attached, Console, Io, Keys, Outcome, RawScreen, Started, DID_NOT_START, OLDER_WINDOW, OPENED_ELSEWHERE, PLAYER_BUSY, PLAYER_READY_WAIT,
    REPLACED_BY_A_NEWER_BUILD, STOPPED_UNEXPECTEDLY,
};
use prestissimo_tui::{inbox, App, FakeCatalog, Inbox, RecordingEngine, Saved, Update};
use ratatui::Terminal;
use std::io::{self, BufRead, BufReader, Cursor, Write};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::System::Threading::CreateEventW;

fn unique_name() -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    format!(r"\\.\pipe\prestissimo-window-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

fn unique_event() -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    format!("prestissimo-window-test-ready-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

/// Runs `body` on a thread of its own and fails the test, rather than hanging it, if it has not
/// finished within `limit`.
fn within<T: Send + 'static>(limit: Duration, body: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = channel();
    let thread = std::thread::spawn(move || {
        let _ = tx.send(body());
    });
    match rx.recv_timeout(limit) {
        Ok(done) => {
            thread.join().unwrap();
            done
        }
        Err(RecvTimeoutError::Timeout) => panic!("not done within {limit:?}: the window is stuck"),
        Err(RecvTimeoutError::Disconnected) => std::panic::resume_unwind(thread.join().unwrap_err()),
    }
}

/// A manual-reset event, not set. Named, it is what a player sets once it serves the pipe; unnamed,
/// it stands in for a process that is still running (a handle that can be waited on and is never
/// signalled).
fn event(name: Option<&str>) -> OwnedHandle {
    let wide: Option<Vec<u16>> = name.map(|n| n.encode_utf16().chain(Some(0)).collect());
    let name = wide.as_ref().map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr()));
    // SAFETY: `wide` is NUL-terminated and outlives the call; the handle it returns is ours.
    let handle = unsafe { CreateEventW(None, true, false, name) }.expect("creating an event");
    // SAFETY: a valid handle we own from here on.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

/// A real process that has exited, or is about to, with `code`: what a player that found another
/// one gives the window that started it.
fn exited_with(code: i32) -> OwnedHandle {
    let child = std::process::Command::new("cmd").args(["/C", &format!("exit {code}")]).spawn().expect("starting cmd");
    OwnedHandle::from(child)
}

/// What a stand-in player did as it started.
#[derive(Debug, PartialEq)]
enum StandIn {
    /// It serves the pipe, and its loop runs.
    Serving,
    /// A player of its build already serves the pipe, so it leaves, as the real one exits with
    /// [`EXIT_SAME_BUILD`].
    SameBuild,
}

/// A player of `build` on the pipe `name`, as `prestissimo --headless` starts: it serves the pipe
/// through `start_player` (taking over from a player of another build that has it), sets the event
/// `ready` once it does, and runs the player's loop with no window until one attaches. Says which
/// of the two it did.
fn stand_in(name: &str, build: &'static str, ready: Option<String>) -> Receiver<StandIn> {
    stand_in_of(name, build, ready, 100)
}

/// [`stand_in`] with a library of `songs` songs.
fn stand_in_of(name: &str, build: &'static str, ready: Option<String>, songs: usize) -> Receiver<StandIn> {
    let (said, did) = channel();
    let name = name.to_owned();
    std::thread::spawn(move || {
        let (n, inbox) = inbox();
        let link = WindowLink::new();
        match control::start_player(&name, &n, build, link.clone()) {
            PlayerStart::Serving { serving, .. } => {
                if let Some(ready) = ready {
                    control::signal_ready(&ready).expect("the window's event is there to set");
                }
                said.send(StandIn::Serving).unwrap();
                let mut app = App::new(FakeCatalog::demo(songs), RecordingEngine::default(), Saved::default());
                app.set_inbox(inbox);
                app.set_headless();
                app.set_build(build);
                let terminal = Terminal::new(WindowBackend::new(link.clone())).unwrap();
                let _ = player::run(app, terminal, Parts { link, state_path: None, queue_path: None, media_keys: None, after_first_pass: None, on_loop_end: None });
                // Its process would exit now, and the pipe with it.
                serving.stop();
            }
            PlayerStart::SameBuild => said.send(StandIn::SameBuild).unwrap(),
            other => panic!("a stand-in player's start: {other:?}"),
        }
    });
    did
}

/// A player is serving `name` and its loop answers: it is the one the tests attach to.
fn running_player(name: &str, build: &'static str) {
    running_player_of(name, build, 100);
}

/// [`running_player`] with a library of `songs` songs.
fn running_player_of(name: &str, build: &'static str, songs: usize) {
    assert_eq!(stand_in_of(name, build, None, songs).recv_timeout(Duration::from_secs(10)), Ok(StandIn::Serving));
    // Answered by the loop, so the loop is up.
    assert!(matches!(ask(name, &ControlRequest::NowPlaying), ControlResponse::NowPlaying { .. }));
}

/// One request through the pipe, as prestissimo-mcp sends it, and its answer.
fn ask(name: &str, request: &ControlRequest) -> ControlResponse {
    let deadline = Instant::now() + Duration::from_secs(5);
    let pipe = loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(name) {
            Ok(f) => break f,
            Err(e) if e.raw_os_error() == Some(231) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
            Err(e) => panic!("connecting to {name}: {e}"),
        }
    };
    let mut line = serde_json::to_string(request).unwrap();
    line.push('\n');
    (&pipe).write_all(line.as_bytes()).unwrap();
    let mut answer = String::new();
    BufReader::new(&pipe).read_line(&mut answer).unwrap();
    serde_json::from_str(&answer).unwrap_or_else(|e| panic!("{e}: {answer:?}"))
}

/// A `start` that launches a stand-in player of `build`: the window's ready event is a fresh named
/// one that the stand-in sets, and its process is one that runs, or one that has exited with
/// [`EXIT_SAME_BUILD`] when the stand-in found a player of its build serving.
fn starting(name: &str, build: &'static str, calls: Arc<AtomicUsize>) -> impl FnMut() -> io::Result<Started> {
    let name = name.to_owned();
    move || {
        calls.fetch_add(1, Ordering::SeqCst);
        let ready_name = unique_event();
        let ready = event(Some(&ready_name));
        let process = match stand_in(&name, build, Some(ready_name)).recv_timeout(Duration::from_secs(20)).expect("the stand-in decided") {
            StandIn::Serving => event(None),
            StandIn::SameBuild => exited_with(EXIT_SAME_BUILD),
        };
        Ok(Started { ready, process })
    }
}

/// The window's connection, or a failure that says what the outcome was.
fn attached(outcome: Outcome) -> Attached {
    match outcome {
        Outcome::Attached(attached) => attached,
        other => panic!("not attached: {other:?}"),
    }
}

/// The next whole frame the player sent.
fn next_frame(attached: &mut Attached) -> Vec<u8> {
    match read_output(&mut attached.reader).expect("the player sends a frame") {
        WindowOutput::Frame(bytes) => bytes,
        other => panic!("{other:?}"),
    }
}

/// A window joins a player that runs: the connection is the screen, and the first frame is
/// there within the first frame's budget, from the window's connect to the frame read. The player
/// holds the 50,000-song library the budget is held at (`tests/ui.rs`), so a cost that grows with
/// the library shows.
#[test]
fn a_window_attaches_to_a_running_player_within_the_first_frame_budget() {
    within(Duration::from_secs(60), || {
        let name = unique_name();
        running_player_of(&name, "a", 50_000);
        let mut no_start = || -> io::Result<Started> { panic!("a player runs: the window starts none") };
        let t = Instant::now();
        let mut window = attached(connect(&name, "a", (120, 40), None, &mut no_start, PLAYER_READY_WAIT));
        let frame = next_frame(&mut window);
        let took = t.elapsed();
        eprintln!("attached, and the first frame read, in {took:?}");
        assert!(!frame.is_empty());
        assert!(took < Duration::from_millis(50), "the first frame came after {took:?}");
    });
}

/// A player of another build is not one this window pairs with: it starts a player of its own,
/// once, which takes over from the other, and attaches to that.
#[test]
fn a_window_of_another_build_starts_its_own_player() {
    within(Duration::from_secs(60), || {
        let name = unique_name();
        running_player(&name, "a");
        let calls = Arc::new(AtomicUsize::new(0));
        let outcome = connect(&name, "b", (80, 24), None, &mut starting(&name, "b", calls.clone()), PLAYER_READY_WAIT);
        let mut window = attached(outcome);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "one player started");
        assert!(!next_frame(&mut window).is_empty());
        // The player that serves it is of the window's build now.
        assert!(matches!(ask(&name, &ControlRequest::NowPlaying), ControlResponse::NowPlaying { .. }));
    });
}

/// A player that never serves the pipe (a locked library, an open sign-in window) is given up on
/// after the time given, and the window does not hang.
#[test]
fn a_player_that_never_gets_ready_is_given_up_on() {
    within(Duration::from_secs(60), || {
        let name = unique_name();
        let mut start = || Ok(Started { ready: event(None), process: event(None) });
        let t = Instant::now();
        let outcome = connect(&name, "a", (80, 24), None, &mut start, Duration::from_millis(300));
        let took = t.elapsed();
        assert!(matches!(outcome, Outcome::DidNotStart), "{outcome:?}");
        // Never short of the time given (a wait the clock ended a tick early waits out the rest),
        // and not much over it.
        assert!(took >= Duration::from_millis(300) && took < Duration::from_millis(450), "{took:?}");
    });
}

/// Two windows opened at the same moment with no player running: each starts one, one serves, the
/// other finds a player of its build and leaves with [`EXIT_SAME_BUILD`], and both windows attach,
/// in turn, with nobody seeing an error. The one that had the screen is told another took it.
#[test]
fn two_windows_at_once_share_one_player() {
    within(Duration::from_secs(120), || {
        let name = unique_name();
        let calls = Arc::new(AtomicUsize::new(0));
        let windows: Vec<_> = (0..2)
            .map(|_| {
                let (name, calls) = (name.clone(), calls.clone());
                std::thread::spawn(move || connect(&name, "a", (80, 24), None, &mut starting(&name, "a", calls), PLAYER_READY_WAIT))
            })
            .collect();
        let windows: Vec<Attached> = windows.into_iter().map(|w| attached(w.join().unwrap())).collect();
        assert!((1..=2).contains(&calls.load(Ordering::SeqCst)), "{} players started", calls.load(Ordering::SeqCst));
        // Each window reads its screen on a thread of its own: only the first to attach hears that
        // another opened.
        let (heard, hear) = channel();
        for (i, mut window) in windows.into_iter().enumerate() {
            let heard = heard.clone();
            std::thread::spawn(move || loop {
                match read_output(&mut window.reader) {
                    Ok(WindowOutput::Frame(_) | WindowOutput::Copy(_)) => {}
                    Ok(WindowOutput::Bye(why)) => {
                        let _ = heard.send((i, Some(why)));
                        // Keeps the connection until the test ends: its closing is not the news here.
                        std::thread::park();
                    }
                    Err(_) => {
                        let _ = heard.send((i, None));
                        return;
                    }
                }
            });
        }
        let (_, why) = hear.recv_timeout(Duration::from_secs(10)).expect("the window that had the screen was told");
        assert_eq!(why, Some(Bye::OpenedElsewhere));
        assert!(hear.recv_timeout(Duration::from_millis(500)).is_err(), "the other window keeps the screen");
    });
}

/// Ctrl+C is a key like any other for the player: it reaches it as a plain key with the Control
/// modifier (2), for the player to answer. What the player never took is let go.
#[test]
fn ctrl_c_is_a_key_for_the_player() {
    let ctrl_c = TermEvent::Key(KeyEvent::new(TermKeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(to_input(ctrl_c, || false), Some(WindowInput::Key(Key { code: KeyCode::Char('c'), modifiers: 2, kind: KeyKind::Press, pasted: false })));
    // A resize says the new size, and the window gaining focus says the person is back (issue
    // #101). What the player never took (focus going elsewhere, the mouse) is let go, and so is a
    // media key, which means nothing to it.
    assert_eq!(to_input(TermEvent::Resize(120, 40), || false), Some(WindowInput::Resize { width: 120, height: 40 }));
    assert_eq!(to_input(TermEvent::FocusGained, || false), Some(WindowInput::Focused));
    assert_eq!(to_input(TermEvent::FocusLost, || false), None);
    let media = TermEvent::Key(KeyEvent::new(TermKeyCode::Media(MediaKeyCode::Play), KeyModifiers::NONE));
    assert!(matches!(to_input(media, || false), Some(WindowInput::Key(k)) if k.code == KeyCode::Null));
}

/// A Tab with more input waiting right behind it is part of a paste (so a space in the search
/// box); one typed alone has nothing behind it yet, not even its own key release.
#[test]
fn a_tab_with_more_waiting_is_marked_pasted() {
    let tab = || TermEvent::Key(KeyEvent::new(TermKeyCode::Tab, KeyModifiers::NONE));
    assert!(matches!(to_input(tab(), || true), Some(WindowInput::Key(k)) if k.code == KeyCode::Tab && k.pasted));
    assert!(matches!(to_input(tab(), || false), Some(WindowInput::Key(k)) if k.code == KeyCode::Tab && !k.pasted));
    let letter = TermEvent::Key(KeyEvent::new(TermKeyCode::Char('q'), KeyModifiers::NONE));
    assert!(matches!(to_input(letter, || panic!("only a Tab asks")), Some(WindowInput::Key(k)) if k.code == KeyCode::Char('q') && !k.pasted));
    let release = TermEvent::Key(KeyEvent::new_with_kind(TermKeyCode::Tab, KeyModifiers::NONE, KeyEventKind::Release));
    assert!(matches!(to_input(release, || panic!("a release is no Tab typed")), Some(WindowInput::Key(k)) if !k.pasted));
}

/// A player that exits as it starts saying a window of its own holds the pipe (a release from
/// before the window became a view) is named for what it is; any other exit is named for its exit
/// code.
#[test]
fn an_older_window_holding_the_pipe_is_named() {
    within(Duration::from_secs(60), || {
        let name = unique_name();
        let mut start = || Ok(Started { ready: event(None), process: exited_with(EXIT_OLDER_WINDOW) });
        let outcome = connect(&name, "a", (80, 24), None, &mut start, PLAYER_READY_WAIT);
        assert!(matches!(outcome, Outcome::OlderWindow), "{outcome:?}");

        let t = Instant::now();
        let mut start = || Ok(Started { ready: event(None), process: exited_with(1) });
        let outcome = connect(&name, "a", (80, 24), None, &mut start, PLAYER_READY_WAIT);
        assert!(matches!(outcome, Outcome::PlayerExited(1)), "{outcome:?}");
        assert!(t.elapsed() < Duration::from_secs(10), "an exit is not waited out: {:?}", t.elapsed());
    });
}

/// A player that exits as it starts, with the code Windows gives a program that could not load,
/// is named for it: the window says what went wrong and what to do, not that the player "did not
/// start in time", and it does not wait out the time. Each code the issue names has its sentence.
#[test]
fn a_player_that_exits_as_it_starts_is_named_for_its_exit_code() {
    for (code, sentence) in [
        (STATUS_DLL_NOT_FOUND, MISSING_DLL),
        (STATUS_ENTRYPOINT_NOT_FOUND, WRONG_DLL),
        (STATUS_INVALID_IMAGE_FORMAT, DAMAGED_FILE),
        (STATUS_ACCESS_VIOLATION, CRASHED),
        (STATUS_DLL_INIT_FAILED, NOT_STARTED),
        (STATUS_ACCESS_DENIED, ACCESS_DENIED),
    ] {
        let name = unique_name();
        let (console, counts) = Counting::new();
        let said = Said::new(&counts);
        let io = Io { out: Box::new(Screen::default()), keys: Box::new(Silent), said: Box::new(said.clone()) };
        // The stand-in start: a process that has exited with the code, as one that could not load.
        let start = move || Ok(Started { ready: event(None), process: exited_with(code as i32) });
        let t = Instant::now();
        let exit = within(Duration::from_secs(60), move || {
            run_on(RawScreen::new(console), io, start, |start| {
                let outcome = connect(&name, "a", (80, 24), None, start, PLAYER_READY_WAIT);
                assert!(matches!(outcome, Outcome::PlayerExited(c) if c == code), "{outcome:?}");
                outcome
            })
        });
        assert_eq!(exit, 1, "{code:#X}");
        assert_eq!(said.text(), format!("{sentence}\n"), "{code:#X}");
        assert!(t.elapsed() < Duration::from_secs(10), "an exit is not waited out: {:?}", t.elapsed());
        // The terminal was taken while the player started and is back before the word is said.
        assert_eq!((counts.enters.load(Ordering::SeqCst), counts.restores.load(Ordering::SeqCst)), (1, 1), "{code:#X}");
        assert_eq!(*said.restores_at_first_word.lock().unwrap(), Some(1), "{code:#X}");
    }
}

/// What a window says of the player's own exit codes: 1 is a start that failed in the player's
/// own code, which said why in `headless.log`; any other code is given in hex.
#[test]
fn a_player_whose_start_failed_in_its_own_code_points_to_its_log_and_any_other_code_is_given() {
    let said_for = |code: u32| {
        let (console, counts) = Counting::new();
        let went = go_on(console, counts, None, move |start| {
            start().unwrap();
            Outcome::PlayerExited(code)
        });
        assert_eq!(went.code, 1);
        went.said.text()
    };
    assert_eq!(said_for(1), format!("{PLAYER_FAILED}\n"));
    assert_eq!(said_for(3), format!("{OLDER_WINDOW}\n"));
    let other = said_for(0x1234);
    assert!(other.starts_with("Prestissimo stopped with code 0x00001234. "), "{other}");
    assert_eq!(other, format!("{}\n", OTHER_EXIT.replace("{code}", "0x00001234")));
}

/// A player that served the pipe and then crashed is named for its exit code too: the connection
/// closed with no answer, and the window reads how the process it started ended. One that has not
/// ended is only a player that stopped answering, and so is one that found another of its build
/// serving (its own exit is no failure).
#[test]
fn a_player_that_crashes_once_it_serves_the_pipe_is_named_for_its_exit_code() {
    within(Duration::from_secs(60), || {
        let name = unique_name();
        let mut start = || {
            let ready_name = unique_event();
            let ready = event(Some(&ready_name));
            let _server = hangs_up(&name);
            control::signal_ready(&ready_name).expect("the window's event is there to set");
            Ok(Started { ready, process: exited_with(STATUS_ACCESS_VIOLATION as i32) })
        };
        let outcome = connect(&name, "a", (80, 24), None, &mut start, PLAYER_READY_WAIT);
        assert!(matches!(outcome, Outcome::PlayerExited(c) if c == STATUS_ACCESS_VIOLATION), "{outcome:?}");

        // The player the window started found another serving and left with EXIT_SAME_BUILD: it
        // is the other one that hung up, and nothing is wrong with the one that left.
        let name = unique_name();
        let mut start = || {
            let _server = hangs_up(&name);
            Ok(Started { ready: event(None), process: exited_with(EXIT_SAME_BUILD) })
        };
        let outcome = connect(&name, "a", (80, 24), None, &mut start, PLAYER_READY_WAIT);
        assert!(matches!(outcome, Outcome::Stopped), "{outcome:?}");
    });
}

/// A player's loop that answers its `n`th control request (counting from 0) with `answer(n)`, on a
/// thread of its own, and how many requests it was sent.
fn answering(its: Inbox, answer: impl Fn(usize) -> ControlResponse + Send + 'static) -> Arc<AtomicUsize> {
    answering_after(its, Duration::ZERO, answer)
}

/// [`answering`], each answer `delay` after its request came: a loop that is busy takes the pipe
/// server's whole [`control::REPLY_TIMEOUT`] to say so, and a window that is told so asks again
/// only then. An answer at once would have the window open connections in a tight loop.
fn answering_after(its: Inbox, delay: Duration, answer: impl Fn(usize) -> ControlResponse + Send + 'static) -> Arc<AtomicUsize> {
    let (wake, woken) = channel::<()>();
    its.set_waker(Arc::new(move || {
        let _ = wake.send(());
    }));
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = asked.clone();
    std::thread::spawn(move || {
        while woken.recv_timeout(Duration::from_secs(30)).is_ok() {
            while let Some(update) = its.try_recv() {
                if let Update::Control { reply, .. } = update {
                    std::thread::sleep(delay);
                    let _ = reply.send(answer(counted.fetch_add(1, Ordering::SeqCst)));
                }
            }
        }
    });
    asked
}

/// A player that is on its way out is replaced, not attached to; a player that cannot be started
/// is the window's failure, in words.
#[test]
fn a_player_on_its_way_out_is_replaced_and_a_start_that_fails_is_said() {
    within(Duration::from_secs(60), || {
        let name = unique_name();
        let (n, its) = inbox();
        // A loop that tells every window the player is shutting down.
        let _asked = answering(its, |_| ControlResponse::Error { message: SHUTTING_DOWN.into() });
        let _serving = control::serve_player_on(&name, n, WindowLink::new()).unwrap();
        let started = Arc::new(AtomicUsize::new(0));
        let counted = started.clone();
        // Windows refuses the new player: a security program blocks the file.
        let mut start = move || {
            counted.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::from_raw_os_error(ERROR_VIRUS_INFECTED))
        };
        let outcome = connect(&name, "a", (80, 24), None, &mut start, PLAYER_READY_WAIT);
        assert_eq!(started.load(Ordering::SeqCst), 1, "a player on its way out is replaced");
        assert!(matches!(&outcome, Outcome::Failed(why) if why == ACCESS_DENIED), "{outcome:?}");
    });
}

/// A player Windows will not create at all (the call that starts it fails, so there is no exit code)
/// is named for the error: a damaged file or one for another kind of PC says so and what to do, a
/// security program that refuses it says to allow it, Smart App Control or a policy that refuses it
/// says what is true of it (Smart App Control cannot allow one app), and any other error is given by
/// its number.
#[test]
fn a_player_windows_would_not_start_is_named_for_the_error() {
    within(Duration::from_secs(60), || {
        for (error, sentence) in [
            (ERROR_BAD_EXE_FORMAT, DAMAGED_FILE.to_owned()),
            (ERROR_EXE_MACHINE_TYPE_MISMATCH, DAMAGED_FILE.to_owned()),
            (ERROR_ACCESS_DENIED, ACCESS_DENIED.to_owned()),
            (ERROR_VIRUS_INFECTED, ACCESS_DENIED.to_owned()),
            (ERROR_VIRUS_DELETED, ACCESS_DENIED.to_owned()),
            (ERROR_INVALID_IMAGE_HASH, POLICY_BLOCKED.to_owned()),
            (ERROR_ACCESS_DISABLED_BY_POLICY, POLICY_BLOCKED.to_owned()),
            (ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION, POLICY_BLOCKED.to_owned()),
            (ERROR_SYSTEM_INTEGRITY_REPUTATION_MALICIOUS, POLICY_BLOCKED.to_owned()),
            (ERROR_SYSTEM_INTEGRITY_REPUTATION_PUA, POLICY_BLOCKED.to_owned()),
            (ERROR_SYSTEM_INTEGRITY_REPUTATION_DANGEROUS_EXT, POLICY_BLOCKED.to_owned()),
            (ERROR_SYSTEM_INTEGRITY_REPUTATION_OFFLINE, POLICY_BLOCKED.to_owned()),
            (ERROR_SYSTEM_INTEGRITY_REPUTATION_UNFRIENDLY_FILE, POLICY_BLOCKED.to_owned()),
            (ERROR_SYSTEM_INTEGRITY_REPUTATION_UNATTAINABLE, POLICY_BLOCKED.to_owned()),
            (ERROR_SYSTEM_INTEGRITY_REPUTATION_EXPLICIT_DENY_FILE, POLICY_BLOCKED.to_owned()),
            (2, spawn_sentence(Some(2))),
        ] {
            // Nobody serves the pipe, so the window starts a player, and Windows will not.
            let name = unique_name();
            let (console, counts) = Counting::new();
            let said = Said::new(&counts);
            let io = Io { out: Box::new(Screen::default()), keys: Box::new(Silent), said: Box::new(said.clone()) };
            let exit = run_on(
                RawScreen::new(console),
                io,
                || -> io::Result<Started> { Err(io::Error::from_raw_os_error(error)) },
                |start| connect(&name, "a", (80, 24), None, start, PLAYER_READY_WAIT),
            );
            assert_eq!(exit, 1, "{error}");
            assert_eq!(said.text(), format!("{sentence}\n"), "{error}");
            assert_eq!((counts.enters.load(Ordering::SeqCst), counts.restores.load(Ordering::SeqCst)), (0, 0), "{error}: no terminal was taken");
        }
    });
}

/// A player that says no for a reason of its own is the window's failure, in the player's words,
/// and no player is started over it.
#[test]
fn a_player_that_says_no_is_not_replaced() {
    within(Duration::from_secs(60), || {
        let name = unique_name();
        let (n, its) = inbox();
        let asked = answering(its, |_| ControlResponse::Error { message: NO_SCREEN.into() });
        let _serving = control::serve_player_on(&name, n, WindowLink::new()).unwrap();
        let mut start = || -> io::Result<Started> { panic!("a player that says no is not replaced") };
        let outcome = connect(&name, "a", (80, 24), None, &mut start, PLAYER_READY_WAIT);
        assert!(matches!(&outcome, Outcome::Failed(why) if why == NO_SCREEN), "{outcome:?}");
        assert_eq!(asked.load(Ordering::SeqCst), 1, "asked once");
    });
}

/// A player whose loop did not come to the window's `Attach` in time says it is busy, and an
/// `Attach` that was answered so never attaches: the window asks again, and is not told of a
/// request that "may still take effect". It does not start a player over it.
#[test]
fn a_player_that_is_busy_is_asked_again_and_not_replaced() {
    within(Duration::from_secs(60), || {
        let name = unique_name();
        let (n, its) = inbox();
        let asked = answering(its, |i| if i < 2 { ControlResponse::Error { message: BUSY_MESSAGE.into() } } else { ControlResponse::Ok });
        let _serving = control::serve_player_on(&name, n, WindowLink::new()).unwrap();
        let mut start = || -> io::Result<Started> { panic!("a player that is busy is not replaced") };
        let _window = attached(connect(&name, "a", (80, 24), None, &mut start, PLAYER_READY_WAIT));
        assert_eq!(asked.load(Ordering::SeqCst), 3, "asked again after each busy answer, until the loop came to it");
    });
}

/// A player that stays busy is given up on after the time given, with a sentence for the user
/// that is not the request's wording.
#[test]
fn a_player_that_stays_busy_is_given_up_on_in_words() {
    within(Duration::from_secs(60), || {
        let name = unique_name();
        let (n, its) = inbox();
        // A busy loop says so after a delay, as the real server does, so the window asks a few
        // times in its 300 ms and not as fast as it can.
        let asked = answering_after(its, Duration::from_millis(100), |_| ControlResponse::Error { message: BUSY_MESSAGE.into() });
        let _serving = control::serve_player_on(&name, n, WindowLink::new()).unwrap();
        let mut start = || -> io::Result<Started> { panic!("a player that is busy is not replaced") };
        let t = Instant::now();
        let outcome = connect(&name, "a", (80, 24), None, &mut start, Duration::from_millis(300));
        assert!(matches!(&outcome, Outcome::Failed(why) if why == PLAYER_BUSY), "{outcome:?}");
        assert!(!PLAYER_BUSY.contains("request") && !PLAYER_BUSY.contains("may still take effect"), "{PLAYER_BUSY}");
        assert!(t.elapsed() >= Duration::from_millis(300), "{:?}", t.elapsed());
        assert!(asked.load(Ordering::SeqCst) <= 6, "asked {} times in 300 ms: the window asks again only when it is told the player is busy", asked.load(Ordering::SeqCst));
    });
}

/// A server of the pipe `name` that reads the window's request and hangs up, as a player does that
/// dies right after it served the pipe (its library or its engine would not open). The pipe exists
/// when this returns.
fn hangs_up(name: &str) -> std::thread::JoinHandle<()> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{ReadFile, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT};
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call; the pipe has the default security.
    let server = unsafe { CreateNamedPipeW(PCWSTR(wide.as_ptr()), PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT, 1, 4096, 4096, 0, None) };
    assert!(!server.is_invalid(), "{}", io::Error::last_os_error());
    // SAFETY: a valid handle we own from here on.
    let server = unsafe { OwnedHandle::from_raw_handle(server.0) };
    std::thread::spawn(move || {
        use std::os::windows::io::AsRawHandle;
        let handle = HANDLE(server.as_raw_handle());
        // SAFETY: a valid pipe handle and a buffer that outlives the calls, which wait for them.
        unsafe {
            let _ = ConnectNamedPipe(handle, None);
            let (mut buf, mut read) = ([0u8; 4096], 0u32);
            let _ = ReadFile(handle, Some(&mut buf[..]), Some(&mut read as *mut u32), None);
        }
        drop(server);
    })
}

/// A player that closes the connection before it answers the `Attach` has stopped: the window says
/// so, pointing to `headless.log`, whether it found the player or started it, and does not say that
/// it could not read an answer.
#[test]
fn a_player_that_hangs_up_before_it_answers_has_stopped_unexpectedly() {
    within(Duration::from_secs(60), || {
        // A player that runs.
        let name = unique_name();
        let server = hangs_up(&name);
        let mut no_start = || -> io::Result<Started> { panic!("a player runs: the window starts none") };
        let outcome = connect(&name, "a", (80, 24), None, &mut no_start, PLAYER_READY_WAIT);
        assert!(matches!(outcome, Outcome::Stopped), "{outcome:?}");
        server.join().unwrap();

        // A player the window started, which serves the pipe, says it is ready, and then dies.
        let name = unique_name();
        let mut start = || {
            let ready_name = unique_event();
            let ready = event(Some(&ready_name));
            let _server = hangs_up(&name);
            control::signal_ready(&ready_name).expect("the window's event is there to set");
            Ok(Started { ready, process: event(None) })
        };
        let outcome = connect(&name, "a", (80, 24), None, &mut start, PLAYER_READY_WAIT);
        assert!(matches!(outcome, Outcome::Stopped), "{outcome:?}");
    });
}

/// A player that sets its ready event and ends before the window reaches the pipe (it crashed just
/// after it said it served) is named for its exit code, not for a start that took too long. One
/// that is still running is the player that did not come up.
#[test]
fn a_player_that_is_ready_and_has_ended_by_the_time_the_window_reaches_the_pipe_is_named_for_its_exit_code() {
    within(Duration::from_secs(60), || {
        let name = unique_name();
        let mut start = || {
            let ready_name = unique_event();
            let ready = event(Some(&ready_name));
            control::signal_ready(&ready_name).expect("the window's event is there to set");
            Ok(Started { ready, process: exited_with(STATUS_DLL_NOT_FOUND as i32) })
        };
        let t = Instant::now();
        let outcome = connect(&name, "a", (80, 24), None, &mut start, PLAYER_READY_WAIT);
        assert!(matches!(outcome, Outcome::PlayerExited(c) if c == STATUS_DLL_NOT_FOUND), "{outcome:?}");
        assert!(t.elapsed() < Duration::from_secs(10), "an exit is not waited out: {:?}", t.elapsed());

        // The same, with a process that runs: nothing says why, so it is the start that did not come to
        // anything.
        let name = unique_name();
        let mut start = || {
            let ready_name = unique_event();
            let ready = event(Some(&ready_name));
            control::signal_ready(&ready_name).expect("the window's event is there to set");
            Ok(Started { ready, process: event(None) })
        };
        let outcome = connect(&name, "a", (80, 24), None, &mut start, Duration::from_secs(5));
        assert!(matches!(outcome, Outcome::DidNotStart), "{outcome:?}");
    });
}

/// A console that counts how often it was taken and given back.
#[derive(Default)]
struct Counts {
    enters: AtomicUsize,
    restores: AtomicUsize,
}

struct Counting {
    counts: Arc<Counts>,
    /// The terminal cannot be taken.
    cannot_enter: bool,
}

impl Counting {
    fn new() -> (Counting, Arc<Counts>) {
        let counts = Arc::new(Counts::default());
        (Counting { counts: counts.clone(), cannot_enter: false }, counts)
    }
}

impl Console for Counting {
    fn enter(&self) -> io::Result<()> {
        if self.cannot_enter {
            return Err(io::Error::other("not a terminal"));
        }
        self.counts.enters.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn restore(&self) {
        self.counts.restores.fetch_add(1, Ordering::SeqCst);
    }
}

/// What was written, and how many times the terminal had been given back when the first word
/// came.
#[derive(Clone)]
struct Said {
    text: Arc<Mutex<Vec<u8>>>,
    restores_at_first_word: Arc<Mutex<Option<usize>>>,
    counts: Arc<Counts>,
}

impl Said {
    fn new(counts: &Arc<Counts>) -> Said {
        Said { text: Arc::default(), restores_at_first_word: Arc::default(), counts: counts.clone() }
    }

    fn text(&self) -> String {
        String::from_utf8(self.text.lock().unwrap().clone()).unwrap()
    }
}

impl Write for Said {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.restores_at_first_word.lock().unwrap().get_or_insert(self.counts.restores.load(Ordering::SeqCst));
        self.text.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Collects what is written, the terminal's side of the frames.
#[derive(Clone, Default)]
struct Screen(Arc<Mutex<Vec<u8>>>);

impl Write for Screen {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A terminal that is written to by a bug.
struct Panicking;

impl Write for Panicking {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        panic!("a bug in the window's output");
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A console that has no event for the window: it waits for ever.
struct Silent;

impl Keys for Silent {
    fn next(&mut self) -> io::Result<TermEvent> {
        loop {
            std::thread::park();
        }
    }

    fn more_waiting(&mut self) -> bool {
        false
    }
}

/// What the player sent, as the window reads it: these messages, then the end of the stream.
fn sent(messages: &[WindowOutput]) -> Attached {
    let mut wire = Vec::new();
    for message in messages {
        write_output(&mut wire, message).unwrap();
    }
    Attached::new(Box::new(Cursor::new(wire)), Box::new(io::sink()))
}

/// What a window came to: its exit code, the terminal's counts, and what it said.
struct Went {
    code: i32,
    counts: Arc<Counts>,
    said: Said,
    screen: Screen,
}

/// Runs the window on a console that counts, with `out` as the terminal's output and `connect`
/// as the attaching.
fn go(out: Option<Box<dyn Write + Send>>, connect: impl FnOnce(&mut dyn FnMut() -> io::Result<Started>) -> Outcome + Send + 'static) -> Went {
    let (console, counts) = Counting::new();
    go_on(console, counts, out, connect)
}

fn go_on(
    console: Counting,
    counts: Arc<Counts>,
    out: Option<Box<dyn Write + Send>>,
    connect: impl FnOnce(&mut dyn FnMut() -> io::Result<Started>) -> Outcome + Send + 'static,
) -> Went {
    let said = Said::new(&counts);
    let screen = Screen::default();
    let io = Io { out: out.unwrap_or_else(|| Box::new(screen.clone())), keys: Box::new(Silent), said: Box::new(said.clone()) };
    let start = || Ok(Started { ready: event(None), process: event(None) });
    let code = within(Duration::from_secs(60), move || run_on(RawScreen::new(console), io, start, connect));
    Went { code, counts, said, screen }
}

/// A frame as the player sends one.
fn frame() -> WindowOutput {
    WindowOutput::Frame(b"\x1b[2Jhello".to_vec())
}

/// Every way a window ends gives the terminal back exactly once, and before anything is said:
/// the player's goodbye, another window taking the screen, the end of the connection with no
/// goodbye, an older window, a player that did not start, and a panic in the thread that writes the
/// screen.
#[test]
fn every_way_out_restores_the_terminal() {
    let taken_once_and_given_back_once = |went: &Went| {
        assert_eq!(went.counts.enters.load(Ordering::SeqCst), 1, "the terminal was taken once");
        assert_eq!(went.counts.restores.load(Ordering::SeqCst), 1, "and given back once");
    };

    // The player quit: its goodbye, and the window ends with no word.
    let went = go(None, |_| Outcome::Attached(sent(&[frame(), WindowOutput::Bye(Bye::Quit)])));
    assert_eq!(went.code, 0);
    taken_once_and_given_back_once(&went);
    assert_eq!(went.said.text(), "");
    assert_eq!(*went.screen.0.lock().unwrap(), b"\x1b[2Jhello", "the frame was written as it came");

    // Another window took the screen.
    let went = go(None, |_| Outcome::Attached(sent(&[frame(), WindowOutput::Bye(Bye::OpenedElsewhere)])));
    assert_eq!(went.code, 0);
    taken_once_and_given_back_once(&went);
    assert_eq!(went.said.text(), format!("{OPENED_ELSEWHERE}\n"));
    assert_eq!(*went.said.restores_at_first_word.lock().unwrap(), Some(1), "the terminal was back before the word");

    // The connection ended with no goodbye: the player stopped unexpectedly.
    let went = go(None, |_| Outcome::Attached(sent(&[frame()])));
    assert_eq!(went.code, 1);
    taken_once_and_given_back_once(&went);
    assert_eq!(went.said.text(), format!("{STOPPED_UNEXPECTEDLY}\n"));
    assert_eq!(*went.said.restores_at_first_word.lock().unwrap(), Some(1));

    // A player of another build took over (an update): the window says so and stays to be read.
    let went = go(None, |_| Outcome::Attached(sent(&[frame(), WindowOutput::Bye(Bye::Replaced)])));
    assert_eq!(went.code, 1, "a window that closed without a word would look like a crash");
    taken_once_and_given_back_once(&went);
    assert_eq!(went.said.text(), format!("{REPLACED_BY_A_NEWER_BUILD}\n"));
    assert_eq!(*went.said.restores_at_first_word.lock().unwrap(), Some(1));

    // The player's end of the connection closed before it answered: it stopped unexpectedly.
    let went = go(None, |start| {
        start().unwrap();
        Outcome::Stopped
    });
    assert_eq!(went.code, 1);
    taken_once_and_given_back_once(&went);
    assert_eq!(went.said.text(), format!("{STOPPED_UNEXPECTEDLY}\n"));
    assert_eq!(*went.said.restores_at_first_word.lock().unwrap(), Some(1));

    // An older window holds the pipe, and a player that did not start in time: the terminal was
    // taken while the player started, and is given back before the word.
    let went = go(None, |start| {
        start().unwrap();
        Outcome::OlderWindow
    });
    assert_eq!(went.code, 1);
    taken_once_and_given_back_once(&went);
    assert_eq!(went.said.text(), format!("{OLDER_WINDOW}\n"));
    assert_eq!(*went.said.restores_at_first_word.lock().unwrap(), Some(1));
    let went = go(None, |start| {
        start().unwrap();
        Outcome::DidNotStart
    });
    assert_eq!(went.code, 1);
    taken_once_and_given_back_once(&went);
    assert_eq!(went.said.text(), format!("{DID_NOT_START}\n"));
    assert_eq!(*went.said.restores_at_first_word.lock().unwrap(), Some(1));

    // A panic inside the thread that writes the screen.
    let went = go(Some(Box::new(Panicking)), |_| Outcome::Attached(sent(&[frame(), WindowOutput::Bye(Bye::Quit)])));
    assert_eq!(went.code, 1);
    taken_once_and_given_back_once(&went);
}

/// A copy the player asks for reaches the terminal as OSC 52, written by the window outside the
/// frames: the frame before it is whole, the one after it follows, and the window goes on to the
/// player's goodbye as ever.
#[test]
fn a_copy_the_player_asks_for_is_written_to_the_terminal_as_osc_52() {
    let link = "https://music.apple.com/us/song/made-up/1";
    let went = go(None, move |_| {
        Outcome::Attached(sent(&[frame(), WindowOutput::Copy(link.into()), WindowOutput::Frame(b"\x1b[Hmore".to_vec()), WindowOutput::Bye(Bye::Quit)]))
    });
    assert_eq!(went.code, 0);
    assert_eq!(went.said.text(), "");
    let want = [&b"\x1b[2Jhello"[..], &osc52(link), b"\x1b[Hmore"].concat();
    assert_eq!(*went.screen.0.lock().unwrap(), want);
    assert_eq!(osc52(link), b"\x1b]52;c;aHR0cHM6Ly9tdXNpYy5hcHBsZS5jb20vdXMvc29uZy9tYWRlLXVwLzE=\x1b\\", "the exact bytes");
}

/// A window that failed before it took the terminal never gives it back; one that cannot take it
/// says so, and the player is left as it was.
#[test]
fn a_terminal_never_taken_is_never_given_back() {
    let went = go(None, |_| Outcome::Failed("Prestissimo could not start its player: no program.".into()));
    assert_eq!(went.code, 1);
    assert_eq!((went.counts.enters.load(Ordering::SeqCst), went.counts.restores.load(Ordering::SeqCst)), (0, 0));
    assert_eq!(went.said.text(), "Prestissimo could not start its player: no program.\n");

    let (mut console, counts) = Counting::new();
    console.cannot_enter = true;
    let went = go_on(console, counts, None, |_| Outcome::Attached(sent(&[WindowOutput::Bye(Bye::Quit)])));
    assert_eq!(went.code, 1);
    assert_eq!((went.counts.enters.load(Ordering::SeqCst), went.counts.restores.load(Ordering::SeqCst)), (0, 0));
    assert!(went.said.text().contains("could not use this terminal") && went.said.text().contains("not a terminal"), "{}", went.said.text());
}

/// A panic hook gives the terminal back through the same once-only rule as the guard, so a panic
/// that then unwinds through the guard does not give it back twice.
#[test]
fn the_panic_hooks_restore_and_the_guards_never_both_run() {
    let (console, counts) = Counting::new();
    let screen = RawScreen::new(console);
    let restore = screen.restorer();
    restore();
    assert_eq!(counts.restores.load(Ordering::SeqCst), 0, "nothing was taken yet");
    screen.enter().unwrap();
    screen.enter().unwrap();
    assert_eq!(counts.enters.load(Ordering::SeqCst), 1, "taking it again does nothing");
    restore();
    assert_eq!(counts.restores.load(Ordering::SeqCst), 1);
    drop(screen);
    restore();
    assert_eq!(counts.restores.load(Ordering::SeqCst), 1, "given back once, whoever came first");
}

/// The window's keys go up while it waits for the next frame: the connection reads and writes at
/// once. With the player idle (nothing playing, so nothing redraws), a window that held its keys
/// back until the next frame would never get `q` to the player, and would never end.
#[test]
fn a_key_goes_up_while_the_window_waits_for_a_frame_and_q_quits_the_player() {
    within(Duration::from_secs(120), || {
        let name = unique_name();
        running_player(&name, "a");
        let (console, counts) = Counting::new();
        let screen = Screen::default();
        let said = Said::new(&counts);
        let (events, to_keys) = channel::<TermEvent>();
        struct Scripted(Receiver<TermEvent>);
        impl Keys for Scripted {
            fn next(&mut self) -> io::Result<TermEvent> {
                self.0.recv().map_err(|_| io::Error::other("the console is gone"))
            }
            fn more_waiting(&mut self) -> bool {
                false
            }
        }
        let io = Io { out: Box::new(screen.clone()), keys: Box::new(Scripted(to_keys)), said: Box::new(said.clone()) };
        // The test is the user: it presses q once the first frame is on the screen, when the
        // window is waiting for the next one.
        let watching = screen.clone();
        let typist = std::thread::spawn(move || {
            let t = Instant::now();
            while watching.0.lock().unwrap().is_empty() {
                assert!(t.elapsed() < Duration::from_secs(10), "no frame came");
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(300));
            events.send(TermEvent::Key(KeyEvent::new(TermKeyCode::Char('q'), KeyModifiers::NONE))).unwrap();
            events
        });
        let start = || -> io::Result<Started> { panic!("a player runs") };
        let t = Instant::now();
        let code = run_on(RawScreen::new(console), io, start, |start| connect(&name, "a", (100, 30), None, start, PLAYER_READY_WAIT));
        let _events = typist.join().unwrap();
        eprintln!("the window ended {:?} after it opened", t.elapsed());
        assert_eq!(code, 0, "the player quit, and said so");
        assert_eq!(said.text(), "");
        assert_eq!((counts.enters.load(Ordering::SeqCst), counts.restores.load(Ordering::SeqCst)), (1, 1));
        assert!(!screen.0.lock().unwrap().is_empty(), "the player's screen reached the terminal");
    });
}
