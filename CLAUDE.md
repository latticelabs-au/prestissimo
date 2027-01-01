# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

Prestissimo is a native Apple Music player for Windows that runs in the terminal. It is a Rust
workspace (`crates/`, and the Audiobooks plugin in `plugins/audiobooks`), plus a Cloudflare Worker
for claude.ai access (`relay/`), a Worker for the short install link (`install-link/`), a
PowerShell installer (`install.ps1`), and the content of the plugin template and plugin list
repos (`templates/`). It builds and runs on Windows only: PlayReady through Media Foundation,
named pipes, WebView2.

## Commands

Build and test through `.\build.ps1`, not bare `cargo`. It puts rustup's MSVC toolchain ahead of
any other `rustc` on PATH (a GNU toolchain cannot build this) and runs cargo at below-normal
priority on half the cores (`CARGO_BUILD_JOBS` overrides). With no arguments it runs
`build --release`.

```powershell
.\build.ps1 test --release --workspace                        # every test (run tests with --release: suites carry wall-clock budgets at 50,000 songs)
.\build.ps1 test --release -p prestissimo-library             # one crate
.\build.ps1 test --release -p prestissimo-tui --test ui <filter>   # one integration test file, filtered by name
.\build.ps1 test --release -p prestissimo-tui --lib <filter>       # unit tests inside the crate
.\build.ps1 test --release -p prestissimo-audiobooks               # the Audiobooks plugin
.\build.ps1 build --release -p prestissimo-audiobooks              # its DLL: target\release\audiobooks.dll
```

PowerShell drops a bare `--` before it reaches `build.ps1`, so quote it when passing arguments to
the test binary: `.\build.ps1 test --release -p prestissimo-mcp --test wrangler_dev '--' --ignored`.
`build.ps1` also splits an argument with spaces into several, quoted or not: build first, then run
the binary in `target\release` (or `target\release\examples`) directly for such arguments.

The C runtime is linked into every program and DLL (`.cargo/config.toml`, `+crt-static`), so
nothing needs the Visual C++ Redistributable; the plugin template carries the same setting.

Remote build (optional). Set `PRESTISSIMO_BUILD_HOST` to an ssh destination (`user@build-box`) and
`.\build.ps1 build ...` and `.\build.ps1 test ...` run on that Linux machine instead. Without the
variable nothing changes. It takes seconds when little changed: an unchanged one-crate test run is
about 2 seconds with `--lib`, and about 9 seconds with its doc tests (they are compiled again each run).
- On the PC it needs only what Windows ships: `ssh.exe` (key login, no prompts), `C:\Windows\System32\tar.exe`
  and git. Not Git Bash, rsync or WSL.
- On the build machine: Linux with bash, rsync not needed, rustup with the PC's exact stable version
  (`rustc --version` here), `cargo-xwin`, clang, lld, cmake and nasm, `llvm-rc` on the PATH by that
  name (the `llvm` package, or set `RC` to `llvm-rc-18`: `embed-resource` compiles the icon resources
  with it, and `prestissimo-tui` does not build without it), and at least 10 GB free (the build
  refuses below that). The script adds the `x86_64-pc-windows-msvc` target to that toolchain
  when it is missing and accepts the Xwin licence (`XWIN_ACCEPT_LICENSE=1`).
- The tree goes to the PC's own path minus the drive letter (`C:\Users\me\src\prestissimo` becomes
  `/Users/me/src/prestissimo`, so create `/Users/me` there or make it writable). Tests bake paths in
  at compile time, and Windows reads such a path as the same folder on the current drive. Every
  worktree gets its own folder (the path is spelled as the disk spells it, so a lower case root
  does not make a second one). The folder must be a real one there, not reached through a symbolic
  link: the build refuses otherwise, and always uses `<folder>/target`, whatever the build machine's
  cargo settings say. A path with fewer than 3 folders is refused. Tracked and untracked
  files that git does not ignore are copied, only those that changed since the last copy (the PC's
  size and exact time are kept in a list there), so uncommitted work builds and cargo rebuilds only what
  changed. Each file sent gets the build machine's own time, so an edit is never taken for older
  than a compile that was already running; a clock more than a second off is reported. A file
  deleted here is deleted there (before the new files unpack, so a file may become a folder);
  nothing else, and never the `target` folder, is removed. If cargo there has to change
  `Cargo.lock`, the run stops and asks you to update it here (`cargo update -w`).
- Programs, DLLs and build script `out` folders come back to `target\x86_64-pc-windows-msvc\<profile>`
  (not `target\<profile>`, which only a build on this PC fills). `install.ps1 -NoBuild` installs
  the folder with the newest of the four programs. `test` runs the test programs this build made, here, in each
  package's folder with its `CARGO_*` variables and at below-normal priority. `-p`, `--workspace`,
  `--test`, `--lib`, `--release`, `--no-fail-fast`, a name filter and `'--'` arguments work as above.
  Every program's result line is listed at the end; the exit code is non-zero on any failure. Doc
  tests run too: cargo cross-compiles them on the build machine (a failing doc test compile fails
  the build there), a runner there keeps each runnable example's program, and those come back and
  run here in the package's folder, listed as "doc test doctest-0001" and so on (no_run and
  compile_fail examples are only compiled, and a should_panic example would fail there, since
  the build machine cannot run it). `--doc` alone runs just them; `--lib`, `--test` and the like
  leave them out, as in cargo. Only `build` and `test` run remotely, and `--manifest-path`,
  `--target-dir`, `--target` and the like are refused (unset the variable for those).
  `plugins\audiobooks\install-dev.ps1` takes its DLL from the right folder by itself.
- Never write the host name, an address or your user name into the repo: the host comes from the
  variable only.
- `tests\build.tests.ps1` (no network) checks the argument handling, path mirroring and quoting:
  `powershell -NoProfile -ExecutionPolicy Bypass -File tests\build.tests.ps1`.

Ignored tests, run by hand only:
- `crates/apple/tests/live.rs`, `live_browse.rs`: the live Apple Music API, need `PRESTISSIMO_USER_TOKEN`
  (or a saved sign-in). Usage notes are in each file's header (`--test-threads=1`, which to skip).
