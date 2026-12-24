# Soft Close Implementation Plan (#80)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Closing the terminal never stops what plays: the background player is the player, the
window is a thin view attached over the control pipe, and an icon by the clock reopens it.

**Architecture:** `prestissimo --headless` becomes the one player. It owns the engine, the
plugins, the control pipe, the media keys and the icon, and runs one loop for drawing and for
playing. It draws through a ratatui backend whose output goes down the pipe to whichever window
is attached. `prestissimo` without a subcommand becomes a relay: it connects (starting the player
if none runs), sends console input up the pipe, and writes frames to the terminal. A player of
another build is replaced through today's `HandOver`.

**Tech Stack:** Rust 2021, ratatui 0.30, crossterm 0.29 (its `serde` feature is not needed: the
protocol has its own key type), windows 0.62, serde_json, `embed-resource` for the icon
resources, PowerShell 5.1 for `install.ps1`.

**Spec:** `docs/superpowers/specs/2026-12-24-soft-close-design.md`

## Global Constraints

- Nothing may get slower than the baseline Task 1 records, by any amount beyond measurement
  noise. A miss is a stop and a redesign, never a moved budget. Every existing budget test keeps
  passing unchanged.
- Idle CPU stays 0%. No polling timers. The UI loop never waits on a window, a plugin or the
  network.
- One implementation of everything (#12): one loop, one pipe server, one way to start the player,
  one message window, one transport key map.
- `prestissimo_protocol::control` changes land in one commit with both ends. The plugin API does
  not change (`API_VERSION` stays 1).
- **Builds:** only on the build machine. Set `PRESTISSIMO_BUILD_HOST` in the session, never in a
  file, and never write its value anywhere in the repo.
  - Run each build as `powershell -NoProfile -Command ".\build.ps1 <args>" > out.txt 2>&1`, with
    the variable already set, then read `out.txt`.
  - Tests run on the PC through that same command.
  - Never run bare `cargo` on the PC.
- Run tests with `--release`.
- `install.ps1` stays Windows PowerShell 5.1 compatible.
- `docs/plugins.md` and `templates/prestissimo-plugin/GUIDE.md` stay byte for byte equal.
- Prose in code comments, docs and commit messages: plain short sentences from the user's side.
  No em dashes, and no AI attribution in commits.
- Public repo: no personal data, host names, user names, addresses or machine specs, in code,
  tests, fixtures, docs or the speed records.
- Exact user-facing strings, verbatim:
  - Setting label: `Keep playing when the window closes`
  - Setting help: `Closing the window leaves Prestissimo playing; its icon by the clock opens it again`
  - Window, another window took the screen: `Prestissimo opened in another window.`
  - Window, the player stopped unexpectedly:
    `Prestissimo stopped unexpectedly. See %LOCALAPPDATA%\prestissimo\headless.log.`
  - Window, an older window holds the pipe:
    `An older Prestissimo window is open. Close it and open Prestissimo again.`
  - Window, the player did not start:
    `Prestissimo did not start in time. See %LOCALAPPDATA%\prestissimo\headless.log.`
  - Icon menu items: `Open`, `Play`, `Pause`, `Next`, `Previous`, `Quit`
  - Restart wording: replace `the next time Prestissimo starts` with
    `once Prestissimo restarts (quit it with q or from its icon, then open it again)`

## Review Focus

1. **A window resized to almost nothing or to something huge.** It draws at that size with no
   panic: 1x1, 0x0 (a minimised console reports zeros), 500x200. Test in Task 7.
2. **Ctrl+C in the window.** It reaches the player's quit question as a key and never kills the
   relay. Test in Task 8.
3. **A player that never becomes ready** (a locked library, an open sign-in window). The window
   gives up after `PLAYER_READY_WAIT` with its message, and never hangs. Test in Task 8.
4. **Two windows opened at the same moment with no player running.** One player serves, the
   other starting player exits with `EXIT_SAME_BUILD`, both windows attach in turn, and nobody
   sees an error. Test in Task 8.
5. **Wide characters in song titles** (CJK, emoji). They reach the window intact through the
   pipe, with columns aligned as on screen today. Test in Task 5.

---

### Task 1: Baseline, measured the way the README's figures were

The README's figures came from the ignored `crates/tui/tests/e2e_real_engine.rs` and from the
budget tests in `crates/tui/tests/ui.rs`, and they predate the plugin system. This task:
- adds the process-level open cases to the same real-program test file;
- runs everything on today's build;
- records the numbers.

**Files:**
- Modify: `crates/tui/tests/e2e_real_engine.rs`
- Create: `crates/tui/tests/support/conpty.rs`, a small pseudo console driver for tests, included
  with `#[path = "support/conpty.rs"] mod conpty;`
- Create: `docs/speed.md`

**Interfaces:**
- Produces, in `support/conpty.rs`:
  - `pub struct Pty`
  - `pub fn launch(exe: &Path, args: &[&str], env: &[(&str, &OsStr)], cols: i16, rows: i16) -> io::Result<Pty>`
  - `impl Pty { pub fn wait_for(&mut self, needle: &[u8], limit: Duration) -> Option<Duration>; pub fn send(&mut self, bytes: &[u8]) -> io::Result<()>; pub fn kill(self) }`

  `wait_for` measures from `launch` (or from the last `send`) to the first output containing
  `needle`. It reads on a thread of its own and wakes on data, with no polling.
- Produces: `docs/speed.md`, which the later tasks append to.

- [ ] **Step 1: Write the pseudo console driver.** It uses `CreatePseudoConsole` with two
  anonymous pipes, and `CreateProcessW` with `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`. The
  environment block is the current one plus `env`. The crate's `windows` dependency already has
  the console and threading features.

- [ ] **Step 2: Add three ignored cases to `e2e_real_engine.rs`.** Each runs 20 times and prints
  the median and the 95th percentile.
  - **Isolation.** Each case uses an isolated `%APPDATA%` and `%LOCALAPPDATA%` under the temp
    folder, so nothing of the user's is read or written. The plugins folder there holds one copy
    of the stand-in plugin's DLL with a mode, as `hand_over.rs` sets one up.
  - **The marker.** `PRESTISSIMO_DEMO=1` is set. The marker is the first demo song's name:
    `FakeCatalog::demo(50_000).all_songs()[0].name`, which the Songs view draws in its first
    frame.
  - **Nothing else running.** The control pipe is per Windows user, not per folder. Each case
    first checks that nothing serves it, and fails saying "quit Prestissimo first" if something
    does.

```rust
#[test]
#[ignore = "the real program in a pseudo console: run by hand"]
fn opening_the_window_cold_draws_its_first_frame() {
    // Nothing of ours running. Launch prestissimo.exe (beside the test program's deps folder,
    // as engine_exe is found) at 120x40, wait for the marker, kill, repeat 20 times.
    // println!("cold open -> first frame: median {} ms, p95 {} ms", ..);
}

#[test]
#[ignore = "the real program in a pseudo console: run by hand"]
fn opening_the_window_with_a_player_running_draws_its_first_frame() {
    // Start `prestissimo.exe --headless` with the same environment, wait until its control pipe
    // answers NowPlaying, then launch the window as above. Kill both after each run.
    // println!("open with a player running -> first frame: median {} ms, p95 {} ms", ..);
}

#[test]
#[ignore = "the real program in a pseudo console: run by hand"]
fn a_key_in_the_window_redraws() {
    // After the first frame, send the Down arrow ("\x1b[B") and time from the send to the next
    // output (the cursor row moves, so the screen changes); 20 keys, 300 ms apart.
    // println!("key -> frame: median {} ms, p95 {} ms", ..);
}
```

- [ ] **Step 3: Build.** Run `.\build.ps1 build --release --workspace` and
  `.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine --no-run`. Expected: both
  finish, with the programs in `target\x86_64-pc-windows-msvc\release`.

- [ ] **Step 4: Run the baseline on today's build**, while the PC is otherwise idle (no game
  running). The order:
  - `.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine '--' --ignored --nocapture --test-threads=1`
  - `.\build.ps1 test --release -p prestissimo-tui --test ui first_full_frame '--' --nocapture`

  Expected: every case passes and prints its line. The real-engine playback cases need the saved
  sign-in, the network and an audio output; they play at volume 0.

