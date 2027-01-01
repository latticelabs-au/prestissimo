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
| Open to the first frame with a player already running (the window attaches to it; in the `81f69ce` build it takes over from it, see below) | `opening_the_window_with_a_player_running_draws_its_first_frame` | `.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine with_a_player_running '--' --ignored --nocapture --test-threads=1` |
| A key to its redraw (the Down arrow, 20 keys 300 ms apart, after a 1 s rest) | `a_key_in_the_window_redraws` | `.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine a_key_in_the_window '--' --ignored --nocapture --test-threads=1` |

Each prints one line: `cold open -> first frame: median N ms, p95 N ms`,
`open with a player running -> first frame: median N ms, p95 N ms` and
`key -> frame: median N ms, p95 N ms`.

What the case with a player running checks after it takes the time depends on the build:
- In the `81f69ce` build (see "Before soft close"), where the window is the player and takes over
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

### Resuming after the engine idled out (issue #101)

The README's Resume row holds while the engine lives, and is measured half a second after the
engine said it paused (`launch_search_play_next_quit_with_the_real_engine`). With Settings' "Keep
playback warm" on (the default) the player's engine never idles out (issue #116), so a song paused
for longer is still built at its place and its Space is the same resume, with nothing prepared
again. A resume after a long pause is to be measured: no committed case pauses for an hour, and
none puts the PC to sleep, after which the engine renews the song's licence before it plays it
(`Command::PersonBack`, and the wait for the renewal in the engine's loop), which adds a licence
request when the Space comes before the renewal has. A paused pipeline that cannot be resumed after
a sleep or hibernation is joined again at its place, which costs a preparation; that path is held
by the loop's tests only (`a_song_held_as_the_person_came_back_that_fails_as_it_resumes_is_joined_again_at_its_place`
in `crates/engine/src/machine.rs`), and no run on a real PC through a sleep or hibernation is
recorded yet. With warm-up off the engine exits after its
idle limit with nothing playing, and a resume after that is measured by
`resuming_after_the_engine_idled_out`, in the same file. It runs the app in process with the real engine, as the launch case does, on the
saved sign-in and the synced library, at volume 0, with the engine's idle limit at 15 s
(`PRESTISSIMO_ENGINE_IDLE_SECS`, set by the case) so a run takes seconds, not ten minutes. It needs
the network and an active audio output, and no other Prestissimo running (a running player shares
the engine's log and the PC, and the case says so):

```
.\build.ps1 build --release --workspace
.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine resuming_after '--' --ignored --nocapture --test-threads=1
```

The case plays the first library song of 90 s or more, 3 s in. Then each run pauses it, waits for
the engine to say it paused, and waits until the engine has exited because it was idle, with no
engine process left and the song still paused at its place. Space is pressed through the app as a
key, and the time is taken from the key to the app holding the song as playing (the in-process
cases poll every 2 ms, so a figure is that late at most).

| Figure | Line printed | Runs | Budget |
|---|---|---|---|
| Cold resume: Space with no engine, to playing | `resume after the engine idled out -> playing: N ms`, then `median N ms, p95 N ms` | 3 | none; it must play within 1 s of the place it was paused at |
| Resume after the person came back: Space, with the new engine warm and the song built at its place, to playing | `resume after the person came back -> playing: N ms`, then `median N ms, p95 N ms` | 3, after the cold ones | 250 ms each, within 2 s of the place, a Play and never a Resume |
| The person coming back, to the engine warm with the song prepared at its place | `the person coming back -> the engine warm with the song prepared: median N ms, p95 N ms` | 3 | none (on the PC it is bounded by the engine's seed warm-up) |

For a run after the person came back, the case calls what an unlock, a resume, the display coming
on or the window gaining focus calls (`App::person_back`), at least `WARM_RETRY` (30 s) after the
app's last warm-up, as the app allows. It waits until the engine said it is warm (`Warmed`) and
that the song is prepared (`Prefetched`), then 1 s more, as a person takes a moment before Space
and the song's pipeline, built paused, finishes loading meanwhile. Each run also prints the steps
between, each with its time: the commands the app sent and the events it heard. The cold runs add
when the engine said `Ready`, and whether its seed warm-up was done when the song played. The
engine's log has the wall-clock time and the engine's process id on every line, so a trace there
(`PRESTISSIMO_TRACE=1`) can be lined up with these steps. Last, the person comes back once more and
plays nothing: the case checks that the engine exits again after its idle limit, with the song
still paused at its place.

### Moving the song to another output (issue #6)

Measured on a Windows 11 virtual machine with two outputs (a USB audio device chosen in Settings and
a built-in one) and the real player, with nothing but the player running. Which output carries the
player's sound is read from Windows' audio sessions every second, and the song's place from the
player every 10 s. The cases: the chosen output pulled out mid-song and plugged back in, a headset
that sleeps and wakes, the output turned off and on in Sound settings, and another output picked in
Settings while a song plays. A move's silence is the time no output carries the song; the place
lost is how far the place moved on less the time that passed.

Before, each move of Apple Music's song to or from the chosen output was the player's Play at the
song's place, which the engine prepared again (stream lookup, licence and first bytes, about 0.7,
1.4 and 0.8 s there). With the engine alone, Windows moved a song whose chosen output went to the
default output by itself, and with nothing chosen it moved the song on its default stream to each
new default by itself. Either way the media engine held its clock while the output was gone, then
jumped ahead to catch up once Windows moved it, so part of the song was never heard (the table
below).

Now the player sends the output and no Play, and with no output chosen the engine follows Windows'
default by itself: every song is built on an output named by its id (the default by its id when
none is chosen), so Windows never moves a song, and the engine moves it from what its pipeline holds
(its stream, the bytes it downloaded and its licences), with no preparation:

- While the output it plays on is still there (another output picked, the chosen one plugged back
  in, another default with the old one still plugged in), the song is handed over: built on the new
  output paused, a second ahead of its place, while it plays on, and started as the old pipeline
  reaches that place. Built again at its place instead (as this branch did first, and still does
  near a song's end), the old pipeline played on through the build, then the new one played from the
  place read before it: the build's time of the song heard twice, then silence until it played. An
  old pipeline that stalls short of the place (it waits for data) has the song built again at the
  place it reached at once, rather than after a second more of silence.
- When the output it plays on went, the engine reads the place its pipeline holds at Windows' word,
  silences and pauses that pipeline, and builds the song again there at once, rather than leave it
  to Windows' own move. Should Windows' first word still name the output that went the default, the
  song is held silent and paused at its place until Windows names another.

The stand-in tests in `crates/engine/src/machine.rs` hold the count of preparations for every move at
zero and the places the loop builds at exact
(`the_song_that_plays_goes_where_the_player_names_at_its_place_with_no_preparation`,
`a_hand_off_starts_the_new_pipeline_at_the_place_the_old_one_reached`,
`a_song_whose_output_goes_is_built_again_at_the_place_it_holds_at_windows_word`,
`with_no_output_chosen_a_new_default_moves_the_song_once_and_nothing_else_does`). A song that cannot
be built from what its pipeline holds (a live station, or a build that fails) is joined again at its
place, a Play there with one preparation, as every move cost before, so no move is slower than the
Before figures. A live station with no output chosen stays on Windows' default stream, which Windows
moves as before.

The move itself is checked against Windows and Apple by a case run by hand,
`a_real_song_moves_to_another_output_from_what_its_pipeline_holds` in `crates/engine/src/player.rs`.
It plays a song at volume 0 for a few seconds, builds it again at its place from what its pipeline
holds (`Track::rebuild`) on the default output, and times the call to the new pipeline playing
(budget 1 s). It also checks that the song plays on from its place, that no licence was asked of
Apple, and that a renewal through the carried renewer is kept and the song plays on. Last it hands
the song over as the engine's loop does: built again paused a second ahead while it plays on, the
playing pipeline keeping the licences, and started as that one reaches the place; it checks that
the song plays from that place with no licence asked. It needs the sign-in, the network and an
active audio output, and runs alone (it counts the licences the process asks for);
`PRESTISSIMO_MOVE_SONG` names the song, one of a minute or more:

```
.\build.ps1 test --release -p prestissimo-engine a_real_song_moves '--' --ignored --nocapture --test-threads=1
```

It prints `moved at N s: built in N ms, playing N ms after the call (budget 1000 ms), from N s`, and
for the hand-off `handed over at N s (the old pipeline at N s): built ahead in N ms, playing N ms
after its start, from N s`.

The figures below were measured in a Windows 11 virtual machine with two outputs (a QEMU USB audio
device and a built-in HD Audio device), real playback, and the engine's place reported every
0.25 s. Before is v0.3.5's engine (for the chosen output, the player's Play at the place, as before
this branch), After is this branch. This branch's first round left a song whose output went to
Windows' own move, which skipped 1.8 to 10 s of it across runs: that is why the engine now reads the
place at Windows' word and builds the song again there.

| Figure | Before | After |
|---|---|---|
| Building the song again from what it holds, to playing (the case above) | no such step: a move prepared the song again, 2 to 3 s | built in 130 ms, playing 456 ms after the call, from 6.00 s (budget 1 s) |
| Handing the song over (the case above) | no such step | built ahead in 104 ms, playing 27 ms after its start, from 15.70 s with the old pipeline at 15.69 s |
| The chosen output plugged back in (or plugged in while the song plays on the default): what is heard | 2.4 s of silence (a preparation) | handed over: nothing skipped or heard twice |
| The chosen output pulled out mid-song: the place lost | 4.3 s | none: built again at the place held (builds of 89 to 233 ms) |
| Windows names another default with both outputs there, nothing chosen: what is skipped | 11.4 s and 15.2 s | none: handed over |
| The default output pulled out, or plugged back in, nothing chosen: what is skipped | about 2 s | none: built again at the place held when it went, handed over when it came back |

### What the warm engine costs (issue #116)

With "Keep playback warm" on (the default) the player's engine runs as long as Prestissimo does, and
Windows' display-protection watchdog that comes with PlayReady runs with it. The README and
CLAUDE.md publish what that costs while nothing plays. These are the readings behind them, each of
the real engine started by the player with the setting on, on a PC otherwise idle:

| Setup | Held | Processes read | CPU | Memory | Reading |
|---|---|---|---|---|---|
| Windows 11 virtual machine with no graphics card of its own | a song paused, built at its place | `prestissimo-engine` | 0.04% of one core | 68 MB | 120 s |
| The same | nothing, PlayReady loaded | `prestissimo-engine` | 0.000% of one core | 14 MB | 60 s |
| Desktop with a dedicated graphics card | a song paused, built at its place | `prestissimo-engine` and `mfpmp` (Windows' protected media process) together | about half of one core (23.8% and 24.7%) | not read | 30 s |

Each reading is the process's CPU time (`TotalProcessorTime` from PowerShell's `Get-Process`) read
twice, the given length apart, divided by that length, and its working set read at the end. The
virtual machine's readings ran the engine directly (`prestissimo-engine serve` with the idle limit
off), the desktop's read the engine the player had started, with a song paused and no window.
Only these two setups are measured: a laptop with integrated graphics is not, and the README says
so. The next reading, of any setup, goes in this table with the length of the reading, taken this
way:

