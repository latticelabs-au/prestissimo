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
//! Four more ignored cases run the real player, `prestissimo.exe --headless`, with its own library
//! and the real engine, and look at it from outside, through its control pipe and its processes. A
//! window is attached the way `window::run` attaches one, with no terminal. Each starts the
//! programs it needs, ends them as it ends whatever way that is, and stops with a message when a
//! precondition is missing (a player already running, no sign-in, no built program). They play at
//! volume 0, read the song to play from the user's synced library (read only), and run in the same
//! isolated folders as the cases above:
//!
//! - `closing_the_window_keeps_playing`: a window closes while a song plays, and three seconds
//!   later the song has played on by at least 2.5 s, in the same engine.
//! - `a_window_opening_warms_the_engine`: the engine has exited, a window attaches, and the time to
//!   the engine being warm is printed (20 windows, one player; about 12 minutes).
//! - `a_new_build_takes_over_at_the_same_place`: a second player of another build, a copy of the
//!   program with another write time, takes over from the player that plays; the times to serving
//!   the pipe and to playing the song on from the same place are printed (20 runs).
//! - `the_player_idles_within_45_mb`: 11 minutes after it started, with its engine exited, the
//!   player holds at most 45 MB (the case takes 11 minutes).
//!
//! They need the saved sign-in, the network, a synced library and, for all but the last, an active
//! audio output:
//!
//!   .\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine closing_the_window '--' --ignored --nocapture --test-threads=1
//!
//! One more ignored case, `resuming_after_the_engine_idled_out` (issue #101), runs the app in process
//! with the real engine, as the launch case does, with the user's own sign-in and library. It plays
//! a song, pauses it a few seconds in, and waits until the engine has exited on its own (its idle
//! limit is 15 s here, not ten minutes). Three times it then presses Space and times that to the
//! song playing: the cold resume, which asserts only that the song plays from the place it was
//! paused at. Three more times the person first comes back to the PC (the app hears it as it hears an
//! unlock, a resume or the window gaining focus), the case waits until the new engine is warm and
//! has the song built at its place, and then times Space to the song playing: within 250 ms, at the
//! place. A last time the person comes back and plays nothing, and the engine must exit again after
//! its idle limit. It prints both figures:
//!
//!   .\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine resuming_after '--' --ignored --nocapture --test-threads=1
//!
//! One more ignored case, `songs_play_on_past_the_end_of_their_first_licence` (issue #106), runs
//! `prestissimo-engine serve` on its own, over its pipes, with two songs from the user's library (A
//! of 5 minutes 20 or more: it skips without one). Apple's licences run out 15 minutes after they
//! are taken, and the engine renews each one it holds in place 90 s before. Both songs are built
//! ahead, paused, at the start. A is played about 11 minutes later and must play straight through,
//! with no seek, to a minute past its first licence's end, its licence renewed as it plays. B waits,
//! paused, its licence renewed meanwhile; once A is done (B's first licence has run out by then) B's
//! Play must start the pipeline built ahead at once and play for a minute. Nothing is prepared
//! again. It prints the timeline (each preparation and renewal with when its licence runs out, the
//! Plays, where the song playing was every 30 seconds) and takes about 17 minutes:
//!
//!   .\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine first_licence '--' --ignored --nocapture --test-threads=1
//!
//! Three more tests here are not ignored, and run with the normal suite. None starts Prestissimo,
//! and none needs a token, network, audio output or control pipe. One checks the pseudo console
//! driver itself (the one with `pseudo_console_driver` in its name), on `cmd.exe`. Another
//! (`the_player_cases_read`) checks the helpers the player cases read their figures with: the
//! engine's log, the process list and the memory call. The third (`the_licence_case_reads`) checks
//! how the licence case reads the engine's log lines on the songs' licences.
//!
//! Prints timings only (never lyrics or library contents beyond the queried word).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use prestissimo_library::{Album, LibrarySource, Playlist, Song};
use prestissimo_protocol::control::{pipe_name, ControlRequest, ControlResponse, NowPlaying, SongInfo};
use prestissimo_protocol::{Command as EngineCommand, Event};
use prestissimo_protocol::window::{read_output, Key, KeyCode as WindowKeyCode, KeyKind, WindowInput, WindowOutput};
use prestissimo_tui::app::search::Section;
use prestissimo_tui::app::{CatalogState, PlayState, SearchRow, WARM_RETRY};
use prestissimo_tui::control::player_args;
use prestissimo_tui::engine::Waker;
use prestissimo_tui::state::{self, OpenOn};
use prestissimo_tui::window::{self, Attached, Outcome, Started, Waited, PLAYER_READY_WAIT};
use prestissimo_tui::{App, EngineLink, FakeCatalog, ProcessEngine, Saved, View};
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX, PROCESS_MEMORY_COUNTERS_EX2};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows::Win32::System::Threading::{GetCurrentProcess, WaitForSingleObject};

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
    // A fresh search puts the cursor on the library's first row in display order (Artists, Albums,
    // Playlists, Songs), so Enter there opens an artist's page. Down to the first library song
    // that can play, as a person looking for a song does.
    let mut under_cursor = None;
    for _ in 0..100 {
        if app.search_cursor_section() == Some(Section::Songs) {
            if let Some(SearchRow::Library(song)) = app.search_row_at_cursor() {
                if song.catalog_id.is_some() {
                    under_cursor = song.catalog_id.clone();
                    break;
                }
            }
        }
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(app.search_cursor_section(), Some(Section::Songs), "the cursor reaches the library's songs");
    let under_cursor = under_cursor.expect("a library song that can play, under the cursor");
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
    assert_eq!(playing, under_cursor, "the song under the cursor is the one that plays");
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
    // The engine is asked to prepare the song under the cursor only once it is up: say which it was.
    println!("engine alive when the cursor came to rest: {}", app.engine_alive());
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
        Headless::start_with(exe, &["--headless"], vars)
    }

    /// The program with `args`. Of the variables that change what a player does, only `vars` reach
    /// it: one this program's own environment has (the engine of an earlier case, say) does not.
    fn start_with(exe: &Path, args: &[&str], vars: &[(&'static str, OsString)]) -> Headless {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let child = Command::new(exe)
            .args(args)
            .env_remove("PRESTISSIMO_DEMO")
            .env_remove("PRESTISSIMO_ENGINE")
            .env_remove("PRESTISSIMO_ENGINE_IDLE_SECS")
            .envs(vars.iter().map(|(name, value)| (*name, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap_or_else(|e| panic!("could not start {} {}: {e}", exe.display(), args.join(" ")));
        Headless(child)
    }

    /// The player's process id.
    fn id(&self) -> u32 {
        self.0.id()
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

// ---- the player outlives its window ----
//
// Since soft close the window is a view of the player: closing it stops nothing, a window that
// opens warms a stopped engine, and a new build takes over from the player that plays. These cases
// run the real player (`prestissimo.exe --headless` with its own library, not the demo) with the
// real engine, and look at it from outside, through its control pipe and its processes. A window
// is attached the way `window::run` attaches one (`window::connect`), without a terminal.
//
// Three of them play a real song at volume 0 and need the saved sign-in, the network and an active
// audio output; they take the song from the library the user has synced, read only. The memory
// case needs the sign-in and that synced library, and no audio output. Each runs in the same
// isolated folders as the cases above, and the player is given only what it needs of the user's
// setup: the sign-in in its environment (never printed), a library of that one song synced just
// now (so nothing syncs), Apple's cached developer token and the engine's warm-up seed when the
// user has them, and a saved state with the volume at 0. Every program a case starts ends as the
// case does, whatever way it ends.

/// A song at least this long is played, so it cannot end during a case.
const MIN_SONG_MS: u32 = 90_000;
/// How long a song may take to play after the Play (the engine starts or is warm, the song is
/// prepared, the audio starts).
const PLAY_LIMIT: Duration = Duration::from_secs(30);
/// How long a window stays open, and how long the case waits after it closed.
const WINDOW_OPEN: Duration = Duration::from_secs(1);
const AFTER_CLOSE: Duration = Duration::from_secs(3);
/// The least a song's place moves on in [`AFTER_CLOSE`]: the player reports it every 250 ms.
const LEAST_ADVANCE: f64 = 2.5;
/// How often the case asks what plays while it looks for a gap, and how far the place may step back
/// between answers: the player's bar runs ahead of the engine's last report and snaps to the next,
/// so it can step back a little, never by the second or more that a restart of the song would.
const SAMPLE_EVERY: Duration = Duration::from_millis(100);
const STEP_BACK_SLACK: f64 = 0.5;
/// A song plays this long before a new build takes over from the player that plays it, so the
/// take-over is at a place well into it.
const PLAYED_BEFORE_TAKE_OVER: f64 = 3.0;
/// How long a take-over may take in all, from the new player's start. The longest it can is the
/// look at what plays, the preparation, and the wait for the other player to exit.
const TAKE_OVER_LIMIT: Duration = Duration::from_secs(40);
/// A new player's place may be this far ahead of what the old one's place and the time since
/// allow, before the case says it did not play on from the same place.
const PLACE_SLACK: f64 = 1.0;
/// The engine exits this many seconds after it last had work, so a case does not wait for the
/// default ten minutes.
const ENGINE_IDLE_SECS: &str = "10";
/// [`ENGINE_IDLE_SECS`] as a time (`the_player_cases_read_...` holds the two equal).
const ENGINE_IDLE: Duration = Duration::from_secs(10);
/// What the engine's own start and exit may add to the times above.
const ENGINE_SLACK: Duration = Duration::from_secs(10);
/// How long the player may take to start its engine as it starts.
const ENGINE_COMES: Duration = Duration::from_secs(20);
/// How long the engine may take to exit afterwards. The engine counts a warm-up in progress as
/// work, and gives a warm-up up to its own `WARM_LIMIT` (60 s, `crates/engine/src/serve.rs`)
/// before it gives up. Its idle limit then starts, so the longest it can take is that, the idle
/// limit and its start-up slack (80 s), and a budget shorter than that fails on a warm-up the
/// engine itself allows.
const ENGINE_GOES: Duration = Duration::from_secs(WARM_LIMIT.as_secs() + ENGINE_IDLE.as_secs() + ENGINE_SLACK.as_secs());
/// How long the engine may take to say it is warm (the engine's own limit for a warm-up).
const WARM_LIMIT: Duration = Duration::from_secs(60);
/// A window opening warms the engine only this long after the last warm-up (`app::WARM_RETRY`),
/// and the case waits this much longer than that.
const WARM_MARGIN: Duration = Duration::from_secs(2);
/// The player's memory is read this long after it started, as the plan asks (11 idle minutes), by
/// which time its engine has long since exited.
const IDLE_READ_AT: Duration = Duration::from_secs(11 * 60);
/// The owner's figure for the idle player, in megabytes.
const IDLE_LIMIT_MB: f64 = 45.0;
/// How many of the engine's last log lines a case that gave up on it prints.
const ENGINE_LOG_LINES: usize = 30;

/// What the cases that run the real player take of the user's own setup, read only: the Apple Music
/// sign-in, and a song to play from the library the user has synced. The token goes to the
/// programs under test in their environment and is never printed: this type has no `Debug`.
struct Apple {
    token: String,
    song: Song,
}

impl Apple {
    fn require() -> Apple {
        let (token, songs) = Apple::require_library();
        let song = songs
            .into_iter()
            .find(|s| s.duration_ms >= MIN_SONG_MS)
            .unwrap_or_else(|| panic!("no song of {} s or more with a catalogue id in the first 2,000 songs of the library: sync it first", MIN_SONG_MS / 1000));
        Apple { token, song }
    }

    /// The sign-in, and the songs with a catalogue id (radio aside) among the first 2,000 of the
    /// library.
    fn require_library() -> (String, Vec<Song>) {
        let token = std::env::var("PRESTISSIMO_USER_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty())
            .or_else(|| prestissimo_apple::saved_user_token(&prestissimo_apple::user_token_path()).ok().flatten())
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| panic!("these cases play through Apple Music and need the saved sign-in: run `prestissimo setup` first (or set PRESTISSIMO_USER_TOKEN)"));
        let library = prestissimo_library::open_read_only(&prestissimo_library::default_path())
            .unwrap_or_else(|e| panic!("sync the library first (these cases play a song from it): {e:#}"));
        let songs = library
            .songs(prestissimo_library::SongSort::Name, 0, 2000)
            .expect("the library's songs")
            .into_iter()
            .filter(|s| s.catalog_id.as_deref().is_some_and(|id| !prestissimo_apple::radio::is_radio_id(id)))
            .collect();
        (token, songs)
    }

    /// The song as the control protocol carries it.
    fn info(&self) -> SongInfo {
        let song = &self.song;
        SongInfo { catalog_id: song.catalog_id.clone(), name: song.name.clone(), artist: song.artist.clone(), album: song.album.clone(), duration_ms: song.duration_ms, rating: None }
    }
}

/// A library source with one song in it, to give the player a library that is neither empty nor
/// stale, so that it syncs nothing.
struct OneSong(Song);

impl LibrarySource for OneSong {
    fn songs(&self, progress: &mut dyn FnMut(usize, Option<usize>)) -> anyhow::Result<Vec<Song>> {
        progress(1, Some(1));
        Ok(vec![self.0.clone()])
    }

    fn albums(&self) -> anyhow::Result<Vec<Album>> {
        Ok(Vec::new())
    }

    fn playlists(&self) -> anyhow::Result<Vec<Playlist>> {
        Ok(Vec::new())
    }

    fn playlist_tracks(&self, _: &Playlist) -> anyhow::Result<Vec<Song>> {
        Ok(Vec::new())
    }
}

impl Home {
    /// The player's own folder in the isolated `%LOCALAPPDATA%`, and in the isolated `%APPDATA%`.
    fn local(&self) -> PathBuf {
        self.root.join("local").join("prestissimo")
    }

    fn roaming(&self) -> PathBuf {
        self.root.join("roaming").join("prestissimo")
    }

    /// What the real player needs of the user's setup, after [`Home::reset`]: a library of the one
    /// song, synced just now; the saved state at volume 0 on the Songs view (so a window shows no
    /// Home page to fetch) with Autoplay off (so nothing asks Apple for more songs to queue, and
    /// every run plays the one song); and what the user's own player has cached, which a player of
    /// this folder would otherwise fetch or build first: Apple's public developer token, and the
    /// engine's warm-up seed (the encrypted start of a song that has no license).
    fn seed(&self, apple: &Apple) {
        let local = self.local();
        std::fs::create_dir_all(&local).expect("a folder for the player's files");
        let mut library = prestissimo_library::open(&local.join("library.db")).expect("a library of the test's own");
        library.sync(&OneSong(apple.song.clone()), &mut |_| {}).expect("a library of one song");
        drop(library);
        let saved = Saved { volume: 0.0, view: View::Songs, open_on: OpenOn::Songs, autoplay: false, ..Saved::default() };
        state::save(&self.roaming().join("state.json"), &saved).expect("the saved state");
        let theirs = prestissimo_apple::cache_dir();
        let _ = std::fs::copy(theirs.join("dev-token.txt"), local.join("dev-token.txt"));
        let seed = local.join("warm-seed");
        if !seed.join("segment.bin").exists() {
            let _ = std::fs::create_dir_all(&seed);
            for file in ["init.bin", "segment.bin"] {
                let _ = std::fs::copy(theirs.join("warm-seed").join(file), seed.join(file));
            }
        }
    }

    /// The environment of a real player on top of this one's: the isolated folders, the user's
    /// sign-in, and `extra`. The demo is not on (a case stops before it starts if this program's
    /// environment has it on, see [`require_a_real_player`]).
    fn real_env(&self, apple: &Apple, extra: &[(&'static str, &str)]) -> Vec<(&'static str, OsString)> {
        let mut vars = vec![
            ("APPDATA", self.root.join("roaming").into_os_string()),
            ("LOCALAPPDATA", self.root.join("local").into_os_string()),
            ("PRESTISSIMO_USER_TOKEN", apple.token.clone().into()),
        ];
        vars.extend(extra.iter().map(|(name, value)| (*name, OsString::from(value))));
        vars
    }
}

/// The programs a real-player case needs, or a failure that says what to build.
fn require_a_real_player() -> PathBuf {
    assert!(std::env::var_os("PRESTISSIMO_DEMO").is_none(), "PRESTISSIMO_DEMO is set in this environment: it would put the demo library in the player, so unset it");
    let engine = built_program("prestissimo-engine.exe");
    assert!(engine.exists(), "build prestissimo-engine first (.\\build.ps1 build --release --workspace): {}", engine.display());
    let exe = built_program("prestissimo.exe");
    assert!(exe.exists(), "build prestissimo first (.\\build.ps1 build --release --workspace): {}", exe.display());
    exe
}

/// What the player serving the pipe says it plays, and its build; an error when none answers.
fn heard() -> io::Result<(Option<NowPlaying>, Option<String>)> {
    match ask(&ControlRequest::NowPlaying)? {
        ControlResponse::NowPlaying { now, build } => Ok((now, build)),
        ControlResponse::Error { message } => Err(io::Error::other(message)),
        _ => Err(io::Error::other("an answer that is not what plays")),
    }
}

/// The build of the player serving the pipe, which a window has to name to pair with it.
fn the_players_build() -> String {
    match heard() {
        Ok((_, Some(build))) => build,
        Ok((_, None)) => panic!("the player did not say its build"),
        Err(e) => panic!("the player did not answer: {e}"),
    }
}

/// Plays `song` at once, as an AI client's Play does, and fails unless the player took it.
fn play(song: &SongInfo) {
    match ask(&ControlRequest::Play { songs: vec![song.clone()], start: 0 }) {
        Ok(ControlResponse::Ok) => {}
        Ok(ControlResponse::Error { message }) => panic!("the player did not take the Play: {message}"),
        Ok(_) => panic!("the player answered the Play with something else than Ok"),
        Err(e) => panic!("the Play did not reach the player: {e}"),
    }
}

/// Waits until `song` plays and its place is `at_least` seconds on, and returns what the player
/// said then.
fn wait_until_it_plays(song: &SongInfo, at_least: f64) -> NowPlaying {
    let deadline = Instant::now() + PLAY_LIMIT;
    loop {
        let seen = match heard() {
            Ok((Some(now), _)) if now.state == "playing" && now.song.catalog_id == song.catalog_id && now.position >= at_least => return now,
            Ok((Some(now), _)) => format!("{} at {:.1} s", now.state, now.position),
            Ok((None, _)) => "nothing playing".to_owned(),
            Err(e) => format!("no answer ({e})"),
        };
        assert!(
            Instant::now() < deadline,
            "the song was not playing {at_least} s in within {PLAY_LIMIT:?} of the Play (last seen: {seen}); this needs the saved sign-in, the network and an active audio output"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What the player says plays now, which must be `song` playing: a player that has stopped or
/// paused it fails the case at once, without waiting for it to play.
fn now_playing_of(song: &SongInfo, when: &str) -> NowPlaying {
    match heard() {
        Ok((Some(now), _)) if now.song.catalog_id == song.catalog_id => {
            assert_eq!(now.state, "playing", "the player is {} {when}, not playing", now.state);
            now
        }
        Ok((Some(_), _)) => panic!("the player plays another song {when}"),
        Ok((None, _)) => panic!("the player plays nothing {when}"),
        Err(e) => panic!("the player did not answer {when}: {e}"),
    }
}

/// Asks what plays every [`SAMPLE_EVERY`] for `how_long` after `from` (an answer given before), and
/// fails the case when the song is not playing at any answer or its place steps back by more than
/// [`STEP_BACK_SLACK`] from the furthest it has been. The protocol has no gap event and the engine
/// logs neither a pause and resume nor a restart of the song, so this is what shows them. Returns
/// the last answer.
fn watch_it_play_on(song: &SongInfo, from: &NowPlaying, how_long: Duration, when: &str) -> NowPlaying {
    let until = Instant::now() + how_long;
    let mut furthest = from.position;
    loop {
        std::thread::sleep(SAMPLE_EVERY);
        let now = now_playing_of(song, when);
        assert!(
            now.position >= furthest - STEP_BACK_SLACK,
            "the place went back from {furthest:.2} s to {:.2} s {when}: the song restarted, or stopped and played again",
            now.position
        );
        furthest = furthest.max(now.position);
        if Instant::now() >= until {
            return now;
        }
    }
}

/// A window attached the way `window::run` does it: `window::connect` to the player serving the
/// pipe, which is never to start one here. The player draws for it until it is dropped.
fn attach_window(build: &str) -> Attached {
    let mut no_start = || -> io::Result<Started> { Err(io::Error::other("a player runs, so no window starts one here")) };
    match window::connect(&pipe_name(), build, (COLS as u16, ROWS as u16), None, &mut no_start, PLAYER_READY_WAIT) {
        Outcome::Attached(attached) => attached,
        other => panic!("the window did not attach to the player: {other:?}"),
    }
}

/// Reads the window's first frame, so that the window has been drawn for, and gives the window
/// back. The frame is read on a thread, so a player that never draws fails the case after
/// [`OPEN_LIMIT`] and does not hang it.
fn draws_its_first_frame(mut window: Attached) -> Attached {
    // The reader goes to a thread of its own and comes back; the rest of the window stays here.
    let mut reader = std::mem::replace(&mut window.reader, Box::new(std::io::empty()));
    let (tx, rx) = mpsc::channel();
    let reading = std::thread::spawn(move || {
        let drawn = matches!(read_output(&mut reader), Ok(WindowOutput::Frame(_)));
        let _ = tx.send(drawn);
        reader
    });
    assert!(matches!(rx.recv_timeout(OPEN_LIMIT), Ok(true)), "the window was not drawn for within {OPEN_LIMIT:?} of attaching");
    window.reader = reading.join().expect("the thread that read the first frame");
    window
}

/// A key typed in an attached window, as the window sends it.
fn type_into(window: &mut Attached, c: char) {
    let key = WindowInput::Key(Key { code: WindowKeyCode::Char(c), modifiers: 0, kind: KeyKind::Press, pasted: false });
    let mut line = serde_json::to_string(&key).expect("a key always encodes");
    line.push('\n');
    window.writer.write_all(line.as_bytes()).expect("the key into the window's connection");
}

/// Ends a player the way a person does: `q` in a window. Then the player exits and its pipe goes.
fn quit_in(window: &mut Attached, player: &mut Headless) {
    type_into(window, 'q');
    assert!(player.exits_within(QUIT_LIMIT), "the player was still running {QUIT_LIMIT:?} after q");
    wait_until_the_pipe_is_free();
}

/// The ids of the processes named `name` (letters of any case) that the process `parent` started.
fn children_named(parent: u32, name: &str) -> Vec<u32> {
    // SAFETY: a snapshot of the running programs, closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.expect("a list of the running programs");
    let mut found = Vec::new();
    let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    // SAFETY: `entry` is a valid out value, and `snapshot` is open, for each of the calls.
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();
    while more {
        let name_end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
        if entry.th32ParentProcessID == parent && String::from_utf16_lossy(&entry.szExeFile[..name_end]).eq_ignore_ascii_case(name) {
            found.push(entry.th32ProcessID);
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
    }
    // SAFETY: the snapshot handle is ours, and not used again.
    let _ = unsafe { CloseHandle(snapshot) };
    found
}

/// The ids of the `prestissimo-engine.exe` processes that the player `parent` started.
fn engines_of(parent: u32) -> Vec<u32> {
    children_named(parent, "prestissimo-engine.exe")
}

/// The last `lines` lines of the engine's log at `log`, for a failure's message: what the engine
/// was doing when the case gave up waiting for it.
fn engine_log_tail(log: &Path, lines: usize) -> String {
    let text = match std::fs::read(log) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) => return format!("(the engine's log could not be read: {e})"),
    };
    let all: Vec<&str> = text.lines().collect();
    if all.is_empty() {
        return "(the engine's log is empty)".to_owned();
    }
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// Waits until the player `pid` has no engine running. The engine's log (`log`) is in the failure's
/// message, so a limit missed shows what the engine was still doing.
fn wait_until_the_engine_is_gone(pid: u32, log: &Path) {
    let deadline = Instant::now() + ENGINE_GOES;
    while !engines_of(pid).is_empty() {
        assert!(
            Instant::now() < deadline,
            "the player's engine was still running {ENGINE_GOES:?} on, though it exits after {ENGINE_IDLE_SECS} s with nothing to do (after a warm-up of up to {WARM_LIMIT:?}). The engine's log, its last {ENGINE_LOG_LINES} lines:\n{}",
            engine_log_tail(log, ENGINE_LOG_LINES)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Waits until the player `pid` has started its engine, as it does as it starts (the warm-up), and
/// that engine has exited on its own.
fn wait_until_the_engine_has_come_and_gone(pid: u32, log: &Path) {
    let deadline = Instant::now() + ENGINE_COMES;
    while engines_of(pid).is_empty() {
        assert!(
            Instant::now() < deadline,
            "the player started no engine within {ENGINE_COMES:?}: it warms its engine as it starts, which needs the saved sign-in and a song in the library, and Settings' warm-up on"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    wait_until_the_engine_is_gone(pid, log);
}

/// What the engine writes to its log from the moment this is made (the log's length then) on. The
/// log is opened once, and each read takes only what was appended since, so a case that times the
/// engine's warm-up does not read the whole file every few milliseconds beside the engine. The
/// engine appends to it, and rotates it only past 4 MB, which a case does not reach.
struct EngineLog {
    path: PathBuf,
    file: Option<std::fs::File>,
    from: u64,
    said: Vec<u8>,
}

impl EngineLog {
    /// The log at `path` as it is now: what it holds is not read, what is appended is.
    fn at(path: &Path) -> EngineLog {
        EngineLog { path: path.to_path_buf(), file: None, from: std::fs::metadata(path).map_or(0, |m| m.len()), said: Vec::new() }
    }

    /// Everything the engine has written since [`EngineLog::at`], as text. A line the engine is
    /// still writing is in it as far as it is written. A log that does not exist yet has nothing.
    fn new_text(&mut self) -> String {
        if self.file.is_none() {
            self.file = std::fs::File::open(&self.path).ok().and_then(|mut file| file.seek(SeekFrom::Start(self.from)).ok().map(|_| file));
        }
        if let Some(file) = self.file.as_mut() {
            let _ = file.read_to_end(&mut self.said);
        }
        String::from_utf8_lossy(&self.said).into_owned()
    }
}

/// What the engine's own line says its warm-up took, in milliseconds, once the line is whole (the
/// engine writes a line in several pieces).
fn warm_up_ms(log: &str) -> Option<u64> {
    let line = &log[log.find("warm-up done in ")?..];
    let line = &line[..line.find('\n')?];
    line.trim_start_matches("warm-up done in ").split_whitespace().next()?.parse().ok()
}

/// Waits until the engine says it is warm (it says so in its log, after the point `log` was made
/// at), and returns the time since `since` and the engine's own figure. A warm-up that fails or is
/// given up is a failure of the case, with the engine's line.
fn wait_until_the_engine_is_warm(log: &mut EngineLog, since: Instant) -> (Duration, u64) {
    loop {
        let said = log.new_text();
        if let Some(ms) = warm_up_ms(&said) {
            return (since.elapsed(), ms);
        }
        if let Some(line) = said.lines().find(|l| l.contains("warm-up") && (l.contains("failed") || l.contains("given up"))) {
            panic!("the engine's warm-up did not finish: {line}");
        }
        assert!(since.elapsed() < WARM_LIMIT, "the engine did not say it was warm within {WARM_LIMIT:?} of the window attaching (is a warm-up seed kept? is Settings' warm-up on?)");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn sleep_until(when: Instant) {
    std::thread::sleep(when.saturating_duration_since(Instant::now()));
}

/// What a program holds privately, in bytes: its private working set (memory only it uses and that
/// is in RAM, which Task Manager's Memory column shows) when Windows gives it, and its private bytes
/// (`PrivateUsage`, the commit charge, which is at least as much).
struct Memory {
    working_set: Option<usize>,
    private_bytes: usize,
}

fn memory_of(process: HANDLE) -> Memory {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX2 { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32, ..Default::default() };
    // SAFETY: `counters` is a valid out value of the size `cb` says, and the process handle is open.
    let asked = unsafe { GetProcessMemoryInfo(process, std::ptr::from_mut(&mut counters).cast::<PROCESS_MEMORY_COUNTERS>(), counters.cb) };
    if asked.is_ok() && counters.PrivateWorkingSetSize > 0 {
        return Memory { working_set: Some(counters.PrivateWorkingSetSize), private_bytes: counters.PrivateUsage };
    }
    // A Windows that does not document the larger structure (before 10 22H2 or 11 22H2 with the
    // September 2023 update, whichever it is): private bytes only.
    let mut counters = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: as above.
    unsafe { GetProcessMemoryInfo(process, std::ptr::from_mut(&mut counters).cast::<PROCESS_MEMORY_COUNTERS>(), counters.cb) }.expect("the player's memory");
    Memory { working_set: None, private_bytes: counters.PrivateUsage }
}

/// The first Windows build that is certain to give a private working set. Microsoft documents
/// `PROCESS_MEMORY_COUNTERS_EX2` as needing Windows 10 22H2 or Windows 11 22H2, each with the
/// September 2023 cumulative update, and an earlier build may not give one. Windows 11 24H2
/// (build 26100) ships with that update, so from this build it is owed.
const PRIVATE_WORKING_SET_FROM_BUILD: u32 = 26100;

/// This Windows' build number, `CurrentBuildNumber` in the registry (what `winver` shows after the
/// dot). Not `GetVersionEx`, which says Windows 8 to a program with no manifest for it.
fn windows_build() -> u32 {
    let mut text = [0u16; 16];
    let mut size = std::mem::size_of_val(&text) as u32;
    // SAFETY: the buffer is `size` bytes long, and the call only writes into it and into `size`.
    let found = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    assert_eq!(found, ERROR_SUCCESS, "the registry gives the Windows build number");
    let digits = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..digits]).trim().parse().expect("the Windows build number is a number")
}

/// Waits until the player `new`, started with `--ready <the event's name>`, serves the pipe: the
/// way a window waits for the player it started (`window::wait_for`, which ends on the event the
/// player sets or on the player's end). Fails when the player ends first or `limit` passes.
fn wait_until_ready(ready: OwnedHandle, new: &Headless, limit: Duration) {
    let process = new.0.as_handle().try_clone_to_owned().expect("a handle of the new player's process");
    match window::wait_for(&Started { ready, process }, Instant::now() + limit) {
        Waited::Ready => {}
        Waited::Exited(code) => panic!("the new player ended (exit code {code}) before it served the pipe: it did not take over (exit code 2 is its own build serving, 3 an older window holding the pipe)"),
        other => panic!("the new player did not serve the pipe within {limit:?} ({other:?})"),
    }
}

/// A second build of the player: the program and its engine copied into a folder of their own, with
/// the copy's write time changed, so that its build id (the version, the file's size and its write
/// time) is another. It finds its engine beside it, as an installed one does. Returns the copy.
fn another_build(home: &Home, exe: &Path) -> PathBuf {
    let folder = home.root.join("another-build");
    std::fs::create_dir_all(&folder).expect("a folder for the other build");
    let engine = built_program("prestissimo-engine.exe");
    std::fs::copy(&engine, folder.join("prestissimo-engine.exe")).expect("a copy of the engine");
    let copy = folder.join("prestissimo.exe");
    std::fs::copy(exe, &copy).expect("a copy of the program");
    let file = std::fs::OpenOptions::new().write(true).open(&copy).expect("the copy, to change its write time");
    file.set_modified(SystemTime::now()).expect("a new write time for the copy");
    copy
}

#[test]
#[ignore = "the real program, real engine, network, token and audio output: run by hand"]
fn closing_the_window_keeps_playing() {
    let exe = require_a_real_player();
    let apple = Apple::require();
    let song = apple.info();
    let home = Home::new("close");
    home.reset();
    home.seed(&apple);
    let vars = home.real_env(&apple, &[]);
    require_nothing_serves_the_pipe();
    let mut player = Headless::start(&exe, &vars);
    player.wait_until_it_answers();
    let build = the_players_build();

    // The song plays at volume 0 before any window is open.
    play(&song);
    let before = wait_until_it_plays(&song, 1.0);
    assert_eq!(before.volume_percent, 0, "the song plays at volume {}, which would be heard: the saved state at volume 0 was not read", before.volume_percent);
    let engines = engines_of(player.id());
    assert_eq!(engines.len(), 1, "one engine plays the song: {engines:?}");

    // A window attaches as window.rs does, is drawn for, stays a moment and closes.
    let mut log = EngineLog::at(&home.local().join("engine.log"));
    let window = draws_its_first_frame(attach_window(&build));
    std::thread::sleep(WINDOW_OPEN);
    let at_close = now_playing_of(&song, "as the window closes");
    drop(window);

    // Three seconds on, it plays on: asked every 100 ms, it is playing at each answer and its place
    // never steps back (a pause and resume, or a restart of the song, would show), the place has
    // moved on by about the time that passed, and it is the same engine (nothing stopped or
    // started one).
    let after = watch_it_play_on(&song, &at_close, AFTER_CLOSE, "in the seconds after the window closed");
    let advanced = after.position - at_close.position;
    println!("closing the window: the place moved on {advanced:.2} s in the {:.1} s after it closed, {}", AFTER_CLOSE.as_secs_f64(), after.state);
    assert!(advanced >= LEAST_ADVANCE, "the place moved on {advanced:.2} s in {AFTER_CLOSE:?}, less than {LEAST_ADVANCE} s: the music did not play on when the window closed");
    assert_eq!(engines_of(player.id()), engines, "the engine that played before the window closed is not the one that plays after it");
    // No gap: the engine logs a wait for data when the audio ran short of it, and logged none.
    let said = log.new_text();
    assert!(!said.contains("waiting for data"), "the engine waited for data while the window opened and closed, which is a gap in the audio (or the network's)");

    let mut window = attach_window(&build);
    quit_in(&mut window, &mut player);
}

#[test]
#[ignore = "the real program, real engine, network, token and audio output: run by hand; takes about 12 minutes"]
fn a_window_opening_warms_the_engine() {
    let exe = require_a_real_player();
    let apple = Apple::require();
    let home = Home::new("warm");
    home.reset();
    home.seed(&apple);
    let vars = home.real_env(&apple, &[("PRESTISSIMO_ENGINE_IDLE_SECS", ENGINE_IDLE_SECS)]);
    require_nothing_serves_the_pipe();

    // The player warms its engine as it starts, and the engine exits on its own after its idle
    // limit: that leaves a player with no window and no engine, which is where a window opens in
    // a day's use. One player takes every window, as the user's does.
    let mut player = Headless::start(&exe, &vars);
    player.wait_until_it_answers();
    // The player answers only once it has set up its auto-warm, so its first warm-up was sent
    // before now: counting the retry wait from here is never too early.
    let mut last_warm = Instant::now();
    let build = the_players_build();
    let log = home.local().join("engine.log");
    wait_until_the_engine_has_come_and_gone(player.id(), &log);
    let seed = home.local().join("warm-seed").join("segment.bin");
    assert!(seed.exists(), "the engine kept no warm-up seed ({}): a warm-up with none is another, longer one, so no run would be like the user's", seed.display());

    let (mut times, mut engine_times) = (Vec::new(), Vec::new());
    for run in 0..RUNS {
        // A window warms an engine that has exited, and only WARM_RETRY after the last warm-up.
        wait_until_the_engine_is_gone(player.id(), &log);
        sleep_until(last_warm + WARM_RETRY + WARM_MARGIN);
        assert!(engines_of(player.id()).is_empty(), "run {run}: an engine runs before the window opens");
        let mut warm_log = EngineLog::at(&log);
        let attached = Instant::now();
        let window = attach_window(&build);
        // The player warms as it takes the window, so the next window waits out the retry from here.
        last_warm = Instant::now();
        let (warm, engine_ms) = wait_until_the_engine_is_warm(&mut warm_log, attached);
        drop(window);
        times.push(warm);
        engine_times.push(Duration::from_millis(engine_ms));
    }
    report("window opens -> engine warm", &times);
    report("the engine's own warm-up (it starts with the Warm)", &engine_times);

    let mut window = attach_window(&build);
    quit_in(&mut window, &mut player);
}

#[test]
#[ignore = "the real program, real engine, network, token and audio output: run by hand; takes about 8 minutes"]
fn a_new_build_takes_over_at_the_same_place() {
    let exe = require_a_real_player();
    let apple = Apple::require();
    let song = apple.info();
    let home = Home::new("take-over");
    let newer = another_build(&home, &exe);
    let (mut served, mut played) = (Vec::new(), Vec::new());
    for run in 0..RUNS {
        home.reset();
        home.seed(&apple);
        let vars = home.real_env(&apple, &[]);
        require_nothing_serves_the_pipe();

        // The player of this build plays a song, well into it.
        let mut old = Headless::start(&exe, &vars);
        old.wait_until_it_answers();
        let old_build = the_players_build();
        play(&song);
        let before = wait_until_it_plays(&song, PLAYED_BEFORE_TAKE_OVER);
        let seen = Instant::now();

        // A player of another build starts as a window starts one (`--headless --ready <event>`).
        // It asks the player that plays to hand over, prepares the song first, and plays it on.
        let event = format!("prestissimo-ready-e2e-{}-{run}", std::process::id());
        let ready = window::named_event(&event).expect("an event for the player to set when it is ready");
        let args = player_args(&event, None);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let started = Instant::now();
        let mut new = Headless::start_with(&newer, &args, &vars);
        wait_until_ready(ready, &new, TAKE_OVER_LIMIT);
        served.push(started.elapsed());

        // The first answer from the new player says its build. A window that started it attaches as
        // it serves the pipe: without one, what comes after its first frame waits for one, up to
        // `player::ATTACH_WAIT`, and that wait would be counted. Then it plays on.
        let mut window: Option<Attached> = None;
        let took = loop {
            assert!(started.elapsed() < TAKE_OVER_LIMIT, "run {run}: the new build was not playing the song {TAKE_OVER_LIMIT:?} after it started");
            if let Ok((now, Some(theirs))) = heard() {
                let answered = started.elapsed();
                if theirs != old_build {
                    if window.is_none() {
                        window = Some(attach_window(&theirs));
                    }
                    if let Some(now) = now.filter(|n| n.state == "playing" && n.song.catalog_id == song.catalog_id) {
                        assert!(
                            now.position >= before.position,
                            "run {run}: the new build plays from {:.2} s, before the {:.2} s the old one had played to",
                            now.position,
                            before.position
                        );
                        let latest = before.position + seen.elapsed().as_secs_f64() + PLACE_SLACK;
                        assert!(now.position <= latest, "run {run}: the new build plays from {:.2} s, past the {latest:.2} s that the time since allows", now.position);
                        break answered;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        played.push(took);
        assert!(old.exits_within(QUIT_LIMIT), "run {run}: the old player was still running {QUIT_LIMIT:?} after the new build took over");

        let mut window = window.expect("a window attached to the new build");
        quit_in(&mut window, &mut new);
    }
    report("new build -> serving the pipe", &served);
    report("new build -> playing the song at the same place", &played);
}

#[test]
#[ignore = "the real program, network and token: run by hand; takes 11 minutes"]
fn the_player_idles_within_45_mb() {
    let exe = require_a_real_player();
    let apple = Apple::require();
    let home = Home::new("memory");
    home.reset();
    home.seed(&apple);
    let vars = home.real_env(&apple, &[("PRESTISSIMO_ENGINE_IDLE_SECS", ENGINE_IDLE_SECS)]);
    require_nothing_serves_the_pipe();

    // A player with its engine exited, no window and nothing playing: it warms its engine as it
    // starts, and the engine exits on its own, here after its idle limit of ENGINE_IDLE_SECS
    // seconds and not the default ten minutes (the player's own memory does not depend on which).
    // Its memory is then read 11 minutes after the player started, as the plan asks.
    let started = Instant::now();
    let mut player = Headless::start(&exe, &vars);
    player.wait_until_it_answers();
    let build = the_players_build();
    wait_until_the_engine_has_come_and_gone(player.id(), &home.local().join("engine.log"));
    let engine_gone = started.elapsed();
    sleep_until(started + IDLE_READ_AT);
    assert!(engines_of(player.id()).is_empty(), "an engine runs: the player is not idle");
    let read_at = started.elapsed();
    let memory = memory_of(HANDLE(player.0.as_raw_handle()));
    let mb = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
    let held = memory.working_set.unwrap_or(memory.private_bytes);
    println!(
        "idle player, read {:.0} s after it started (its engine had exited after {:.0} s of that; no window, nothing playing): private working set {} MB, private bytes {:.1} MB",
        read_at.as_secs_f64(),
        engine_gone.as_secs_f64(),
        memory.working_set.map_or_else(|| "not given by this Windows".to_owned(), |b| format!("{:.1}", mb(b))),
        mb(memory.private_bytes)
    );

    let mut window = attach_window(&build);
    quit_in(&mut window, &mut player);
    assert!(mb(held) <= IDLE_LIMIT_MB, "the idle player holds {:.1} MB, more than the {IDLE_LIMIT_MB} MB the owner's figure allows", mb(held));
}

// ---- resuming after the engine idled out (issue #101) ----
//
// The app runs in process with the real engine, as the launch case runs it, on the user's own
// sign-in and library. A song plays and is paused a few seconds in, the engine exits on its own
// (it does after `PRESTISSIMO_ENGINE_IDLE_SECS` with nothing to do, ten minutes by default and
// [`RESUME_IDLE`] here), and Space then resumes it the cold way (`App::toggle_pause`, the paused
// arm with no engine): a new engine, the song licensed and built again at its place, then played.
// The case times Space to the song playing, and prints the steps in between.
//
// Then the same with the person coming back first (`App::person_back`, what an unlock, a resume, the
// display coming on or the window gaining focus calls): the app warms a new engine, which builds the
// paused song at its place, and Space starts that ([`PRESENCE_BUDGET`]). Last, the person comes back
// and plays nothing: that engine exits again after its idle limit.

/// How many times the case pauses, waits for the engine to idle out, and resumes.
const RESUME_RUNS: usize = 3;
/// The engine's idle limit for this case, in seconds, as the engine reads it.
const RESUME_IDLE_SECS: &str = "15";
/// [`RESUME_IDLE_SECS`] as a time (`the_player_cases_read_...` holds the two equal).
const RESUME_IDLE: Duration = Duration::from_secs(15);
/// How long the engine may take to exit after a pause: a warm-up in progress counts as work for it
/// and is given up after [`WARM_LIMIT`], its idle limit then starts, and its exit takes some
/// seconds. A budget shorter than that fails on a warm-up the engine itself allows (see
/// [`ENGINE_GOES`], which is the same sum for the player cases' idle limit).
const RESUME_ENGINE_GOES: Duration = Duration::from_secs(WARM_LIMIT.as_secs() + RESUME_IDLE.as_secs() + ENGINE_SLACK.as_secs());
/// A song plays this many seconds in before the case pauses it the first time.
const PLAYED_BEFORE_PAUSE: f64 = 3.0;
/// A resumed song plays this long before the case checks it plays on and pauses it again.
const PLAYED_AFTER_RESUME: Duration = Duration::from_secs(1);
/// The least a resumed song's place moves on in [`PLAYED_AFTER_RESUME`].
const LEAST_RESUME_ADVANCE: f64 = 0.5;
/// How often the case looks at the engine's log for the seed warm-up's line while it waits.
const SEED_LOOK: Duration = Duration::from_millis(10);
/// Space to the song playing, once the person came back and the engine built the song at its place:
/// a seek and a resume of a pipeline that is built (32 to 64 ms warm, as the README's resume).
const PRESENCE_BUDGET: Duration = Duration::from_millis(250);
/// How far from the place it was paused at a song resumed after the person came back may play from.
const PRESENCE_PLACE_SLACK: f64 = 2.0;
/// How long the new engine may take, from the person coming back, to be warm and have the song
/// prepared at its place: its start-up, its seed warm-up (given up after [`WARM_LIMIT`]) and the
/// preparation, which the Play would have waited for too.
const PRESENCE_READY_LIMIT: Duration = Duration::from_secs(WARM_LIMIT.as_secs() + PLAY_LIMIT.as_secs());
/// How long the case waits after the engine has the song prepared before it presses Space: a person
/// takes a moment after coming back, and the song's pipeline, built paused, finishes loading meanwhile.
const PRESENCE_SETTLE: Duration = Duration::from_secs(1);

/// One thing the app said to the engine or heard from it. The engine's `Position` reports, four a
/// second while it plays, are left out.
#[derive(Clone, Debug)]
enum Said {
    Sent(&'static str),
    Heard(Event),
}

/// What the app and the engine said to each other, and when the app sent it or read it. The app
/// reads the engine's events as the case's loop polls it (every 2 ms), so a time here is that late
/// at most, as every other figure of the in-process cases is.
#[derive(Clone, Default)]
struct Timeline(Arc<Mutex<Vec<(Instant, Said)>>>);

impl Timeline {
    fn note(&self, said: Said) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push((Instant::now(), said));
    }

    /// How much has been said so far, to read what is said from here on with [`Timeline::since`].
    fn mark(&self) -> usize {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    fn since(&self, mark: usize) -> Vec<(Instant, Said)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())[mark..].to_vec()
    }

    /// When the app last sent a command of this kind.
    fn last_sent(&self, name: &str) -> Option<Instant> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().find_map(|(at, said)| matches!(said, Said::Sent(n) if *n == name).then_some(*at))
    }
}

/// The word for a command in a timeline: the kind, never the song.
fn sent_name(cmd: &EngineCommand) -> &'static str {
    match cmd {
        EngineCommand::Play { .. } => "Play",
        EngineCommand::Pause => "Pause",
        EngineCommand::Resume => "Resume",
        EngineCommand::Seek { .. } => "Seek",
        EngineCommand::SetVolume { .. } => "SetVolume",
        EngineCommand::SetOutput { .. } => "SetOutput",
        EngineCommand::Stop => "Stop",
        EngineCommand::Prefetch { .. } => "Prefetch",
        EngineCommand::Warm { .. } => "Warm",
        EngineCommand::PersonBack => "PersonBack",
        EngineCommand::StayWarm { .. } => "StayWarm",
        EngineCommand::Shutdown => "Shutdown",
    }
}

/// What a step of a timeline says, in words: never a song's id, name or an error's message.
fn step_label(said: &Said) -> String {
    match said {
        Said::Sent(name) => format!("{name} sent"),
        Said::Heard(Event::Ready { startup_ms }) => format!("Ready (its start-up {startup_ms} ms)"),
        Said::Heard(Event::Loading { .. }) => "Loading".to_owned(),
        Said::Heard(Event::Playing { first_audio_ms: Some(ms), .. }) => format!("Playing (first audio {ms} ms after the Play)"),
        Said::Heard(Event::Playing { first_audio_ms: None, .. }) => "Playing".to_owned(),
        Said::Heard(Event::Paused { .. }) => "Paused".to_owned(),
        Said::Heard(Event::Position { .. }) => "Position".to_owned(),
        Said::Heard(Event::Ended { .. }) => "Ended".to_owned(),
        Said::Heard(Event::Prefetched { .. }) => "Prefetched".to_owned(),
        Said::Heard(Event::NoOutputDevice) => "NoOutputDevice".to_owned(),
        Said::Heard(Event::Error { fatal: true, .. }) => "Error (fatal)".to_owned(),
        Said::Heard(Event::Error { fatal: false, .. }) => "Error".to_owned(),
        Said::Heard(Event::Exiting { reason }) => format!("Exiting ({reason})"),
        Said::Heard(Event::Warmed { ms, .. }) => format!("Warmed ({ms} ms)"),
    }
}

/// A link that notes, in a [`Timeline`], every command the app sends and every event it reads, and
/// passes both on to `inner` (the real [`ProcessEngine`] in the case). The app does not say when its
/// engine was ready or when it started: this does.
struct Timed<E: EngineLink> {
    inner: E,
    timeline: Timeline,
}

impl<E: EngineLink> EngineLink for Timed<E> {
    fn send(&mut self, cmd: EngineCommand) -> anyhow::Result<()> {
        self.timeline.note(Said::Sent(sent_name(&cmd)));
        self.inner.send(cmd)
    }

    fn try_recv(&mut self) -> Option<Event> {
        let event = self.inner.try_recv()?;
        if !matches!(event, Event::Position { .. }) {
            self.timeline.note(Said::Heard(event.clone()));
        }
        Some(event)
    }

    fn set_waker(&mut self, waker: Waker) -> bool {
        self.inner.set_waker(waker)
    }

    fn generation(&self) -> u64 {
        self.inner.generation()
    }

    fn has_output(&self, device: Option<&str>) -> bool {
        self.inner.has_output(device)
    }

    fn person_back(&mut self) {
        self.timeline.note(Said::Sent("PersonBack"));
        self.inner.person_back()
    }

    fn stay_warm(&mut self, on: bool) {
        self.timeline.note(Said::Sent("StayWarm"));
        self.inner.stay_warm(on)
    }
}

/// The two variables the engine the case starts reads from this program's environment: which
/// program it is, and its idle limit. They are taken out again as the case ends, whichever way, so
/// that no other case run beside it starts an engine that exits early.
struct EngineEnv;

impl EngineEnv {
    fn set(program: &Path, idle_secs: &str) -> EngineEnv {
        std::env::set_var("PRESTISSIMO_ENGINE", program);
        std::env::set_var("PRESTISSIMO_ENGINE_IDLE_SECS", idle_secs);
        EngineEnv
    }
}

impl Drop for EngineEnv {
    fn drop(&mut self) {
        std::env::remove_var("PRESTISSIMO_ENGINE_IDLE_SECS");
        std::env::remove_var("PRESTISSIMO_ENGINE");
    }
}

/// Looks, while the case waits for a song to play, for the engine's line that says its seed warm-up
/// is done (`seed warm-up done in N ms`), and notes the time it came. A new engine warms from the
/// seed as it starts, so the line says whether that warm-up was still running when the song played.
/// The engine's log rotates past 4 MB as an engine starts, which a log this long would do once: a
/// case that starts then reads nothing of the new log, and says the line was not seen.
struct SeedWatch {
    log: EngineLog,
    looked: Option<Instant>,
    done_at: Option<Instant>,
    engine_ms: Option<u64>,
}

impl SeedWatch {
    /// The engine's log at `path` as it is now: what an engine writes from here on is read.
    fn from_now(path: &Path) -> SeedWatch {
        SeedWatch { log: EngineLog::at(path), looked: None, done_at: None, engine_ms: None }
    }

    /// Looks at what the engine has written, at most once in [`SEED_LOOK`] and not again once the line
    /// has come.
    fn look(&mut self) {
        if self.done_at.is_some() || self.looked.is_some_and(|at| at.elapsed() < SEED_LOOK) {
            return;
        }
        self.looked = Some(Instant::now());
        self.read();
    }

    /// Looks now, whatever the last look was.
    fn read(&mut self) {
        if self.done_at.is_none() {
            if let Some(ms) = warm_up_ms(&self.log.new_text()) {
                self.done_at = Some(Instant::now());
                self.engine_ms = Some(ms);
            }
        }
    }
}

/// Runs the app until its song plays at least `at_least` seconds in, and fails with what the app
/// says when it does not within `limit`, or when no audio output is active (nothing can play then).
fn pump_until_it_plays<C: prestissimo_tui::Catalog, E: EngineLink>(app: &mut App<C, E>, at_least: f64, limit: Duration, when: &str) {
    let played = pump(app, limit, |a| (a.player().state == PlayState::Playing && a.player().position >= at_least) || a.player().no_output);
    assert!(!app.player().no_output, "no audio output is active (connect headphones or wake a monitor with speakers), so nothing can play");
    assert!(
        played.is_some(),
        "the song was not playing {at_least} s in within {limit:?} {when}: state {:?}, status {:?}",
        app.player().state,
        app.status()
    );
}

/// Runs the app until the engine it started has exited (it said so, and its process is gone). The
/// engine's log is in the failure's message, so a limit missed shows what the engine was still doing.
/// The app is run meanwhile, as the player's loop runs it, so it hears the engine go as it does.
fn pump_until_the_engine_idles_out<C: prestissimo_tui::Catalog, E: EngineLink>(app: &mut App<C, E>, me: u32, log: &Path) {
    let deadline = Instant::now() + RESUME_ENGINE_GOES;
    loop {
        let _ = pump(app, Duration::from_millis(50), |_| false);
        if !app.engine_alive() && engines_of(me).is_empty() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the engine was still running {RESUME_ENGINE_GOES:?} after the pause, though it exits after {RESUME_IDLE_SECS} s with nothing to do (after a warm-up of up to {WARM_LIMIT:?}). The engine's log, its last {ENGINE_LOG_LINES} lines:\n{}",
            engine_log_tail(log, ENGINE_LOG_LINES)
        );
    }
}

/// Pauses the song, hears the engine say so, and runs the app until the engine has exited because
/// it was idle, with the song still paused at a place past its start and no engine running. Returns
/// that place, which Space resumes at.
fn pause_until_the_engine_idles_out<C: prestissimo_tui::Catalog, E: EngineLink>(app: &mut App<C, E>, timeline: &Timeline, me: u32, log: &Path, run: &str) -> f64 {
    // Pause, and hear the engine say so: the place it paused at is the engine's.
    let before_pause = timeline.mark();
    press(app, KeyCode::Char(' '));
    pump(app, PLAY_LIMIT, |_| timeline.since(before_pause).iter().any(|(_, said)| matches!(said, Said::Heard(Event::Paused { .. })))).unwrap_or_else(|| {
        panic!("{run}: the engine did not say it paused within {PLAY_LIMIT:?}: state {:?}, status {:?}", app.player().state, app.status())
    });
    assert_eq!(app.player().state, PlayState::Paused, "{run}: the song is paused");

    // The engine exits on its own, after its idle limit, and says it is idle.
    pump_until_the_engine_idles_out(app, me, log);
    let said = timeline.since(before_pause);
    assert!(
        said.iter().any(|(_, said)| matches!(said, Said::Heard(Event::Exiting { reason }) if reason.starts_with("idle for "))),
        "{run}: the engine left, but not because it idled: {:?}",
        said.iter().map(|(_, said)| step_label(said)).collect::<Vec<_>>()
    );
    assert_eq!(app.player().state, PlayState::Paused, "{run}: the song is still paused after the engine left");
    // The place Space resumes at is the one the app holds now.
    let paused_at = app.player().position;
    assert!(paused_at > 0.0, "{run}: it paused at {paused_at} s, so a resume has a place to go back to");
    paused_at
}

#[test]
#[ignore = "real engine, network, token and audio output: run by hand; takes about 4 minutes"]
fn resuming_after_the_engine_idled_out() {
    let engine_exe = built_program("prestissimo-engine.exe");
    assert!(engine_exe.exists(), "build prestissimo-engine first: {}", engine_exe.display());
    let apple = Apple::require();
    let song = apple.info();
    if pipe_is_served() {
        println!("note: a Prestissimo player serves the control pipe. This case does not use it, but that player shares the engine's log and the PC with this run: quit it (q in its window, or Quit on its icon) for a cleaner figure");
    }
    let _env = EngineEnv::set(&engine_exe, RESUME_IDLE_SECS);
    let library = prestissimo_library::open(&prestissimo_library::default_path()).expect("library");
    let timeline = Timeline::default();
    let link = Timed { inner: ProcessEngine::new().expect("a link to the engine"), timeline: timeline.clone() };
    let mut app = App::new(library, link, Saved { volume: 0.0, view: View::Songs, autoplay: false, ..Saved::default() });
    app.set_rows(30);
    // Settings' warm-up is on by default, so the player warms its engine as it starts. The song under
    // the list's cursor is not prefetched here (a window attached would): it is the user's, not the
    // case's, and preparing it beside the resume would make the figure depend on it.
    app.enable_auto_warm();
    let (me, log) = (std::process::id(), state::local_dir().join("engine.log"));

    // The first Play starts an engine cold, which is not what is measured: the song plays a few
    // seconds in, as a song does before a person pauses it.
    assert_eq!(app.handle_control(ControlRequest::Play { songs: vec![song.clone()], start: 0 }), ControlResponse::Ok);
    pump_until_it_plays(&mut app, PLAYED_BEFORE_PAUSE, PLAY_LIMIT + Duration::from_secs(PLAYED_BEFORE_PAUSE as u64 + 1), "after the Play");

    let (mut playing_times, mut ready_times, mut ready_to_playing_times) = (Vec::new(), Vec::new(), Vec::new());
    for run in 1..=RESUME_RUNS {
        let paused_at = pause_until_the_engine_idles_out(&mut app, &timeline, me, &log, &format!("cold run {run}"));
        let engines_at_space = engines_of(me).len();
        assert_eq!(engines_at_space, 0, "run {run}: an engine runs as Space is pressed");
        let seed_kept = prestissimo_apple::cache_dir().join("warm-seed").join("segment.bin").exists();

        // Space: the cold resume.
        let mut seed = SeedWatch::from_now(&log);
        let mark = timeline.mark();
        let pressed = Instant::now();
        press(&mut app, KeyCode::Char(' '));
        let came = pump(&mut app, PLAY_LIMIT, |a| {
            seed.look();
            a.player().state == PlayState::Playing || a.player().no_output
        });
        let playing = pressed.elapsed();
        assert!(!app.player().no_output, "run {run}: no audio output is active, so nothing can play");
        assert!(came.is_some(), "run {run}: the song was not playing {PLAY_LIMIT:?} after Space: state {:?}, status {:?}", app.player().state, app.status());
        let steps = timeline.since(mark);
        let resumed_at = app.player().position;
        assert_eq!(app.queue().current().and_then(|s| s.catalog_id.clone()), song.catalog_id, "run {run}: the song that plays is the song that was paused");
        assert!(
            (resumed_at - paused_at).abs() <= PLACE_SLACK,
            "run {run}: it resumed at {resumed_at:.2} s, not at the {paused_at:.2} s it was paused at"
        );

        // It plays on from there.
        let _ = pump(&mut app, PLAYED_AFTER_RESUME, |_| {
            seed.look();
            false
        });
        seed.read();
        assert_eq!(app.player().state, PlayState::Playing, "run {run}: the song stopped playing in the second after it resumed");
        assert!(
            app.player().position >= resumed_at + LEAST_RESUME_ADVANCE,
            "run {run}: the song resumed at {resumed_at:.2} s and was at {:.2} s {PLAYED_AFTER_RESUME:?} later",
            app.player().position
        );

        // The figures, as the other cases print them, and what the app and the engine did between.
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let offset = |at: Instant| ms(at.saturating_duration_since(pressed));
        println!(
            "resume after the engine idled out -> playing: {:.0} ms (run {run} of {RESUME_RUNS}: paused at {paused_at:.1} s, played again from {resumed_at:.1} s; engines running when Space was pressed: {engines_at_space})",
            ms(playing)
        );
        let trace: Vec<String> = steps.iter().filter(|(at, _)| *at <= pressed + playing).map(|(at, said)| format!("{} +{:.0} ms", step_label(said), offset(*at))).collect();
        println!("  steps from Space: {}", trace.join(", "));
        let ready = steps.iter().find_map(|(at, said)| match said {
            Said::Heard(Event::Ready { startup_ms }) => Some((offset(*at), *startup_ms)),
            _ => None,
        });
        match ready {
            Some((ready_ms, startup_ms)) => {
                println!(
                    "  engine: started about {:.0} ms after Space, Ready {ready_ms:.0} ms after Space ({startup_ms} ms of its own start-up), Ready -> playing {:.0} ms",
                    ready_ms - startup_ms as f64,
                    ms(playing) - ready_ms
                );
                ready_times.push(Duration::from_secs_f64(ready_ms / 1000.0));
                ready_to_playing_times.push(playing.saturating_sub(Duration::from_secs_f64(ready_ms / 1000.0)));
            }
            None => println!("  engine: it said no Ready before the song played"),
        }
        // No engine ran as Space was pressed (the case waited for the last one to exit, and an engine
        // does not exit while a warm-up runs), so no seed warm-up was running then. This engine's own
        // is what the Play can wait behind.
        match (seed.done_at, seed.engine_ms) {
            (Some(done), Some(engine_ms)) => println!(
                "  seed warm-up (kept at Space: {seed_kept}; none ran as Space was pressed): done {:.0} ms after Space by the engine's log ({engine_ms} ms by its own count); the song played {:.0} ms after Space, so it was {} when the song started playing",
                offset(done),
                ms(playing),
                if done > pressed + playing { "still running" } else { "already done" }
            ),
            _ => println!(
                "  seed warm-up (kept at Space: {seed_kept}; none ran as Space was pressed): no line in the engine's log within {PLAYED_AFTER_RESUME:?} of the song playing, so {}",
                if seed_kept { "it was still running when the song started playing (or the log rotated as the engine started)" } else { "none ran" }
            ),
        }
        playing_times.push(playing);
    }
    report("resume after the engine idled out -> playing", &playing_times);
    if ready_times.len() == RESUME_RUNS {
        report("resume after the engine idled out -> the engine's Ready", &ready_times);
        report("resume after the engine idled out -> Ready to playing", &ready_to_playing_times);
    }

    // The person comes back first: a new engine is warmed and builds the song at its place.
    let song_id = song.catalog_id.clone().expect("a library song with a catalogue id");
    let (mut presence_times, mut ready_after_times) = (Vec::new(), Vec::new());
    for run in 1..=RESUME_RUNS {
        let paused_at = pause_until_the_engine_idles_out(&mut app, &timeline, me, &log, &format!("presence run {run}"));
        assert_eq!(engines_of(me).len(), 0, "presence run {run}: an engine runs as the person comes back");
        // The app warms at most once per WARM_RETRY: the person comes back no sooner than that after
        // the last warm-up it sent (the idle exit can come sooner).
        if let Some(last) = timeline.last_sent("Warm") {
            let _ = pump(&mut app, (last + WARM_RETRY).saturating_duration_since(Instant::now()), |_| false);
        }
        let mark = timeline.mark();
        let back = Instant::now();
        app.person_back();
        assert!(
            timeline.since(mark).iter().any(|(_, said)| matches!(said, Said::Sent("Warm"))),
            "presence run {run}: the person coming back warmed no engine: state {:?}",
            app.player().state
        );
        // Until the new engine is warm and has the song prepared at its place (and built from it).
        let ready = pump(&mut app, PRESENCE_READY_LIMIT, |a| {
            let said = timeline.since(mark);
            let warm = said.iter().any(|(_, said)| matches!(said, Said::Heard(Event::Warmed { .. })));
            let prepared = said.iter().any(|(_, said)| matches!(said, Said::Heard(Event::Prefetched { catalog_id }) if *catalog_id == song_id));
            (warm && prepared) || a.player().no_output
        });
        assert!(!app.player().no_output, "presence run {run}: no audio output is active, so nothing can play");
        let ready_after = back.elapsed();
        let steps: Vec<String> = timeline
            .since(mark)
            .iter()
            .map(|(at, said)| format!("{} +{:.0} ms", step_label(said), at.saturating_duration_since(back).as_secs_f64() * 1000.0))
            .collect();
        assert!(ready.is_some(), "presence run {run}: the engine was not warm with the song prepared {PRESENCE_READY_LIMIT:?} after the person came back: {}", steps.join(", "));
        println!("  presence run {run}, steps from the person coming back: {}", steps.join(", "));
        let _ = pump(&mut app, PRESENCE_SETTLE, |_| false);
        assert_eq!(app.player().state, PlayState::Paused, "presence run {run}: the song waits paused until Space");

        let mark = timeline.mark();
        let pressed = Instant::now();
        press(&mut app, KeyCode::Char(' '));
        let came = pump(&mut app, PLAY_LIMIT, |a| a.player().state == PlayState::Playing || a.player().no_output);
        let playing = pressed.elapsed();
        assert!(!app.player().no_output, "presence run {run}: no audio output is active, so nothing can play");
        assert!(came.is_some(), "presence run {run}: the song was not playing {PLAY_LIMIT:?} after Space: state {:?}, status {:?}", app.player().state, app.status());
        let resumed_at = app.player().position;
        let said = timeline.since(mark);
        assert_eq!(app.queue().current().and_then(|s| s.catalog_id.clone()), song.catalog_id, "presence run {run}: the song that plays is the song that was paused");
        assert!(
            (resumed_at - paused_at).abs() <= PRESENCE_PLACE_SLACK,
            "presence run {run}: it resumed at {resumed_at:.2} s, not at the {paused_at:.2} s it was paused at"
        );
        assert!(said.iter().any(|(_, said)| matches!(said, Said::Sent("Play"))), "presence run {run}: Space sent no Play");
        assert!(said.iter().all(|(_, said)| !matches!(said, Said::Sent("Resume"))), "presence run {run}: Space sent a Resume, which a new engine ignores");
        let trace: Vec<String> = said
            .iter()
            .filter(|(at, _)| *at <= pressed + playing)
            .map(|(at, said)| format!("{} +{:.0} ms", step_label(said), at.saturating_duration_since(pressed).as_secs_f64() * 1000.0))
            .collect();
        let _ = pump(&mut app, PLAYED_AFTER_RESUME, |_| false);
        assert_eq!(app.player().state, PlayState::Playing, "presence run {run}: the song stopped playing in the second after it resumed");
        assert!(
            app.player().position >= resumed_at + LEAST_RESUME_ADVANCE,
            "presence run {run}: the song resumed at {resumed_at:.2} s and was at {:.2} s {PLAYED_AFTER_RESUME:?} later",
            app.player().position
        );
        println!(
            "resume after the person came back -> playing: {:.0} ms (run {run} of {RESUME_RUNS}: the engine was warm with the song prepared {:.0} ms after the person came back; paused at {paused_at:.1} s, played again from {resumed_at:.1} s)",
            playing.as_secs_f64() * 1000.0,
            ready_after.as_secs_f64() * 1000.0
        );
        println!("  steps from Space: {}", trace.join(", "));
        presence_times.push(playing);
        ready_after_times.push(ready_after);
    }
    report("resume after the engine idled out -> playing", &playing_times);
    report("resume after the person came back -> playing", &presence_times);
    report("the person coming back -> the engine warm with the song prepared", &ready_after_times);
    for (i, took) in presence_times.iter().enumerate() {
        assert!(*took <= PRESENCE_BUDGET, "presence run {}: Space to playing took {took:?}, over the {PRESENCE_BUDGET:?} budget", i + 1);
    }

    // The person comes back and plays nothing: the engine warmed for the song exits again after its
    // idle limit, and the song still waits paused at its place.
    let paused_at = pause_until_the_engine_idles_out(&mut app, &timeline, me, &log, "nothing played");
    if let Some(last) = timeline.last_sent("Warm") {
        let _ = pump(&mut app, (last + WARM_RETRY).saturating_duration_since(Instant::now()), |_| false);
    }
    let mark = timeline.mark();
    app.person_back();
    let ready = pump(&mut app, PRESENCE_READY_LIMIT, |_| timeline.since(mark).iter().any(|(_, said)| matches!(said, Said::Heard(Event::Prefetched { catalog_id }) if *catalog_id == song_id)));
    assert!(ready.is_some(), "nothing played: the engine did not prepare the song after the person came back");
    pump_until_the_engine_idles_out(&mut app, me, &log);
    assert!(
        timeline.since(mark).iter().any(|(_, said)| matches!(said, Said::Heard(Event::Exiting { reason }) if reason.starts_with("idle for "))),
        "nothing played: the engine warmed for the song left, but not because it idled"
    );
    assert_eq!(app.player().state, PlayState::Paused, "nothing played: the song still waits paused");
    assert_eq!(app.player().position, paused_at, "nothing played: at its place");
    println!("the person came back and played nothing: the engine exited after its idle limit, the song still paused at {paused_at:.1} s");

    press(&mut app, KeyCode::Char('q'));
    assert!(app.should_quit());
}

/// Song A of the licence case lasts at least this long: it plays straight through for
/// [`LICENCE_A_PLAYS_BEFORE`] and [`LICENCE_PLAYS_PAST`] around its first licence's end.
const LICENCE_SONG_A_MS: u32 = 320_000;
/// Song A is played this long before its first licence runs out: about 11 minutes after it was
/// prepared, with Apple's 15-minute licences, so that its licence is renewed while it plays.
const LICENCE_A_PLAYS_BEFORE: Duration = Duration::from_secs(240);
/// How far past its first licence's end each song must play on.
const LICENCE_PLAYS_PAST: Duration = Duration::from_secs(60);
/// The engine's idle limit in the licence case, as text: longer than the case, so it never exits.
const LICENCE_IDLE_SECS: &str = "3600";
/// How long the engine may take to start and to prepare and build both songs.
const LICENCE_PREPARE_LIMIT: Duration = Duration::from_secs(60);
/// A song playing reports its place four times a second: one not heard of for this long has stopped.
const LICENCE_POSITION_GAP: Duration = Duration::from_secs(3);
/// The Play of a song built ahead starts that pipeline: playing within this long.
const LICENCE_BUILT_START: Duration = Duration::from_millis(1_500);

/// What the engine's log says a licence's time left is, in seconds, in the lines the licence case
/// reads (see [`licence_line`]). None for any other line.
fn licence_runs_out_in(line: &str) -> Option<f64> {
    let rest = &line[line.find("runs out in ")? + "runs out in ".len()..];
    rest.strip_suffix(" s").or_else(|| rest.split(" s").next())?.trim().parse().ok()
}

/// One of the engine's log lines on a licence of the song `id`, with the seconds that licence has
/// left, as the licence case reads them. None for any other line, or a line on another song.
#[derive(Debug, PartialEq)]
enum LicenceLine {
    /// `prepared <id>: lookup ... ms, license ... ms, bytes ... ms; its licence runs out in 900 s`.
    Prepared(f64),
    /// `renewed the licence of <id>: it runs out in 900 s`: renewed in place, playing or paused.
    Renewed(f64),
}

fn licence_line(line: &str, id: &str) -> Option<LicenceLine> {
    let left = licence_runs_out_in(line)?;
    if line.starts_with(&format!("prepared {id}:")) {
        Some(LicenceLine::Prepared(left))
    } else if line.starts_with(&format!("renewed the licence of {id}:")) {
        Some(LicenceLine::Renewed(left))
    } else {
        None
    }
}

/// What the engine's log said of one song's licences: when each line came, and when the licence
/// it names runs out.
#[derive(Default)]
struct SongLicences {
    prepared: Vec<(Instant, Instant)>,
    renewed: Vec<(Instant, Instant)>,
}

impl SongLicences {
    /// When the licence it was first prepared with runs out.
    fn first_end(&self) -> Option<Instant> {
        self.prepared.first().map(|(_, ends)| *ends)
    }
}

/// `prestissimo-engine serve` with its input, output and log in pipes, as the licence case drives
/// it: what it says (its events, and its log's lines) comes with the time it came. It is told to
/// shut down, and ended if it does not, as the case ends whichever way.
struct EngineProcess {
    child: Child,
    input: std::process::ChildStdin,
    events: mpsc::Receiver<(Instant, Event)>,
    log: mpsc::Receiver<(Instant, String)>,
}

impl EngineProcess {
    fn start(exe: &Path, idle_secs: &str) -> EngineProcess {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut child = Command::new(exe)
            .arg("serve")
            .env("PRESTISSIMO_ENGINE_IDLE_SECS", idle_secs)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap_or_else(|e| panic!("could not start {}: {e}", exe.display()));
        let input = child.stdin.take().expect("its input");
        let (events_tx, events) = mpsc::channel();
        let stdout = child.stdout.take().expect("its output");
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if let Ok(event) = prestissimo_protocol::decode::<Event>(&line) {
                    if events_tx.send((Instant::now(), event)).is_err() {
                        return;
                    }
                }
            }
        });
        let (log_tx, log) = mpsc::channel();
        let stderr = child.stderr.take().expect("its log");
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { return };
                if log_tx.send((Instant::now(), line)).is_err() {
                    return;
                }
            }
        });
        EngineProcess { child, input, events, log }
    }

    fn send(&mut self, cmd: &EngineCommand) {
        let mut line = prestissimo_protocol::encode(cmd);
        line.push('\n');
        self.input.write_all(line.as_bytes()).and_then(|()| self.input.flush()).expect("the engine reads its input");
    }
}

impl Drop for EngineProcess {
    fn drop(&mut self) {
        let mut line = prestissimo_protocol::encode(&EngineCommand::Shutdown);
        line.push('\n');
        let _ = self.input.write_all(line.as_bytes()).and_then(|()| self.input.flush());
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What the licence case heard so far: the engine's events and its log's lines on the two songs'
/// licences, and the timeline it prints (seconds since the case began; the songs are A and B, never
/// named). `playing` is the song that plays now, as the case sent its Plays.
struct LicenceWatch {
    t0: Instant,
    songs: [(String, &'static str); 2],
    licences: [SongLicences; 2],
    playing: Option<usize>,
    timeline: Vec<(f64, String)>,
}

impl LicenceWatch {
    fn at(&self, when: Instant) -> f64 {
        when.saturating_duration_since(self.t0).as_secs_f64()
    }

    fn note(&mut self, when: Instant, what: String) {
        let t = self.at(when);
        self.timeline.push((t, what));
    }

    fn timeline(&self) -> String {
        self.timeline.iter().map(|(t, what)| format!("  {t:7.1} s  {what}\n")).collect()
    }

    /// What the engine said since the last look: its log's lines on the songs' licences are noted,
    /// and its events returned. An error, an exit or no output fails the case.
    fn hear(&mut self, engine: &EngineProcess) -> Vec<(Instant, Event)> {
        while let Ok((when, line)) = engine.log.try_recv() {
            for i in 0..2 {
                let (id, name) = (self.songs[i].0.clone(), self.songs[i].1);
                let Some(said) = licence_line(&line, &id) else { continue };
                let (LicenceLine::Prepared(left) | LicenceLine::Renewed(left)) = said;
                let ends = when + Duration::from_secs_f64(left.max(0.0));
                let what = match said {
                    LicenceLine::Prepared(_) => {
                        self.licences[i].prepared.push((when, ends));
                        "prepared and built ahead, paused"
                    }
                    LicenceLine::Renewed(_) => {
                        self.licences[i].renewed.push((when, ends));
                        if self.playing == Some(i) {
                            "licence renewed in place, playing"
                        } else {
                            "licence renewed in place, paused (built ahead)"
                        }
                    }
                };
                let at_end = self.at(ends);
                self.note(when, format!("{name}: {what}; that licence runs out at {at_end:.1} s"));
            }
        }
        let mut heard = Vec::new();
        while let Ok((when, event)) = engine.events.try_recv() {
            match &event {
                Event::Error { message, .. } => panic!("the engine failed at {:.1} s: {message}\ntimeline:\n{}", self.at(when), self.timeline()),
                Event::Exiting { reason } => panic!("the engine exited at {:.1} s ({reason})\ntimeline:\n{}", self.at(when), self.timeline()),
                Event::NoOutputDevice => panic!("no audio output is active (connect headphones or wake a monitor with speakers), so nothing can play"),
                _ => {}
            }
            heard.push((when, event));
        }
        heard
    }

    /// Plays song `i` (sent now, with the Prefetch the app sends after a Play: the songs `after` it)
    /// and follows it until `until`: it must start within [`LICENCE_BUILT_START`] (it is built
    /// ahead), and from then report its place without a gap; where it is goes on the timeline every
    /// 30 seconds.
    fn play_until(&mut self, engine: &mut EngineProcess, i: usize, after: &[String], until: Instant) -> Played {
        let (id, name) = (self.songs[i].0.clone(), self.songs[i].1);
        let first_end = self.licences[i].first_end().expect("prepared");
        let asked = Instant::now();
        engine.send(&EngineCommand::Play { catalog_id: id.clone(), position: None });
        engine.send(&EngineCommand::Prefetch { catalog_ids: after.to_vec(), from: None, held: false });
        self.playing = Some(i);
        self.note(asked, format!("{name}: Play sent, {:+.0} s from its first licence's end", secs_between(first_end, asked)));
        let mut played = Played::default();
        let mut next_note = Instant::now() + Duration::from_secs(30);
        while Instant::now() < until {
            for (when, event) in self.hear(engine) {
                match event {
                    Event::Playing { catalog_id, first_audio_ms, .. } if catalog_id == id && played.since.is_none() => {
                        played.since = Some(when);
                        self.note(when, format!("{name}: playing ({} ms after the Play)", first_audio_ms.map_or("?".to_owned(), |ms| ms.to_string())));
                    }
                    Event::Position { catalog_id, position, .. } if catalog_id == id => played.report(when, position),
                    Event::Ended { catalog_id } if catalog_id == id => panic!("{name} ended at {:.1} s, before the case was done with it\ntimeline:\n{}", self.at(when), self.timeline()),
                    _ => {}
                }
            }
            match played.since {
                Some(_) => played.check_going(name, first_end, self),
                None => assert!(asked.elapsed() < LICENCE_BUILT_START, "{name} was not playing {LICENCE_BUILT_START:?} after its Play\ntimeline:\n{}", self.timeline()),
            }
            if Instant::now() >= next_note {
                if let Some((when, position)) = played.last {
                    self.note(when, format!("{name}: at {position:.1} s into it, {:+.0} s from its first licence's end", secs_between(first_end, when)));
                }
                next_note += Duration::from_secs(30);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let (last, position) = played.last.expect("it reported its place");
        self.note(last, format!("{name}: still playing at {position:.1} s into it, {:.0} s past its first licence's end", secs_between(first_end, last)));
        played
    }
}

/// Where a song playing was, by the engine's reports, and how much of it played: the sum of the
/// steps forward between reports.
#[derive(Default)]
struct Played {
    since: Option<Instant>,
    last: Option<(Instant, f64)>,
    total: f64,
}

impl Played {
    fn report(&mut self, when: Instant, position: f64) {
        if let Some((_, was)) = self.last {
            let step = position - was;
            if step > 0.0 && step < 2.0 {
                self.total += step;
            }
        }
        self.last = Some((when, position));
    }

    /// Fails the case when the song has not reported its place for [`LICENCE_POSITION_GAP`].
    fn check_going(&self, name: &str, first_end: Instant, watch: &LicenceWatch) {
        if let Some((when, position)) = self.last {
            assert!(
                when.elapsed() < LICENCE_POSITION_GAP,
                "{name} stopped: no place reported for {:.1} s, at {position:.1} s into it ({:.1} s after its first licence's end)\ntimeline:\n{}",
                when.elapsed().as_secs_f64(),
                secs_between(first_end, Instant::now()),
                watch.timeline()
            );
        }
    }

    /// Fails the case unless the song played on in real time from when it started to its last
    /// report, for `least` (less a second, for the last report and the case's own step).
    fn check_real_time(&self, name: &str, least: Duration) {
        let (since, (last, _)) = (self.since.expect("it played"), self.last.expect("it reported its place"));
        let wall = last.duration_since(since).as_secs_f64();
        assert!(wall >= least.as_secs_f64() - 1.0 && self.total >= wall - 3.0, "{name} played on in real time for {least:?}: {:.1} s played in {wall:.1} s", self.total);
    }
}

/// Two songs from the user's library play on past the ends of their first licences in a real engine
/// (issue #106), each on the pipeline built from its first licence alone, its licence renewed in
/// place: no seek, and nothing prepared or built again. Both are prepared and built ahead, paused,
/// at the start, as a held song and the one after it are. Song A is played about 11 minutes later
/// (four minutes before its first licence runs out), so its licence is renewed while it plays, and
/// it must play straight through to a minute past its first licence's end. Song B waits, paused,
/// as the song built next; its licence is renewed while it waits. It is played once A is done,
/// after its first licence ran out, must start from the pipeline built ahead at once, and play for
/// a minute. The timeline is printed: each preparation and renewal with when its licence runs out,
/// the Plays, and where the song playing was every 30 seconds. Both play at volume 0, and no song
/// id or name is printed. It needs a song of 5 minutes 20 or more for A, and skips without one.
#[test]
#[ignore = "real engine, network, token and audio output: run by hand; takes about 17 minutes"]
fn songs_play_on_past_the_end_of_their_first_licence() {
    let engine_exe = built_program("prestissimo-engine.exe");
    assert!(engine_exe.exists(), "build prestissimo-engine first: {}", engine_exe.display());
    let (_token, songs) = Apple::require_library();
    let Some(a) = songs.iter().find(|s| s.duration_ms >= LICENCE_SONG_A_MS) else {
        println!("skipped: no song of {} s or more with a catalogue id in the first 2,000 songs of the library, for A to play straight through", LICENCE_SONG_A_MS / 1000);
        return;
    };
    let b = songs
        .iter()
        .find(|s| s.catalog_id != a.catalog_id && s.duration_ms >= MIN_SONG_MS)
        .unwrap_or_else(|| panic!("no second song of {} s or more with a catalogue id in the first 2,000 songs of the library: sync it first", MIN_SONG_MS / 1000));
    let a_lasts = Duration::from_millis(a.duration_ms.into());
    let id = |s: &Song| s.catalog_id.clone().expect("a song with a catalogue id");
    let (a, b) = (id(a), id(b));
    if pipe_is_served() {
        println!("note: a Prestissimo player serves the control pipe. This case does not use it, but its engine shares the PC with this one: quit it (q in its window, or Quit on its icon) for a cleaner run");
    }
    let mut watch = LicenceWatch { t0: Instant::now(), songs: [(a.clone(), "A"), (b.clone(), "B")], licences: Default::default(), playing: None, timeline: Vec::new() };
    let mut engine = EngineProcess::start(&engine_exe, LICENCE_IDLE_SECS);

    // Both are prepared and built ahead, paused: A as a song held paused, B as the one after it.
    engine.send(&EngineCommand::SetVolume { volume: 0.0 });
    engine.send(&EngineCommand::Prefetch { catalog_ids: vec![a.clone(), b.clone()], from: None, held: true });
    watch.note(Instant::now(), "A and B: Prefetch sent, A held".to_owned());
    let mut prefetched = 0;
    while prefetched < 2 || watch.licences.iter().any(|l| l.first_end().is_none()) {
        assert!(watch.t0.elapsed() < LICENCE_PREPARE_LIMIT, "A and B were not both prepared within {LICENCE_PREPARE_LIMIT:?}\ntimeline:\n{}", watch.timeline());
        for (_, event) in watch.hear(&engine) {
            if matches!(event, Event::Prefetched { .. }) {
                prefetched += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let (a_first_end, b_first_end) = (watch.licences[0].first_end().expect("checked above"), watch.licences[1].first_end().expect("checked above"));
    assert!(
        a_first_end.max(b_first_end) < watch.t0 + Duration::from_secs(20 * 60),
        "the songs' first licences run out more than 20 minutes on: Apple's licences no longer last 15 minutes, and this case is made for those\ntimeline:\n{}",
        watch.timeline()
    );

    // A waits, paused, then plays straight through to a minute past its first licence's end.
    let play_a = a_first_end.checked_sub(LICENCE_A_PLAYS_BEFORE).unwrap_or(a_first_end);
    let a_until = a_first_end + LICENCE_PLAYS_PAST;
    assert!(
        a_until + Duration::from_secs(5) < play_a.max(Instant::now()) + a_lasts,
        "A ({:.0} s) is too short to play from {:.0} s to {:.0} s: its first licence runs out at {:.0} s\ntimeline:\n{}",
        a_lasts.as_secs_f64(),
        watch.at(play_a),
        watch.at(a_until),
        watch.at(a_first_end),
        watch.timeline()
    );
    while Instant::now() < play_a {
        watch.hear(&engine);
        std::thread::sleep(Duration::from_millis(200));
    }
    let played_a = watch.play_until(&mut engine, 0, std::slice::from_ref(&b), a_until);

    // B, renewed while it waited, plays from the pipeline built ahead for a minute.
    assert!(Instant::now() > b_first_end, "B's first licence had not run out by its Play\ntimeline:\n{}", watch.timeline());
    let played_b = watch.play_until(&mut engine, 1, &[], Instant::now() + LICENCE_PLAYS_PAST + LICENCE_BUILT_START);
    println!("timeline (seconds since the case began):\n{}", watch.timeline());

    let a_since = played_a.since.expect("it played");
    let (a_lic, b_lic) = (&watch.licences[0], &watch.licences[1]);
    assert!(a_lic.renewed.iter().any(|(at, _)| *at > a_since && *at < a_first_end), "A's licence was renewed in place while it played, before its first one ran out\ntimeline:\n{}", watch.timeline());
    played_a.check_real_time("A", a_until.saturating_duration_since(a_since));
    let b_since = played_b.since.expect("it played");
    assert!(b_lic.renewed.iter().any(|(at, _)| *at < b_first_end && *at < b_since), "B's licence was renewed in place while it waited, paused, before its first one ran out\ntimeline:\n{}", watch.timeline());
    let (b_last, _) = played_b.last.expect("it reported its place");
    assert!(b_last > b_first_end + LICENCE_PLAYS_PAST, "B played on to a minute past its first licence's end\ntimeline:\n{}", watch.timeline());
    played_b.check_real_time("B", LICENCE_PLAYS_PAST);
    assert_eq!((a_lic.prepared.len(), b_lic.prepared.len()), (1, 1), "neither song was prepared (or built) again\ntimeline:\n{}", watch.timeline());
}

/// Seconds from `from` to `to`, negative when `to` is earlier.
fn secs_between(from: Instant, to: Instant) -> f64 {
    if to >= from {
        to.duration_since(from).as_secs_f64()
    } else {
        -from.duration_since(to).as_secs_f64()
    }
}

/// The licence case reads the engine's log lines on a song's licences, checked where nothing of
/// Prestissimo runs: the line a preparation writes and the line a renewal writes, for that song and
/// no other, and no other line.
#[test]
fn the_licence_case_reads_the_engines_licence_lines() {
    assert_eq!(licence_runs_out_in("prepared 7: lookup 120 ms, license 380 ms, bytes 410 ms; its licence runs out in 900 s"), Some(900.0));
    assert_eq!(licence_runs_out_in("renewed the licence of 7: it runs out in 901 s"), Some(901.0));
    assert_eq!(licence_runs_out_in("prepared 7: lookup 120 ms, license 380 ms, bytes 410 ms"), None, "Windows gave no time and the engine said none");
    assert_eq!(licence_runs_out_in("seed warm-up done in 3100 ms"), None);
    assert_eq!(licence_line("prepared 7: lookup 120 ms, license 380 ms, bytes 410 ms; its licence runs out in 900 s", "7"), Some(LicenceLine::Prepared(900.0)));
    assert_eq!(licence_line("renewed the licence of 7: it runs out in 901 s", "7"), Some(LicenceLine::Renewed(901.0)));
    assert_eq!(licence_line("prepared 70: lookup 1 ms, license 1 ms, bytes 1 ms; its licence runs out in 900 s", "7"), None, "another song");
    assert_eq!(licence_line("renewed the licence of 70: it runs out in 901 s", "7"), None);
    assert_eq!(licence_line("renewing the licence of 7 (90 s left)", "7"), None);
}

/// What the player cases read their figures with, checked where nothing of Prestissimo runs, so a
/// slip in one shows here and not after twelve minutes of a case: the engine's warm-up line is read
/// whole or not at all, the engine's log is read from where it was and no earlier, the process list
/// finds a program started by this one by its name (and by no other parent or name), and a
/// process's memory is read (this program's own, with its private working set on a Windows that
/// gives one). It runs with the normal suite.
#[test]
fn the_player_cases_read_the_engine_log_the_process_list_and_memory() {
    assert_eq!(warm_up_ms("prepared 1: lookup 5 ms\nseed warm-up done in 3100 ms\n"), Some(3100));
    assert_eq!(warm_up_ms("seed warm-up done in 31"), None, "a line the engine is still writing is not read");
    assert_eq!(warm_up_ms("seed warm-up done in 3100 ms"), None, "the line is whole once its end is written");
    assert_eq!(warm_up_ms("prepared 1: lookup 5 ms\n"), None);
    assert_eq!(warm_up_ms(""), None);

    // The log is read from the length it had, as the engine appends to it.
    let log = std::env::temp_dir().join(format!("prestissimo-e2e-log-check-{}.log", std::process::id()));
    std::fs::write(&log, "an earlier run: warm-up done in 9 ms\n").expect("a log of the test's own");
    let mut tail = EngineLog::at(&log);
    assert_eq!(tail.new_text(), "", "nothing is new yet: what the log held when it was opened is not read");
    let mut file = std::fs::OpenOptions::new().append(true).open(&log).expect("the log, to append to it as the engine does");
    file.write_all(b"seed warm-up done in 31").expect("a line begun");
    assert_eq!(warm_up_ms(&tail.new_text()), None, "a line still being written is not read");
    file.write_all(b"00 ms\n").expect("the line finished");
    let said = tail.new_text();
    assert_eq!(said, "seed warm-up done in 3100 ms\n", "only what was appended since the log was opened, both pieces");
    assert_eq!(warm_up_ms(&said), Some(3100), "the earlier run's line is not the figure");
    drop((file, tail));
    // A failure shows the log's last lines, whole lines, and says so when there is no log or it is empty.
    std::fs::write(&log, "one\ntwo\nthree\n").expect("a log of the test's own");
    assert_eq!(engine_log_tail(&log, 2), "two\nthree");
    assert_eq!(engine_log_tail(&log, 10), "one\ntwo\nthree", "a log shorter than asked is shown whole");
    std::fs::write(&log, "").expect("an empty log");
    assert_eq!(engine_log_tail(&log, 2), "(the engine's log is empty)");
    let _ = std::fs::remove_file(&log);
    assert!(engine_log_tail(&log, 2).starts_with("(the engine's log could not be read"), "no log, no lines");
    assert_eq!(ENGINE_IDLE_SECS.parse::<u64>().ok(), Some(ENGINE_IDLE.as_secs()), "the idle limit is one figure, told to the engine as text");
    assert_eq!(RESUME_IDLE_SECS.parse::<u64>().ok(), Some(RESUME_IDLE.as_secs()), "the resume case's idle limit is one figure, told to the engine as text");
    let mut absent = EngineLog::at(&log);
    assert_eq!(absent.new_text(), "", "a log that does not exist yet has nothing in it");

    // The process list finds a child of this program by its name, whatever the case of the letters,
    // and no other: not under another parent, not under another name.
    let system = std::env::var_os("SystemRoot").expect("Windows sets SystemRoot");
    let cmd = Path::new(&system).join("System32").join("cmd.exe");
    // `pause` waits for a key on its piped input, which this program never sends, so it stays.
    let child = Command::new(&cmd).args(["/D", "/C", "pause"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("cmd.exe, as a child to find");
    // `Headless` ends it (kill, then wait) at the `drop` below, before anything is asserted, and
    // on a panic before that.
    let child = Headless(child);
    let (me, it) = (std::process::id(), child.id());
    let by_name = children_named(me, "cmd.exe");
    let by_upper_case = children_named(me, "CMD.EXE");
    let under_itself = children_named(it, "cmd.exe");
    let other_name = children_named(me, "prestissimo-engine.exe");
    drop(child);
    assert!(by_name.contains(&it), "cmd.exe is a child of this program, and the process list found {by_name:?}, not {it}");
    assert!(by_upper_case.contains(&it), "the name is matched whatever the case of its letters");
    assert!(!under_itself.contains(&it), "a program is not its own child: the parent is matched too");
    assert!(!other_name.contains(&it), "a child of another name is not an engine");
    assert!(engines_of(me).is_empty(), "this program started no engine");

    // SAFETY: the pseudo handle for this process, which needs no closing.
    let memory = memory_of(unsafe { GetCurrentProcess() });
    let mb = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
    println!("this program: private working set {:?} MB, private bytes {:.1} MB", memory.working_set.map(mb), mb(memory.private_bytes));
    // The call works and fills its fields. What a lean test program holds is not asserted.
    assert!(memory.private_bytes > 0, "a running program holds private bytes");
    // `memory_of` gives a private working set only when it is above zero, and otherwise falls back
    // to the private bytes without a word. So on a Windows that documents one (Windows 11 24H2 and
    // later, see `PRIVATE_WORKING_SET_FROM_BUILD`), the check is that it is given: the memory case
    // would hold the private bytes in its place, and say it held the other. An earlier build may
    // or may not give one, so nothing is asserted there.
    let build = windows_build();
    if build >= PRIVATE_WORKING_SET_FROM_BUILD {
        assert!(memory.working_set.is_some(), "Windows build {build} gives a private working set (from build {PRIVATE_WORKING_SET_FROM_BUILD}), and the memory call did not");
    }
}

/// What the resume case reads its steps with, checked where nothing of Prestissimo runs: the link
/// notes each command the app sends and each event it reads (not the engine's position reports),
/// in order and in words that name no song, and passes both on; the seed warm-up's line is read
/// from the log as it is written, and only once it is whole.
#[test]
fn the_resume_case_notes_what_the_app_and_the_engine_say() {
    let mut link = Timed { inner: prestissimo_tui::RecordingEngine::default(), timeline: Timeline::default() };
    let timeline = link.timeline.clone();
    link.inner.events.extend([
        Event::Ready { startup_ms: 5 },
        Event::Position { catalog_id: "7".into(), position: 1.0, duration: 200.0 },
        Event::Playing { catalog_id: "7".into(), position: 1.0, duration: 200.0, first_audio_ms: Some(9) },
        Event::Exiting { reason: "idle for 15 s".into() },
    ]);
    let before = timeline.mark();
    assert_eq!(before, 0);
    link.send(EngineCommand::Play { catalog_id: "7".into(), position: Some(1.0) }).expect("a Play is sent");
    link.send(EngineCommand::Prefetch { catalog_ids: vec!["8".into()], from: None, held: false }).expect("a Prefetch is sent");
    while link.try_recv().is_some() {}
    let steps: Vec<String> = timeline.since(before).iter().map(|(_, said)| step_label(said)).collect();
    assert_eq!(steps, ["Play sent", "Prefetch sent", "Ready (its start-up 5 ms)", "Playing (first audio 9 ms after the Play)", "Exiting (idle for 15 s)"]);
    assert_eq!(link.inner.sent.len(), 2, "what the app sends goes on to the engine");
    assert!(link.inner.events.is_empty(), "what the engine says is read from it");
    let later = timeline.mark();
    link.send(EngineCommand::Pause).expect("a Pause is sent");
    assert_eq!(timeline.since(later).len(), 1, "only what is said after the mark is read");
    assert_eq!(step_label(&timeline.since(later)[0].1), "Pause sent");

    // The seed warm-up's line is noted when it is whole, with the engine's own figure.
    let log = std::env::temp_dir().join(format!("prestissimo-e2e-seed-check-{}.log", std::process::id()));
    std::fs::write(&log, "an earlier engine: seed warm-up done in 9 ms\n").expect("a log of the test's own");
    let mut seed = SeedWatch::from_now(&log);
    seed.read();
    assert!(seed.done_at.is_none(), "a line from before the watch began is not this engine's");
    let mut file = std::fs::OpenOptions::new().append(true).open(&log).expect("the log, to append to it as the engine does");
    file.write_all(b"seed warm-up done in 31").expect("a line begun");
    seed.read();
    assert!(seed.done_at.is_none(), "a line still being written is not read");
    file.write_all(b"00 ms\n").expect("the line finished");
    seed.read();
    assert!(seed.done_at.is_some());
    assert_eq!(seed.engine_ms, Some(3100));
    drop((file, seed));
    let _ = std::fs::remove_file(&log);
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