- [ ] **Step 5: Write `docs/speed.md`.**
  - For each figure: the README row, the test that produces it, and the exact command.
  - Then a "Before soft close" table with today's numbers.
  - No machine details.

- [ ] **Step 6: Commit.**

```bash
git add crates/tui/tests/e2e_real_engine.rs crates/tui/tests/support/conpty.rs docs/speed.md
git commit -m "Speed: measure opening the real program, and record today's figures before soft close (#80)"
```

---

### Task 2: The protocol: Attach, HandOver with a build, and the window stream

**Files:**
- Modify: `crates/protocol/src/control.rs`
- Create: `crates/protocol/src/window.rs`
- Modify: `crates/protocol/src/lib.rs` (`pub mod window;`)
- Modify: every use of `ControlRequest::HandOver` (`crates/tui/src/control.rs:270`, `:559`, and its
  tests). Behaviour is unchanged in this task: send `HandOver { build: None }` and match
  `HandOver { .. }`.

**Interfaces:**
- Produces, in `control.rs`:
```rust
Attach { build: String, width: u16, height: u16, #[serde(default)] open: Option<String> },
HandOver { #[serde(default)] build: Option<String> },
```
- Produces, in `window.rs`:
```rust
pub enum WindowInput { Key(Key), Resize { width: u16, height: u16 } }      // window to player, one JSON line each
pub struct Key { pub code: KeyCode, pub modifiers: u8, pub kind: KeyKind, #[serde(default)] pub pasted: bool }
// modifiers: crossterm 0.29 KeyModifiers bits (SHIFT 1, CONTROL 2, ALT 4, SUPER 8, HYPER 16, META 32)
pub enum KeyCode { Backspace, Enter, Left, Right, Up, Down, Home, End, PageUp, PageDown, Tab, BackTab,
    Delete, Insert, F(u8), Char(char), Null, Esc, CapsLock, ScrollLock, NumLock, PrintScreen, Pause,
    Menu, KeypadBegin }                                                      // crossterm's Media and Modifier codes map to Null
pub enum KeyKind { Press, Repeat, Release }
pub enum WindowOutput { Frame(Vec<u8>), Bye(Bye) }                          // player to window, framed
pub enum Bye { Quit, OpenedElsewhere }
pub const MAX_FRAME: usize = 16 << 20;
pub fn write_output(w: &mut impl std::io::Write, out: &WindowOutput) -> std::io::Result<()>;
pub fn read_output(r: &mut impl std::io::Read) -> std::io::Result<WindowOutput>;
```
- Framing: one tag byte (0 frame, 1 bye), a little-endian `u32` length, then the payload. A frame
  payload is terminal bytes. A bye payload is one byte, 0 for quit and 1 for opened elsewhere. A
  length above `MAX_FRAME` is `InvalidData`, and nothing is allocated for it.

- [ ] **Step 1: Write the failing tests** in the `tests` modules of `control.rs` and `window.rs`.

```rust
#[test]
fn a_hand_over_without_a_build_still_reads() {
    assert_eq!(serde_json::from_str::<ControlRequest>(r#"{"op":"hand_over"}"#).unwrap(), ControlRequest::HandOver { build: None });
}
#[test]
fn an_older_player_reads_a_hand_over_that_carries_a_build() {
    #[derive(serde::Deserialize, Debug, PartialEq)]
    #[serde(tag = "op", rename_all = "snake_case")]
    enum Old { HandOver }
    assert_eq!(serde_json::from_str::<Old>(r#"{"op":"hand_over","build":"0.2.2+1-2"}"#).unwrap(), Old::HandOver);
}
#[test]
fn attach_round_trips_and_open_is_optional() {
    let a = ControlRequest::Attach { build: "b".into(), width: 120, height: 40, open: Some("audiobooks".into()) };
    assert_eq!(serde_json::from_str::<ControlRequest>(&serde_json::to_string(&a).unwrap()).unwrap(), a);
    assert!(matches!(serde_json::from_str::<ControlRequest>(r#"{"op":"attach","build":"b","width":1,"height":1}"#).unwrap(), ControlRequest::Attach { open: None, .. }));
}
// window.rs
#[test]
fn every_key_code_round_trips() { /* each KeyCode variant, F(12), Char('é'), Char('漢'), with each KeyKind and pasted true/false */ }
#[test]
fn output_round_trips_and_an_oversized_length_is_refused() {
    // Frame(vec![b'x'; 1 << 20]) and Bye(Bye::OpenedElsewhere) through a Vec<u8> and back.
    // A header [0, 0x01, 0x00, 0x00, 0x01] (MAX_FRAME + 1, little-endian) reads as ErrorKind::InvalidData.
}
```

- [ ] **Step 2: Run them and see them fail.**
  `.\build.ps1 test --release -p prestissimo-protocol`. Expected: compile errors for `Attach`,
  `build` and `window`.
- [ ] **Step 3: Implement the types and framing** as the Interfaces list them. Update the call
  sites listed under Files.
- [ ] **Step 4: Run the tests.** `.\build.ps1 test --release -p prestissimo-protocol` and
  `.\build.ps1 test --release -p prestissimo-tui --lib control`. Expected: PASS.
