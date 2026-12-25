//! End to end through the real stack: the app's own logic (no terminal), the synced SQLite
//! library, and the real `prestissimo-engine` process, at volume 0. Needs the Apple Music token, the
//! network and an active audio output, so it runs only by hand:
//!
//!   .\build.ps1 build --release -p prestissimo-engine
//!   .\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine -- --ignored --nocapture
//!
//! Three cases open the real program, `prestissimo.exe` (the window), in a pseudo console and time
//! what a person would see: the first frame from a cold start (the window starts the player), the
//! first frame while a player is already running, and a key to its redraw. They need no token,
//! network or audio output, but they use the control pipe, which is per Windows user, so they run
//! one at a time with no other Prestissimo running (they stop and say so if one is). The player
//! outlives its window, so each case ends by pressing `q`, which quits the player, and waits for
//! its pipe to go:
//!
//!   .\build.ps1 build --release --workspace
//!   .\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine '--' --ignored --nocapture --test-threads=1
//!
//! One more test here is not ignored: the check of the pseudo console driver itself (the one with
//! `pseudo_console_driver` in its name). It starts `cmd.exe`, not Prestissimo, needs no token, network,
//! audio output or control pipe, and runs with the normal suite.
//!
//! Prints timings only (never lyrics or library contents beyond the queried word).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use prestissimo_protocol::control::{pipe_name, ControlRequest, ControlResponse};
use prestissimo_tui::app::search::Section;
use prestissimo_tui::app::{CatalogState, PlayState};
use prestissimo_tui::{App, FakeCatalog, ProcessEngine, Saved, View};
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::Threading::WaitForSingleObject;

#[path = "support/conpty.rs"]
mod conpty;

/// A program built beside this test program: `target\release`, or `target\<triple>\release` from
/// a remote build, where the test program sits in their `deps` folder.
fn built_program(file: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent()?.parent().map(|dir| dir.join(file)))
        .filter(|path| path.exists())
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release").join(file))
}

fn press<C: prestissimo_tui::Catalog, E: prestissimo_tui::EngineLink>(app: &mut App<C, E>, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    app.prepare();
}

