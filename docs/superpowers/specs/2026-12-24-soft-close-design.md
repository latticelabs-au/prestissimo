# Soft close: the window is a view of the player (#80)

## Intent

Closing the terminal should feel like closing the window of any music app: the music keeps going,
an icon by the clock brings the window back, and only Quit stops it.

The owner's model, which this design follows: the background player is the player, and the
terminal is only a UI. Prestissimo already has the background player (`prestissimo --headless`),
so the window becomes a view of it. Closing a view stops nothing, so there is no gap to manage.

Today the window is the player: it starts its own engine and runs the plugins in its own
process, and a headless player hands its queue to a window that opens and exits
(`control::take_over`, `hand_over.rs`). That is what changes.

## Goals

- Closing the window (its X, closing the tab, quitting the terminal) never interrupts what plays,
  Apple Music or a plugin. Nothing stops, restarts or seeks.
- An icon in the notification area, by the clock, while the player runs.
  - Left click: Open.
  - Right click, a menu: Open, Play or Pause (the label follows the state), Next, Previous, Quit.
  - Tooltip: what is heard, by the play bar's rule (the plugin that last started playing, else
    Apple Music's song).
- Opening a window (the Start menu entry, `prestissimo`, `prs`, `prestissimo <plugin id>`, the
  icon) shows the running player with its queue, place, mode and screen as they are.
- `q`, Ctrl+C answered yes, and the icon's Quit quit the player: the music stops, the plugins hear
  Quit, the state is saved, the icon goes, and an open window closes.
- A setting, "Keep playing when the window closes", in Settings > Playback, on by default. Off,
  closing the window quits the player, as closing it does today.
- Media keys, the media overlay and AI control keep working with or without a window, as they do
  for a headless player today.
- The player stays running until Quit, as other music apps do, with no idle exit while its icon
  shows. Cold opens then happen once per sign-in to Windows, not on every launch. It costs idle
  memory only; idle CPU stays 0%.
- A window that opens finds the player warm: the engine is warming the moment a window attaches,
  and what the player has loaded is still there.

## Non-goals

- Handing a running engine or a plugin's audio from one process to another. Not needed: the
  player never changes process.
- Two windows showing the player at once.
- A graphical window or mini player.
- Starting Prestissimo when Windows starts.
- Any change to the plugin API. `API_VERSION` stays 1, and plugins cannot tell a window from none.

## Anti-goals (failure even if it works)

- Anything slower than today, by any amount: an open, a key, a song change. See Speed.
- The player's loop waiting on a window. A stuck or slow terminal must never hold up playback,
  engine events, remote control or plugins.
