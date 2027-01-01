//! `prestissimo-start`, which Windows runs at sign-in while claude.ai is connected: it starts the
//! player quietly (`--headless --at-sign-in`), detached and with no window, and exits. The player
//! here is a stand-in (the `stand_in_started` example), which writes what it was given and exits
//! with a code the test chooses. A player that cannot load, or is not there, is told in
//! headless.log, since nobody is there at sign-in to be told; one that found its own build serving
//! the pipe is no failure.

use prestissimo_protocol::failure;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Temp {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!("prestissimo-start-test-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Temp(p)
    }

    fn args(&self) -> PathBuf {
        self.0.join("args.txt")
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.0.join("prestissimo").join("headless.log")).unwrap_or_default()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn starter() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_prestissimo-start"))
}

fn stand_in() -> PathBuf {
    let path = starter().parent().unwrap().join("examples").join(format!("stand_in_started{}", std::env::consts::EXE_SUFFIX));
    assert!(path.is_file(), "cargo test builds the stand_in_started example at {}", path.display());
    path
}

/// Runs the starter with `player` as the player and the stand-in's exit code `exit`: whether it
/// succeeded, and how long it took.
fn run(temp: &Temp, player: &Path, exit: u32, args: &[&str]) -> (bool, Duration) {
    let t = Instant::now();
    let status = Command::new(starter())
        .args(args)
        .env("PRESTISSIMO_PLAYER", player)
        .env("PRESTISSIMO_STAND_IN_ARGS", temp.args())
        .env("PRESTISSIMO_STAND_IN_EXIT", exit.to_string())
        .env("LOCALAPPDATA", &temp.0)
        .status()
        .expect("the starter runs");
    (status.success(), t.elapsed())
}

#[test]
fn the_starter_starts_the_player_quietly_and_exits() {
    let temp = Temp::new("starts");
    let (ok, took) = run(&temp, &stand_in(), 0, &[]);
    assert!(ok);
    eprintln!("the starter ran for {took:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    assert_eq!(std::fs::read_to_string(temp.args()).unwrap(), "--headless\n--at-sign-in\n", "started as a quiet player");
    assert_eq!(temp.log(), "", "nothing to tell");

    // A player that found its own build serving the pipe is no failure either.
    let temp = Temp::new("same-build");
    assert!(run(&temp, &stand_in(), failure::EXIT_SAME_BUILD as u32, &[]).0);
    assert_eq!(temp.log(), "");
}

#[test]
fn a_player_that_cannot_load_is_told_in_the_log() {
    let temp = Temp::new("missing-dll");
    let (ok, _) = run(&temp, &stand_in(), 0xC000_0135, &[]);
    assert!(ok, "the player was started");
    let log = temp.log();
    assert!(log.contains("prestissimo-start") && log.contains("ended at once"), "{log}");
    assert!(log.contains(&failure::player_exit_sentence(0xC000_0135)), "in the words the window uses: {log}");
}

#[test]
fn a_missing_player_is_told_in_the_log_and_the_check_starts_nothing() {
    let temp = Temp::new("no-player");
    let (ok, _) = run(&temp, &temp.0.join("no-such-player.exe"), 0, &[]);
    assert!(!ok);
    assert!(temp.log().contains("could not start the player at sign-in"), "{}", temp.log());

    // The installer's check: it loads, starts nothing, and says so with 0.
    let temp = Temp::new("check");
    let (ok, _) = run(&temp, &stand_in(), 0, &["--check"]);
    assert!(ok);
    assert!(!temp.args().exists(), "nothing was started");
    assert!(!run(&temp, &stand_in(), 0, &["--what"]).0, "an unknown word is refused");
    assert!(!temp.args().exists());
}
