# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

Prestissimo is a native Apple Music player for Windows that runs in the terminal. It is a Rust
workspace (`crates/`), plus a Cloudflare Worker for claude.ai access (`relay/`), a Worker for the
short install link (`install-link/`) and a PowerShell installer (`install.ps1`). It builds and runs
on Windows only: PlayReady through Media Foundation, named pipes, WebView2.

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
```

PowerShell drops a bare `--` before it reaches `build.ps1`, so quote it when passing arguments to
the test binary: `.\build.ps1 test --release -p prestissimo-mcp --test wrangler_dev '--' --ignored`.
`build.ps1` also splits an argument with spaces into several, quoted or not: build first, then run
the binary in `target\release` (or `target\release\examples`) directly for such arguments.

Ignored tests, run by hand only:
- `crates/apple/tests/live.rs`, `live_browse.rs`: the live Apple Music API, need `PRESTISSIMO_USER_TOKEN`
  (or a saved sign-in). Usage notes are in each file's header (`--test-threads=1`, which to skip).
- `crates/tui/tests/e2e_real_engine.rs`: the real engine; needs the token, network and an active
  audio output. Build `prestissimo-engine` first.
- `crates/mcp/tests/wrangler_dev.rs`: the real Worker under `wrangler dev` (Node and `npm ci` in `relay/`).
- PlayReady tests in `crates/media/src/win/playready.rs` and `crates/engine/src/drm.rs`, the WebView2
  sign-in window (`crates/tui/src/login.rs`), the media overlay (`crates/tui/src/media_keys.rs`).

Other suites:
- Installer: `powershell -NoProfile -ExecutionPolicy Bypass -File tests\install.tests.ps1`. It parses
  `install.ps1` under Windows PowerShell 5.1, so `install.ps1` must stay 5.1 compatible.
- Relay Worker (in `relay/`): `npm ci`, `npm test` (vitest inside workerd), `npx tsc --noEmit`,
  `npx wrangler dev` (needs a `.dev.vars`, see `.dev.vars.example`). After editing `wrangler.jsonc`,
  run `npm run types` to regenerate `worker-configuration.d.ts`.

Running and diagnostics:
- `powershell -ExecutionPolicy Bypass -File .\install.ps1` builds and installs to
  `%LOCALAPPDATA%\Programs\prestissimo`; `-NoBuild` installs what is already in `target\release`.
- `PRESTISSIMO_DEMO=1` (or `--features demo` on `prestissimo-tui`) runs a generated 50,000-song library.
- `prestissimo-engine play <song id | ra. id | search terms> --seconds 20`, `prestissimo-engine devices`.
- `PRESTISSIMO_TRACE=1` gives millisecond-stamped engine traces.

## Architecture

Four executables, all built into `target\release` and expected to sit in one folder:

- **`prestissimo`** (`crates/tui`): the ratatui TUI. Subcommands `setup`, `connect` and `signin`
  branch off in `main.rs`, and `prestissimo <plugin id>` (for example `audiobooks`) starts on a
  plugin's screen. `--headless` is the same player with no terminal, started by
  the MCP server when no player runs; remote control is all it has, and it exits after 15 idle minutes.
- **`prestissimo-engine`** (`crates/engine`): the playback process. The TUI drives
  `prestissimo-engine serve` over stdin/stdout, one JSON object per line (`prestissimo_protocol::Command`
  in, `Event` out, stderr is free-form logging). It is a separate process because Windows' PlayReady
  stack starts a display-polling watchdog thread that lives until its process exits, so the engine
  exits after `PRESTISSIMO_ENGINE_IDLE_SECS` (default 600) with nothing playing, and after a fatal
  error (sign-in refused or missing, PlayReady unavailable). Speed comes from `Prefetch` and `Warm`
  commands and from building the next track paused so the handover at a track's end is near gapless.
- **`prestissimo-mcp`** (`crates/mcp`): the stdio MCP server for local AI clients. Player and queue
  operations go to the running player over the named pipe `\\.\pipe\prestissimo-control-<user>`
  (`prestissimo_protocol::control`). Searches never go through the player: it opens `library.db`
  read-only per call and asks Apple directly. It starts `prestissimo --headless` when needed
  (`PRESTISSIMO_PLAYER` overrides where it looks). There is no lyrics tool, on purpose.
- **`prestissimo-relay`** (`crates/mcp/src/bin`, `crates/mcp/src/relay`): the PC end of claude.ai
  access. It holds an outbound WebSocket to the user's own Worker (`relay/`) and answers each message
  with the same handler the stdio server uses (`crates/mcp/src/dispatch.rs`). `tests/parity.rs`
  requires stdio and relay answers to be identical. The wire contract in `docs/remote-mcp.md` is fixed;
  the Worker and the PC side change together.

Library crates:

- `prestissimo-protocol`: the engine protocol (`lib.rs`) and the control-pipe protocol (`control.rs`).
  This is the contract between tui, engine and mcp; change both ends in the same commit.
- `prestissimo-apple`: Apple Music over HTTP (music.apple.com's web endpoints and the web player's
  public developer token): catalogue, library, pages and shelves, radio, lyrics (TTML), the stream
  source and the license endpoint.
- `prestissimo-library`: the local SQLite mirror of the user's library (bundled rusqlite, FTS5 over
  folded text, WAL so the UI reads while a background sync writes). Browse and search never wait
  on the network.
- `prestissimo-media`: fMP4 and CENC parsing plus Windows PlayReady and a protected Media Foundation
  source. Vendored from snowlark under MPL-2.0; the four files listed in `crates/media/NOTICE.md`
  stay unmodified. The rest of the repo is AGPL-3.0-only.

Plugins (the player is a harness; Apple Music is its built-in source):

- `prestissimo-inproc` (`crates/inproc`): the TUI's in-process mode interface, for plugins compiled
  into the player (`Plugin` trait, `Mailbox` from a plugin's threads, transport `Command`s, `look`
  drawing kit shared with the player). Its crate docs state
  the rules: the player has modes (Apple Music's, then one per plugin, `0` to the next), each a
  whole screen of its own under the player's top row; switching modes never changes what is
  heard; one source plays at a time (a plugin that starts playing pauses Apple Music, and any
  Apple Music Play or Resume sent to the engine first pauses the plugin playing, in `App::send`);
  media keys, the media overlay and AI transport reach the source that last started playing.
- The player's side is `crates/tui/src/plugins.rs` (tests in `plugins_tests.rs`, with a stand-in
  plugin). The player names no plugin: `main.rs` registers them, each behind a cargo feature
  (`audiobooks`, on by default); `--no-default-features` builds the bare player.
- `prestissimo-audiobooks` (`crates/audiobooks`): the Audiobooks plugin. Screens in `lib.rs` and
  `ui.rs`; all network and audio on its worker thread (`worker.rs`), which reports the place as
  Audiobookshelf listening sessions (that is what Prologue reads back). Its live test is ignored
  by default and needs `PRESTISSIMO_ABS_SERVER`, `_USER`, `_PASSWORD` and `_BOOK`.
- `prestissimo-audiobookshelf` (`crates/audiobookshelf`): blocking Audiobookshelf client (sign-in
  with refresh-token rotation, books, places, listening sessions; credentials file readable only by
  the user). `prestissimo-bookplayer` (`crates/bookplayer`): Media Foundation decoding, a Sonic port
  for pitch-kept speed, WASAPI output; `examples/probe.rs` opens any path or URL and times it.

Inside the TUI:

- `App<C: Catalog, E: EngineLink>` is generic so tests run it with `FakeCatalog` and `RecordingEngine`
  on ratatui's `TestBackend` (`crates/tui/tests/ui.rs`, 50,000 songs, wall-clock budgets). Production
  uses the real catalogue and `ProcessEngine`.
- `app.rs` pulls in `actions`, `pages`, `search`, `settings` and `plugins` as child modules via
  `#[path]`; most have a `*_ui.rs` file for their drawing.