- `crates/tui/tests/e2e_real_engine.rs`: the real engine; needs the token, network and an active
  audio output. Build `prestissimo-engine` first. It also holds three cases that open the real
  program in a pseudo console (the cold open, the open with a player running, a key to its redraw):
  they need no token, network or audio output, but a build of the whole workspace
  (`.\build.ps1 build --release --workspace`), no other Prestissimo running (q in its window, or
  Quit on its icon: closing the window leaves it running) and `'--' --ignored --test-threads=1`. And
  a check of the pseudo console driver itself, on `cmd.exe`, which is not ignored and runs with the
  normal suite. And `resuming_after_the_engine_idled_out` (issue #101): the app in process with the
  real engine (its idle limit 15 s), three cold resumes after the engine idled out under a paused
  song, then three after the person came back (`App::person_back`), each timed from Space to playing
  (the second within 250 ms); `'--' --ignored --nocapture --test-threads=1`, about 4 minutes. And
  `songs_play_on_past_the_end_of_their_first_licence` (issue #106): the real engine on its own, over
  its pipes, with two songs from the library (the first of 5 minutes 20 or more; it skips without
  one), both built ahead, paused, at the start. The first is played about 11 minutes later and must
  play straight through, with no seek, to a minute past its first licence's end, its licence renewed
  in place as it plays. The second waits, paused, its licence renewed meanwhile, and its Play after
  its first licence's end must start the pipeline built ahead at once and play for a minute. Nothing
  is prepared again. It prints the timeline. `first_licence '--' --ignored --nocapture
  --test-threads=1`, about 17 minutes.
  `docs/speed.md` records how each published figure is measured, and the figures before and after
  soft close.
- `crates/tui/src/clipboard.rs`: `the_real_clipboard_round_trips_text` writes the real Windows clipboard
  (it replaces what you have copied) and reads it back, and `the_owner_window_is_still_there_after_the_copy`
  checks that a window of the player owns the clipboard after a copy, so run them by hand in a desktop
  session: `.\build.ps1 test --release -p prestissimo-tui --lib clipboard '--' --ignored --nocapture`.
- `crates/mcp/tests/wrangler_dev.rs`: the real Worker under `wrangler dev` (Node and `npm ci` in `relay/`).
- `plugins/audiobooks/tests/live.rs`: a real Audiobookshelf server, through the plugin. Needs
  `PRESTISSIMO_ABS_SERVER`, `_USER`, `_PASSWORD` and `_BOOK` (a book nobody is listening to: it
  refuses one in progress); run with `--test live '--' --ignored --nocapture --test-threads=1`.
  Its `live_finds_the_local_route` needs only `PRESTISSIMO_ABS_SERVER`, and passes only on a
  network where the server also answers (at home).
- PlayReady tests in `crates/media/src/win/playready.rs` and `crates/engine/src/drm.rs`, the WebView2
  sign-in window (`crates/tui/src/login.rs`), the media overlay (`crates/tui/src/media_keys.rs`).
- `crates/engine/src/player.rs`: `a_real_song_moves_to_another_output_from_what_its_pipeline_holds`
  (issue #6) plays a real song at volume 0, builds it again at its place from what its pipeline holds
  (`Track::rebuild`), as a move to another output does, and checks the move plays within 1 s, from
  the place, with no licence asked and the licences and serial carried over, then that a renewal
  through the carried renewer is kept and it plays on. Run in the Windows 11 VM with real audio:
  built in 112 ms, playing 548 ms after the call, from 6.00 s to 6.00 s. Needs the token, network
  and an active audio output; `PRESTISSIMO_MOVE_SONG` names the song (a minute or more). It counts
  the licences the process asks for, so run it alone:
  `.\build.ps1 test --release -p prestissimo-engine a_real_song_moves '--' --ignored --nocapture --test-threads=1`.

Other suites:
- Installer: `powershell -NoProfile -ExecutionPolicy Bypass -File tests\install.tests.ps1`. It parses
  `install.ps1` under Windows PowerShell 5.1, so `install.ps1` must stay 5.1 compatible.
- The plugin template: `powershell -NoProfile -ExecutionPolicy Bypass -File templates\check.ps1`.
  It copies `templates\prestissimo-plugin` to `%TEMP%\prs-template`, points its SDK dependency at
  `crates\plugin` by path, runs its tests, builds its DLL, loads it with
  `crates\pluginhost\examples\probe_plugin.rs` ("loaded example 0.1.0, first screen list"), reads
  its scripts, checks a new version in `Cargo.toml` needs a build before `cargo build --locked`
  takes `Cargo.lock`, and runs `check-release.sh` against fixture manifests, `Cargo.toml` and
  `Cargo.lock` files with a stub `gh`.
- The plugin list's script: `bash templates/prestissimo-plugins/test/dry-run.sh`, in Git for
  Windows' bash (in PowerShell, `bash` may be WSL's), with `jq` on PATH (`scoop install jq`). It
  runs `scripts/build-index.sh` against `test/fixture` through `test/gh-stub.sh` and compares the
  list with `test/expected-index.json`. Nothing reaches GitHub.
- Relay Worker (in `relay/`): `npm ci`, `npm test` (vitest inside workerd), `npx tsc --noEmit`,
  `npx wrangler dev` (needs a `.dev.vars`, see `.dev.vars.example`). After editing `wrangler.jsonc`,
  run `npm run types` to regenerate `worker-configuration.d.ts`.
- The release scripts: `bash tests/release.tests.sh` (bash, git and Python 3, no network). It tests the
  tag and release notes check and the zip's layout and checksum, and packages this repository's own
  committed revision, so a release that lacks a file `install.ps1` needs fails here.

CI and releases:
- `.github/workflows/ci.yml` runs on every push to main and every pull request, on GitHub's Windows
  runner: `cargo build --release --workspace --locked`, then the tests through cargo-nextest,
  `cargo nextest run --release --workspace --locked --profile ci` (the ignored tests stay ignored),
  then the doc tests, `cargo test --doc --release --workspace --locked --no-fail-fast -- --test-threads=1`
  (nextest does not run them), then a dry run of the release zip, unpacked the way `install.ps1` does.
  `release.yml` runs the same tests. A newer push to a branch cancels the older run. Rust 1.98.1, nasm
  and cmake are set up in `.github/actions/build-setup`, the one place the Rust version is named: move
  it there when the build machine and the PC move. Every action is pinned by commit SHA.
- The `ci` profile in `.config/nextest.toml` runs one test at a time, because the wall-clock budgets
  must not share the runner's few cores with other tests, and runs a failed test again, twice at most.
  The runner is shared, and its own noise now and then makes one budget miss (a sync at 2.8 s, a key
  at 20 ms against 16 ms) that passes on the next try. No budget is loosened: a real slowdown misses
  on every try and fails the run. A test that passed on a retry is listed as flaky in nextest's
  summary, so a budget that keeps needing retries shows there: look at that list in a run's log and
  find out why. nextest runs each test in a process of its own, and the PC's `.\build.ps1 test` is
  still cargo test, with no retries. nextest is installed from a prebuilt release by
  `taiki-e/install-action`, pinned by commit SHA and to one version, which the action checks against
  the SHA-256 in its manifest. Both workflows name that version: change both together.
- A release is made by pushing a tag, never by hand: bump `[workspace.package] version` in `Cargo.toml`,
  run `cargo update -w`, add `docs/releases/v<version>.md` (what changed for the user, ending with the
  one-line install command), merge that to main, then push the tag `v<version>`. `release.yml` fails
  unless the tag is `v` plus the workspace version and the notes exist. It builds, tests, packages
  `prestissimo-windows-x64.zip` (`.github/scripts/package-release.py`: the layout `install.ps1` reads,
  with `NOTICE-MPL.md` made from `crates/media/NOTICE.md`), attests the zip and the four programs, and
  publishes `install.ps1`, the zip and its `.sha256`. Check a download with
  `gh attestation verify prestissimo-windows-x64.zip --repo latticelabs-au/prestissimo`.

Running and diagnostics:
- `powershell -ExecutionPolicy Bypass -File .\install.ps1` builds and installs to
  `%LOCALAPPDATA%\Programs\prestissimo`; `-NoBuild` installs what is already in `target\release`.
  A player that runs is replaced, not stopped: after replacing every program the installer starts the
  new player, detached and with the installer's environment, and it takes over from the old one.
  It does so only for a `--headless` player running from the install folder, and never as an
  administrator (it would run as one too): then it only says to open Prestissimo, which starts a
  player of the new build that takes over the same way. A `prestissimo-relay` an older release
  runs from the install folder is stopped and its program removed (the claude.ai relay runs inside
  the player now; a copy that fails before the programs are all in place starts it again, as it
  was), its Run value is replaced by the player's (`Update-PrestissimoRunValue`, only for a value
  that starts this install's `prestissimo-relay.exe`), and with no player running the new one is
  started through `prestissimo-start`, as at sign-in, so claude.ai stays linked. The Worker's folder
  (`relay`) is copied as before. Before it says Prestissimo is installed it starts each installed
  program once with a quick command that runs no player (`prestissimo plugin list`,
  `prestissimo-engine` with no command, `prestissimo-mcp` with its input closed, `prestissimo-start
  --check`), and a program that cannot start stops the install, named, with the sentence for its
  exit code or for the error Windows gave when it would not create the process
  (`Get-PrestissimoStartProblem`; the words are `failure.rs`' own, copied). Only a code that has a
  sentence of its own counts for the engine and the MCP server, since their ordinary exits are not
  0. `-Uninstall` removes the player's Run value and an older release's, and the programs,
  `prestissimo-relay.exe` among them.
- `powershell -ExecutionPolicy Bypass -File plugins\audiobooks\install-dev.ps1` builds the
  Audiobooks plugin and copies `manifest.toml` and `audiobooks.dll` into
  `%LOCALAPPDATA%\prestissimo\plugins\audiobooks\`. It refuses while any Prestissimo runs
  (`prestissimo.exe` or `prs.exe`, the installer's hard link to it): Windows keeps a loaded DLL
  locked. The player runs on after its window closes, so quit it first (`q`, or Quit on its icon).
- `PRESTISSIMO_DEMO=1` (or `--features demo` on `prestissimo-tui`) runs a generated 50,000-song
  library. It applies to a player that the window starts, and a window attaches to whatever player
  runs: with one already running (the player stays after its window closes), it shows that
  player's library, so quit it first (`q`, or Quit on its icon).
- `prestissimo-engine play <song id | ra. id | search terms> --seconds 20`, `prestissimo-engine devices`.
- `PRESTISSIMO_TRACE=1` gives millisecond-stamped engine traces. Every line of `engine.log` starts
  with the wall-clock time it came (UTC, to the millisecond) and the engine's process id: the player
  reads the engine's stderr and writes it there (`engine.rs`, `stamp_lines`).

## Architecture

Three programs, and a starter for sign-in, all built into `target\release` and expected to sit in
one folder:

- **`prestissimo`** (`crates/tui`): the player and the window that shows it, one program with two
  roles. Subcommands `setup`, `connect`, `signin` and `plugin` branch off in `main.rs`.
  - **The window** (`window.rs`) is `prestissimo` with no subcommand (`prs` is the same program, and
    `prestissimo <plugin id>`, for example `audiobooks`, names a plugin's mode to open in). It is a
    view and nothing more: it opens no library, starts no engine and loads no plugin, and closing it
    stops nothing (with `keep_playing` on, the default). It asks the player on the control pipe to
    show its screen (`ControlRequest::Attach`: the window's build, size, mode and Windows session).
    That connection then carries the terminal's keys, its size and the window gaining focus up
    (`WindowInput`, one JSON line each; the window asks its terminal for focus reports, and
    `Focused` is sent only when the terminal gives one)
    and the player's drawing down (`WindowOutput`: ANSI bytes in frames, a copy for the terminal to
    put on the clipboard (`Copy`), and a last word, `Bye`), both in `prestissimo_protocol::window`.
    Two threads, each asleep until there is work. With no player running it starts one first thing
    (`prestissimo --headless --ready <event> [--open <id>]`
    through `prestissimo_protocol::spawn`, the one way the window, the icon and prestissimo-mcp
    start a program: detached, or in a console of its own for a window the icon opens), sets up the
    terminal while that starts, and waits on the event and the process: nothing polls. It gives the
    terminal back on every way out and says why it ended. A program that cannot load (a DLL it needs
    is missing) fails before any code of its own runs, so the window reads the exit code of the
    player it started, as the player ends during its start, as the pipe is not there when the
    player said it served it, or as the connection to it closes, and says what it means and what to
    do. It also holds the process of the player it attached to (`PlayerProcess`, opened as it
    attached), so a player that crashes while attached is told by its exit code, not by a log a crash
    never wrote. A process Windows would not create at all (a damaged file, a security program) is told
    by the error's number (`failure::spawn_sentence`). `failure.rs` in `prestissimo-protocol` holds the
    words and the player's own exit codes, which `control.rs` re-exports; `window.rs` the window's
    other sentences. Every program that starts others (`prestissimo`, `prestissimo-mcp`) first calls
    `spawn::fail_critical_errors`, so a child that cannot load ends at once with its exit code instead
    of waiting behind the system's "code execution cannot proceed" box.
  - **The player** is `prestissimo --headless` (`player.rs`, `screen.rs`, `tray.rs`): the one process
    that plays, with a window open or not. It owns the engine, the plugins, the control pipe, the
    library, the state file, the media keys, the icon by the clock and, while claude.ai is
    connected, the claude.ai relay. It runs until Quit (`q`,
    Ctrl+C answered yes, the icon's Quit, or the window closing with Settings' `keep_playing` off),
    with no idle exit while its icon shows: only a player whose icon could not be added exits, after
    `IDLE_EXIT` (15 minutes with no window, nothing playing and no request). Its failures go to
    `headless.log`.
    - One loop (`player::run`, #12). It sleeps until the engine or the inbox has something (remote
      control, background results, a plugin's traffic, the window's keys and size, the icon's
      clicks) or a timer is due, and draws through a ratatui `Terminal` on `screen::WindowBackend`
      (which always writes ANSI: the player has no console to use) only while a window is attached.
      With none it only resets the dirty flag.
    - `screen.rs` joins the loop to the window (`WindowLink`). The loop never waits on a window: a
      frame passes to the link's writer thread through a one-slot handoff, and a window that falls
      behind is sent a whole redraw (the loop clears the screen and draws all of it) once it catches
      up (a frame that finds one waiting that the writer has not taken yet is added to its end, which
      is exact). A copy (`WindowLink::send_copy`) waits in a queue of its own beside that slot, so no
      dropped or joined frame takes it along, and the writer sends it between messages. One window
      has the screen at a time: a new `Attach` takes it, and the first is told
      `Bye::OpenedElsewhere`. A window attaching also warms a stopped engine (when Settings' warm-up is on).
      The first frame is drawn before the plugins load: a window answered in the first pass is waited
      for (`App::attach_pending`, at most `ATTACH_WAIT`) so the plugins come after its frame.
    - Closing the window is one more update (`App::window_gone`). Nothing it had is dropped (pages,
      search results, the Apple Music clients, the prepared next song, each plugin's state), and the
      player plays on. The setting `keep_playing` ("Keep playing when the window closes", on by
      default) off quits it instead.
    - The person coming back to the PC (`App::person_back`, issue #101): the session unlocked or
      connected to, a resume from sleep they made, the display coming on (from the message window,
      `Update::PersonBack`), or the window gaining focus (`WindowInput::Focused`). A running engine
      is told (`Command::PersonBack`, issue #116): one that lived through a sleep renews at once the
      licences that ran out meanwhile (see `prestissimo-engine` below). When a song waits
      paused and no engine holds it (`App::paused_without_track`: it idled out, say), the player
      warms a new engine, through `maybe_warm` and its rules (`WARM_RETRY`, never while halted, in
      the demo, for radio, while a plugin plays or a plugin's mode is open, or with Settings'
      warm-up off). While such a song waits, `send_prefetch` names it first, at its place (`from`,
      sent even at 0:00) and held (`held`: the app holds it paused and nothing plays), with the
      queue's next songs after it. The engine builds the song there and the next one too
      (`machine.rs`, `Second`), so Space, which sends a Play at the place (an engine that exits
      leaves the song `Hold::Released`), starts it as a resume, and Next starts the next song as
      fast as ever. With warm-up on the engine does not idle out (issue #116), so this is for an
      engine that ended otherwise (a crash, a fatal error) or one with warm-up off, which exits
      again after its idle limit with nothing playing.
    - `clipboard.rs` is every copy (Copy Link, Settings' update command and claude.ai setup command),
      on the worker that asks for it and never the UI thread: CF_UNICODETEXT written in process
      through Win32 by a thread of its own (`OpenClipboard` retried with a backoff for about a
      second, `EmptyClipboard`, `SetClipboardData`, `CloseClipboard` always), then checked, through
      the `Clipboard` trait so tests use a fake: the sequence number moved and the text reads back.
      That thread holds a message-only window as the clipboard's owner for as long as the player
      runs, and pumps its messages (also while it waits for the clipboard): the programs that carry
      the clipboard to another machine skip a clipboard with no owner and sample it some 230 ms after
      a write, and a program that empties the clipboard waits for its owner's answer. The read-back
      opens the clipboard with that window too, not NULL. The outcome is `Copied`, `Replaced` (the
      sequence number moved again: another program changed it at once), `Unverified(why)` (Windows
      took it and it could not be checked: the read-back failed, or read other text with nothing else
      having changed the clipboard) or `Failed` with its reason (busy, naming the program that has it
      open, or only "another program" when none has a window to name; no access; other Win32 errors
      in words). A sequence number of 0 before the write does not stop it being tried.
    - Only `Failed` goes on to the window: `clipboard::finish` (called by `App::copy_finished`, as
      `Update::Copied`) hands the text to the window attached, which writes OSC 52
      (`prestissimo_protocol::window::osc52`) to its terminal outside the frames, and the status line
      says which way it went, with what happened first and the reason after, since the line is cut at
      the window's width. With no window it says it failed. A write Windows took is never also sent
      to the window, read back or not: two writes close together make Remote Desktop's clipboard drop
      one, and a listener such as Remote Desktop is what keeps the read-back from being made. The
      status line says "copied" only for `Copied`; for `Unverified` it says the text was set but not
      checked. The one exception is a window in another Windows session than the player (the window
      sends its session in `Attach`, and `clipboard::note_window_session` keeps it for the worker):
      each session has a clipboard of its own, so the player's is not that window's user's
      (`Window::Elsewhere`). The player does not write at all for such a window: `clipboard::copy_for`
      answers `Failed(OtherSession)` without calling the write (a write would replace what the
      player's own session holds, which Remote Desktop carries to the machine at the other end), and
      `finish` hands that to the window like any `Failed`. A write that landed while the window was
      attaching is asked of the window as well, whatever its outcome.
    - A copy is made once or not at all, and what is said of it is true of what was done
      (`clipboard/thread.rs`, behind the `Os` trait so tests run it on a fake thread). Each hand-off
      between the worker and the clipboard thread goes through a `Claim` (waiting, started by the
      thread, or cancelled by the worker, once): the thread makes a copy only if it began its claim,
      and the worker gives up on a copy only if it cancelled the claim. A copy whose wait ran out
      before the thread began it is cancelled and is `Failed(NoAnswer)`, which the window is asked
      for, and the thread leaves it. One the thread had begun is waited for `Waits::grace` more, and
      is its own outcome when it answers, or `Unverified(NoAnswer)` when it does not, which the
      window is never asked for. A thread that stopped (it cannot be sent to or woken, or ended with
      the copy unread) is started again once. The thread's start is claimed the same way: a worker
      that gives up on a slow start cancels it, and the late thread finds the claim cancelled (or its
      starter gone), destroys the window it made and ends, so none is left behind. A thread nothing
      can send to (every end of its copy queue is gone: `serve` says `Queue::Disconnected`) looks at
      its queue as it starts and at each wake-up, destroys its window and ends, so a thread left over
      from a start the worker gave up on does not go on pumping. The log line says
      "owner window not known" when the thread did not answer, not "no owner window".
    - Every outcome but `Copied` is one line to `headless.log`, worded by outcome: the Win32 error and
      the program that had the clipboard open, the window station, the player's session, the attached
      window's session, whether the owner window was made, and whether the job forbids clipboard
      writes. Never the text, and nothing in `Debug` shows the text either. There is no `clip.exe`: it
      gave no reason for a failure, decoded piped text by the console code page and kept a byte order
      mark as a stray character.
    - Apple Music's queue is kept between runs (`queue_file.rs`, `queue_keep.rs`, and the loop's
      `Keeper` in `player.rs`). The file is `%LOCALAPPDATA%\prestissimo\queue.json` (version 1: the
      songs in play order with their unshuffled places, the Autoplay songs, the current song, shuffle,
      repeat, the algorithmic station and the live stations among the songs; never the place in the
      song, never a plugin's place). `Queue::rev` counts every change, and `App::queue_stamp` (the
      revision and a number for the station) is what the loop compares each pass: no timer runs while
      it stays. A second after the last change (`SAVE_DELAY`, every change pushes it back) the loop
      takes `App::take_queue_snapshot` (the queue's entries are an `Arc<Vec<Entry>>` shared with the
      snapshot, copied by a change only while a writer still holds them, so a 50,000-song queue costs
      a pointer) and hands it to `queue_file::Writer`, a thread of its own started with the first
      snapshot that coalesces to the newest and writes a temporary file, syncs it and renames it; as
      the loop ends it hands over the last state once more, a player that handed over too (the pass
      that answers the hand-over ends its loop, and the write runs while its plugins quit), and waits
      for the write after the engine and plugins have shut down. The player that took over starts
      only once that process has exited, so the file holds the last state, whole, by then.
      - Restoring. `main.rs` starts `restore_in_background` (a thread that reads and checks the file,
        and logs one line to `headless.log` for a file it ignores) right after the pipe is served, and
        the result arrives as `Update::QueueRestored`, in the first frame if it is read by then. The
        engine's warm-up never waits for it (it starts at once, with the library's first song, as
        with no queue kept, so a big queue's parse delays nothing). The queue comes back paused at the
        start of its current song with no track in the engine, as a paused song after a take-over
        does, so the held Prefetch (issue #101) goes as the restore arrives, or as the engine's Ready
        does, and Space plays it from 0:00. It is applied only to a player with an empty queue that
        has not played and has no station waiting for its songs, and never in a player that took a
        queue over (`handed`) or in the demo (`queue_file::plan`, one tested decision).
      - A player that took a queue over keeps its own from the first change on. The hand-over's answer
        says whether the player that handed over keeps a queue file (`HandedOver::queue_kept`, false
        from an older answer), and it has then written its last state, whole, before it exits. The
        player that took over leaves that file as it is until its own queue changes (`take_handed_over`
        counts the handed queue as kept only then), because a hand-over carries no station, shuffle
        order, repeat or Autoplay songs and a write a second later would drop them. From a player
        that keeps none (a build from before the queue was kept) the queue handed over is kept as any
        changed queue is, a second later, as there is no file to leave.
      - Until a song of it plays (`queue_idle`), a restored queue asks for no Autoplay songs and no
        more of a station's, and the media overlay leaves it out (`App::overlay_playing`).
      - A song Apple took off the catalogue since is not known when the file is read. The engine
        reports it when it cannot play it, and `App::skip_unplayable_restored` moves the queue on
        for one error only: Apple's answer that the song has no assets
        (`webPlayback HTTP {status}: no assets (failureType ..)`, made in `prestissimo-apple`'s
        `Client::web_playback`; `queue_keep::apple_will_not_serve` reads it, a test holds the words,
        and a 5xx, 408, 429, 401 or 403 is no word on the song). Any other failure (a connection that
        broke, a licence, an output that went) is shown as any playback error is, with the queue
        where it was. The Play the person asked for goes on with the next song at once; one they
        stopped while it loaded (Space again, with the error already on its way) leaves the queue
        paused at the next song's start. A failed build ahead says nothing to the app (the engine
        only logs it), so it never gets here. No error reaches the status line for a song nobody
        chose. It holds only while no song of the queue has played and the person has not changed it
        (the revision it was counted at), and for at most `RESTORED_SKIPS` (3) songs in a row: Apple
        may say the same of every song alike, which must not walk the queue to its end.
      - Budgets the tests hold: the snapshot of a 50,000-song queue within 16 ms (a pointer), the file
        of 50,000 songs read and checked within 500 ms (the hand-over's budget) and handed to the
        writer within 16 ms.
    - `tray.rs` is the icon by the clock. A left click opens a window (`launch::open_window_in_background`,
      as the Start menu entry does: Windows Terminal, or a console of its own). A right click shows
      Open, Play or Pause, Next, Previous and Quit, and the tooltip names what is heard. The mark
      (`assets/icon`, built into the program by `crates/tui/build.rs` and `prestissimo.rc` with
      embed-resource, which uses llvm-rc under `cargo xwin`) follows the taskbar's theme. It lives on
      the one message window thread that also holds the media keys and the overlay
      (`media_keys.rs`); its clicks reach the loop through the inbox (`Update::Tray`, and
      `Update::TrayShown` for whether the icon shows). Its tests go through a stand-in `Shell`. The
      same window is registered for session changes (`WTSRegisterSessionNotification`) and the
      console display's power state, and hears `WM_POWERBROADCAST`; `media_keys::Presence` decides
      which of these say the person is back.
    - A failure nobody may see (the engine failing or not loading, a sign-in Apple refuses or that
      could not open, a plugin that stops) is told by the app (`failures.rs`: `App::set_failure_notice`
      and `tell_failure`). The player's notice (`main.rs`) writes it to `headless.log` and asks the
      icon for a balloon (`Icon::balloon`: `Shell_NotifyIconW` with `NIF_INFO`, through
      `media_keys::Balloons`), once per cause while the player runs and only while no window is
      attached. The same words are on the status line, where a window that attaches later (or a click
      on the balloon opens one) reads them: the engine's fatal error stays as the lasting problem
      (`App::problem`), and any other failure told with no window attached (an engine that stopped
      under a song, a plugin that stopped) is kept as `unseen_failure` and put on the status line of
      the window that attaches next, once. The balloon's words have no key to press (the status
      line's say to press space). A balloon the icon could not show (no icon yet, the shell refused)
      stays queued and is shown as the icon shows; its cause is used up only by a balloon that was shown.
    - The claude.ai relay (`relay.rs`, over `prestissimo_mcp::relay::host::Host`, issue #115). The
      player that serves the pipe keeps the link to the user's own Worker on threads of its own
      while claude.ai is connected (a valid `relay.json` with no `.exposed` note): a thread that
      holds the per-user mutex `Local\prestissimo-relay-<SID>` and drives a tokio runtime with two
      workers (as `prestissimo-relay` did: a current-thread one answered the 1,000-envelope burst
      about half as fast), each tool call on a blocking thread, answered with `dispatch.rs`'
      handler, the one `prestissimo-mcp` serves over stdio (`parity.rs`). It starts after the first
      frame, in `Parts::after_first_pass` after the plugins, and when `prestissimo connect
      claude-web` asks (`ControlRequest::StartRelay`, `App::set_relay_starter`); with claude.ai not
      connected its thread reads relay.json and ends, writing nothing. The tools reach the player
      through its own loop, not the pipe (`LoopPlayer`: `control::ask_loop`, the pipe server's
      `ask`, with its `REPLY_TIMEOUT` and `SHUTTING_DOWN`), so the loop never waits on the relay and
      the relay never starts another player; searches read `library.db` and ask Apple off the loop,
      and a search that needs a sign-in opens the player's own sign-in window (`signin::request`,
      Background). It is told to stop as the loop ends (`Parts::on_loop_end`, before the plugins
      quit, never waited for): the link closes with code 1001 and a player that took over starts its
      own after its first frame. relay.log, the backoff and the refusals (an `.exposed` note, a
      relay.json others can open, one another account encrypted) are the relay's as before. The demo
      runs none (`NO_RELAY`). While linked the relay runtime keeps two timers: the keepalive (a ping
      every 30 s, the wire contract's) and the silence limit (a link that said nothing for 75 s is
      dropped; each frame from the Worker moves it on); the loop never wakes for either. A start
      asked while the relay runs (`connect claude-web` with it linked) makes it go round once more
      as its run ends, only while relay.json is there: after `--remove` it never asks for the mutex
      again, which `--remove`'s wait may hold just then.
    - A player started at sign-in (`--at-sign-in`, from `prestissimo-start`) starts quietly: it
      opens no Apple sign-in window as it starts. It warms the engine after its first pass as any
      player does (with Settings' warm-up on, issue #116), so the first Play after sign-in is warm;
      an engine's refused sign-in then opens no window until something plays or a window shows
      Apple Music's mode (`App::hold_sign_in_window`), and the status line says to play something
      to sign in. Its library syncs at launch when due and by the clock (Settings' Auto sync)
      as any player's does (`settings::launch_sync`): claude.ai's library tools read `library.db`,
      and that player may run for days with no window. It syncs with the saved sign-in only: until a
      window shows Apple Music's mode, a sync whose sign-in Apple refuses fails quietly instead of
      opening the sign-in window (`signin::Hold`), and is asked for again as a window shows that
      mode (`App::on_apple_music_shown`, from `App::window_attached`), when the window may open.
      Only a start in a plugin's mode holds the sync itself back (`App::defer_library_sync`).
  - **Taking over** is only for a player that replaces one of another build. A build is the
    program's version plus its file's size and write time (`build.rs`; `prs.exe` is a hard link, so
    the same build), and `Attach` and `HandOver` carry it: a window and a player pair only when their
    builds are equal, so a window that finds another build's player starts a new one of its own
    build. `control::start_player` (it replaces `take_over`) is how a player starts: it serves the
    pipe, or asks the one that does to hand over. That player (`hand_over.rs`) answers
    `ControlRequest::HandOver` with its queue, place and volume (and the id of the plugin playing, if
    one is, and whether it keeps a queue file, which it writes whole as it goes), goes quiet, lets
    its plugins quit and exits (its window, if one is open, is told `Bye::Replaced` and says so).
    The new player waits for that process to end, asleep on its handle,
    then serves the pipe, loads the plugins and plays on, and the plugin named hears `Event::PlayOn`
    after `Started`. The old player's claude.ai relay stopped as its loop ended, and the new one
    starts its own after its first frame, so claude.ai reconnects within seconds. A new player
    that finds its own build serving the pipe exits at once (`EXIT_SAME_BUILD`; the running player
    answers `SAME_BUILD` and keeps the pipe), and the window attaches to the running player. One
    that finds a window of its own holding the pipe (a release from before the window became a
    view) is refused with `HAS_A_WINDOW` and exits with `EXIT_OLDER_WINDOW`, and the window says
    so. A player too busy to come to the request within the pipe server's 3 s wait drops it
    (`HandOverClaim`) and keeps the pipe. A player on its way out answers at once that it is
    shutting down, and the starter waits for its pipe (`HAND_OVER_WAIT`).
    The new player prepares the song before it asks (`control::start_player_prepared`): it looks at
    what plays and the song after it (`peek`), warms its engine and builds that song at the place it
    plays at (and prepares the next one from its start, without building it, and without `held`:
    the engine builds on the thread that reads the Play, so a second build would hold the switch
    up) while the old player plays on, so the switch is a prepared start. It sends the engine the
    Play as the answer arrives (`HandedOver::started`), not once the old player has exited and this
    one has started: the old engine is muted the moment it answers. The app then takes the song in with no second Play, and what the engine said waits in
    the link until it has (`App::hold_engine_events_for_started_play`). A player that would refuse is never
    prepared for, so a refusal comes as fast as ever. A song built at a place has no audio before
    it, so a seek before that place (Previous seeks to 0:00) prepares the song again at the place
    sought, as a Play there does, and a paused one is built there paused for Resume (`machine.rs`,
    issue #81). A Pause that comes before such a song is built has it built paused too, and the
    link's watchdog gives its build the time a Play's gets. `install.ps1` starts the new player after it
    replaces the programs, but only when a player from the install folder was running and the
    installer is not elevated. Otherwise the old player runs on beside the new programs until
    Prestissimo is opened (the window's player is then of the new build and takes over) or the old
    player is quit.
- **`prestissimo-engine`** (`crates/engine`): the playback process. The TUI drives
  `prestissimo-engine serve` over stdin/stdout, one JSON object per line (`prestissimo_protocol::Command`
  in, `Event` out, stderr is free-form logging). It is a separate process because Windows' PlayReady
  stack starts a display-polling watchdog thread that lives until its process exits. It exits after
  `PRESTISSIMO_ENGINE_IDLE_SECS` with nothing playing (600 s when unset), never on idle when that is
  0, and after a fatal error (sign-in refused or missing, PlayReady unavailable). The player's engine
  stays warm (issue #116): with Settings' warm-up on, the default, `ProcessEngine::staying_warm`
  starts every engine with the limit 0 (unless the player's own environment sets one, as the
  tests that time an idle exit do), so a song paused for any length of time stays built at its
  place and resumes at once. The setting changed while the player runs reaches the engine running
  (`EngineLink::stay_warm`, `Command::StayWarm`): off, it exits after 600 s with nothing playing,
  counted from then; on, it stays. An engine that crashed or was killed as hung is warmed again at
  once (`App::maybe_warm`), three times in a row at most with no Play or window in between
  (`CRASH_WARMS`), then on the next key. What staying up costs depends on the PC, measured with a
  song paused (`docs/speed.md`, "What the warm engine costs"): in a Windows 11 virtual machine with
  no graphics card of its own, the engine costs 0.04% of one core and 68 MB (0.000% and 14 MB with
  nothing held); on a desktop with a dedicated graphics card, the engine and Windows' protected
  media process together cost about half of one core (Windows' display-protection watchdog). A
  laptop with integrated graphics is not measured yet. Warm-up off trades that for a cold start
  after 10 idle minutes.
  - An engine that lives for days meets what a short-lived one never did. The PC sleeps, and the
    loop's timers do not count it: the player tells the engine as the person comes back
    (`App::person_back`: a wake, an unlock, the display on, the window's focus;
    `EngineLink::person_back`, `Command::PersonBack`), which renews at once what ran out or came
    due and tries a failed renewal again. A Resume (or the Play that starts a song built for it)
    never starts a pipeline whose licence ran out: it waits for the renewal, up to 10 s
    (`machine::Awaiting`, `LAPSED_WAIT`), then prepares the song again at its place. A song that
    fails with `0x8004C009` as it plays on is joined again at its place, once per ask of the app's
    (a Play, a Resume, the person coming back), with no error. A pipeline the engine held at the
    person's last return (paused, built ahead, held or playing) that later fails in any other way
    is joined again at its place (a song built ahead is built again there) once, with no error
    (`back` in `machine::run`): sleep or hibernation may take the protected media path it was built
    on. The window gaining focus counts as a return, so this covers any such pipeline's first
    failure after the window was last focused, not only one after a sleep. A failure that reaches
    the engine before the player has told it of the return (the wake is seen by the player's
    message window first) is told as any playback error is. While nothing plays or waits, a
    wanted song that is only prepared (the queue's second next song, the song under the cursor) is
    not prepared again as it goes stale until the next Prefetch, Play or Resume (`went_stale` in
    `machine::run`). Apple's developer token, taken once as the engine starts, expires in time: a
    401 from webPlayback or the license server, or from a radio station's or episode's stream
    lookup or key server (`radio::look_up`, `radio::license_key`, for an episode's renewals and a
    live station's keys too), loads a fresh one into every clone of the client
    (`Client::refresh_dev_token`) and the call is made once more before it counts as a refused
    sign-in (`fatal::with_fresh_dev_token`).
  Speed comes from `Prefetch` and `Warm` commands and from building the next track paused so the
  handover at a track's end is near gapless.
  Its control loop is `machine.rs` (`run`): everything it does to Windows and Apple goes through a
  `Media` (the real one in `serve.rs`), so its tests drive the very loop with a stand-in output,
  pipelines and Apple and count preparations. With no audio output (issue #102) it prepares, builds
  and warms nothing ahead (looked for before the seed, a warm-up and each build ahead, as for a
  Play, and taken from Windows' word that the default output went), says `NoOutputDevice` only to a
  Play that waits for one (once per Play: the app shows the wait until that Play plays, fails or is
  stopped, or the engine exits, so nothing else may set it), and builds again when Windows says an
  output arrived or another became the default (`prestissimo_bookplayer::watch_devices`, the one
  `IMMNotificationClient` the engine and the player share; no timer). That word covers every
  endpoint, microphones too, so the loop looks at the default output (`meter::default_output`) and
  acts only when it changed (`Outputs::changed`). A build ahead that fails any way is not prepared
  again until then, or for 10 minutes (`UNBUILDABLE_FOR`, `Outputs::forget_failures`), so no failure
  loops licence requests; only one that lost its output while another is there is built again on
  that one, once (`Outputs::build_failed`).
  The output chosen in Settings (`Command::SetOutput`, issue #6) is given to the media engine
  (`IMFMediaEngineAudioEndpointId`, in `protected_engine`) only while Windows has it active
  (`meter::output_active`: `GetDevice` and `GetState`, checked against Windows by a test that runs
  with the normal suite and looks at nothing on a PC with no output). The media engine takes an id
  that is not (unplugged, a headset asleep, turned off) and fails later, as it makes its audio sink,
  so the loop builds on the default output instead, and logs it (`Outputs::choose`,
  `Outputs::songs`). It looks as SetOutput names the output and again on Windows' word
  (`Outputs::look_at_chosen`), never on a Play, and with no output chosen there is none to look at;
  without Windows' word it looks before each build. On each of Windows' words the output the song
  that plays is on is looked at once too (`GetState`, in `follow_output`), chosen or not, and never
  on a Play. With no output chosen (or the chosen one away), a song
  is built on the default output named by its id (`Outputs::songs`: the id the loop keeps from
  Windows' word, so a Play makes no extra Windows call), never on Windows' own default stream:
  Windows moves a song on that stream by itself as the default changes, and the media engine then
  held its clock and jumped ahead, so about 2 s of the song went unheard at each change (measured
  on v0.3.5). Without Windows' word the default stream is kept (the loop cannot know where the
  default is). A live station goes on the default stream all the same (`Outputs::stations`,
  `Media::set_output` names both): it cannot be built again from what it holds, and Windows' move
  costs it less than joining it again. What the engine holds follows the output songs are built on
  whenever that changes (the player names another, Windows says the chosen one went or came back,
  or Windows names another default, only when it really changed: `Outputs::changed`;
  `follow_output`). Each pipeline is built again there from what it holds (`Media::rebuild`,
  `player::Track::rebuild`): its stream, the bytes it downloaded (fed from the segment of the place,
  the rest fetched from where its download got to), its licences, renewer and serial. A key is the
  module's, not one pipeline's, so the licences serve the new pipeline (checked against PlayReady by
  the case run by hand above); no stream lookup, licence request or first bytes (`move_song`):
  - The song that plays, while the output it plays on is still there (another output chosen, the
    chosen one back, another default with the old one plugged in), is handed over
    (`machine::Handoff`): built there paused `HANDOFF_LEAD` (1 s) ahead of its place while it plays
    on, started as the old pipeline reaches that place (a one-shot timer, `Handoff::due`), and the
    old one let go at once. The silence is the start of a pipeline built paused, as Next's, with
    nothing skipped or heard twice (measured in a Windows 11 VM: built ahead in 104 ms, playing
    27 ms after its start, from 15.70 s with the old pipeline at 15.69 s); building it again at its
    place instead cost about 0.4 s of silence and 0.1 s heard twice (a build of 112 ms, playing
    548 ms after the call). The old one keeps the licences until the hand-off
    (`Pipeline::take_licences_from`), and both share the serial, so renewals go on by the one rule.
    A hand-off is let go when its song no longer plays there (Pause, Stop, another song, its end),
    on a seek, when the song moves elsewhere or its old output goes, when the old one has not
    reached its place `HANDOFF_GRACE` (1 s) late (it stalled), and when its own pipeline fails as
    it preloads (the loop reads it on each pass until it starts) or will not start; the song is
    then built again at its place while the old one plays. One whose old pipeline says it waits for
    data short of the place (`TrackEvent::Waiting`), and has not said it plays again by the next
    pass (`Handoff::stalled`), is given up then: the old one is silenced and paused, and the song
    built again at the place it reached, so nothing is heard twice. Near its end (`HANDOFF_TAIL`)
    it is built again at its place.
  - The song that plays when the output it played on went (the chosen one pulled out, or the
    default, as Windows names another): at Windows' word the loop reads the place its pipeline
    holds (the media engine holds its clock while the device is gone), silences and pauses that
    pipeline, so Windows' late move of it can neither be heard nor move it on, builds the song again
    there at once and lets the old one go, so nothing is skipped (measured: builds of 89 to
    233 ms); before, the loop left it to Windows' move, which skipped 1.8 to 10 s of it in the VM
    runs. Should Windows' first word still name the output that went the default, the song is
    silenced and paused there (`holding`), with nothing said to the app, and built again playing
    as Windows names another; back first, it plays on.
    While held it counts as playing (no idle exit under it, a Resume leaves it held, a seek that
    prepares it again has it play). A Pause ends the hold and gives it its volume back; Windows
    naming no output at all ends it too: the song stays paused at its place, the app hears it paused
    (`Event::Paused`), and the output that arrives has it built again there paused, for Space. A
    song that plays when Windows' first word names no output at all ends the same way, whichever
    order Windows speaks in. A song paused on an output that went, before Windows names another
    (`stranded`), is never started there: a Resume (or the player's late Play) puts it back in the
    hold, and the app hears it load, and that it waits for an output when there is none
    (`machine::hold_again`). Next from such a song (or a held one) puts the song built ahead on
    that output in the hold the same way, never starts it there.
  - A paused one is built again paused at its place, so Space is still a warm resume; the next song
    and the second song of a held set paused where their audio begins.
  Should a song's pipeline fail for want of its output before Windows says so (`is_no_output`), the
  loop asks Windows where the default is now and moves it there before the app hears of a failure
  (`machine::Rescue`): built again from what it holds at its place, once until it plays again. A
  pipeline built again for a move that fails in any way before it plays is joined again (no error
  to the app), so an unchecked case costs one preparation. A licensed warm-up on the old output is
  let go, so a Play cannot adopt it there (that Play builds the song on the new output); the seed's
  warms on. A live station whose output went with nothing to go to but the default stream is left
  to Windows' move (`Pipeline::output_went`), and any other move of one joins it again, as a Play of
  it does (`machine::join_again`: prepared afresh at the place, paused for Resume when it was
  paused, and Loading only for one that played). So is a song whose new pipeline cannot be built,
  whether for a move or after its output went, and one that failed again before it played: one
  preparation, as every move cost before, and a song never stays on the output it left nor waits on
  the app. Only a failure of a song joined again goes to the app, so nothing loops. What is on that
  output already stays, so a burst of Windows' words, or a SetOutput naming where the engine builds
  already, builds nothing. A moved pipeline keeps the serial, so a renewal under way for the old one
  serves the new, and its licences are renewed by the one rule below.
  Licences (issue #106): Apple's licences run out 15 minutes after they are taken, and Windows says
  nothing as one does (no renewal message; the key reads "usable" past its end, and the pipeline
  fails with `0x8004C009` as it decrypts on). A fresh licence for the same key, taken in a new
  session of the same module after the pipeline was built, serves that pipeline, playing or built
  paused and played later (measured). So there is one rule: every licence the engine holds is
  renewed in place 90 s before it runs out (`RENEW_MARGIN`), whatever happens: the song playing, the
  song built ahead, the second song of a held set, paused or not, again for each new licence.
  Nothing is built again and a Play never looks at the licence left.
  - Each `drm::License` knows when it runs out (the session's `GetExpiration`, else 15 minutes from
    when it was asked for, `machine::licence_runs_out`, capped at a day). The loop asks the `Media`
    to take a fresh licence for the same key in a new session of the same module, on a worker
    (`Media::renew`, through the track's `drm::Renew`), and the track keeps it while it lives
    (`Msg::Renewed`, `Pipeline::keep_licence`; those that ran out are closed off the loop's thread,
    `machine::keep_fresh`). A renewal whose track went is closed off the loop's thread too
    (`Media::let_go`).
  - A renewal that fails is tried again after 0.5, 1 and 2 s, then doubling to 30 s (`renew_due`),
    and never stops playback; a sign-in Apple refuses ends the engine with that cause, as from a
    preparation. For a pipeline that plays the tries stop as the licence runs out (it then fails as
    it decrypts on). One that does not play (built ahead, the second song of a held set, a paused
    song) decrypts nothing until it starts, so its tries go on past the end, 30 s apart at most,
    for 5 minutes (`RENEW_PAST_END`, `Renewals::due`), and its Play starts it with the licence one
    brought. Then they stop, with no timer for them, until the person comes back or a Resume or
    Play asks for that song (`Renewals::hurry`), which tries at once and for 5 minutes more: an
    engine that stays warm under a song paused on a PC that went offline, or a song Apple no longer
    serves, asks Apple nothing meanwhile. Such a Resume waits for the renewal (`Awaiting`) and
    prepares the song again at its place when none comes.
  - `prestissimo-engine play` renews its track's licence by the same rule (`player::play_once`: on
    a thread, one renewal at a time), so a song or an episode longer than a licence plays through.
  - The renewal's time is one of the loop's timers only while a pipeline holds a licence, and none
    is taken for after the engine's idle exit; the loop itself only keeps the books. A preparation
    that is not built holds a licence nobody renews: it is dropped after 10 minutes (`PREPARED_TTL`).
  - A live station's streamer renews the licence of every key its stream's playlist names, 90 s
    before it runs out, as it reads the playlist again each target duration (`radio::renew_keys`; a
    failure is tried again at a later reading), drops the licences of its keys that ran out, and
    licenses afresh a key the stream comes back to after its licence ran out
    (`radio::needs_licence`). A key no longer named is left to run out. A sign-in Apple refuses there
    ends the engine too (`Pipeline::fatal`). A radio episode has its one key renewed by the loop, as
    a song.
- **`prestissimo-mcp`** (`crates/mcp`): the stdio MCP server for local AI clients. Player and queue
  operations go to the running player over the named pipe `\\.\pipe\prestissimo-control-<user>`
  (`prestissimo_protocol::control`). Searches never go through the player: it opens `library.db`
  read-only per call and asks Apple directly. It starts `prestissimo --headless` when needed,
  the same player a window shows (`PRESTISSIMO_PLAYER` overrides where it looks), and holds the
  process it started, so that a player that ends before it serves the pipe (a DLL missing, say)
  gives the AI client the plain reason from its exit code, not a timeout, and a player Windows would
  not create gives it by the error (`failure::spawn_error_sentence`); a player that runs but never
  serves says the window's own `failure::DID_NOT_START`. There is no lyrics tool,
  on purpose.
- **`prestissimo-start`** (`crates/tui/src/bin/prestissimo-start.rs`, GUI subsystem): what the Run
  value `prestissimo` runs at sign-in while claude.ai is connected (`prestissimo connect claude-web`
  sets it to `"<install folder>\prestissimo-start.exe"`, `--remove` removes it, and it replaces the
  `prestissimo-relay` value an older release left). It starts `prestissimo --headless --at-sign-in`
  detached (`launch::start_player_at_sign_in`, `PRESTISSIMO_PLAYER` overrides the player), watches
  it for `SIGN_IN_WATCH` (5 s) and writes an exit code that says it could not load to
  `headless.log`, then exits. It exists because `prestissimo.exe` is a console program, and one
  started from the Run key gets a console window (or a Windows Terminal window) of its own; it
  never runs at rest. `--check` starts nothing (the installer's check).

The claude.ai relay (`crates/mcp/src/relay`, run by the player, see above) is the PC end of
claude.ai access: it holds an outbound WebSocket to the user's own Worker (`relay/`) and answers
each message with the same handler the stdio server uses (`crates/mcp/src/dispatch.rs`).
`tests/parity.rs` requires stdio and relay answers to be identical, and `tests/relay_link.rs`
drives the link and `relay::host::Host` against a fake Worker. There is no `prestissimo-relay`
program any more. The wire contract in `docs/remote-mcp.md` is fixed; the Worker and the PC side
change together. `prestissimo connect claude-web` makes the Worker's admin calls (status,
revoke-all) in its own process with the relay's client (`link::admin`), starts the relay in the
player that runs (or starts a player), and `prestissimo connect --list` and `setup --check` say
that the relay runs inside Prestissimo.

Library crates:

- `prestissimo-protocol`: the engine protocol (`lib.rs`), the control-pipe protocol (`control.rs`),
  what an attached window and the player say to each other (`window.rs`), starting a program
  detached and reading how it ended (`spawn.rs`) and the words for why Prestissimo could not start or
  stopped (`failure.rs`). This is the contract between tui, engine and mcp; change both ends in the
  same commit. `failure.rs` is the one place those words are written: an exit code such as
  `0xC0000135` (a DLL it needs is missing), `0xC0000139`, `0xC000007B`, `0xC0000005` or
  `0xC0000142` is turned into a sentence that says what went wrong and what to do, and the window,
  `prestissimo-mcp`, the engine link, the sign-in, the icon's balloon and the status line all read
  it. `install.ps1` is PowerShell and keeps a copy of the sentences: a test in `failure.rs` reads
  `install.ps1`, and `tests/install.tests.ps1` reads `failure.rs`, so either fails if they differ.
  An error from the call that starts a program (rather than an exit code) is `spawn_sentence`, from
  its Win32 error number, with its own table the installer copies too (`NAMED_SPAWN_ERRORS`). Two
  sentences say "Windows did not let Prestissimo run", each for what is true of its cause:
  `ACCESS_DENIED` for a security program (5, 225, 226, and the exit code `0xC0000022`; it says
  "likely", as a file's access rights give 5 and `0xC0000022` too) says to allow Prestissimo in
  Windows Security (Protection history) or the program, and to reinstall it if it was removed;
  `POLICY_BLOCKED` for Smart App Control or a policy (577, 1260 for group policy or AppLocker, and
  4551, 4556 to 4559 and 4580 to 4582 for Smart App Control and App Control) says that Smart App
  Control cannot allow one app (Microsoft's FAQ, https://support.microsoft.com/kb/5008908), so it
  is turned off in Windows Security or the PC's administrator is asked. That sentence never
  tells a person to allow Prestissimo, which would do nothing; signing the releases is the real fix,
  tracked in issue #90. The missing-DLL sentence names no Visual C++ Redistributable: the programs
  import no C runtime DLL (`llvm-readobj --coff-imports`), `prestissimo` imports `mfplat.dll` and
  `mfreadwrite.dll`, and `prestissimo-engine` imports `mfplat.dll` only, which a Windows N edition
  lacks without Microsoft's Media Feature Pack.
- `prestissimo-apple`: Apple Music over HTTP (music.apple.com's web endpoints and the web player's
  public developer token): catalogue, library, pages and shelves, radio, lyrics (TTML), the stream
  source and the license endpoint.
- `prestissimo-library`: the local SQLite mirror of the user's library (bundled rusqlite, FTS5 over
  folded text, WAL so the UI reads while a background sync writes). Browse and search never wait
  on the network.
- `prestissimo-secrets` (`crates/secrets`): every secret at rest, and the one place that reads or
  writes one: the Apple user token (`user-token.txt`), `relay.json` (and `relay-setup.json`) and
  each plugin's `secrets.json`. A secret file is DPAPI's blob (`CryptProtectData` with the current
  user's key, no prompt, the entropy `ENTROPY`), so a copy is of no use to another account or on
  another PC, written through a new owner-only file renamed over the old one (`owner_only.rs`,
  the one owner-only rule and its Win32 calls, which `setup.rs`, the relay's `sys.rs` and the
  plugin host's `private_file.rs` re-export). `read` decrypts; a plain file from an earlier
  release is read as it is and rewritten encrypted, whoever could open it. When others could, a
  note beside it (`<name>.exposed`, `may_have_been_seen`) is written first, since its secret may
  have been seen: the relay in the player refuses such a relay.json until `prestissimo connect
  claude-web` saves new secrets, and `prestissimo setup --check` says the token may have been seen. `write`
  removes the note just before its rename, and puts it back should the rename fail, so its Err
  always means nothing was saved and a secret it saved never has a note beside it; `remove`
  deletes the file, then the note if it can (beside no file a note says nothing). The plain file
  is replaced only while it still holds what was read, checked just before the rename; one
  program's changes take turns (a lock), so a secret saved meanwhile in the same program is never
  replaced. `encrypt_if_plain` encrypts without decrypting anything: the player that runs plugins
  has a worker pass every plugin's `secrets.json` through it as it starts
  (`encrypt_plain_secrets`), those of plugins turned off or removed included. A file this account
  cannot decrypt (DPAPI's NTE_BAD_KEY_STATE, ERROR_INVALID_DATA or NTE_BAD_DATA) is
  `Error::NotThisAccount`, told in a plain sentence: the token's readers then count no token (the
  app opens the sign-in), the relay stops (the player plays on), and the plugin host moves `secrets.json` aside
  to `.bad`. A file this account cannot read for good (access denied, as for a profile moved with
  another account's access lists, or a folder in its place) is `Error::Unreadable`: the token's
  readers count no token either, and say to sign in again (the sign-in's save goes over it);
  the relay tries again on its backoff, and the plugin host keeps the file, never moving
  it aside unasked. Only a failure that may pass is `Error::Io` (`Error::may_pass`): a failure to
  decrypt other than those three, or to read that Windows may allow in a moment (`READ_MAY_PASS`:
  another program holding the file unshared or locked, the disk not ready, a redirected AppData's
  network, no memory or resources). The token still counts then, the relay tries again on
  its backoff, and the plugin host keeps the file. Off Windows nothing is encrypted (its own tests
  use a stand-in cipher).
- `prestissimo-media`: fMP4 and CENC parsing plus Windows PlayReady and a protected Media Foundation
  source. Vendored from snowlark under MPL-2.0; the four files listed in `crates/media/NOTICE.md`
  stay as vendored, bar the changes that file lists. The rest of the repo is AGPL-3.0-only with the plugin exception
  (`PLUGIN-EXCEPTION.md`), except the MIT crates, each with its own `LICENSE`: the SDK
  (`crates/plugin`), the stand-in plugin (`crates/plugin-fixture`) and the Audiobooks plugin
  (`plugins/audiobooks`), which depends on nothing AGPL, dev-dependencies included, and except the
  Prestissimo mark in `assets/icon`, which is Lattice Labs' and all rights reserved, not under the
  AGPL (`assets/icon/NOTICE.md`; it is built into `prestissimo.exe`, and a fork replaces it).

Plugins (the player is a harness; Apple Music is its built-in source). Every plugin is a DLL
plugin, found in `%LOCALAPPDATA%\prestissimo\plugins\<id>\` (a `manifest.toml` and the DLL) and
loaded as the player starts; the player has none compiled in. `docs/plugins.md` is the authoring
guide and must describe the API as built; `PLUGIN-EXCEPTION.md` (AGPL section 7) lets a plugin use
any licence. The spec is `docs/superpowers/specs/2026-12-15-plugin-system-design.md`; the plans
are `docs/superpowers/plans/2026-12-15-plugin-host.md` (the host and SDK),
`2026-12-16-audiobooks-plugin.md` (Audiobooks as a DLL plugin) and
`2026-12-16-plugin-marketplace.md`.

- `prestissimo-plugin` (`crates/plugin`, MIT, its own `LICENSE`): the SDK. The `Plugin` trait,
  `Host` (one method per host call), every type that crosses (`Event`, `Screen` and its blocks,
  `PlayRequest`, `DownloadJob`, `Playing`, `ControlOp`, `HostCall` and `HostAnswer`), `export!`,
  and the C boundary (`abi.rs`: two C tables, JSON both ways, panics caught at every entry, at
  most 16 MiB a message). Feature `testkit` is a stand-in host for a plugin's own tests
  (`TestHost`, `drive`, and `check_rules`, the conformance check: events within 50 ms, a screen
  within 1 s of the mode opening, a Pause reflected at once, Quit within 2 s); feature
  `host` is the host's side (`LoadedPlugin`). `tests/guide.rs` holds
  `templates/prestissimo-plugin/GUIDE.md` byte for byte equal to `docs/plugins.md`: copy one
  over the other when the guide changes. `API_VERSION = 1`: within a version, fields may only
  be added (optional, `#[serde(default)]`); enums are `{"kind": ..., "value": ...}`.
- `prestissimo-pluginhost` (`crates/pluginhost`): finds plugins (`discover`, `manifest.rs`), loads
  their DLLs (`load`, which asks the DLL's API version before resolving its start), runs each on a
  thread of its own (`Runner`: panics stop one plugin; quitting gives every plugin Quit at once and
  2 s in all) and answers their calls (`Services`, `calls.rs`). The services: the player service
  (`player.rs`, over `prestissimo-bookplayer`, one plugin holding it at a time), downloads
  (`downloads/`: resume, `job.json` written last, a stopped job never writes again), watching
  (`watch.rs`, one rule for what is news), storage (`storage.rs`, secrets encrypted and owner-only
  through prestissimo-secrets) and acting (searches and playlists on the plugin's own thread through
  `prestissimo-sources`, the rest to the UI). The UI's side is the `Bridge` trait: the host never
  calls into the UI thread or waits on it.
- The marketplace's side of the host, `crates/pluginhost/src/market/`: the plugin list
  (`mod.rs`: `index.json` from the index repo, fetched only when asked, kept a day in
  `plugin-index.json`, every entry checked as it is read and an unsound one dropped) and
  `install.rs` (install from the list, with the manifest, API and SHA-256 checked, or by
  `owner/repo`; update; remove). A download goes to `plugins\.incoming` and is placed so a
  running Prestissimo's loaded DLL is never overwritten: the old DLL is renamed `.old`, and
  `manifest.toml.new` is renamed over the manifest. `source.rs`: where each plugin came from
  (`source.toml` in its folder, with GitHub's number for the repository, `repo_id`, when the
  list gave one); an update comes only from there, and another repository's plugin with the
  same id is never an update, and replaces an installed one only through `Market::replace` (the
  marketplace's `i`, asked first, then one step under `plugins\.lock`). `Home` decides "the same repository": by
  `repo_id` when both sides have one (so a renamed repository's plugin still updates), by
  address otherwise. `plugins\.lock` keeps two
  Prestissimos from changing the folder at once, and a plugin folder that is a link is never
  written to. `tidy` finishes what was left, as the player that runs plugins starts, before any
  loads. Everything there blocks: workers only. Prestissimo
  never calls GitHub's API, only the list and the releases' files, all `https`.
- `prestissimo-plugin-fixture` (`crates/plugin-fixture`, MIT): the stand-in plugin, built as a DLL
  beside the test programs, which load it like any plugin; its crate docs list what each action
  and setting does. `prestissimo-plugin-fixture-api2`: a DLL that reports API version 2, for the
  loader's own check.
- `prestissimo-sources` (`crates/sources`): the library (`library.db` read only, a connection per
  call) and the Apple Music catalogue as remote control and plugins search them, and
  `pick_playlist`. Shared by `prestissimo-mcp` and the plugin host, so a query means the same to
  both.
- The in-process mode interface, `crates/tui/src/inproc.rs` (`crate::inproc`, a crate of its own
  until plan 2): DLL plugins are adapted onto it, and the TUI's tests implement it for stand-ins
  (`Plugin` trait, `Mailbox` from a plugin's threads, transport `Command`s). The player's look
  (colours and drawing helpers) is `crates/tui/src/look.rs`. What every mode shares is the
  harness's, built once and showing what is heard (the plugin that last started playing, else Apple
  Music's song, else the mode's own source): `source.rs` (`Source`: Apple Music
  over the app's state, every plugin through the one `PluginSource` adapter; the one transport key
  map), `playbar.rs` (the one play bar, drawn by `ui.rs`' footer with the status line),
  `question.rs` (the one yes or no question, a box drawn through `look::panel`, the one panel every
  overlay uses), `volume.rs` (the one volume and mute, applied to the engine and the player service) and
  `output.rs` (the audio output, chosen in Settings and applied to the engine and the player
  service; `Command::SetOutput` in the engine protocol. The saved choice is read as the player
  starts (`main.rs`), before anything can start an engine: the link tells it to every engine it
  starts before any other command (`ProcessEngine::with_saved_output`), and the player service gets
  it as it is made. The outputs are listed on a thread of their own (`output::Watch`, which the
  settings worker hands `Request::Outputs` to, `settings::Worker`), never behind Settings' slow
  jobs. It registers for Windows' word as the player starts (`prestissimo_bookplayer::watch_devices`)
  and lists the outputs at once on each burst of it, with a window attached or not, and the list
  reaches the app as `Outcome::Outputs`. So a chosen output that is unplugged mid-song is said and
  the default plays, and one plugged back in takes the song and the book playing back then; no
  timer. For Apple Music the app sends the engine SetOutput and nothing more (`App::apply_output`):
  the engine moves what it holds itself, a paused song included (it stays `Hold::Held`, so Space is a
  Resume), and never a Play that would prepare the song again. With no output chosen the app sends
  nothing as Windows names another default: the engine hears Windows itself and moves the song to
  the new default (handed over while the old one is still there, built again at its held place when
  it went; see the engine above). The engine moves a song whose
  pipeline failed as its output went by itself, joining it again when it cannot build it from what
  it held, and the app only hears it load and play. A song whose failure still reaches the app (no
  output at all as it failed, or one the engine gave up on) plays again from its place when the
  list says the output went or came back (`recover_failed_song`). Each list
  Windows' word brings is a line in `headless.log`, by the output's name, when it differs from the
  line logged before (`output::ListingLog`: Windows says one change three or four times over), and
  so is each move of what plays to another output. The app drops the watch as it goes, which lets
  go of Windows' word on its thread). The interface's module docs state the
  rules: the player has modes (Apple Music's, then one per plugin, `0` to the next), each its own
  content area between the player's top row and its play bar (Settings and the keys list open over
  it from every mode, and Ctrl+C asks first in every mode); switching modes never changes what is
  heard; one source plays at a time (a plugin that starts playing pauses Apple Music and every
  other plugin playing, and any Apple Music Play or Resume sent to the engine first pauses every
  plugin playing, in `App::send`); media keys, the media overlay and AI transport reach the source
  that last started playing.
- The player's side, in `crates/tui/src`: `plugins.rs` (modes, the speakers, acting on the player,
  telling watchers what Apple Music and in-process plugins play; tests in `plugins_tests.rs`),
  `plugins_dll.rs` (`DllPlugin`, a `Runner` and a `BlockView` as an in-process plugin; loading;
  the plugins log), `plugin_bridge.rs` (`TuiBridge`: what plugins send arrives through the inbox,
  one screen, notice, question, audio change and settings page waiting per plugin), `blocks.rs` and
  `blocks_ui.rs` (building blocks: lists, pages, forms and text, drawn in the player's look),
  `settings_plugins.rs` (Settings › Plugins and each plugin's page), `settings_market.rs`
  (Settings › Plugins › Marketplace, `crate::app::settings::market`: the list asked for only by
  Browse plugins, and the kept one once for the update marks; installs, updates and removals on
  the settings worker), `plugin_cli.rs` (`prestissimo plugin list | install | update |
  remove`, branched off in `main.rs`; Settings says the same sentences) and `hand_over.rs` (both
  sides of a take-over by another build: the older player's answer and the new player's start).
  `crates/tui/tests/dll_plugins.rs` and `hand_over.rs` load the stand-in's DLL.
- How plugins load: only the player that serves the control pipe runs DLL plugins, so none runs
  twice, and it runs them with a window attached or not. They load right after the player's first
  frame (`Parts::after_first_pass`, `plugins_dll::start_window_plugins`), so none holds up the first
  draw; a plugin mode a window names (`prestissimo <id>`, `--open`) opens once its plugin is up. A
  new player takes the pipe from one of another build before it loads any. With no window attached
  no mode is on screen, so a plugin's question is answered no at once. Plugins turned off are kept
  in the state file (`plugins_off`), and a folder plugin with the id of one the player has already
  is skipped. What is turned on or off, installed, updated or removed takes effect once the player
  restarts (quit it with `q` or from its icon, then open it again).
- Budgets the plugin tests hold: start with 20 plugins within 150 ms; a 5,000-row list block
  scrolls and searches within 16 ms per key, frame included; a key in a plugin's mode to its
  redrawn screen within 16 ms; a watch event reaches 20 watchers within 16 ms; a downloaded book
  of 500 files resolves within 50 ms; a search of a 50,000-song library through the host within
  100 ms; a plugin's queue request over a 50,000-song queue within 16 ms; a 50,000-song queue
  handed over within 500 ms; a plugin list of 2,000 plugins read within 50 ms, and searched in the
  marketplace within 16 ms per key, frame included; a 32 MB plugin installed from localhost
  within 2 s; start with 20 plugins, `tidy` included, within 150 ms.
- `prestissimo-audiobooks` (`plugins/audiobooks`, MIT, lib `audiobooks`, built as
  `audiobooks.dll` and an rlib for its tests): the Audiobooks plugin, made as anyone's plugin
  would be, through the SDK alone. It stays a workspace member until it moves to a repo of its
  own. `abs/` is its blocking Audiobookshelf client (sign-in with refresh-token rotation, books,
  places, listening sessions). `Plugin::event` hands each event to its worker thread
  (`worker.rs`) and returns; only Quit waits, at most 1.8 s. Screens are building blocks
  (`screens.rs`), books play through the player service (`playback.rs`) and download through the
  download service (`downloads.rs`), and the sign-in is the host secret `credentials`. The place
  rules (`places.rs`, `Ours`) are what Prologue relies on and must not weaken: a playing session
  always reports; a paused one writes only when the server's place is ours; a newer place set
  elsewhere wins. `carry_over.rs` carries the old compiled-in plugin's sign-in and settings over
  once. Tests use the Audiobookshelf fake (`tests/support`) and the SDK's `TestHost`.
  The local route (`local.rs`): for an https server whose name resolves to public addresses, it
  probes port 443 on the other hosts of this PC's private /24s (150 ms each, 64 at once, 1.5 s in
  all) and takes the first that answers `/ping` with `{"success": true}` over a connection pinned
  to it with TLS checked for the server's own name (`abs/route.rs`, `Pinned`); no token goes
  anywhere before that. Failing that, once the books are read, plain http on port 13378 of the
  same hosts, used only after a book's cover from it equals the public one byte for byte
  (`find_plain`, `Route::use_local_plain`, no token before). It is kept in the setting `local_route` and checked with one `/ping` at
  start. A request over it that fails on the way goes the public way at once (`abs/route.rs`),
  and the plugin looks again after a failure or as its mode opens, at most every 5 minutes, never
  on a timer. The player and download services get URLs on a loopback relay (`abs/relay.rs`,
  `127.0.0.1`, a random 128-bit key in the path) that sends each request on over the route.
  Tests give the plugin a `Network` of their own (`tests/local_route.rs`).
- `prestissimo-bookplayer` (`crates/bookplayer`): Media Foundation decoding, a Sonic port for
  pitch-kept speed, WASAPI output, under the player service; `examples/probe.rs` opens any path or
  URL and times it. An open `WasapiOutput` hears Windows say the outputs changed (the client
  `watch_devices` registers, once from its first open until it closes), which wakes the render
  thread's wait at once: a device that goes, which never signals its stream again, is fallen back
  from then (`AudioOutput::moved`), not when the 2 s wait on the output runs out (`OUTPUT_WAIT`,
  kept as the safety net). What a word about the devices means for the stream that plays is
  `after_device_word`, from what its own client answers and what its endpoint's state reads: it is
  lost only when its client says the device went (`AUDCLNT_E_DEVICE_INVALIDATED`), or fails while
  its endpoint reads as gone. A healthy stream on an active endpoint is never judged lost, nor one
  whose endpoint's state cannot be read, nor one whose failure may pass while its endpoint is
  active: Windows says several words as an endpoint comes up, and a stream judged lost on one of
  them was opened again, which could wait out the whole `OUTPUT_WAIT` for a word that never came
  (about 2 s of a book went unheard after it moved back to its chosen output in the VM). A stream
  whose endpoint reads as gone while it still answers is in doubt: a stream is made where the output
  opens now while it plays on, and takes its place only if it opened elsewhere (a device that went
  is still left at once); the player says so when that takes it off its chosen device or back. An
  open that fails then because no output was found, or the device went or was being reconfigured as
  it was opened (`device_change_may_fix`: also `AUDCLNT_E_ENDPOINT_CREATE_FAILED` and
  `AUDCLNT_E_RESOURCES_INVALIDATED`), is tried again on each word from Windows
  (`AudioOutput::outputs_changed`) and once more as `OUTPUT_WAIT` runs out, and on nothing else: a
  control call wakes that wait and opens nothing. There is no count of tries: neither a word nor a
  control call uses anything up, and the deadline is the only limit on them (`RenderThread::reopen`).
  A success ends the wait, and so do a pause and closing; any other failure (another app holds the
  output alone) stops the book at once. A pause during the wait pauses at once; the
  resume opens the output, and `Event::OutputFellBack` then says where it landed. A book with no
  output chosen follows Windows' default output as it changes, at the same place: the stream on the
  new default is made while the old one plays on, so a default that cannot be opened leaves the book
  playing where it was until Windows next names one. One on a chosen output never moves with the
  default.
- `templates/`: the content of two repos, authored and checked here and published by hand.
  `prestissimo-plugin/` is the template repo (`latticelabs-au/prestissimo-plugin`): README,
  AGENTS.md, GUIDE.md (a copy of `docs/plugins.md`), the example plugin "Recently played" with
  its tests, `manifest.toml`, `install-dev.ps1`, and two workflows (tests; a release on a `v*`
  tag, checked by `.github/scripts/check-release.sh`, built on GitHub's Windows runner and
  attested). Its SDK dependency is the `plugin-api-v1` tag of this repo. `prestissimo-plugins/`
  is the plugin list repo (`latticelabs-au/prestissimo-plugins`): `index.json`, `held-ids.json`,
  and an hourly workflow running `scripts/build-index.sh` (bash, `gh`, `jq`), which lists a
  plugin only when its repo was made from the template, has the topic `prestissimo-plugin`, its
  manifest keeps none of the template's placeholders, and its release's DLL is attested. A repo
  holds an id once a release of it is listed, and keeps it for good (`held-ids.json`, by GitHub's
  number for the repo), so another repo with that id is left out and a release never listed
  holds nothing; of two repos that pass every check in one run, the one made earlier is listed.
  Each entry carries the repo's `repo_id`. No JavaScript is written anywhere: the workflows
  clone with `git`, and the one action used is GitHub's attest-build-provenance.

Inside the TUI:

- `App<C: Catalog, E: EngineLink>` is generic so tests run it with `FakeCatalog` and `RecordingEngine`
  on ratatui's `TestBackend` (`crates/tui/tests/ui.rs`, 50,000 songs, wall-clock budgets). Production
  uses the real catalogue and `ProcessEngine`.
- `app.rs` pulls in `actions`, `pages`, `search`, `settings`, `plugins`, `blocks`, `blocks_ui` and
  `hand_over` as child modules via `#[path]`; most have a `*_ui.rs` file for their drawing.
- The player's loop (`player.rs`) sleeps until an engine event or an inbox update: the window's keys
  and size arrive through the inbox, as do remote control, the icon's clicks and what background
  threads such as `browse_worker` and `online` post via a `Notifier`. It ticks at 4 Hz only while a
  song plays, redraws only on change and only while a window is attached, and draws only visible
  rows. The UI thread never waits on the network or on a window, and idle CPU is 0%: do not add
  polling timers.

User data: `%APPDATA%\prestissimo\` holds `user-token.txt` (encrypted to the user's Windows account
and openable only by it; `PRESTISSIMO_USER_TOKEN` overrides it), `relay.json` (encrypted the same
way), and `plugin-data\<id>\` for each plugin (`settings.json`, the encrypted, owner-only
`secrets.json`, and `downloads\`: Audiobooks' downloaded books, one folder per book). Plain secret
files from earlier releases are encrypted as they are first read, whoever could open them, and
plugins' as the player starts; one other accounts could open gets a `<name>.exposed` note beside
it until a new secret is saved (prestissimo-secrets). The old compiled-in Audiobooks'
`audiobookshelf.json` and `audiobooks.json` there are carried over once by the plugin and removed.
`%LOCALAPPDATA%\prestissimo\` holds `library.db`, `queue.json` (Apple Music's queue, see the player
above), `headless.log`, `relay.log`, `plugins.log`, `plugin-index.json` (the plugin list, kept a
day) and `plugins\` (the plugins, with `.incoming\` for downloads under way); its old
`audiobooks\` folder is no longer read.

## Conventions

- Speed is the product. The README publishes measured latencies, and tests assert wall-clock budgets
  against a 50,000-song library. Keep that pattern for anything on a hot path. Budget tests in
  `prestissimo-mcp` take `budget_lock()` so they never share the CPU with another heavy test.
  `docs/speed.md` records how each published figure is measured, and the figures before and after
  soft close; nothing may get slower than the "before" figures.
- The Apple user token is never printed, logged or returned, and every secret on disk is encrypted
  to the user through prestissimo-secrets, which alone reads and writes them. Lyrics never reach AI clients, the
  relay or plugins. Live tests print counts and field presence only. Relay logs never hold message
  bodies, tool arguments or secrets, and no Debug form of a plugin type shows a secret, a form's
  values or an address's token.
- The play bar, status line, volume and mute, audio output, playback keys and the harness's own
  keys are the harness's: one shared implementation for every mode, showing what is heard.
  A plugin draws only its content area.
- The UI thread never calls into plugin code or waits on it. `prestissimo_protocol::control`
  changes land in the same commit as both ends; the plugin API's types change only by adding
  optional fields within an API version.
- `docs/parity.md` is the feature checklist against music.apple.com (have, todo, n/a); update it when
  a feature lands. The README's Keys section lists every key; keep it in sync with the TUI.
  `docs/radio.md` records how Apple serves radio.
- Prose in the README, docs, comments and commit messages is plain, short sentences that describe
  behaviour from the user's side, with no em dashes. Commit subjects follow the same style, for
  example "Audiobooks from Audiobookshelf, in step with Prologue".