- [ ] **Step 5: Commit.** `git commit -m "Control pipe: Attach, a build on HandOver, and the window stream (#80)"`

---

### Task 3: One way to start the player, and the build id

**Files:**
- Create: `crates/protocol/src/spawn.rs`. The `detached` module and `spawn_detached` move from
  `crates/mcp/src/player.rs:225-330`, unchanged in behaviour, along with their tests.
- Modify: `crates/mcp/src/player.rs`, to call `prestissimo_protocol::spawn::spawn_detached`.
- Create: `crates/tui/src/build.rs`
- Modify: `crates/tui/src/lib.rs` (`pub mod build;`)

**Interfaces:**
- Produces:
  - `prestissimo_protocol::spawn::spawn_detached(program: &Path, args: &[&str], dir: Option<&Path>) -> std::io::Result<u32>`, as today;
  - `prestissimo_protocol::spawn::open_process(pid: u32) -> std::io::Result<std::os::windows::io::OwnedHandle>`, with `SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION`, so the window can wait on the player and read its exit code.
- Produces:
  - `prestissimo_tui::build::id() -> &'static str`: `"{CARGO_PKG_VERSION}+{len}-{modified_nanos}"` of `current_exe()`, computed once (`OnceLock`);
  - `pub(crate) fn id_of(exe: &Path) -> std::io::Result<String>`.

- [ ] **Step 1: Write the failing tests.**

```rust
#[test]
fn the_build_id_names_the_version_and_stays_the_same() {
    assert!(build::id().starts_with(concat!(env!("CARGO_PKG_VERSION"), "+")));
    assert_eq!(build::id(), build::id());
}
#[test]
fn a_hard_link_has_the_same_build_and_a_rebuilt_file_another() {
    // hard_link(current_exe, temp\link.exe): id_of(link) == id_of(current_exe).
    // copy to temp\copy.exe, then File::set_modified(now + 1 s): id_of(copy) != id_of(current_exe).
}
```

- [ ] **Step 2: Run them and see them fail.**
  `.\build.ps1 test --release -p prestissimo-tui --lib build`. Expected: the `build` module is
  missing.
- [ ] **Step 3: Move `spawn_detached`, add `open_process`, and implement `build`.**
- [ ] **Step 4: Run the tests.**
  - `.\build.ps1 test --release -p prestissimo-tui --lib build`
  - `.\build.ps1 test --release -p prestissimo-protocol`
  - `.\build.ps1 test --release -p prestissimo-mcp`

  Expected: PASS, and the MCP suites are unchanged.
- [ ] **Step 5: Commit.** `git commit -m "One way to start the player, shared by the window and prestissimo-mcp; the build id (#80)"`

---

### Task 4: A player replaces another build, and says when it is ready

**Files:**
- Modify: `crates/tui/src/hand_over.rs`, with the rule
- Modify: `crates/tui/src/control.rs`, with `start_player`, `signal_ready` and the constants
- Modify: `crates/tui/src/app.rs`, with `set_build`
- Modify: `crates/tui/src/main.rs`, for `--headless [--ready <event name>]` and the exit codes
- Test: `crates/tui/tests/hand_over.rs`, with its window take-over tests rewritten as player
  take-over tests, and the existing budgets kept

**Interfaces:**
- Consumes: `ControlRequest::HandOver { build }` (Task 2); `build::id()` (Task 3).
- Produces, in `control.rs`:
```rust
pub const SAME_BUILD: &str = "This build of Prestissimo is already running.";
pub const EXIT_SAME_BUILD: i32 = 2;
pub const EXIT_OLDER_WINDOW: i32 = 3;
pub enum PlayerStart { Serving { serving: Serving, handed: Option<HandedOver> }, SameBuild, OlderWindow, Failed(String) }
pub fn start_player(name: &str, notifier: &Notifier, build: &str) -> PlayerStart;   // serve, else HandOver{build: Some(build)}
pub fn signal_ready(event_name: &str) -> std::io::Result<()>;                       // OpenEventW(EVENT_MODIFY_STATE) + SetEvent
```
- Produces: `App::set_build(&mut self, build: &str)`. A headless player's hand-over rule
  (`App::hand_over(asker: Option<&str>)`):
  - `None`: `Error { HAS_A_WINDOW }`. That is the exact old text, which windows from before this
    change classify as refused.
  - `Some(own build)`: `Error { SAME_BUILD }`.
  - Any other build: `HandedOver`, as today.

  A player with a window of its own (the in-process window, until Task 8 removes it) still
  refuses with `HAS_A_WINDOW`.
- Produces: `start_player` maps the answers:
  - `SAME_BUILD`: `SameBuild`.
  - `HAS_A_WINDOW`: `OlderWindow`.
  - A handed-over answer: `Serving` once the pipe frees, within `HAND_OVER_WAIT`, exactly as
    `take_over_with` waits today.

  `main` exits with `EXIT_SAME_BUILD` or `EXIT_OLDER_WINDOW`, and calls `signal_ready` once the
  pipe is served. That is before the library opens, so the window can attach while the player
  starts.
- Produces: at the very top of `--headless`, before any thread starts, `main` sets
  `TERM=xterm-256color` when `TERM` is unset. crossterm then writes ANSI in a process with no
  usable console (it falls back to `TERM` when the console check fails).

- [ ] **Step 1: Write the failing tests** in `crates/tui/tests/hand_over.rs`.

```rust
#[test]
fn a_player_hands_over_only_to_another_build() {
    // A headless test app with set_build("a"):
    // HandOver{build: Some("b")} -> HandedOver; Some("a") -> Error SAME_BUILD; None -> Error HAS_A_WINDOW.
}
#[test]
fn a_starting_player_takes_over_from_another_build_and_plays_on() {
    // Today's a_window_takes_the_queue_and_position_from_a_headless_player_and_plugins_load_once,
    // through start_player(name, &n, "b") against a headless player of build "a": Serving with
    // the queue, place and volume; the plugins load once.
}
#[test]
fn a_starting_player_that_finds_its_own_build_says_so_at_once() {
    // start_player against a headless player of the same build: SameBuild within 1 s.
}
#[test]
fn the_ready_event_is_set_once_the_pipe_is_served() {
    // CreateEventW(manual reset, unset, unique name); signal_ready(name); WaitForSingleObject(h, 0) == WAIT_OBJECT_0.
}
```

  `a_queue_of_fifty_thousand_songs_hands_over_within_budget` stays, through `start_player`: a
  50,000-song queue within 500 ms.

