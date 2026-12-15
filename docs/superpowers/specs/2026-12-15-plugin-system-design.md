# Plugins for Prestissimo: add-ons that never change the base

Decided with the owner on 2026-12-15. It replaces the plugin parts of
`2026-12-14-prologue-plugin-design.md`. That document's Audiobookshelf and Prologue findings
still stand: places, listening sessions, and what Prologue reads.

## Intent

Prestissimo is the harness, and Apple Music is its built-in source. Plugins are add-ons, as in
Obsidian. Someone writes one, others install it, and Prestissimo itself never changes or gets
rebuilt for it. The project is open source, so making a plugin must be easy for anyone. That is
the whole point of having plugins.

Audiobooks (Audiobookshelf, in step with Prologue) stops being compiled into the player. It
becomes the first plugin, made the same way anyone else's would be.

## Goals

- Plugins are installed, turned on and off, updated and removed without rebuilding Prestissimo.
- The only way to make a plugin is GitHub's "Use this template" on one base repo. That repo holds
  the instructions, a working example, the SDK dependency and the release workflow. The
  marketplace finds plugins by what was made from that template.
- A marketplace inside Settings to browse, install and update plugins. A command line does the
  same.
- A plugin can do everything. It can:
  - add a mode (a whole screen of its own),
  - watch what plays from every source (Apple Music and every plugin, recursively),
  - act on the player (play, queue, search, playlists, transport),
  - use any crate or Windows API.

  No permissions and no prompts: the developer decides.
- Plugin screens look and behave like Prestissimo, because the base draws them from building
  blocks.
- Speed stays the product: plugins never make the UI wait, and every new hot path has a
  wall-clock budget test.

## Non-goals (for now)

- AI clients (the MCP server and the relay) reaching plugins' own tools.
- Turning a plugin on or off without a restart. DLLs load once, at start.
- Paid plugins, ratings and reviews.
- Platforms other than Windows on x86-64 with MSVC.
- Offline listening for books. Downloads stay "local copies only", as before.

## Anti-goals (failure even if it works)

- A plugin that needs a change to the base to install or run.
- JavaScript anywhere in the plugin story. Plugins are Rust only (owner, firmly).
- A permission system, capability prompts, or an in-app review step.
- The UI thread calling into plugin code, or waiting on it.
- Polling timers. Idle CPU stays 0%.

## Constraints

- Windows only. Build through `.\build.ps1`.
- The project's existing rules hold:
  - Wall-clock budgets against large inputs.
  - The UI thread never waits on the network.
  - Idle CPU is 0%.
  - Plain prose with no em dashes in docs, comments and UI text.
- The base never hands out the Apple user token or lyrics through the plugin API. That is in line
  with the project's rules for AI clients. A plugin is native code and could read files itself,
  so this is about what the base offers, not a wall (marked as a call below).
- Modes, as built on 2026-12-15 (crates/tui/src/plugins.rs):
  - Apple Music's mode, then one per plugin, each a whole screen under the player's top row
    (brand and mode label).
  - `0` moves to the next mode.
  - Switching modes never changes what is heard.
  - One source plays at a time: a plugin starting pauses Apple Music, and Apple Music about to
    play pauses the plugin playing.
  - Media keys, the media overlay and AI transport reach the source that last started playing.

## Approaches considered