1. Quit every Prestissimo, then open it with "Keep playback warm" on, play a song for 10 s and
   pause it. Wait a minute, so the engine's warm-up and the song's build ahead are over.
2. Read the total CPU time of `prestissimo-engine.exe` and of `mfpmp.exe` (in PowerShell,
   `(Get-Process prestissimo-engine, mfpmp).CPU`, in seconds), wait 60 s, and read it again. The
   difference over 60 is the share of one core. Read the engine's working set
   (`(Get-Process prestissimo-engine).WorkingSet64`) at the end.
3. For "nothing held": the engine warmed up with no song prepared or built, as in a player with
   no window, nothing played and an empty queue. Wait a minute after its warm-up, then read as in
   step 2.

What the engine asks Apple for meanwhile is held by tests rather than read: with a song paused it
renews only the licences it holds, about every 13.5 minutes each, and renewals that keep failing
stop 5 minutes past a licence's end until the person comes back
(`renewals_that_keep_failing_past_the_end_stop_after_a_while_with_no_idle_limit` in
`crates/engine/src/machine.rs`).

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
and library tests, and the MCP handshake). The run is made from a build of commit `81f69ce`: the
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

## After soft close

The same figures on the finished soft close build, plus the new paths, run the way "Before soft
close" was: the PC otherwise idle, `--release`, one real-program case at a time. First the whole
suite must pass with every budget in it (`.\build.ps1 test --release --workspace`), then the
cases, in the order of the tables below. Each figure of the first table is held against its row
in "Before soft close": a median counts as slower only when it is above the baseline by more than
the gap between the two baseline runs.