- [ ] **Step 2: Run them and see them fail.** `.\build.ps1 test --release -p prestissimo-tui --test hand_over`.
- [ ] **Step 3: Implement** the rule, `start_player`, `signal_ready`, the `--headless` arguments,
  the exit codes and `TERM`.
- [ ] **Step 4: Run the tests.** `.\build.ps1 test --release -p prestissimo-tui --test hand_over`
  and `--lib control`. Expected: PASS, with the 500 ms budget held.
- [ ] **Step 5: Commit.** `git commit -m "A player replaces a player of another build, and says when it is ready (#80)"`

---

### Task 5: The attached window, on the player's side

**Files:**
- Create: `crates/tui/src/screen.rs`
- Modify: `crates/tui/src/control.rs`:
  - `serve_with` takes `Option<WindowLink>`;
  - `serve_client` switches a connection to the screen after an `Attach` answered `Ok`;
  - `serve_player(notifier, link)` is the player's entry, and `serve` keeps passing `None`.
- Modify: `crates/tui/src/inbox.rs`:
  - `Update::WindowInput(WindowInput)`;
  - `Update::WindowAttached { open: Option<String> }`;
  - `Update::WindowGone`.
- Modify: `crates/tui/src/app.rs`: `handle_control(Attach)`.
  - Its build differs from `set_build`: `Error { OTHER_BUILD }`.
  - The in-process window (until Task 8): `Error { HAS_A_WINDOW }`.
  - Otherwise: `Ok`.

**Interfaces:**
- Consumes: `WindowOutput`, `Bye`, `write_output` (Task 2); `start_player` (Task 4), which gains a
  last parameter `link: WindowLink` here and serves with it.
- Produces, in `screen.rs`:
```rust
#[derive(Clone)] pub struct WindowLink(/* Arc<Mutex<..>> */);
impl WindowLink {
    pub fn new() -> WindowLink;
    pub fn attached_for_tests(width: u16, height: u16) -> WindowLink;     // attached, frames discarded
    pub fn attach(&self, out: Box<dyn std::io::Write + Send>, width: u16, height: u16) -> u64; // the one attached before gets Bye::OpenedElsewhere and is dropped
    pub fn detach(&self, id: u64) -> bool;                                  // true when `id` was attached
    pub fn attached(&self) -> bool;
    pub fn size(&self) -> (u16, u16);
    pub fn resize(&self, id: u64, width: u16, height: u16);
    pub fn take_redraw(&self) -> bool;                                      // once after an attach, a resize or a dropped frame
    pub fn bye(&self, why: Bye);                                            // say goodbye to the window attached, if any
}
pub struct WindowBackend { /* link, an inner CrosstermBackend<FrameBuf> */ }
impl WindowBackend { pub fn new(link: WindowLink) -> WindowBackend }
impl ratatui::backend::Backend for WindowBackend { /* draw, cursor and clear go to the inner backend; size and window_size come from the link; flush hands the frame to the writer */ }
pub const OTHER_BUILD: &str = "This Prestissimo is another build.";
```
- How frames move:
  - Each attach gets one writer thread.
  - Frames pass to it through a one-frame slot, as `write_output(Frame)`.
  - A frame that finds the slot still full drops both frames and sets the redraw flag, so the
    loop then clears and draws the whole screen.
  - The UI thread only ever swaps the slot. It never writes to the pipe.
- How the connection is served:
  - After `Ok` for `Attach`, the client thread calls `link.attach(Box::new(pipe.try_clone()?), w, h)`
    and sends `Update::WindowAttached { open }`.
  - It then reads `WindowInput` lines and sends `Update::WindowInput`, or calls `link.resize`
    for a resize, and sends that too.
  - At the end of input it calls `link.detach(id)`. When that returns true, it sends
    `Update::WindowGone`.

- [ ] **Step 1: Write the failing tests** in `screen.rs`.

```rust
#[test]
fn a_frame_reaches_the_window_as_ansi() {
    // std::io::pipe(); link.attach(writer, 40, 5); Terminal::new(WindowBackend::new(link)) draws "hello";
    // read_output on the reader gives Frame(bytes) containing b"hello" and b"\x1b[".
}
#[test]
fn wide_characters_reach_the_window_intact() {
    // Draw "漢字 song 🎵" at x=0 and "|" right after it: the frame holds the UTF-8 of each, and the
    // cursor positioning puts "|" at the same column as TestBackend's buffer does.
}
#[test]
fn a_window_that_stops_reading_never_holds_up_drawing() {
    // Attach a pipe whose reader never reads; draw 1,000 full 200x60 frames: each draw returns in
    // under 2 ms. Start reading: take_redraw() is true.
}
#[test]
fn a_second_window_takes_the_screen_and_the_first_is_told() {
    // The first reader gets Bye(OpenedElsewhere), then the end of input; attached() stays true.
}
#[test]
fn the_size_is_the_windows() {
    // attach at 120x40: size() == (120, 40); resize(id, 80, 24): size() == (80, 24) and take_redraw().
}
```

  And in `control.rs`'s tests, `an_attach_turns_the_connection_into_the_screen`: a fake loop
  answers `Ok`, the client gets the `Ok` line, then a `Frame` after a draw. A key line sent up
  arrives as `Update::WindowInput`, and closing the client gives `Update::WindowGone`.

- [ ] **Step 2: Run them and see them fail.** `.\build.ps1 test --release -p prestissimo-tui --lib screen`
- [ ] **Step 3: Implement `screen.rs`, the server switch, and `handle_control(Attach)`.**
- [ ] **Step 4: Run the tests.** `.\build.ps1 test --release -p prestissimo-tui --lib screen` and
  `--lib control`. Expected: PASS.
- [ ] **Step 5: Commit.** `git commit -m "The player draws into the window attached over the control pipe, and never waits on it (#80)"`

---

### Task 6: The setting, Keep playing when the window closes

**Files:**
- Modify: `crates/tui/src/state.rs`, adding `Saved.keep_playing: bool` (default true), read with
  `flag("keep_playing")` and written as `"keep_playing"`
- Modify: `crates/tui/src/settings.rs`:
  - `Item::KeepPlaying`, with the label and help verbatim from Global Constraints;
  - its row right after `Row::Item(Item::WarmUp)`;
  - the toggle, as `WarmUp` is toggled at `settings.rs:1273`;
  - add it to the flag lists at `settings.rs:2351` and `:2384`.

**Interfaces:**
- Produces: `Saved.keep_playing` and `App::keep_playing(&self) -> bool`.

- [ ] **Step 1: Write the failing tests.**
  - `state.rs`: `keep_playing_is_on_unless_saved_off`. A file without the key reads true,
    `"keep_playing": false` reads false, and `"keep_playing": "no"` reads true.
  - `settings.rs`: `keep_playing_toggles_and_is_saved`. Enter on the item shows `Off`, and the
    state written holds false.