- Polling of any kind: for a window, for the icon, or on the pipe. Idle CPU stays 0%.
- Two of anything (#12): two loops, two pipe servers, two ways to start the player, two message
  windows, two transport key maps.
- The window process opening the library, starting an engine or loading plugins.

## Constraints

- Windows only. Builds under `cargo xwin` on the build machine as well as on Windows. The icon must
  get into the program without a step that only works on Windows (no `rc.exe`).
- `prestissimo_protocol::control` changes land in one commit with both ends.
- The pipe stays local and owner-only (the control pipe's DACL and `PIPE_REJECT_REMOTE_CLIENTS`).
- No secrets reach the window process beyond what is drawn on screen today.
- Public repo: no personal data in code, tests, fixtures or docs.

## Speed

Prestissimo exists to be the fastest Apple Music player there is. This change may not make
anything slower, by any amount beyond measurement noise. No figure below is a trade-off.

The figures are measured fresh on today's build, before any change. The README's figures
predate the plugin system. The harnesses that produced them do the measuring:
- `crates/tui/tests/e2e_real_engine.rs`: the playback figures;
- `crates/tui/tests/ui.rs`: the first frame and the other budgets.

They are extended with cases for the new paths: opening the real program, opening with a player
running, and a key through the window. The same tests then produce the after figures, the same
way. `docs/speed.md` records how each figure is measured, and the numbers.

What they measure:
- the README's published latencies: the table, a library opening in about 2 ms, the first frame
  in about 1 ms, search in under 2 ms, 0% CPU idle;
- the wall-clock budgets the test suites hold, at 50,000 songs and listed in CLAUDE.md:
  - a key to its redrawn frame within 16 ms;
  - the first frame within 50 ms (`crates/tui/tests/ui.rs`);
  - a 50,000-song queue handed over within 500 ms;
  - start with 20 plugins within 150 ms;
  - and the rest.

Every existing budget test keeps passing unchanged, and every README figure stays true. The new
paths are held to the same figures:
- **The cold open.** The player draws its first frame within the same budgets as the window does
  today. The one new step is starting the player's process, and two things take it off the path:
  - The window starts it first thing, before setting up the terminal.
  - The player draws its first frame before it tidies and loads the plugins. Today that happens
    before the first frame; now the plugins load right after it, off the first frame's path. A
    plugin mode named at start (`prestissimo <plugin id>`) shows its loading line for the
    milliseconds until its DLL is up.

  If the README's figures still don't hold, the design changes. A miss is a stop, never a reason
  to move a budget. A slower open is never accepted.
- **The open with a player running.** The window joins and gets its first frame within the first
  frame budget. Today's open in that case waits for a take-over, so this replaces a 500 ms budget
  with a far shorter path.
- **A key to its redrawn frame through the pipe.** It is held to the same 16 ms test at 50,000
  songs. The pipe hop and the writer thread may not add measurable time to it.
- **Every playback figure in the README.** Next song, seek, pause, resume and a new song stay as
  published, since the player does the same work, with a window attached or with none.

Two further checks:
- Closing the window: what plays loses no audio. The engine and the player service receive no
  Stop, Pause or Play when the window goes.
- Idle with no window and nothing playing: no wake-ups at all.
- Idle memory: the player with its engine exited holds 30 to 45 MB (the owner's figure). This is
  measured on the PC with the user's library and plugins, and goes into the README beside the
  105 MB figure for playing.

## Approaches

1. **The window hands over to a new background player as it closes, which starts the song again.**
   - Windows ends a closing terminal's processes a few seconds after warning them.
   - A fresh start measures 1.55 s (warm engine) to 4.75 s (cold) in the README, so it leaves a
     gap. It can even miss the deadline.
   - Dropped.
2. **The same hand-over, but the running engine's pipes are passed to the new player.**
   - Apple Music would not skip.
   - Audiobooks would still start again, the race with the close stays, and there are more
     moving parts.
   - Dropped.
3. **The background player always plays; the window is a view of it.** The owner's pick.
   - Nothing changes process on close, so there is no gap and no race.
   - Most of the work exists already:
     - the headless player runs the whole app with no terminal;
     - the window's loop draws through a ratatui backend that can be swapped;
     - keys reach the loop through one channel.

## Design

### Processes

- **The player** is what `prestissimo --headless` starts. It owns:
  - the engine, the plugins and the control pipe;
  - the media keys, the icon, the library and the state file.

  It runs detached: no console of ours, its own process group, and out of the terminal's job when
  the job allows it. It is started the way `prestissimo-mcp` starts it today (`spawn_detached` in
  `crates/mcp/src/player.rs`). That code moves to one place that both the window and
  `prestissimo-mcp` use. The engine stays tied to the player process (`tie_to_this_process`):
  music never outlives the player.
- **The window** is `prestissimo` started without a subcommand, as today (the same exe, so `prs`
  works).
  - It connects to the player, starting one if none runs.
  - It puts the terminal in raw mode on the alternate screen.
  - It sends the terminal's input events to the player, and writes what the player sends to the
    terminal.

  It never opens the library, an engine or a plugin. A double-click still lands in Windows
  Terminal (`launch.rs`).
- **`prestissimo-mcp`** is unchanged. It finds the same player on the control pipe.
- The subcommands `setup`, `connect`, `signin` and `plugin` are unchanged.

### Attaching a window

- A new request on the existing control pipe, `ControlRequest::Attach`. It carries:
  - the window's size;
  - the plugin mode to open (`prestissimo <plugin id>`), if any.

  The player answers, and from then on that connection carries the screen. The player sends
  terminal output; the window sends input events, one per line. The same server and DACL serve
  it. The control pipe protocol is the one contract, documented in `control.rs`.
- One window at a time. A new Attach takes the screen. The window that had it gets a last message
  and exits, saying the player opened in another window.
- On Attach the player draws the whole screen at the window's size, in the mode it is in (or the
  mode named).
- **Warm on attach.** When a window attaches and the engine has exited, the player starts
  warming it at once, as the warm-up at start does today (when Settings has it on). Opening the
  window says play is likely next, so most plays find a warm engine instead of a cold one.
- A window whose connection closes, for any reason, is gone. The player stops drawing and plays
  on. With the setting off, it quits instead.
- **Detaching clears nothing.** The next window gets all of these as they were:
  - browse pages and artwork;
  - search results;
  - the Apple Music clients and their connections;
  - the prepared next song;
  - each plugin's state (Audiobooks' sign-in, books and local route).
- The window needs no handler for Windows' close warning: it has nothing to save or hand over.

### One loop in the player

- Today there are two near-identical loops: `headless_loop` (`headless.rs`) and `event_loop`
  (`lib.rs`). They become one (#12). It draws only while a window is attached, and otherwise
  resets the dirty flag as `headless_loop` does.
- It ticks at 4 Hz only while a song plays and saves the state after `SAVE_DELAY`.
- **No idle exit while the icon shows.** The player runs until Quit.
  - The 15-minute idle exit (`IDLE_EXIT`) stays only for a player whose icon could not be added
    (no Explorer in the session, for example). A player nobody can see or quit never stays for
    good.
  - The engine keeps its own idle exit (`PRESTISSIMO_ENGINE_IDLE_SECS`, 10 minutes). Windows'
    protected playback starts a watchdog thread that lives until its process exits, so the
    engine's memory is never held while idle.
- Input from the window reaches the loop the way the input thread's events do today (the `Wake`
  channel or the inbox, the builder's call), as the same crossterm events.
  - `input_wake` decides that a Tab with more input waiting came in a paste. The "more waiting"
    part needs the console, so the window works it out and sends it with the key.
  - Resizes come from the window.
- The backend writes ANSI to the screen connection.
  - crossterm picks ANSI or console calls by the process's console, and the player has no
    usable console. It must always write ANSI: either `TERM` is set for crossterm, which then
    takes ANSI, or a small backend of our own. Builder's call.
- **The loop never waits on the window.** Frames go to a writer thread through a one-slot handoff.
  ratatui sends only the changes against the last frame, so a window that falls behind cannot
  skip frames. The writer drops what queued and the loop sends a full redraw once the window
  catches up.

### The window process

- It restores the terminal on every way out: the player quit, the pipe broke, another window
  took the screen.
- Two threads, each asleep until there is work:
  - console events to the pipe;
  - the pipe to the terminal.
- `q` in the window quits the player. The player closes the connection, and the window exits, so
  the tab closes.
- A player that stops unexpectedly closes the pipe too. The window then says so, points to
  `headless.log`, and exits with a non-zero code, so Windows Terminal keeps the tab open to read.
- Starting a player:
  - With no player running, the window starts one first thing, then sets up the terminal while it
    starts.
  - It waits for the pipe with no polling, and for no longer than a fixed limit (the builder's
    figure, a few seconds).
  - It then attaches.
  - `PRESTISSIMO_DEMO` applies to a player the window starts. A window attaches to whatever
    player runs.

### Updates, and players of another version

Today a player restarts each time its window closes. From now on it runs until Quit. So after `install.ps1` replaces the programs (it renames running ones aside), the player
still running is the older version, and that is the normal case, not a rare one. The rule: a
player started by a window or by the installer takes over from a player of any other build, and
a window only ever pairs with a player of its own build.

A build is the program's version plus its file's size and write time. `prs.exe` is a hard link to
the same file, so it has the same build. The version alone is not enough: it stays the same
across many builds, every development install included.

- **Attach carries the window's build from its first release.** A window and a player of
  different builds never pair. This keeps the window's input format free to change between
  releases.
- **The newer player takes over from the older one** through today's `HandOver` (`control::take_over`,
  `hand_over.rs`): the older one hands over its queue, place, volume and the plugin playing, then
  exits, and the newer one plays on from that place.
  - The aim is a switch as short as starting a prepared song (the README's 63 ms).
  - So before asking, the newer player warms its engine and prepares the song. It learns which
    song from `NowPlaying` and `Queue`, the existing requests.
  - How it prepares is the builder's call; the short switch is the target.
- **Who starts the newer player:**
  - `install.ps1`, straight after replacing the programs, when a player was running. The new
    player starts and takes over, so the old player never runs for long beside newer programs.
    That includes starting a newer engine after its own engine's idle exit.
  - A window that finds a player of another build: by Attach's build, or because the player
    doesn't know Attach. The window starts a newer player, which takes over, then attaches. This covers a
    build run straight from `target`.
- **A player starts while one of its own build serves the pipe.** It exits at once, and the
  window attaches to the one running.
- **A player hands over only to another build.** `HandOver` gains the asker's build as an
  added optional field. A player refuses an asker with no build (a window from before this
  change) with the words such a window already knows. Players from before this change ignore it and hand over as they do today.
- **An older window holds the pipe** (it refuses `HandOver`). The new player cannot serve the pipe
  and exits. The new window says an older Prestissimo window is open, and to close it and open
  again.
- **An older window starts while a newer player runs.** It is refused `HandOver` and runs without
  the pipe and plugins, as such a window does today.
- **"The next time Prestissimo starts".** Settings, the marketplace and `prestissimo plugin` say a
  change takes effect then. Closing the window no longer restarts the player, so the wording
  changes to name what does restart it: quitting (`q`, or Quit on its icon) and opening it again.

### The icon

- It shows while the player runs, with or without a window, as other music apps do. It is also
  the one place to open or quit a player that an AI client started.
- Open starts a window the way the Start menu entry does: `wt -w new --title Prestissimo`
  with the exe, or the plain console when Windows Terminal is missing. That window then takes the
  screen.
- Play or Pause, Next and Previous go through the same path as the media keys, which reaches the
  harness's one transport map, so they act on the source that last started playing.
- Quit quits the player.
- The tooltip changes only when what is heard changes. It is deduplicated as the media overlay's
  updates are.
- It lives on the player's one message window thread. Today's hidden media keys window becomes the
  process's single message window.
  - The icon is added as the player starts.
  - SMTC still starts with the first song.
  - The thread needs a window class of our own for the icon's messages and for Explorer's
    `TaskbarCreated`: the icon comes back after Explorer restarts.
- The icon images are icon resources in `prestissimo.exe`, compiled with `embed-resource`. That
  uses `llvm-rc` under `cargo xwin` on the build machine and `rc.exe` on Windows. This means:
  - the Start menu shortcut, which already points at `prestissimo.exe,0`, shows the mark;
  - the release package does not change;
  - the icon is loaded at the right size for each display scaling with `LoadIconMetric`.
- **The image is the Lattice Labs mark**, from `latticelabs-au/lattice-brand-assets`, as a
  product of its own in that family.
  - Every product there uses the same hexagon lattice and LL monogram in its own accent colour,
    over a dark tint of it, with a variant for dark and for light backgrounds.
  - Prestissimo's accent is the player's own, `look::ACCENT` (`#fa2d55`), so the icon matches
    the play bar. On light backgrounds it uses a deeper shade.
  - Prestissimo is added as a product in the brand repo, which stays the one source of the mark.
    Only its icon set is needed now; the wide and social images can follow with the launch
    graphics.
  - The icon's geometry is the same for every product, so its SVGs come from the existing ones
    with Prestissimo's colours and need no fonts.
- **Rendered once, committed.** A script rasterises the brand repo's own size files (16, 24, 32,
  48 px and up) into `.ico` files with the sizes Windows asks for at each display scaling. It runs
  on the build machine, and its outputs are committed with it. Nothing rasterises at build time
  or at run time.
- **The icon follows the taskbar.** The dark-background mark shows on a dark taskbar and the
  light-background one on a light taskbar. The theme is read once at start, from Windows'
  `SystemUsesLightTheme`, and again only on Windows' theme-change message. No polling.
- **Licence.** The mark is Lattice Labs' and all rights reserved, not under the AGPL. Its folder
  carries a notice that says so, and that a fork replaces it, as `crates/media/NOTICE.md` does for
  its files.

### Settings and state

- A new `Saved` field, `keep_playing`, stored as `"keep_playing"` in the state file, true by
  default. Missing or malformed reads as true, as the other flags do.
- In Settings > Playback: "Keep playing when the window closes", with the help line "Closing the
  window leaves Prestissimo playing; its icon by the clock opens it again".

### Docs

- README: what closing the window does, the icon, the setting, and what an update does to a
  running player. Every figure stays as published.
- CLAUDE.md: the architecture section changes in four places:
  - the window is a view;
  - the player is the one process that plays;
  - the take-over is only for a newer player replacing an older one;
  - one loop.
- `docs/remote-mcp.md` and `docs/plugins.md`: only where they say that a window takes over.

## Tests

- **Attaching:**
  - attach, draw, close the connection: the player plays on and sends the engine and the player
    service nothing;
  - attach again at another size: a full redraw at that size.
- **The setting off:** closing the connection quits the player.
- **A second window:** it takes the screen, and the first is told and exits.
- **A stuck window:**
  - a window that stops reading never holds up the loop, which handles 1,000 engine events and
    remote requests meanwhile;
  - once it reads again, it gets a full redraw.
- **Budgets:**
  - a key to a redrawn frame through the pipe within 16 ms, at 50,000 songs;
  - both opens within the first frame budget, and every existing budget test unchanged.
- **Idle:**
  - no window and nothing playing: no wake-ups, and no exit while the icon shows;
  - with no icon: the exit at the idle limit, and the icon removed (as today's headless tests do).
- **Warm on attach:** a window attaching with the engine exited sends the warm-up at once, and
  sends nothing when the warm-up setting is off.
- **Detaching:** after a window closes, a new one gets the same screen without any refetch. The
  test asserts that the browse source and the catalogue see no request.
- **The icon's menu:** each item maps to the transport, and Quit quits.
- **Versions and updates:**
  - a newer player takes over from an older one and plays on from its place (today's hand-over
    tests move here);
  - it prepares the song before asking: the engine has the song prepared before the hand-over
    request goes;
  - a player finding one of its own build exits;
  - a window never pairs with a player of another build;
  - `install.ps1` starts the new player after replacing the programs when one was running
    (`tests\install.tests.ps1`).
- **First frame before plugins:** the first frame is drawn before any plugin loads, and a plugin
  mode named at start opens once its DLL is up.
- **The window process:** it restores the terminal when the player quits, when the pipe breaks,
  and when another window takes the screen.

## Decided by the owner

- The background player is the player; the window is only a view (approach 3).
- Nothing may get slower. The baseline is the figures the repo records, and a miss is a stop.
- The player stays running until Quit. Idle memory of 30 to 45 MB is reasonable.
- Warm on attach, and caches kept across windows.
- The icon is the Lattice Labs mark, from the brand assets repo.

## Decided by Claude (the owner can overrule)

- The icon shows whenever the player runs, not only while no window is open.
- The icon's colours are `look::ACCENT` and a dark tint of it, and it follows the taskbar's theme.
- Prestissimo becomes a product in the brand repo, rather than its icon living only here.
- A new window takes the screen from an open one, rather than bringing the open one forward
  (Windows Terminal gives no reliable way to focus another process's tab).
- The take-over stays, but only for a newer player replacing an older one.
- An update replaces a running player at once: `install.ps1` starts the new player, which takes
  over at the same place. The choice was against leaving the old one running (version skew, the
  window's format frozen for good) and against the installer stopping the music.
- Plugins load after the player's first frame, not before it.
- The two loops become one.
- The screen runs over the existing control pipe, through a new request, not over a second pipe
  and server.

## Left to the builder

- The exact wire format of the window's input events: a type in `prestissimo_protocol`, mapped to
  crossterm at each end, so the protocol crate does not depend on crossterm.
- How the player always writes ANSI.
- The message window refactor and the icon's window class.
- How the icon image gets into the program, within the `cargo xwin` constraint.
- The writer thread, within the rule that the loop never waits on the window.
- The limit on waiting for a starting player's pipe.