- The event loop sleeps until a key, a resize, an engine event or an inbox update (background
  threads such as `browse_worker` and `online` post to the inbox via a `Notifier`). It ticks at 4 Hz
  only while a song plays, redraws only on change and draws only visible rows. The UI thread never
  waits on the network, and idle CPU is 0%: do not add polling timers.

User data: `%APPDATA%\prestissimo\` holds `user-token.txt` (readable only by the user's account;
`PRESTISSIMO_USER_TOKEN` overrides it), `relay.json` and the Audiobooks plugin's
`audiobookshelf.json` and `audiobooks.json`. `%LOCALAPPDATA%\prestissimo\` holds `library.db`,
`headless.log`, `relay.log` and `audiobooks\` (downloaded books, one folder per book).

## Conventions

- Speed is the product. The README publishes measured latencies, and tests assert wall-clock budgets
  against a 50,000-song library. Keep that pattern for anything on a hot path. Budget tests in
  `prestissimo-mcp` take `budget_lock()` so they never share the CPU with another heavy test.
- The Apple user token is never printed, logged or returned. Lyrics never reach AI clients or the
  relay. Live tests print counts and field presence only. Relay logs never hold message bodies,
  tool arguments or secrets.
- `docs/parity.md` is the feature checklist against music.apple.com (have, todo, n/a); update it when
  a feature lands. The README's Keys section lists every key; keep it in sync with the TUI.
  `docs/radio.md` records how Apple serves radio.
- Prose in the README, docs, comments and commit messages is plain, short sentences that describe
  behaviour from the user's side, with no em dashes. Commit subjects follow the same style, for
  example "Audiobooks from Audiobookshelf, in step with Prologue".