- [ ] **Step 2: Run them and see them fail.** `.\build.ps1 test --release -p prestissimo-tui --lib state`
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the tests.** `--lib state` and `--lib settings`. Expected: PASS.
- [ ] **Step 5: Commit.** `git commit -m "Settings: Keep playing when the window closes, on by default (#80)"`

---

### Task 7: One loop in the player

The loops in `headless.rs` and `lib.rs` become one, in `crates/tui/src/player.rs`. Both modules'
tests move there and keep their assertions.

**Files:**
- Create: `crates/tui/src/player.rs`
- Modify: `crates/tui/src/lib.rs`, removing `run_app_with` and `event_loop` (their tests move)
- Delete: `crates/tui/src/headless.rs` (its loop and tests move, and `IDLE_EXIT` moves with them)
- Modify: `crates/tui/src/app.rs`:
  - window input, attach and gone;
  - warm on attach;
  - `set_icon_shown`;
  - plugin questions with no window, which are answered no at once.
- Modify: `crates/tui/src/main.rs`, where the `--headless` path runs `player::run`

**Interfaces:**
- Consumes: `WindowLink`, `WindowBackend` (Task 5); `keep_playing` (Task 6).
- Produces:
```rust
pub enum Exit { Quit, Idle, HandedOver }
pub struct Parts<C, E> {
    pub link: WindowLink,
    pub state_path: Option<PathBuf>,
    pub media_keys: Option<LazyMediaKeys>,
    /// Runs once, right after the loop's first pass (which draws when a window is attached):
    /// the plugins load here, and what a player of another build handed over is taken on.
    pub after_first_pass: Option<Box<dyn FnOnce(&mut App<C, E>)>>,
}
pub fn run<C: Catalog, E: EngineLink, B: Backend>(app: App<C, E>, terminal: Terminal<B>, parts: Parts<C, E>) -> Result<Exit>
where B::Error: std::error::Error + Send + Sync + 'static;
// App:
pub fn window_input(&mut self, input: WindowInput);          // Key: handle_pasted_key when pasted, else handle_key; Resize: resize
pub fn window_attached(&mut self, open: Option<String>);     // warm on attach (maybe_warm when warm_up), open the mode named (or once its plugin loads), dirty
pub fn window_gone(&mut self);                               // quit when !keep_playing
pub fn set_icon_shown(&mut self, shown: bool);               // the idle exit applies only while false
```
- The loop's rules, each from today's loops:
  - Each pass polls the engine, then the inbox (window updates included), then `prepare`, the
    media keys and `publish_playing`.
  - When `link.take_redraw()` is true, it runs `terminal.clear()` and
    `app.resize(link.size())`.
  - It draws only while `link.attached()`, and otherwise resets the dirty flag.
  - When `should_quit()` turns true it calls `link.bye(Bye::Quit)` and returns `Exit::Quit`.
  - It ticks at 4 Hz only while `wants_tick()`, saves after `SAVE_DELAY`, and expires the quit
    prompt.
  - It exits idle only while `!icon_shown`, with no window, nothing heard and no request, for
    `IDLE_EXIT`.
  - After the loop, a player that handed over waits for `hand_over_sent`, as
    `run_headless_for` does today.

- [ ] **Step 1: Write the failing tests** in `player.rs`. Every test from `lib.rs` and `headless.rs`
  moves with it. They use `TestBackend` with `WindowLink::attached_for_tests`, or `WindowLink::new()`
  for the headless ones.

```rust
#[test]
fn closing_the_window_stops_nothing() {
    // Play c0 (RecordingEngine reports Playing), attach, then WindowGone: nothing after the detach
    // in engine.sent is Stop, Pause, Play or Shutdown; should_quit() is false; frames stop.
}
#[test]
fn with_keep_playing_off_closing_the_window_quits() { /* Saved{keep_playing: false}: WindowGone -> Exit::Quit */ }
#[test]
fn a_window_attaching_warms_an_engine_that_exited() {
    // warm_up on, engine not alive: WindowAttached -> Command::Warm sent in that pass; warm_up off -> no Warm.
}
#[test]
fn attaching_at_another_size_draws_everything_at_that_size() { /* attach 80x24 then 160x50: a full frame at 160x50 */ }
#[test]
fn a_tiny_or_huge_window_draws_without_panic() { /* 1x1, 0x0, 500x200 attach and resize */ }
#[test]
fn with_the_icon_shown_it_never_exits_idle_and_never_wakes() {
    // set_icon_shown(true), idle limit 200 ms: still running at 600 ms with 0 wakes and 0 ticks; then a Quit request ends it.
}
#[test]
fn plugins_load_after_the_first_frame() { /* after_first_pass sees frames == 1 when a window was attached at start */ }
#[test]
fn a_new_window_after_one_closed_refetches_nothing() {
    // Open Home (the browse source answers once), attach, detach, attach again: the browse source,
    // the catalogue search and the album fetcher see no request after the first answer, and the
    // second window's first frame shows the same page.
}
#[test]
fn a_plugin_mode_named_at_attach_opens_once_its_plugin_has_loaded() { /* open: Some("fixture") before after_first_pass; the mode is on screen after it */ }
#[test]
fn a_key_through_the_pipe_redraws_within_16ms_at_50000_songs() {
    // Real pipe: serve_player on a unique name, a 50,000-song FakeCatalog, the loop on its thread,
    // a client that Attaches and sends Down 50 times 30 ms apart; each key to its Frame within
    // 16 ms (budget_lock held).
}
```

- [ ] **Step 2: Run them and see them fail.** `.\build.ps1 test --release -p prestissimo-tui --lib player`
- [ ] **Step 3: Implement `player.rs`, the `App` methods, and the `--headless` wiring in `main.rs`.**
  - The order in `main`: `serve_player`, `signal_ready`, the library, `App::new`, the media keys,
    the workers. Today's window-only workers (catalogue search, browse, actions, settings, lyrics,
    auto sync) now start in the player too, since a window can attach.
  - Then `player::run`, with `after_first_pass` loading the plugins through
    `start_window_plugins(.., Runs::Window, None, handed)`.
- [ ] **Step 4: Run the tests.** `--lib player`, `--test ui` and `--test hand_over`. Expected: PASS.
  The 16 ms and 50 ms budgets in `ui.rs` hold unchanged.
- [ ] **Step 5: Commit.** `git commit -m "One loop: the player plays and draws, only while a window is attached (#80)"`

---

### Task 8: The window is a relay

**Files:**
- Create: `crates/tui/src/window.rs`
- Modify: `crates/tui/src/main.rs`:
  - with no subcommand and no `--headless`, call `std::process::exit(window::run(start_on))`;
  - remove the in-process window path, `Runs::Elsewhere`, and the `self.headless` window branch
    in `hand_over`.