The tables are filled in by a commit of their own, from the PC's runs. Until then every cell says
"to be measured", and nothing here is a measurement.

Build: to be filled in with the figures (the commit the program was built from).

### The figures of the baseline

The same cases and commands as "How each figure is measured", unchanged.

| Figure | Median | p95 | Notes |
|---|---|---|---|
| Cold open to the first frame | to be measured | to be measured | median and p95 of 20 |
| Open to the first frame with a player running | to be measured | to be measured | median and p95 of 20; the window attaches |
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

### The new paths

Four more real-program cases, in `crates/tui/tests/e2e_real_engine.rs`, run the real player
(`prestissimo.exe --headless`, with its own library and the real engine) and look at it from
outside, through its control pipe and its processes. They need the saved sign-in, the network and
a synced library, and play at volume 0 (all but the memory case need an active audio output). A
check of the helpers they read their figures with needs none of that and runs with the normal
suite.

| Figure | Test | Command |
|---|---|---|
| Helpers the cases read with (the engine's log, the process list, the memory call) | `the_player_cases_read_the_engine_log_the_process_list_and_memory` | `.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine the_player_cases_read '--' --nocapture` |
| Idle memory of the player | `the_player_idles_within_45_mb` | `.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine the_player_idles_within_45_mb '--' --ignored --nocapture --test-threads=1` |
| Closing the window keeps playing | `closing_the_window_keeps_playing` | `.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine closing_the_window_keeps_playing '--' --ignored --nocapture --test-threads=1` |
| A new build takes over at the same place | `a_new_build_takes_over_at_the_same_place` | `.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine a_new_build_takes_over_at_the_same_place '--' --ignored --nocapture --test-threads=1` |
| A window opening warms the engine | `a_window_opening_warms_the_engine` | `.\build.ps1 test --release -p prestissimo-tui --test e2e_real_engine a_window_opening_warms_the_engine '--' --ignored --nocapture --test-threads=1` |

| Figure | Median | p95 | Notes |
|---|---|---|---|
| Idle memory: private working set of `prestissimo.exe --headless` | to be measured | | One run, in MB, expected 30 to 45 and at most 45. Read 11 minutes after the player started, with its engine idle shortened to 10 s (`PRESTISSIMO_ENGINE_IDLE_SECS=10`, so the engine had exited long before the read), no window and nothing playing. The case also prints the private bytes, which are at least as much. Prints `idle player, read N s after it started ...` |
| Closing the window: how far the place moved on in the 3 s after it closed | to be measured | | One run, at least 2.5 s, the same engine process, no "waiting for data" in the engine's log, the place never more than 0.5 s behind its furthest. Prints `closing the window: the place moved on N s ...` |
| A window opens, to the engine warm | to be measured | to be measured | median and p95 of 20, one player, the engine exited before each window (about 12 minutes). Prints `window opens -> engine warm`, and the engine's own figure as `the engine's own warm-up` |
| A new build starts, to serving the pipe | to be measured | to be measured | median and p95 of 20 (about 8 minutes). Prints `new build -> serving the pipe` |
| A new build starts, to playing the song at the same place | to be measured | to be measured | median and p95 of 20. Prints `new build -> playing the song at the same place`. It is the time until the new player answers with the song playing, not the silence heard, and not the README's 63 ms, which is the engine's start of a prepared song |