1. **JavaScript run inside Prestissimo** (Obsidian's own model). Rejected by the owner: no
   JavaScript.
2. **Separate programs in any language, over JSON lines** (like the engine). Rejected: users
   would need runtimes or authors would ship programs, and the owner wants Rust plugins running
   inside Prestissimo.
3. **Rust compiled to WebAssembly, run in an embedded runtime** (as the Zed editor does).
   Sandboxed and crash-contained. Rejected once the owner ruled that plugins may do everything and
   never change the base. A sandbox can only offer what the base exposes, so the first plugin
   needing something new (Discord's local named pipe, Bluetooth) would need a base change.
4. **Native Rust DLLs behind a C interface, loaded at start. Chosen.**
   - They can do anything.
   - They run as fast as built-in code, with no runtime in the base.
   - The existing Rust carries over.
   - Costs:
     - A plugin runs in Prestissimo's process. Panics are caught at the boundary, but a true
       crash takes the player down.
     - Turning a plugin on or off takes a restart.
     - Rust has no stable binary interface, which the SDK hides (below).

For distribution, plain forks of the base repo were considered: GitHub's fork network makes
detection easy. Rejected: a personal account can hold only one fork of a repo, so each developer
could publish one plugin. A template repo gives the same detection (GitHub records which template
a repo came from) with no limit. Chosen by the owner.

## The design

### Pieces and where they live

| Piece | Where | What |
|---|---|---|
| SDK | `crates/plugin` in this repo (crate `prestissimo-plugin`) | The `Plugin` trait, the host API, building blocks, watch events, the `export!` macro, a test kit |
| Host | `crates/tui` (`plugins.rs` and new modules) | Finds, loads and runs plugins; draws their screens; the player, download, storage and watch services |
| Template | new repo `latticelabs-au/prestissimo-plugin`, marked as a template | Instructions, an example plugin, `manifest.toml`, release workflow |
| Index | new repo `latticelabs-au/prestissimo-plugins` | A scheduled workflow that finds plugins and writes `index.json` |
| Audiobooks | new repo `latticelabs-au/prestissimo-audiobooks`, made from the template | The reference plugin, with the Audiobookshelf client moved into it |

Creating the three repos and publishing releases are outward-facing steps. Each needs the
owner's OK when the plan reaches it. Until the API is fixed, the Audiobooks plugin may be
developed inside this repo (outside the workspace) and moved to its repo once API version 1 is
fixed.

### A plugin on disk

- Code: `%LOCALAPPDATA%\prestissimo\plugins\<id>\` holds `manifest.toml` and `<id>.dll`.
- Data: `%APPDATA%\prestissimo\plugin-data\<id>\` holds the plugin's own files, settings and
  secrets. Secrets are owner-only files, like `audiobookshelf.json` today.
- Which plugins are on: Prestissimo's settings file.

`manifest.toml`:

```toml
id = "audiobooks"          # lowercase, no spaces; also `prestissimo <id>` and the folder name
name = "Audiobooks"        # shown in the mode label, Settings and the marketplace
version = "1.2.0"          # semver; the release tag is v<version>
api = 1                    # the plugin API version it was built against
author = "latticelabs-au"
description = "Audiobooks from Audiobookshelf, in step with Prologue"
repository = "https://github.com/latticelabs-au/prestissimo-audiobooks"
```

### Loading and the binary boundary

- **One player per user runs plugins:** the process that holds the control pipe
  (`\\.\pipe\prestissimo-control-<user>`). When the window starts while a `--headless` player
  (started by an AI client) holds the pipe, the window takes over (owner, 2026-12-15):
  - it asks the headless player to hand over, with a new request on the control pipe;
  - the headless player answers with what it plays (the queue, the current song, the position,
    whether it was playing, the volume), closes its plugins cleanly (Audiobooks reports its
    place) and exits;
  - the window takes the pipe, loads the plugins, and plays the music on from where it was after
    a short gap.

  The request goes into `prestissimo_protocol::control`, with both ends changed in the same
  commit. A headless player too old to know the request is left alone, and the window then runs
  without the pipe and without plugins, saying why. Nothing ever loads a plugin twice for one
  user.
- At start (the window, or `--headless` when it holds the pipe), Prestissimo reads every manifest
  in the plugins folder. For each plugin that is on and whose `api` it supports, it loads the DLL and calls one
  exported entry point. Load failures are a notice in Settings, never a crash. A wrong API version
  is skipped with a notice naming both versions.
- Nothing Rust-specific crosses the boundary. The SDK's `export!` macro generates C-ABI functions,
  and the SDK wraps them on both sides. Authors only implement a Rust trait. Values cross as plain
  bytes (strings, and a serialized form of the SDK's types). The format is the builder's call, with
  two conditions:
  - New optional fields can be added within an API version without breaking older plugins.
  - It meets the budgets below.

  Each side frees its own memory.
- Every plugin runs on its own thread, owned by the host. The host talks to it with messages: keys
  and actions, player and watch events, answers to its requests. The plugin talks back through
  host API calls, which are thread-safe and never block on the UI thread.
- The UI thread draws from the last screen a plugin published, so a busy or stuck plugin only
  stalls itself.
- A panic in plugin code is caught on its thread. The plugin is stopped, its mode says so, and
  Prestissimo carries on. Anything worse (an access violation) ends the process: an accepted cost
  of native plugins.
- DLLs are never unloaded while Prestissimo runs.

### What a plugin can do

The SDK's host API, all of it available to every plugin:

1. **A mode.** If the plugin declares one, it appears in the mode label and on `0`. Its screen is
   built from building blocks, below.
2. **The player service.** The book player from `crates/bookplayer` moves into the base and serves
   every plugin:
   - Play these tracks (URLs or files, with offsets, lengths and chapters) from a place, at a
     speed and volume.
   - Pause, resume, seek, change speed or volume.
   - Events back: playing, paused, position (at most four a second, while the mode is on screen
     or while the plugin asked for them), track changed, ended, error.

   The base handles the media keys, the media overlay, the one-source-at-a-time rule and the mode
   label's ▶ for it. A plugin may play audio its own way instead; it then tells the base what
   plays, so watchers and the overlay still see it.
3. **The download service.** The Audiobooks download work moves into the base, generalized:
   - Download these files (URL, headers, expected size) into the plugin's download folder as one
     job, with resume, version checks, checkpoints and the stall watchdog.
   - Progress events, stop, remove, list.
   - Two fixes the last review left open:
     - A download that is stopped never touches the disk again, not even to trim its partial
       file.
     - One connection is reused across a job's files.
4. **Watching.** Events whenever what plays changes, from every source: Apple Music and every
   plugin. A plugin's own playback through the player service is reported for it. Each event
   carries:
   - the source (`apple-music` or a plugin id),
   - the title,
   - the artist or author,
   - the album or book,
   - the length,
   - the position,
   - the state (playing, paused, stopped),
   - a timestamp, so watchers can measure listening time without position ticks.

   Never the Apple token or lyrics.
5. **Acting on the player.** The operations AI clients have:
   - now playing,
   - play songs,
   - add to the queue (next or last),
   - pause, resume, toggle, next, previous, seek, volume,
   - the queue,
   - search the library (the local SQLite mirror) and the Apple Music catalogue,
   - list playlists and play one.
6. **Storage.** The plugin's data folder, a small settings store, and secrets kept in owner-only
   files.
7. **Notices and questions:** a one-line notice in its mode or on Apple Music's status line, and a
   yes or no question in its mode.
8. **A settings page** under Settings › Plugins › <name>, built from a form block.
9. **Anything else:** it is native Rust. Any crate, the network, files, Windows APIs.

### Building blocks

A plugin publishes a screen, and the base draws it in Prestissimo's look. Moving the cursor,
scrolling, typing into fields and searching a loaded list happen in the base. The plugin hears
only what matters (Enter on a row, an action key, a submitted form, a remote search query).
Blocks:

- **List:**
  - Sections with headings ("Continue Listening", "All Books").
  - Rows with an id, text, a right-hand detail, optional marks (▶, ↓, finished) and a dim style.
  - Search as you type, filtered in the base over folded text (case and accents aside), or sent
    to the plugin when it searches remotely.
- **Page:** a title, a byline, a few info lines, a status line, then a list (a book's chapters).
- **Form:** labelled fields, some secret (shown as dots), submit and back.
- **Text:** styled lines, for anything else.
- **Around every screen:** a header line (for example the account), key hints, and the plugin's
  actions as single keys with labels (`D download`, `X sign out`). The base shows each in the
  hint row and sends the action with the row it was used on.
- **Under every screen,** when the plugin plays something: the now-playing line and progress, drawn
  by the base from the player service.

The Audiobooks screens of today (sign-in form, library with Continue Listening and search, a
book's page with chapters, download line and marks) are the test of this vocabulary. Each must be
expressible with it.

### Settings and the marketplace

Settings gets a **Plugins** section:

- Each installed plugin, with on or off (taking effect at the next start, which Settings says),
  version, author, Update when the index has a newer one, and Remove.
- Then **Browse plugins**, which opens the marketplace:
  - Search as you type over the index.
  - Enter shows a plugin's details: description, author, repository, versions.
  - `i` installs, `u` updates.

```
 prestissimo                                         Apple Music · 0 Audiobooks
 Settings › Plugins › Marketplace
 ──────────────────────────────────────────────────────────────────────────────
 / scrob▏
 › Last.fm Scrobbler      scrobbles everything you play, books too   installed
   Discord Status         shows what you play on your Discord profile
 ──────────────────────────────────────────────────────────────────────────────
 Enter details   i install   u update   Esc back
```

- The index is fetched when the marketplace opens (cached for a day), never in the background.
- Installing downloads the release's `manifest.toml` and DLL. It checks the DLL's SHA-256 against
  the index and the API version against this Prestissimo, then puts them in the plugin's folder.
- The command line does the same: `prestissimo plugin install <id | owner/repo>`,
  `update [<id>]`, `remove <id>`, `list`. Installing by `owner/repo` works for plugins not (yet)
  in the index. It takes that repo's latest release and checks only the manifest and the API
  version. Build attestations are checked by the index, never on the PC.
- Anything in the plugins folder loads, whoever built it. That is also an author's development
  loop: build the DLL and put it (with its manifest) in the folder, or point Prestissimo at the
  build folder. The template's instructions describe it.

### The template repo (`latticelabs-au/prestissimo-plugin`)

- **Instructions.** A README for people, and an `AGENTS.md` (and `CLAUDE.md`) so an AI assistant
  can build a plugin from it.
- **An example plugin** that adds a small mode, watches what plays, and has a test using the SDK's
  test kit.
- **`manifest.toml`** with placeholders.
- **The SDK** as a dependency, pinned to this repo's tag for the API version (`plugin-api-v1`).
  Publishing the SDK to crates.io is left for later (marked as a call below).
- **A release workflow.** On a `v*` tag, on GitHub's Windows runners, it:
  - checks that the manifest's version matches the tag and its id is set,
  - checks that the repo carries the `prestissimo-plugin` topic (failing with a clear message if
    not), which is how the index finds it,
  - builds the DLL,
  - attests its build provenance with GitHub's artifact attestations,
  - publishes a release with `manifest.toml` and `<id>.dll`.

### Licensing (owner, 2026-12-15)

- Plugin authors choose any licence for their plugin, closed source included.
- The SDK (`crates/plugin`) and the template repo are MIT. `crates/plugin` stops inheriting the
  workspace's licence and carries its own MIT licence file.
- Prestissimo itself stays AGPL-3.0-only. Its licence gains a written additional permission (AGPL
  section 7): a plugin that talks to Prestissimo only through the plugin API may be combined with
  it and distributed under any licence. The wording is drafted carefully and lands before the SDK
  tag and the template go public.
- The Audiobooks plugin is MIT, as an example for authors (a call, below).

### The index (`latticelabs-au/prestissimo-plugins`)

- **A scheduled workflow,** hourly, and also by hand. It:
  - searches GitHub for repos with the `prestissimo-plugin` topic,
  - keeps those whose `template_repository` is `latticelabs-au/prestissimo-plugin`,
  - takes each one's latest release,
  - checks the manifest,
  - verifies the DLL's attestation (built by that repo's own workflow from its public source;
    hand-uploaded binaries are not listed),
  - writes `index.json`: per plugin its id, name, author, description, repository, version, API
    version, DLL URL and SHA-256.
- **Two plugins claiming one id:** the earlier repo keeps it, and the later one is left out with a
  note in the workflow's log.
- **Prestissimo reads only `index.json`,** so users never hit GitHub's rate limits.

### Audiobooks as the first plugin

- A repo made from the template.
- It keeps its Audiobookshelf client, its place-keeping rules (the `Ours` logic, five review
  rounds) and its live test.
- It drops its own screens, threads, player and downloads in favour of the base's.
- Its screens are expressed in building blocks. Its book playback goes through the player
  service, and its downloads through the download service.
- The base keeps `prestissimo <id>` for starting in any plugin's mode, so `prestissimo
  audiobooks` still works once it is installed.
- The `audiobooks` cargo feature and the compiled-in crate leave the base.

## Testing and budgets

- **SDK test kit:** a stand-in host, so a plugin author can drive their plugin (keys, actions,
  player and watch events) and check what it publishes, without Prestissimo.
- **Conformance:** a test any plugin can run, checking it against the rules:
  - it publishes a screen when its mode opens,
  - a Pause from the base is reflected at once,
  - it never blocks the calls the base makes into it beyond a short limit.
- **Host tests with stand-in DLLs** built in the workspace:
  - loading, a wrong API version, a missing DLL,
  - a panicking plugin is stopped and the player carries on,
  - modes, watching from every source, acting on the player, settings pages.
- **Marketplace and install** against a fake index and fake releases on localhost, like the
  Audiobookshelf fake.
- **Hand-over:** a window starting while a stand-in headless player holds the pipe gets the queue
  and position, the headless player exits, and the plugins load once. A headless player that does
  not know the request leaves the window without plugins.
- **Budgets,** at the largest plausible size:
  - Start with 20 plugins installed: within 150 ms of today's start (to be measured and fixed as
    a number).
  - A 5,000-row list block: scroll and search within a frame (16 ms per key, with the frame).
  - A key in a plugin's mode to the redrawn screen: within a frame.
  - A watch event reaches 20 watchers within a frame.
  - Searching an index of 2,000 plugins: within a frame.
  - Playing a downloaded book of 500 files: within 50 ms of the player opening (the fixer's
    measure).
- **Audiobooks:** its current tests move with it. The live test still runs against the owner's
  server on a book nobody is listening to.

## Calls made in this document (for the owner to check)

- Native DLLs (approach 4) rather than WebAssembly. Forced by "allow everything" together with
  "never change the base".
- Anything in the plugins folder loads, and `install owner/repo` checks only the manifest and the
  API version. Follows from "allow everything"; the index alone requires attested builds.
- The Audiobooks plugin is MIT.
- Repos: `latticelabs-au/prestissimo-plugin` (template), `latticelabs-au/prestissimo-plugins` (index),
  `latticelabs-au/prestissimo-audiobooks`.
- The SDK as a git dependency on a tag of this repo; crates.io later.
- The base draws plugin screens from building blocks, with a free text block for the rest.
- No Apple token or lyrics through the plugin API.
- The marketplace lists only attested builds. On/off needs a restart.
- Plugins load in `--headless` too, so watchers work when an AI client drives the player.
- The index refreshes hourly. The app caches it for a day and fetches only when the marketplace
  opens.
- Plugin code in `%LOCALAPPDATA%`, plugin data in `%APPDATA%`.

## Left to the builder

- The serialized format across the boundary, within the two conditions above.
- How the host's plugin threads and the UI's inbox are wired, within "the UI never waits".
- The exact block types and fields, as long as the Audiobooks screens fit them.
- The SDK test kit's shape, and the conformance test's limits.
- The order of the work. A sensible one:
  1. the SDK and loader with a stand-in plugin,
  2. building blocks,
  3. the player and download services,
  4. watching and acting,
  5. Audiobooks ported,
  6. Settings and the marketplace,
  7. the template and index repos (with the owner's OK).

## Changed while building (plan 1, the host and SDK)

The plan records each change under its task. The ones that change what this document says:

- The host is a crate of its own, `prestissimo-pluginhost`, rather than modules in `crates/tui`.
  The TUI adapts each DLL plugin onto its in-process mode interface, which became
  `prestissimo-inproc` so the SDK could take the name `prestissimo-plugin`. Library and catalogue
  searches moved to `prestissimo-sources`, shared by prestissimo-mcp and the host.
- A screen says where going back leads (`Screen::back`), and the plugin hears `Event::Back`: a
  form needs a way back.
- The player service sends position events at most four a second while it plays, always, not
  only while the plugin's mode shows or it asked. Left for later.
- `Playing` has a `speed`, so a book at 2x playing on is no seek to watchers. Watchers also hear
  the plugins compiled into the player.
- A download's file has no length in seconds. A redirect is reported, not followed, since the
  plugin's headers would go with it, and a 401 fails the job: renewing a sign-in is the plugin's.
- The development loop is the plugins folder only. Pointing Prestissimo at a build folder is not
  built.
- The hand-over: a headless player refuses requests that reach it after it handed over, saying
  why. A player with a window refuses to hand over. A headless player whose loop comes to the
  request only after its pipe server stopped waiting (3 seconds) drops it, plays on and keeps the
  pipe, as the window was told. The window waits for the pipe as long as a headless player's exit
  can take (4.75 seconds); the music plays on there even if it never frees, without plugins, and
  the status line says so. A window that does not get the pipe lists the plugins in Settings as
  not running there. Apple Music's queue, place and volume cross over, and the id of the plugin
  playing, if one is. That plugin hears Quit in the headless player, as at any exit, and notes
  its place; in the window it hears `Event::PlayOn` right after Started, and plays on from there.
  No other event means play on, since Started comes at every start.
- The plugin exception's wording is in PLUGIN-EXCEPTION.md, as the plan gives it, for the owner to
  check before the SDK tag is published.

## Changed while building (plan 2, Audiobooks as a DLL plugin)

`docs/superpowers/plans/2026-12-16-audiobooks-plugin.md` records each change under its task. The
ones that change what this document says:

- Audiobooks is one MIT crate in this repo, `plugins/audiobooks` (package
  `prestissimo-audiobooks`, `audiobooks.dll`), with the Audiobookshelf client inside it as module
  `abs`. It is a workspace member until plan 3 moves it to `latticelabs-au/prestissimo-audiobooks`,
  so the workspace's tests run its tests too. Of Prestissimo's crates it uses the SDK alone.
- The base has no compiled-in plugin: `crates/audiobooks`, `crates/audiobookshelf` and the
  `audiobooks` cargo feature are gone. A plugin with the id of one the player has already is still
  skipped. The in-process mode interface stays, as the way the TUI sees each DLL plugin (and the
  tests' stand-ins): it is `crates/tui/src/inproc.rs` now, with the player's look beside it in
  `look.rs`, and `prestissimo-inproc` is gone.
- In a plugin's mode, while the player service holds what that plugin plays, the keys its screen
  leaves free are the player's: `Space`, `Left` and `Right` (the request's skips), `n` and `p`,
  `[` and `]` (speed, in tenths) and `+` and `-` (volume). The hints name those the screen has no
  action on. A plugin hears
  `PlayerEvent::Speed` and `PlayerEvent::Volume` when either changes, whoever changed it.
- The plugin's place rules (`Ours`) moved verbatim. The plugin pauses its book itself as it hears
  Quit, so a busy worker never holds the sound, and writes its place within 1.8 s. A book playing
  at Quit plays on at `PlayOn` from the server's place.
- The old sign-in (`audiobookshelf.json`) and settings (`audiobooks.json`) carry over once, read
  from beside the plugin's data folder and removed only after the host holds them. Books
  downloaded by the compiled-in plugin (`%LOCALAPPDATA%\prestissimo\audiobooks`) are not read:
  downloads go through the download service into the plugin's data folder.
- A download refused with a 401 renews the plugin's token and starts again. A second 401 before
  any bytes came with the renewed token asks to sign in again; once bytes came, that token may run
  out in turn on a long download and is renewed again. So it is when the 401 comes a minute or
  more after the renewed token was handed over: the job may have waited in the service's queue
  behind another book until the token ran out. The plugin hands the service a bearer header per
  file, and the file's address carries no token. Removing a download waits up to 2 s
  for a file the player service is still closing.
- A skip, a chapter or a seek while a book plays is reported at once: the plugin tells a jump from
  the player service's position events. A place moved while paused is reported as the book plays
  on.
- `Delete` no longer removes a download in Audiobooks: `x` does, asked first, as before.

## Changed while building (plan 3, the marketplace, the template and the index)

`docs/superpowers/plans/2026-12-16-plugin-marketplace.md` records each change under its task. The
ones that change what this document says:

- The plugin list is `market` in `prestissimo-pluginhost`. It is kept in
  `%LOCALAPPDATA%\prestissimo\plugin-index.json`; a fetch that fails gives the list kept, marked
  stale, and the marketplace says from when. An entry that is not sound is dropped as it is read
  (an id the manifest's rules refuse, an address that is not `https`, a repository off GitHub, a
  short SHA-256, an id already taken, an empty name or version), and control characters in its
  text become spaces.
- Installing checks the manifest's id, version and API against the list, and the DLL's SHA-256 as
  it arrives. Nothing is half placed: downloads go to the plugins folder's `.incoming`, an old
  DLL is renamed aside (Windows renames a loaded DLL but never overwrites or deletes one), and
  `tidy`, as the player that runs plugins starts, finishes or undoes what was cut off. A plugin
  removed while it runs leaves a `removed` file and goes at the next start.
- Installing records where a plugin came from (`source.toml` in its folder), and `update` takes
  it only from there: one installed from the list, from the list alone, while the list has it
  from the same repository; one installed by `owner/repo`, from the list when it has it from that
  repository, otherwise from that repository's latest release (whose manifest must have the
  plugin's id); one copied in by hand, from the list, when it has it from the repository its
  manifest names. The list's plugin with the same id from another repository is never an update,
  and is never installed over an installed one: it must be removed first. Installing from the
  list also checks the release manifest's `repository` against the list's. When the list cannot
  be fetched and none is kept, installing and updating by id fail, saying why: they never go
  around the list. (Review round 1: before, an update of a plugin the list lacked went to the
  repository its downloaded manifest named, with no checks, and an update matched by id alone.)
  "The same repository" is GitHub's: each list entry carries `repo_id`, GitHub's number for the
  repository, which an install from the list records, and the two are compared when both sides
  have one, so a plugin whose repository was renamed still updates from the list under its new
  address; without one, the addresses are compared. (Review round 3: before, a renamed plugin
  never updated.)
- One Prestissimo at a time changes the plugins folder: installing, updating, removing and
  `tidy` hold `<plugins>\.lock`, opened shared with nobody. A plugin folder that is a link to one
  elsewhere is never written to or emptied: removing it removes the link alone. A first install
  that fails, or is cut off, leaves no folder.
- Settings is one page, so the list kept on this PC (never the network) is asked for once, as
  Settings opens with its Plugins section, for the update marks. Browse plugins fetches it when
  the kept one is a day old. On a plugin's row `u` updates and `x` removes, asked first. The
  command line and Settings say the same sentences.
- The SDK's test kit has the conformance test, `check_rules`: each event within 50 ms; with a
  mode, a screen within 1 second of `ModeOpened`; no report of playing after `Transport(Pause)`;
  `Quit` and the plugin's drop within 2 seconds. The template's example and Audiobooks run it.
- The template's example is "Recently played": it watches what plays and lists the last 50 things
  heard in its mode. The template's release workflow also checks the id and `api = 1`, that
  `Cargo.lock` is committed and has the package at `Cargo.toml`'s version (it builds with
  `--locked`), and that the build made the DLL the manifest names. Its workflows clone with
  `git`; the one action used is GitHub's attest-build-provenance, written by GitHub in
  JavaScript, since nothing else can make an attestation.
- The index verifies each DLL's attestation with `--repo`, `--source-ref refs/tags/<tag>` and
  `--deny-self-hosted-runners`: built by the repository's own workflow, from the tag its release
  names, on GitHub's runners. It also requires an author, a description, and the repository's
  own address as the manifest's `repository`, and refuses the template's placeholders (the id
  `example`, the author `your-github-name`, its description), each with a sentence saying what
  to change (so does the template's release check, with the template as the repository's
  origin). A repository holds an id once a release of it is
  listed, and keeps it for good, recorded in the index repo's `held-ids.json` by GitHub's id for
  the repository, so an id never moves from one plugin to another, and a release that is never
  listed holds nothing. (Review round 1: before, the earliest repository whose latest release
  merely named an id held it, and only within one run.) A GitHub call that fails keeps the
  repository's entry as the last list had it; a search that fails or is incomplete stops the run
  with nothing committed. The workflow commits at least every 30 days, so GitHub never turns
  its schedule off.
- The template and the index are authored in this repo, under `templates/`, and checked here:
  the template against the SDK by path (`templates\check.ps1`), and the index script by a dry run
  against a fixture with a stub `gh`. Publishing the repos, the SDK tag and the Audiobooks repo
  waits for the owner's go-ahead (plan 3, Task 8).