- Modify: `crates/tui/src/plugins_dll.rs`, to remove `Runs::Elsewhere` and its "not running here"
  listing
- Test: `crates/tui/tests/window.rs`

**Interfaces:**
- Consumes: `Attach`, `WindowInput`, `read_output` (Task 2); `spawn_detached`, `open_process`
  (Task 3); `EXIT_SAME_BUILD`, `EXIT_OLDER_WINDOW`, `HAND_OVER_WAIT` (Task 4); `OTHER_BUILD`
  (Task 5).
- Produces:
```rust
pub const PLAYER_READY_WAIT: Duration = control::HAND_OVER_WAIT.saturating_add(Duration::from_secs(2));
pub fn run(open: Option<String>) -> i32;                     // the exit code
pub enum Outcome { Attached(std::fs::File), OlderWindow, DidNotStart, Failed(String) }
pub fn connect(name: &str, build: &str, size: (u16, u16), open: Option<&str>, start: &mut dyn FnMut() -> std::io::Result<Started>, wait: Duration) -> Outcome;
pub struct Started { pub ready: OwnedHandle, pub process: OwnedHandle }
pub fn to_input(ev: crossterm::event::Event, more_waiting: impl FnOnce() -> bool) -> Option<WindowInput>;  // the Tab paste rule of lib.rs's input_wake
```
- The `connect` order:
  1. Try `Attach` on the pipe.
  2. No pipe, `OTHER_BUILD`, or a `malformed request` answer: call `start()` once. It spawns
     `current_exe() --headless --ready <name>` with a fresh named event, `PRESTISSIMO_DEMO`
     passing through as an inherited variable.
  3. `WaitForMultipleObjects([ready, process], wait)`:
     - ready: attach again;
     - the process exited with `EXIT_SAME_BUILD`: attach again;
     - with `EXIT_OLDER_WINDOW`: `OlderWindow`;
     - any other exit, or the time ran out: `DidNotStart`.
- What `run` does:
  1. `connect` with `start` spawning first, before any terminal work.
  2. `enable_raw_mode`, `EnterAlternateScreen`, `Hide`, while the player starts.
  3. Two threads:
     - console events to JSON lines, through `to_input`;
     - `read_output` to stdout, writing and flushing each frame.
  4. How it ends:
     - `Bye(Quit)`: exit 0.
     - `Bye(OpenedElsewhere)`: print its sentence, exit 0.
     - The end of input with no bye: print the "stopped unexpectedly" sentence, exit 1.
     - `OlderWindow` and `DidNotStart` print their sentences and exit 1.
  5. The terminal is restored on every path, a panic included. Restoring is a `Drop` guard
     (`RawScreen`) over a `Console` trait (`enter`, `restore`): the real console in production, a
     counting one in tests. A panic hook restores it too.

- [ ] **Step 1: Write the failing tests** in `crates/tui/tests/window.rs`. They use a stand-in
  player: `serve_player` and the loop on threads, on a unique pipe name.

```rust
#[test]
fn a_window_attaches_to_a_running_player_within_the_first_frame_budget() { /* connect -> Attached; the first Frame within 50 ms */ }
#[test]
fn a_window_of_another_build_starts_its_own_player() { /* the stand-in answers OTHER_BUILD: start is called once */ }
#[test]
fn a_player_that_never_gets_ready_is_given_up_on() { /* start returns a ready event never set and a live process; wait 300 ms -> DidNotStart in 300..450 ms */ }
#[test]
fn two_windows_at_once_share_one_player() {
    // No player; both connect at once; each start launches a stand-in that serves or, finding one
    // of its build, exits with EXIT_SAME_BUILD. Both end Attached; the first then reads Bye(OpenedElsewhere).
}
#[test]
fn ctrl_c_is_a_key_for_the_player() {
    // to_input(Key(Char('c'), CONTROL, Press)) == Some(WindowInput::Key(Key{code: Char('c'), modifiers: 2, kind: Press, pasted: false}))
}
#[test]
fn a_tab_with_more_waiting_is_marked_pasted() { /* as lib.rs's input_wake test */ }
#[test]
fn an_older_window_holding_the_pipe_is_named() { /* start's process exits EXIT_OLDER_WINDOW -> OlderWindow */ }
#[test]
fn every_way_out_restores_the_terminal() {
    // With a counting Console: Bye(Quit), Bye(OpenedElsewhere), the end of input, OlderWindow,
    // DidNotStart and a panic inside the output thread each leave restore called exactly once.
}
```

- [ ] **Step 2: Run them and see them fail.** `.\build.ps1 test --release -p prestissimo-tui --test window`
- [ ] **Step 3: Implement `window.rs` and the `main.rs` switch.** Remove the in-process window
  path.
- [ ] **Step 4: Run the tests.** `--test window`, `--test hand_over`, `--test dll_plugins` and
  `--lib`. Expected: PASS.
- [ ] **Step 5: Run the Task 1 cases on this build.** Use the commands from Task 1, Step 4, and
  compare with `docs/speed.md`:
  - the cold open at or under its baseline;
  - the open with a player running under it;
  - a key to its frame at or under it.

  A miss is a stop: report it rather than going on.
- [ ] **Step 6: Commit.** `git commit -m "The window is a view: it attaches to the player, starting one when none runs (#80)"`

---

### Task 9: The icon images, from the brand repo

**Files:**
- Brand repo `latticelabs-au/lattice-brand-assets` (a separate clone under the temp folder):
  - Add `prestissimo/icon/prestissimo-icon-<size>-for-<dark|light>-bg.svg`, the 22 files, made
    from the `labs` icon files by swapping the colours. The geometry is the same for every
    product.
  - Add to `generate.py`:
    - `PRESTISSIMO_DARK = ("#fa2d55", "#2b0a14", "#fa2d55", "#fff1f3", "#fa2d55")`;
    - `PRESTISSIMO_LIGHT = ("#e11d48", "#2b0a14", "#fffefe", "#2b0a14", "#e11d48")`;
    - an icons-only list holding `("prestissimo", PRESTISSIMO_DARK, PRESTISSIMO_LIGHT, MONOGRAM_LL)`,
      written by the same icon loop.
  - Add a README table row: **Prestissimo** | Apple Music player for the terminal | `#fa2d55`
    rose | `#e11d48`.
- Create: `assets/icon/prestissimo-dark-bg.ico` and `assets/icon/prestissimo-light-bg.ico`, with
  sizes 16, 20, 24, 32, 40, 48, 64 and 256.
