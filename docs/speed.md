# Speed

Prestissimo exists to be the fastest Apple Music player there is. A change may not make anything
slower, by any amount beyond measurement noise. This page says how each published figure is
measured, and records the figures before soft close (#80) so the figures after it are measured
the same way and held against them.

## Rules for a measurement

- The PC is otherwise idle: no game, no other build, no other Prestissimo (a window, a player
  an AI client started, an installed `prs`). Closing a window leaves its player running: quit it
  with `q` in the window, or Quit on its icon by the clock. The cases that open the real program
  check for one themselves and stop with "quit Prestissimo first". A case that fails before it
  quits its player quits it as it unwinds (`q` into its window, or ending the player of the program
  under test), so one failure does not leave the next run stopped.
- Tests run with `--release`. The real-program cases run one at a time (`--test-threads=1`),
  because the control pipe is per Windows user.
- Programs come from `.\build.ps1 build --release --workspace`. The test programs find
  `prestissimo.exe` and `prestissimo-engine.exe` beside their `deps` folder.
- Each real-program case runs 20 times and prints the median and the 95th percentile.
- Noise: run the baseline twice in a row before a change. The gap between the two medians is the
  noise. After a change, a median counts as slower only when it is above the baseline by more than
  that gap.
- Nothing here records a machine, a host or a user. Figures are in milliseconds unless they say
  seconds.

## How each figure is measured

### Opening the real program

`crates/tui/tests/e2e_real_engine.rs`, the last three ignored cases. Each starts
`prestissimo.exe` in a pseudo console (`crates/tui/tests/support/conpty.rs`, 120 columns by 40
rows) and times from the start of the process to the first output that holds the first demo song's
name, which the Songs view draws in its first frame. The demo library (`PRESTISSIMO_DEMO=1`) has
50,000 songs and needs no sign-in. `%APPDATA%` and `%LOCALAPPDATA%` point at folders under the
temp folder, so nothing of the user's is read or written; the plugins folder there holds the
stand-in plugin with a mode. The pseudo console adds a little time of its own to every figure,
the same before and after.

| Figure | Test | Command |
|---|---|---|
| Cold open to the first frame, nothing running | `opening_the_window_cold_draws_its_first_frame` | `.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine opening_the_window_cold '--' --ignored --nocapture --test-threads=1` |
| Open to the first frame with a player already running (the window attaches to it; in the `ccefab5` build it takes over from it, see below) | `opening_the_window_with_a_player_running_draws_its_first_frame` | `.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine with_a_player_running '--' --ignored --nocapture --test-threads=1` |
| A key to its redraw (the Down arrow, 20 keys 300 ms apart, after a 1 s rest) | `a_key_in_the_window_redraws` | `.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine a_key_in_the_window '--' --ignored --nocapture --test-threads=1` |

Each prints one line: `cold open -> first frame: median N ms, p95 N ms`,
`open with a player running -> first frame: median N ms, p95 N ms` and
`key -> frame: median N ms, p95 N ms`.

What the case with a player running checks after it takes the time depends on the build:
- In the `ccefab5` build (see "Before soft close"), where the window is the player and takes over
  from the headless one: it checks that the window took over, that is that the headless player has
  exited and the window serves the control pipe. A run where the take-over failed would measure a
  window without the pipe or its plugins, so it fails instead of counting.
- From soft close on, where the window is a view of the player: it checks that the player that was
  started first still runs and serves the pipe, so the window attached to it and started none.

Since the window became a view of the player, the cases measure the new paths with the same
commands and the same marker:
- The cold open starts the player too (the window starts it), so its figure is still from nothing
  running to the first frame.
- With a player running, the window attaches to it.
- Closing the window stops nothing, so each case ends by pressing `q` in the window, which quits
  the player, and waits for the pipe to go before the next run.

The driver has a check of its own that needs no Prestissimo and no pipe. It starts `cmd.exe`, is
not ignored, and runs with the normal suite:
`.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine pseudo_console_driver`.

### The README's table (playback)

The same file's first two ignored cases play through the real engine at volume 0. They need the
saved sign-in, the network and an active audio output.

```
.\build.ps1 build --release --workspace
.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine '--' --ignored --nocapture --test-threads=1
```

The line each README row comes from, with the case that prints it:

| README row | Line printed | Case |
|---|---|---|
| Cold start, playing at once | `Enter -> playing: N ms (launch -> audio N ms)`, the part in brackets | `launch_search_play_next_quit_with_the_real_engine` |
| New song, not queued (63 ms if the cursor rested on it) | `Enter on an Apple Music song (cursor rested on it) -> playing: N ms`; `Enter -> playing` in the first case is the same rested start | `catalogue_search_finds_and_plays_a_song_from_apple_music` |
| Next song (queued) | `n -> next song playing: N ms` | `launch_search_play_next_quit_with_the_real_engine` |
| Jump to 3 s before the end, next song | `song ran out -> next song playing by itself: N ms after the jump (incl. the last 3 s)` | `launch_search_play_next_quit_with_the_real_engine` |
| Pause, Resume | `pause N ms, resume N ms` | `launch_search_play_next_quit_with_the_real_engine` |

No committed case measures these published figures yet: the 1.55 s for a new song with the cursor
not rested (both cases above rest it 1.5 s before Enter), and Seek to 1:00. They stay as the
README has them until a case is added.

### In process, at 50,000 songs

These run the app on ratatui's test backend with a `FakeCatalog`, so they need no pipe and no
sign-in.

| README figure | Test | Command |
|---|---|---|
| The first frame draws in about 1 ms (budget 50 ms) | `first_full_frame_is_under_50ms_from_app_construction`, prints `first frame (...)` | `.\build.ps1 test --release -p prestissimo-tui --test ui first_full_frame '--' --nocapture` |
| A key to its redrawn frame within 16 ms | `search_keystroke_update_plus_render_p95_under_16ms`, prints `search keystrokes: ...` | `.\build.ps1 test --release -p prestissimo-tui --test ui search_keystroke_update '--' --nocapture` |
| Paging over 50,000 songs, a frame each step, within 8 ms | `paging_down_50k_songs_with_a_render_each_step_p95_under_8ms`, prints `PgDn x100 ...` | `.\build.ps1 test --release -p prestissimo-tui --test ui paging_down_50k '--' --nocapture` |
| The app sleeps (0% CPU) when idle | `an_idle_app_never_asks_for_a_redraw_or_a_tick` | `.\build.ps1 test --release -p prestissimo-tui --test ui an_idle_app '--' --nocapture` |
| Search over a 50,000-song library under 2 ms, and its open | `big_library_meets_every_budget`, prints `big library: ...` | `.\build.ps1 test --release -p prestissimo-library --test library big_library_meets_every_budget '--' --nocapture` |
| The read-only open and search a client does | `opening_and_searching_a_50k_library_read_only_is_fast`, prints `read-only open ...` | `.\build.ps1 test --release -p prestissimo-library --test read_only opening_and_searching '--' --nocapture` |
| The MCP handshake (README: 3 ms; budget 200 ms) | `initialize_is_answered_within_200_ms_and_the_tools_are_all_there`, prints `prestissimo-mcp start to initialize answered` | `.\build.ps1 test --release -p prestissimo-mcp --test handshake '--' --nocapture` |

The plugin budgets listed in CLAUDE.md (start with 20 plugins within 150 ms, a 50,000-song queue
handed over within 500 ms, and the rest) are tests that fail when they miss, and run with the
whole suite: `.\build.ps1 test --release --workspace`. The MCP figures for a library search and a
next song (README: 3 ms and 42 ms) have no committed case that prints them.

## Before soft close

Today's build, before any soft close change, on an idle PC. Filled in by the baseline run (the
commands above, in the order: the three real-program cases, the playback cases, then the in-process
and library tests, and the MCP handshake). The run is made from a build of commit `ccefab5`: the
program as it was before soft close (every product file is the one of `ed44435`, the commit before
the design), with the measuring harness of the cases above and the fix that makes its pseudo console
driver start the program with no handles inherited (`STARTF_USESTDHANDLES`). Build it from a
worktree at that commit with `.\build.ps1 build --release --workspace`, and run that commit's own
`e2e_real_engine.rs` (not the later one, which checks the new paths). The table is filled in by a
commit of its own. Until then every cell says "to be measured".

| Figure | Median | p95 | Notes |
|---|---|---|---|
| Cold open to the first frame | to be measured | to be measured | median and p95 of 20 |
| Open to the first frame with a player running | to be measured | to be measured | median and p95 of 20 |
| A key to its redraw | to be measured | to be measured | median and p95 of 20 keys |
| First frame, in process (`ui.rs`) | to be measured | | per view |
| Search keystroke, in process (`ui.rs`) | to be measured | to be measured | |
| Paging, in process (`ui.rs`) | to be measured | to be measured | |
| Library open and search (`library.rs`) | to be measured | | |
| Library read-only open and search, as a client does it (`read_only.rs`) | to be measured | to be measured | open, then search |
| MCP handshake, start to `initialize` answered (`handshake.rs`) | to be measured | | one run |
| Cold start, playing at once | to be measured | | one run |
| New song, cursor rested | to be measured | | one run |
| Next song (queued) | to be measured | | one run |
| Jump to 3 s before the end, next song | to be measured | | one run |
| Pause | to be measured | | one run |
| Resume | to be measured | | one run |