/// Runs the app's event handling until `done` holds or `limit` passes; returns the time taken.
fn pump<C: prestissimo_tui::Catalog, E: prestissimo_tui::EngineLink>(
    app: &mut App<C, E>,
    limit: Duration,
    mut done: impl FnMut(&App<C, E>) -> bool,
) -> Option<Duration> {
    let t = Instant::now();
    while t.elapsed() < limit {
        app.poll_engine();
        app.poll_inbox();
        app.prepare();
        app.run_deferred();
        if done(app) {
            return Some(t.elapsed());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    None
}

#[test]
#[ignore = "real engine, network, token and audio output: run by hand"]
fn launch_search_play_next_quit_with_the_real_engine() {
    let engine_exe = built_program("prestissimo-engine.exe");
    assert!(engine_exe.exists(), "build prestissimo-engine first: {}", engine_exe.display());
    std::env::set_var("PRESTISSIMO_ENGINE", &engine_exe);
    let library = prestissimo_library::open(&prestissimo_library::default_path()).expect("library");
    let songs = library.song_count().expect("count");
    assert!(songs > 0, "sync the library first");
    // A query from the library itself: the first word of the first playable song's artist.
    let first = library
        .songs(prestissimo_library::SongSort::Name, 0, 500)
        .unwrap()
        .into_iter()
        .find(|s| s.catalog_id.is_some())
        .expect("a playable song");
    let query: String = first.artist.split_whitespace().next().unwrap_or("a").to_lowercase();

    let launched = Instant::now();
    let mut app = App::new(library, ProcessEngine::new().unwrap(), Saved { volume: 0.0, view: View::Search, ..Saved::default() });
    app.set_rows(30);
    app.enable_auto_warm();
    app.enable_highlight_prefetch();
    let up = pump(&mut app, Duration::from_secs(30), |a| a.engine_alive()).expect("engine came up");
    println!("engine up {} ms after launch ({songs} songs in the library)", up.as_millis());

    // Search like a person: type, look at the results for a moment, Enter.
    press(&mut app, KeyCode::Char('/')); // into the search box
    for c in query.chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert!(!app.search_results().is_empty(), "no results for {query:?}");
    println!("search {query:?}: {} results", app.search_results().len());
    let _ = pump(&mut app, Duration::from_millis(1500), |_| false); // reading the results
    let t = Instant::now();
    press(&mut app, KeyCode::Enter);
    let first_play = pump(&mut app, Duration::from_secs(30), |a| a.player().state == PlayState::Playing || a.player().no_output);
    assert!(
        !app.player().no_output,
        "no audio output is active (connect headphones or wake a monitor with speakers), so nothing can play"
    );
    let first_play = first_play.unwrap_or_else(|| panic!("the chosen song did not play; status: {:?}", app.status()));
    let playing = app.queue().current().and_then(|s| s.catalog_id.clone()).unwrap();
    println!(
        "Enter -> playing: {} ms (launch -> audio {} ms)",
        first_play.as_millis(),
        launched.elapsed().as_millis() - (t.elapsed().as_millis() - first_play.as_millis())
    );

    // Next track: the queue's next song was prefetched and pre-built while this one played.
    let _ = pump(&mut app, Duration::from_secs(3), |_| false);
    press(&mut app, KeyCode::Char('n'));
    let next = pump(&mut app, Duration::from_secs(15), |a| {
        a.player().state == PlayState::Playing && a.queue().current().and_then(|s| s.catalog_id.as_deref()) != Some(&playing)
    })
    .unwrap_or_else(|| {
        panic!(
            "the next song did not play: state {:?}, current is the first song: {}, status {:?}",
            app.player().state,
            app.queue().current().and_then(|s| s.catalog_id.as_deref()) == Some(&playing),
            app.status()
        )
    });
    println!("n -> next song playing: {} ms", next.as_millis());

    // The song runs out: the next one starts by itself (jump to 3 s before the end and wait).
    let before_end = app.queue().current().and_then(|s| s.catalog_id.clone()).unwrap();
    let length = app.player().duration;
    assert!(length > 10.0, "song length {length}");
    let _ = app.handle_control(prestissimo_protocol::control::ControlRequest::Seek { seconds: length - 3.0 });
    let advanced = pump(&mut app, Duration::from_secs(20), |a| {
        a.player().state == PlayState::Playing && a.queue().current().and_then(|s| s.catalog_id.as_deref()) != Some(&before_end)
    })
    .unwrap_or_else(|| panic!("the next song did not start by itself after the end: state {:?}, status {:?}", app.player().state, app.status()));
    println!("song ran out -> next song playing by itself: {} ms after the jump (incl. the last 3 s)", advanced.as_millis());

    // Pause and resume.
    press(&mut app, KeyCode::Char(' '));
    let paused = pump(&mut app, Duration::from_secs(5), |a| a.player().state == PlayState::Paused).expect("paused");
    let _ = pump(&mut app, Duration::from_millis(500), |_| false);
    press(&mut app, KeyCode::Char(' '));
    let resumed = pump(&mut app, Duration::from_secs(5), |a| a.player().state == PlayState::Playing).expect("resumed");
    println!("pause {} ms, resume {} ms", paused.as_millis(), resumed.as_millis());

    press(&mut app, KeyCode::Char('q'));
    assert!(app.should_quit());
    println!("total {} ms", launched.elapsed().as_millis());
}

#[test]
#[ignore = "real engine, network, token and audio output: run by hand"]
fn catalogue_search_finds_and_plays_a_song_from_apple_music() {
    let engine_exe = built_program("prestissimo-engine.exe");
    assert!(engine_exe.exists(), "build prestissimo-engine first: {}", engine_exe.display());
    std::env::set_var("PRESTISSIMO_ENGINE", &engine_exe);
    let library = prestissimo_library::open(&prestissimo_library::default_path()).expect("library");
    let (notifier, inbox) = prestissimo_tui::inbox();
    let mut app = App::new(library, ProcessEngine::new().unwrap(), Saved { volume: 0.0, view: View::Search, ..Saved::default() });
    app.set_inbox(inbox);
    let online = prestissimo_tui::online::start(notifier);
    app.set_catalog_search(move |q| {
        let _ = online.send(q);
    });
    app.set_rows(40);
    app.enable_auto_warm();
    app.enable_highlight_prefetch();

    // A piece unlikely to be in a personal library.
    let query = "eine kleine nachtmusik allegro";
    press(&mut app, KeyCode::Char('/')); // into the search box
    for c in query.chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let typed = Instant::now();
    let answered = pump(&mut app, Duration::from_secs(20), |a| matches!(a.catalog_state(), CatalogState::Ready | CatalogState::Failed(_)))
        .expect("the Apple Music section answered");
    if let CatalogState::Failed(why) = app.catalog_state() {
        panic!("catalogue search failed: {why}");
    }
    let library_hits = app.search_results().len();
    let catalogue = app.catalog_results().to_vec();
    assert!(!catalogue.is_empty(), "Apple Music found nothing for {query:?}");
    println!(
        "Apple Music section: {} songs {} ms after the last key (library: {library_hits} songs)",
        catalogue.len(),
        answered.as_millis()
    );
    let _ = typed;

    // Down past Top Results and the library's sections onto Apple Music's first song, rest a
    // moment, Enter.
    for _ in 0..500 {
        if app.search_cursor_section() == Some(Section::CatalogSongs) {
            break;
        }
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(app.search_cursor_section(), Some(Section::CatalogSongs), "the cursor reaches Apple Music's songs");
    let _ = pump(&mut app, Duration::from_millis(1500), |_| false);
    let t = Instant::now();
    press(&mut app, KeyCode::Enter);
    let played = pump(&mut app, Duration::from_secs(30), |a| a.player().state == PlayState::Playing)
        .unwrap_or_else(|| panic!("the Apple Music song did not play: {:?}", app.status()));
    let now = app.queue().current().and_then(|s| s.catalog_id.clone());
    assert_eq!(now, catalogue[0].catalog_id, "the song under the cursor is the one that plays");
    assert!(app.queue().len() >= catalogue.len(), "the rest of the section is queued after it");
    let _ = t;
    println!("Enter on an Apple Music song (cursor rested on it) -> playing: {} ms", played.as_millis());
    press(&mut app, KeyCode::Char('q'));
    assert!(app.should_quit());
}

// ---- opening the real program ----
//
// What a person sees when they open Prestissimo, timed at the process level: `prestissimo.exe`
// runs in a pseudo console (see `support/conpty.rs`) and the clock stops when the first song's
// name, which the Songs view draws in its first frame, comes out of it. Each case runs the
// program 20 times and prints the median and the 95th percentile, so the figures before and
// after a change are measured the same way.

/// How many times each case opens the program, or presses its key.
const RUNS: usize = 20;
/// The window's size in the pseudo console, in columns and rows.
const COLS: i16 = 120;
const ROWS: i16 = 40;
/// How long a first frame may take before the case fails.
const OPEN_LIMIT: Duration = Duration::from_secs(10);
/// How long the window rests after its first frame before a key is sent: whatever it still draws
/// must be out, so the key's own redraw is the next output.
const SETTLE: Duration = Duration::from_secs(1);
/// How long the player may take to exit after `q` quits it: its plugins have a few seconds to quit.
const QUIT_LIMIT: Duration = Duration::from_secs(10);
/// The time between one key and the next, and how long a key may take to redraw.
const KEY_GAP: Duration = Duration::from_millis(300);
const KEY_LIMIT: Duration = Duration::from_secs(2);
/// The Down arrow, as a terminal sends it.
const DOWN: &[u8] = b"\x1b[B";

/// Folders of the test's own standing in for `%APPDATA%` and `%LOCALAPPDATA%`, so nothing of the
/// user's is read or written. The plugins folder holds one copy of the stand-in plugin's DLL,
/// with a mode, as `hand_over.rs` sets one up. The folders go when this does.
struct Home {
    root: PathBuf,
}

impl Home {
    fn new(case: &str) -> Home {
        let root = std::env::temp_dir().join(format!("prestissimo-e2e-open-{case}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let plugin = root.join("local").join("prestissimo").join("plugins").join("fixture");
        std::fs::create_dir_all(&plugin).expect("a folder for the stand-in plugin");
        let manifest = "id = \"fixture\"\nname = \"Stand-in fixture\"\nversion = \"1.0.0\"\napi = 1\nauthor = \"latticelabs-au\"\ndescription = \"A stand-in\"\nrepository = \"https://github.com/latticelabs-au/prestissimo\"\nmode = true\n";
        std::fs::write(plugin.join("manifest.toml"), manifest).unwrap();
        // Built with this test program (a dev-dependency), in the `deps` folder it sits in.
        let dll = std::env::current_exe().unwrap().parent().unwrap().join("prestissimo_plugin_fixture.dll");
        assert!(dll.exists(), "the stand-in plugin's DLL is built with this test program, beside it: {}", dll.display());
        std::fs::copy(&dll, plugin.join("fixture.dll")).expect("the stand-in plugin's DLL in the plugins folder");
        let home = Home { root };
        home.reset();
        home
    }

    /// No saved state and no logs, as for a program that was never run. The plugin stays.
    fn reset(&self) {
        let _ = std::fs::remove_dir_all(self.root.join("roaming"));
        std::fs::create_dir_all(self.root.join("roaming")).expect("a folder for the saved state");
        if let Ok(entries) = std::fs::read_dir(self.root.join("local").join("prestissimo")) {
            for entry in entries.flatten().filter(|e| e.path().is_file()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// The program's environment on top of this one's: the demo library (50,000 generated songs,
    /// the same the Songs view draws in `ui.rs`), no hand-over to Windows Terminal (the program
    /// is the only one on its console here, which it would take for a double-click), and the
    /// folders above.
    fn env(&self) -> Vec<(&'static str, OsString)> {
        vec![
            ("APPDATA", self.root.join("roaming").into_os_string()),
            ("LOCALAPPDATA", self.root.join("local").into_os_string()),
            ("PRESTISSIMO_DEMO", "1".into()),
            ("PRESTISSIMO_NO_WT", "1".into()),
        ]
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The program's environment as `conpty::launch` takes it.
fn env_of<'a>(vars: &'a [(&'static str, OsString)]) -> Vec<(&'static str, &'a OsStr)> {
    vars.iter().map(|(name, value)| (*name, value.as_os_str())).collect()
}

/// The first song of the demo library: the Songs view draws it on its first list row, in the
/// window's first frame.
fn first_frame_marker() -> String {
    FakeCatalog::demo(50_000).all_songs()[0].name.clone()
}

/// Whether anything serves the control pipe, which is per Windows user and not per folder. It asks
/// without connecting, so a player that runs is not disturbed.
fn pipe_is_served() -> bool {
    let name: Vec<u16> = OsStr::new(&pipe_name()).encode_wide().chain([0]).collect();
    // SAFETY: `name` is a NUL-ended string that lives through the call.
    let free = unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 1) };
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    // Failing with anything but "no such pipe" (every instance busy, say) still means one exists.
    free.as_bool() || std::io::Error::last_os_error().raw_os_error() != Some(ERROR_FILE_NOT_FOUND)
}

fn require_nothing_serves_the_pipe() {
    assert!(
        !pipe_is_served(),
        "Something already serves Prestissimo's control pipe, so a run here would measure that player: quit Prestissimo first (q in its window, or Quit on its icon by the clock; closing the window leaves it running; a player started for an AI client or an installed prs counts too), then run this again"
    );
}

/// After the player quit, its pipe goes with it: the next run starts from nothing.
fn wait_until_the_pipe_is_free() {
    let deadline = Instant::now() + QUIT_LIMIT;
    while pipe_is_served() {
        assert!(Instant::now() < deadline, "the control pipe is still served {QUIT_LIMIT:?} after the player was told to quit");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Ends a run: `q` in the window quits the player (the window only shows it, and closing the
/// window stops nothing), the window ends with it, and the pipe goes.
fn quit_the_player(mut window: Window) {
    window.send(b"q").expect("q into the pseudo console");
    wait_until_the_pipe_is_free();
    window.finish();
}

/// The window of a run, in a pseudo console, and the guarantee that its player goes whatever
/// happens. The player outlives its window and, with the icon by the clock showing, never idles out:
/// a run that fails before [`quit_the_player`] (a first frame that never comes) would leave it
/// serving the pipe for good, every later run would stop with "quit Prestissimo first", and a stray
/// player would sit by the clock. So a window dropped without `quit_the_player` sends `q` itself
/// and waits for the pipe, and failing that ends the players whose program is this test's `exe`
/// (the path is unique to the target folder, so an installed player is never touched).
struct Window {
    pty: Option<conpty::Pty>,
    exe: PathBuf,
}

impl Window {
    /// The window's pseudo console is closed: the run came out as it should.
    fn finish(mut self) {
        if let Some(pty) = self.pty.take() {
            pty.kill();
        }
    }
}

impl std::ops::Deref for Window {
    type Target = conpty::Pty;

    fn deref(&self) -> &conpty::Pty {
        self.pty.as_ref().expect("the window is open until it is finished")
    }
}

impl std::ops::DerefMut for Window {
    fn deref_mut(&mut self) -> &mut conpty::Pty {
        self.pty.as_mut().expect("the window is open until it is finished")
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let Some(mut pty) = self.pty.take() else { return };
        // A failed run: quit the player the way a person does, and wait for the pipe.
        let _ = pty.send(b"q");
        let deadline = Instant::now() + QUIT_LIMIT;
        while pipe_is_served() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        pty.kill();
        if pipe_is_served() {
            end_players_of(&self.exe);
        }
    }
}

/// Ends every running `prestissimo.exe` whose program file is `exe` (see [`Window`]).
fn end_players_of(exe: &Path) {
    let script = "Get-Process prestissimo -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $env:PRESTISSIMO_E2E_EXE } | Stop-Process -Force";
    let _ = Command::new("powershell").args(["-NoProfile", "-Command", script]).env("PRESTISSIMO_E2E_EXE", exe).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// The window, in a pseudo console.
fn start_window(exe: &Path, vars: &[(&'static str, OsString)]) -> Window {
    let pty = conpty::launch(exe, &[], &env_of(vars), COLS, ROWS).unwrap_or_else(|e| panic!("could not start {} in a pseudo console: {e}", exe.display()));
    Window { pty: Some(pty), exe: exe.to_path_buf() }
}

/// The time to the first frame, or a failure that says what was waited for.
fn first_frame(window: &mut conpty::Pty, marker: &str, run: usize) -> Duration {
    window
        .wait_for(marker.as_bytes(), OPEN_LIMIT)
        .unwrap_or_else(|| panic!("run {run}: the window drew no first frame (a song named {marker:?}) within {OPEN_LIMIT:?}"))
}

/// A player with no window, started as an AI client's server starts one.
struct Headless(Child);

impl Headless {
    fn start(exe: &Path, vars: &[(&'static str, OsString)]) -> Headless {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let child = Command::new(exe)
            .arg("--headless")
            .envs(vars.iter().map(|(name, value)| (*name, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap_or_else(|e| panic!("could not start {} --headless: {e}", exe.display()));
        Headless(child)
    }

    /// Whether the player still runs.
    fn runs(&mut self) -> bool {
        self.0.try_wait().ok().flatten().is_none()
    }

    /// Whether the player has exited within `limit`, as it does once it is told to quit. It waits
    /// on the process handle, so it returns the moment the player is gone.
    fn exits_within(&mut self, limit: Duration) -> bool {
        // SAFETY: the handle is the child's own, and stays open as long as `self.0` does.
        unsafe { WaitForSingleObject(HANDLE(self.0.as_raw_handle()), u32::try_from(limit.as_millis()).unwrap_or(u32::MAX)) == WAIT_OBJECT_0 }
    }

    /// Returns once its control pipe answers a request (the pipe is served before its loop runs,
    /// and a request waits for the loop).
    fn wait_until_it_answers(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if matches!(ask(&ControlRequest::NowPlaying), Ok(ControlResponse::NowPlaying { .. })) {
                return;
            }
            assert!(self.0.try_wait().ok().flatten().is_none(), "the headless player ended before its control pipe answered");
            assert!(Instant::now() < deadline, "the headless player's control pipe did not answer NowPlaying within 15 s");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

impl Drop for Headless {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// One request through the control pipe, as prestissimo-mcp sends it, and its answer.
fn ask(request: &ControlRequest) -> std::io::Result<ControlResponse> {
    let pipe = std::fs::OpenOptions::new().read(true).write(true).open(pipe_name())?;
    let mut line = serde_json::to_string(request).map_err(std::io::Error::other)?;
    line.push('\n');
    (&pipe).write_all(line.as_bytes())?;
    let mut answer = String::new();
    BufReader::new(&pipe).read_line(&mut answer)?;
    serde_json::from_str(&answer).map_err(std::io::Error::other)
}

/// Prints the median and the 95th percentile of `times`, in milliseconds (the percentile as
/// `ui.rs` takes it: the value that 95 in 100 are at or under).
fn report(label: &str, times: &[Duration]) {
    let mut sorted = times.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    let median = if n % 2 == 1 { sorted[n / 2] } else { (sorted[n / 2 - 1] + sorted[n / 2]) / 2 };
    let p95 = sorted[(n * 95).div_ceil(100) - 1];
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    println!("{label}: median {:.1} ms, p95 {:.1} ms", ms(median), ms(p95));
}

#[test]
#[ignore = "the real program in a pseudo console: run by hand"]
fn opening_the_window_cold_draws_its_first_frame() {
    let exe = built_program("prestissimo.exe");
    assert!(exe.exists(), "build prestissimo first (.\\build.ps1 build --release --workspace): {}", exe.display());
    let home = Home::new("cold");
    let (vars, marker) = (home.env(), first_frame_marker());
    let mut times = Vec::new();
    for run in 0..RUNS {
        home.reset();
        require_nothing_serves_the_pipe();
        let mut window = start_window(&exe, &vars);
        let first = first_frame(&mut window, &marker, run);
        quit_the_player(window);
        times.push(first);
    }
    report("cold open -> first frame", &times);
}

#[test]
#[ignore = "the real program in a pseudo console: run by hand"]
fn opening_the_window_with_a_player_running_draws_its_first_frame() {
    let exe = built_program("prestissimo.exe");
    assert!(exe.exists(), "build prestissimo first (.\\build.ps1 build --release --workspace): {}", exe.display());
    let home = Home::new("player");
    let (vars, marker) = (home.env(), first_frame_marker());
    let mut times = Vec::new();
    for run in 0..RUNS {
        home.reset();
        require_nothing_serves_the_pipe();
        // The player answers before the window opens, so the window finds it serving the pipe.
        let mut player = Headless::start(&exe, &vars);
        player.wait_until_it_answers();
        let mut window = start_window(&exe, &vars);
        let first = first_frame(&mut window, &marker, run);
        // The figure counts only if the window attached to this player: it is the one that still
        // runs and serves the pipe (a window starts a player of its own only when none serves it).
        // This is checked after the time was taken.
        assert!(
            player.runs() && pipe_is_served(),
            "run {run}: the player that was started first no longer runs, so this run did not measure an attach to a running player"
        );
        quit_the_player(window);
        assert!(player.exits_within(QUIT_LIMIT), "run {run}: the player that q quit was still running {QUIT_LIMIT:?} later");
        times.push(first);
    }
    report("open with a player running -> first frame", &times);
}

#[test]
#[ignore = "the real program in a pseudo console: run by hand"]
fn a_key_in_the_window_redraws() {
    let exe = built_program("prestissimo.exe");
    assert!(exe.exists(), "build prestissimo first (.\\build.ps1 build --release --workspace): {}", exe.display());
    let home = Home::new("key");
    let (vars, marker) = (home.env(), first_frame_marker());
    require_nothing_serves_the_pipe();
    let mut window = start_window(&exe, &vars);
    first_frame(&mut window, &marker, 0);
    std::thread::sleep(SETTLE);
    // Down moves the cursor row in the Songs view, so the screen changes and the program draws.
    let mut times = Vec::new();
    for key in 0..RUNS {
        let sent = Instant::now();
        window.send(DOWN).expect("a key into the pseudo console");
        let drawn = window
            .wait_for(b"", KEY_LIMIT)
            .unwrap_or_else(|| panic!("key {key}: the window drew nothing within {KEY_LIMIT:?} of the Down arrow"));
        times.push(drawn);
        std::thread::sleep(KEY_GAP.saturating_sub(sent.elapsed()));
    }
    quit_the_player(window);
    report("key -> frame", &times);
}

/// The driver itself, on `cmd.exe`, with no Prestissimo and no control pipe. It runs with the
/// normal suite. Output is timed from the launch or from the last key (never from earlier), a
/// needle that never comes gives `None` when its limit is up, the environment given reaches the
/// program, and a key typed in reaches it.
#[test]
fn the_pseudo_console_driver_times_output_and_takes_keys() {
    let system = std::env::var_os("SystemRoot").expect("Windows sets SystemRoot");
    let cmd = Path::new(&system).join("System32").join("cmd.exe");
    let open = |args: &[&str], env: &[(&str, &OsStr)]| {
        conpty::launch(&cmd, args, env, 80, 25).unwrap_or_else(|e| panic!("could not start {} in a pseudo console: {e}", cmd.display()))
    };
    let limit = Duration::from_secs(10);

    // The environment on top of this one's reaches the program, and the time counts from the launch.
    let launched = Instant::now();
    // `/D` skips cmd.exe's AutoRun commands (clink, say), which would print into the output and
    // change the prompt this check waits for.
    let mut pty = open(&["/D", "/Q", "/C", "echo", "%PRESTISSIMO_PTY_CHECK%-seen"], &[("PRESTISSIMO_PTY_CHECK", OsStr::new("env"))]);
    let took = pty.wait_for(b"env-seen", limit).expect("cmd.exe printed the word its environment gave it");
    assert!(took <= launched.elapsed(), "the time is from the launch, so it cannot be longer than the time since it: {took:?}");
    pty.kill();

    // A key typed in, and the output it causes. This one keeps cmd.exe's echo on: `/Q` turns it
    // off, and cmd.exe then shows no prompt to wait for. The prompt is set to the drive and folder
    // and `>` (`$P$G`, cmd.exe's own default), as a user's own `PROMPT` setting might not end in `>`.
    let mut pty = open(&["/D"], &[("PROMPT", OsStr::new("$P$G"))]);
    pty.wait_for(b">", limit).expect("cmd.exe showed its prompt");
    let sent = Instant::now();
    pty.send(b"echo typed-here\r").unwrap();
    let echoed = pty.wait_for(b"typed-here", limit).expect("the typed line came back");
    assert!(echoed <= sent.elapsed(), "the time is from the send, not from the launch: {echoed:?} against {:?} since the send", sent.elapsed());

    // A needle that never comes is None when its limit is up: not at once, because the limit
    // counts from the send and not from the launch, and not a hang.
    let sent = Instant::now();
    pty.send(b"\r").unwrap();
    assert!(pty.wait_for(b"never printed", Duration::from_millis(300)).is_none(), "a needle that never comes is None");
    let waited = sent.elapsed();
    assert!(waited >= Duration::from_millis(250), "the limit counts from the send, so the wait runs about 300 ms: {waited:?}");
    assert!(waited < Duration::from_secs(5), "a limit is not a hang: {waited:?}");

    // With no needle, the first output of any kind: a bare Enter makes cmd.exe draw a new prompt.
    let sent = Instant::now();
    pty.send(b"\r").unwrap();
    let redrawn = pty.wait_for(b"", limit).expect("the program drew after a key");
    assert!(redrawn <= sent.elapsed(), "the time is from the send: {redrawn:?}");
    pty.kill();
}