- Create: `assets/icon/NOTICE.md`. The mark is Lattice Labs', all rights reserved, not under the
  AGPL. A fork replaces it. It names the brand repo commit it came from.
- Create: `scripts/make-icons.sh`. Run on the build machine, it takes the brand repo commit,
  fetches the two 1024 px SVGs from `raw.githubusercontent.com`, rasterises each size with
  `rsvg-convert`, packs them with ImageMagick, and writes a tar of the two `.ico` files to stdout.
- Create: `crates/tui/prestissimo.rc` (two `ICON` resources, ids 1 for dark and 2 for light) and
  `crates/tui/build.rs` (`embed_resource::compile("prestissimo.rc", embed_resource::NONE)`).
- Modify: `crates/tui/Cargo.toml`, adding `[build-dependencies] embed-resource`.

**Interfaces:**
- Produces: resource ids `ICON_DARK_BG = 1`, `ICON_LIGHT_BG = 2` in `prestissimo.exe`. Id 1 comes
  first, so `prestissimo.exe,0` (the Start menu shortcut) shows the dark-background mark.

- [ ] **Step 1: Check the build machine has the tools.**
  `ssh $env:PRESTISSIMO_BUILD_HOST "command -v llvm-rc || command -v llvm-rc-18; command -v rsvg-convert; command -v convert"`.
  Install any that is missing with `sudo apt-get install -y llvm-18 librsvg2-bin imagemagick`.
  Without `llvm-rc`, `embed-resource` cannot work under `cargo xwin`: stop and report then.
- [ ] **Step 2: Make the brand repo change.** Diff a new SVG against its `labs` source: only
  `fill` and `stroke` values differ. Commit with `Prestissimo joins the family: its icon set`.
  Push only once the owner has approved the plan, which covers this push.
- [ ] **Step 3: Generate the `.ico` files.**
  `ssh $env:PRESTISSIMO_BUILD_HOST "bash -s -- <commit>" < scripts/make-icons.sh > icons.tar`,
  then `tar -xf icons.tar -C assets/icon`. Check each file lists all 8 sizes, by reading the
  ICONDIR count at bytes 4 and 5: it is 8.
- [ ] **Step 4: Build and check the resource.** Run `.\build.ps1 build --release -p prestissimo-tui`.
  Then, on the PC, a test in `crates/tui/src/build.rs` named
  `the_program_carries_both_icon_marks`: `LoadImageW(GetModuleHandleW(None), MAKEINTRESOURCE(1 and 2), IMAGE_ICON, 16, 16, 0)`
  is non-null in the test program. The resource is embedded in every binary of the crate.
- [ ] **Step 5: Commit.** `git commit -m "The Lattice Labs mark as Prestissimo's icon, built into the program (#80)"`

---

### Task 10: The icon by the clock

**Files:**
- Create: `crates/tui/src/tray.rs`, the icon, its menu, tooltip and theme
- Modify: `crates/tui/src/media_keys.rs`:
  - its hidden window becomes the process's one message window, with a registered class of our
    own (`prestissimo-message-window`) and a window procedure;
  - the media keys and the tray both live on its thread;
  - SMTC still starts with the first song;
  - the window and thread start as the player starts.
- Modify: `crates/tui/src/inbox.rs`, adding `Update::Tray(TrayAction)`.
- Modify: `crates/tui/src/main.rs` and `player.rs`. The player creates the tray after
  `signal_ready` and calls `set_icon_shown(true)` once it is added. The tooltip follows
  `now_playing` changes, deduplicated as the overlay's updates are.

**Interfaces:**
- Consumes: the resource ids (Task 9); `Update::MediaKey`; the transport map through
  `handle_media_key`.
- Produces:
```rust
pub enum TrayAction { Open, PlayPause, Next, Previous, Quit }            // to the loop as Update::Tray(TrayAction)
pub fn tray_action(menu_id: u16) -> Option<TrayAction>;                  // 1 Open, 2 Play or Pause, 3 Next, 4 Previous, 5 Quit
pub fn tooltip(now: Option<&NowPlaying>) -> String;                      // "Prestissimo" or "Prestissimo: {name}, {artist}", cut to 127 UTF-16 units
pub fn light_taskbar() -> bool;                                          // HKCU\...\Themes\Personalize SystemUsesLightTheme == 1
// App: Update::Tray(Open) spawns the Start menu command (launch::windows_terminal() with
// -w new --title Prestissimo <exe>, else the exe in a new console); PlayPause, Next and Previous
// go through handle_media_key; Quit quits.
```
- Messages:
  - `Shell_NotifyIconW(NIM_ADD)` with `NOTIFYICON_VERSION_4` and a callback message.
  - Left button up: `Open`. A right button up or `WM_CONTEXTMENU`: `TrackPopupMenu`. The
    Play or Pause label follows the state.
  - `TaskbarCreated` (from `RegisterWindowMessageW`): add the icon again.
  - `WM_SETTINGCHANGE` with `ImmersiveColorSet`: read `light_taskbar()` and swap the image with
    `NIM_MODIFY`. The image comes from `LoadIconMetric(hinst, MAKEINTRESOURCE(id), LIM_SMALL)`.
  - The icon is removed as the player exits.

- [ ] **Step 1: Write the failing tests** in `tray.rs`.

```rust
#[test]
fn menu_ids_map_to_actions() { /* 1..=5 as listed; 0 and 6 -> None */ }
#[test]
fn the_tooltip_names_what_is_heard_and_fits_windows_limit() {
    // None -> "Prestissimo"; a song -> "Prestissimo: Song 001, Artist"; a 300-character title -> at most 127 UTF-16 units, no split surrogate.
}
#[test]
fn the_icon_comes_back_after_explorer_restarts() {
    // Start the message window, add the icon (a test hook counts NIM_ADD calls), post TaskbarCreated: two adds.
}
#[test]
fn tray_actions_reach_the_transport() {
    // App with c0 playing: Update::Tray(PlayPause) -> Pause sent; Next -> the next song; Quit -> should_quit().
}
```

- [ ] **Step 2: Run them and see them fail.** `.\build.ps1 test --release -p prestissimo-tui --lib tray`
- [ ] **Step 3: Implement** the message window refactor, the tray and the wiring.
- [ ] **Step 4: Run the tests.** `--lib tray`, `--lib media_keys` and `--lib player`. Expected:
  PASS. The media keys tests are unchanged, with no wake-ups while idle.
- [ ] **Step 5: Commit.** `git commit -m "An icon by the clock opens, plays, skips and quits Prestissimo (#80)"`

---

### Task 11: A new build takes over like a prepared song

**Files:**
- Modify: `crates/tui/src/main.rs`, for the `--headless` start when the pipe is taken
- Modify: `crates/tui/src/control.rs`, adding `peek`
- Test: `crates/tui/tests/hand_over.rs`

**Interfaces:**
- Consumes: `start_player` (Tasks 4 and 5); `Command::Warm`, `Command::Prefetch`,
  `Event::Prefetched`.
- Produces:
  - `pub fn peek(name: &str) -> Option<(SongInfo, f64)>` in `control.rs`: asks the serving player
    `NowPlaying`, and returns its song and place when its state is `playing`;
  - `pub const PREPARE_WAIT: Duration = Duration::from_secs(3);`
- The start order when `serve_player` says `Taken`:
  1. `peek`.
  2. Build the `App` and its engine.
  3. When a song plays there, send `Warm` and `Prefetch` for it, and wait for `Prefetched` (or
     `PREPARE_WAIT`), reading engine events. The old player keeps playing meanwhile, so nothing
     is heard to stop.
  4. Call `start_player`. Its `HandOver` answer carries the exact place, and `take_handed_over`
     plays the prepared song from there.

- [ ] **Step 1: Write the failing test.**

```rust
#[test]
fn a_new_build_prepares_the_song_before_it_asks_to_take_over() {
    // A headless stand-in of build "a" plays c3 at 42 s. The new player (build "b", a RecordingEngine
    // that answers Prefetch with Prefetched) starts: its engine gets Warm{c3} and Prefetch{[c3]}
    // before the stand-in receives HandOver (stamped on both sides), then Play{c3, Some(p)} with
    // p >= 42.0.
}
```

- [ ] **Step 2: Run it and see it fail.**
  `.\build.ps1 test --release -p prestissimo-tui --test hand_over prepares`
- [ ] **Step 3: Implement** `peek` and the start order.
- [ ] **Step 4: Run the tests.** `.\build.ps1 test --release -p prestissimo-tui --test hand_over`.
  Expected: PASS.
- [ ] **Step 5: Commit.**
  `git commit -m "A new build prepares the song before it takes over, so the switch is a prepared start (#80)"`

---

### Task 12: An install replaces the running player

**Files:**
- Modify: `install.ps1`:
  - `Get-PrestissimoRunningPlayer -TargetDir`: the `prestissimo` processes run from the install
    folder whose command line holds `--headless`.
  - `Start-PrestissimoPlayer -TargetDir`: starts `prestissimo.exe --headless`, hidden.
  - `Update-PrestissimoInstallFolder` notes a running player before replacing the programs, and
    starts the new one after.
- Modify: `tests/install.tests.ps1`, adding stubs that throw for both new functions in the
  safety net, and the test below.

**Interfaces:**
- Produces: `Start-PrestissimoPlayer` and `Get-PrestissimoRunningPlayer`. The new player takes
  over through `start_player` (Task 4), since its build differs.

- [ ] **Step 1: Write the failing test** in `tests/install.tests.ps1`. A running player found by
  the stub means `Start-PrestissimoPlayer` is called once, after `Install-PrestissimoFiles`. With
  no player running, it is never called. The order is recorded by the stubs.
- [ ] **Step 2: Run it and see it fail.** `powershell -NoProfile -ExecutionPolicy Bypass -File tests\install.tests.ps1`
- [ ] **Step 3: Implement**, staying 5.1 compatible.
- [ ] **Step 4: Run the tests.** The same command. Expected: every test passes, and the parse check
  under 5.1 too.
- [ ] **Step 5: Commit.** `git commit -m "An install starts the new player, which takes over from the running one (#80)"`

---

### Task 13: Words and docs

**Files:**
- Modify the restart wording, verbatim from Global Constraints:
  - `crates/tui/src/plugin_cli.rs` (lines 30, 115, 125, 161, 162, 176);
  - `crates/tui/src/question.rs` (111, 117);
  - `crates/tui/src/settings.rs` (207);
  - `crates/tui/src/plugins_dll.rs` (129);
  - and each test asserting those strings.
- Modify: `README.md`:
  - closing the window, the icon and its menu, the setting, and what an install does to a running
    player;
  - the idle memory with the engine exited, next to the 105 MB playing figure, once Task 14
    measures it.
- Modify: `CLAUDE.md`'s architecture section, in four places:
  - the window is a view;
  - the player is the one process that plays;
  - the take-over is only for a player replacing another build;
  - one loop in `player.rs`, plus `screen.rs`, `window.rs` and `tray.rs`.
- Modify: `docs/remote-mcp.md` and `docs/plugins.md`, then copy `docs/plugins.md` over
  `templates/prestissimo-plugin/GUIDE.md`. Change only where they say that a window takes over.
- Modify: `docs/parity.md` only if it lists closing or a tray.

- [ ] **Step 1: Update the strings and the tests that assert them.**
- [ ] **Step 2: Update the docs.**
- [ ] **Step 3: Run the tests.**
  - `.\build.ps1 test --release -p prestissimo-tui --lib`
  - `.\build.ps1 test --release -p prestissimo-plugin --test guide`

  Expected: PASS, with the guide byte-equal.
- [ ] **Step 4: Commit.** `git commit -m "Docs and words for a player that keeps playing when its window closes (#80)"`

---

### Task 14: The after figures, and closing #80

- [ ] **Step 1: Run the whole workspace's tests.** `.\build.ps1 test --release --workspace`.
  Expected: everything passes, every budget included.
- [ ] **Step 2: Run the Task 1 cases on the finished build**, the same commands as Task 1,
  Step 4, with the PC otherwise idle. Then add the new paths' cases to `e2e_real_engine.rs` in
  the same style:
  - `closing_the_window_keeps_playing`: the real engine plays at volume 0, the window detaches,
    and three seconds later the position has moved on by at least 2.5 s with no gap event.
  - `a_window_opening_warms_the_engine`: the engine has exited; a window attaches; time to the
    engine being warm.
  - `a_new_build_takes_over_at_the_same_place`: a second player of another build takes over;
    time from its start to playing again, against the README's 63 ms for a prepared song.

  Expected: each Task 1 figure at or under its baseline, and the new figures printed.
- [ ] **Step 3: Measure idle memory.** Use a player with its engine exited, and the private
  working set of `prestissimo.exe --headless` after 11 idle minutes. Expected: 30 to 45 MB.
- [ ] **Step 4: Write the figures down.** Add the "After soft close" table to `docs/speed.md`,
  and any README figure that changed.
- [ ] **Step 5: Commit.** `git commit -m "Speed: soft close measured the same way as before (#80)"`
- [ ] **Step 6: Final review.** An Opus reviewer checks the whole branch against the spec. The
  fixes come from a separate fixer, and a fresh Opus check follows. Then push (the owner's
  standing yes for reviewed work) and close #80 with the commit subjects.
