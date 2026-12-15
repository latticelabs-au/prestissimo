# Audiobooks as a DLL plugin (plan 2 of 3) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking. In this repo the owner's standing rule replaces the per-task agent loop with a Workflow: implement, then a separate Opus FIND, FIX and fresh VERIFY per task.

**Goal:** Audiobooks becomes a DLL plugin made as anyone's would be: screens from building blocks, books through the player service, downloads through the download service, the sign-in as a host secret, and the place rules exactly as they are. The player keeps no compiled-in plugin.

**Architecture:**
- One MIT crate, `plugins/audiobooks` (package `prestissimo-audiobooks`, lib `audiobooks`, `cdylib` and `rlib`), holds the Audiobookshelf client (module `abs`) and the plugin. It depends on the SDK by path, and stays a workspace member until plan 3 moves it to its own repo.
- `Plugin::event` hands each event to a worker thread and returns (only `Quit` waits, at most 1.8 s). The worker owns all state; network calls run on short threads, as today.
- Places, pauses, stops and the end come from `Event::Player`. The base gains in-mode player keys and two `PlayerEvent`s (speed, volume).
- **Part A** (Tasks 1 to 9) ports the plugin with its tests beside the compiled-in one. **Part B** (Tasks 10 to 13) removes that, folds `prestissimo-inproc` into the TUI, updates the docs and installs the DLL on this PC.

**Tech Stack:** Rust (MSVC, x86-64); the SDK; `ureq` 3, `rustls`, `serde_json`, `anyhow`; in tests, the Audiobookshelf fake and `TestHost`.

**Spec:** `docs/superpowers/specs/2026-12-15-plugin-system-design.md` with its "Changed while building". Plan 1 as built: `docs/superpowers/plans/2026-12-15-plugin-host.md`. The API as built: `docs/plugins.md`.

## Global Constraints

- Windows x86-64, MSVC. Run every build and test from the repo root as `powershell -NoProfile -File .\build.ps1 <args> > $env:TEMP\prs-<name>.txt 2>&1` and read the file. Steps give `<args>` and `<name>`. Quote `'--'` before test-binary arguments.
- Rerun alone before counting as failures: `setup::tests::budget_codex_edit_of_a_1mb_config_under_100ms`, the library's big_library and read_only budgets, the 50k tests in `crates/tui/tests/ui.rs`, the `dll_plugins` flood test, and this plan's budgets.
- The place rules of `crates/audiobooks/src/worker.rs` stay exactly: a playing session always reports; a paused one writes only when the server's place is ours (`Ours`); a newer place set elsewhere wins. `Ours` and its tests move verbatim.
- The UI thread never calls into plugin code. Idle CPU stays 0%: the worker sleeps on its channel, and position events drive reports, never a timer. Budgets at 5,000 books and 500 files a book.
- No secret in a log, a screen, a Debug form or an error: the password, tokens, API keys, track and file addresses.
- Live tests stay `#[ignore]` and run only on a book nobody is listening to.
- `plugins/audiobooks` is MIT with its own `LICENSE`, and depends on nothing AGPL, dev-dependencies included.
- Prose: plain short sentences, no em dashes. Commit subjects are plain sentences, with no "Co-Authored-By" and no mention of Claude or AI. Never push, tag, or create repos or releases. No `reset --hard`, force or stash. Do not touch `C:\Users\me\src\prs-modes-scratch`.

## Review Focus

1. **A place written where it does not belong:** over a newer place set elsewhere (at Quit, a stop, a resume after a long pause), or from a stopped book's late events onto the next book. Tests in Task 7.
2. **The event thread waits on the network:** a hanging server holds up events, or Quit outlasts the host's 2 s. Tests in Tasks 6 and 7.
3. **The sign-in carry-over runs twice, loses the sign-in, or removes the old file before the secret is kept.** Tests in Task 5.
4. **A secret leaks** into the plugins log, a screen or a Debug form. Tests in Tasks 6 and 8.
5. **A download's sign-in runs out partway:** the job fails for good on a 401, or retries without end. Test in Task 8.

---

## Part A: the port, up to a working plugin with its tests

### Task 1: Leftovers from plan 1

**Files:**
- Modify: `crates/tui/src/plugins_dll.rs`; `crates/tui/src/main.rs` (`add_all_plugins` passes `handed` on, in the demo path and the normal one; the separate `take_handed_over` calls go); `crates/tui/tests/hand_over.rs` (`window()`); `CLAUDE.md`.

**Interfaces:**
- `pub fn start_window_plugins<C: Catalog, E: EngineLink>(app: &mut App<C, E>, notifier: &Notifier, places: &PluginPlaces, compiled_in: &[String], runs: Runs, start_on: Option<&str>, handed: Option<crate::control::HandedOver>)`, in this order: `add_dll_plugins`, `App::take_handed_over` (so `PlayOn` comes right after `Started`), `open_plugin_by_id`, the note.

- [x] **Step 1: Write the failing test** in `hand_over.rs`: `a_window_started_in_a_plugins_mode_hears_play_on_before_its_mode_opens`, as `a_plugin_playing_in_the_headless_player_hears_play_on_in_the_window` with `start_on: Some("fixture")`. In the window's lines of the stand-in's log: `started`, then `play_on`, then `mode_opened`, each once.
- [x] **Step 2:** Run `test --release -p prestissimo-tui --test hand_over` (`prs-handover`). Expected: FAIL.
- [x] **Step 3:** Implement. In `CLAUDE.md`, "The rest of the repo is AGPL-3.0-only." becomes "The rest of the repo is AGPL-3.0-only with the plugin exception (`PLUGIN-EXCEPTION.md`), except the MIT crates, each with its own `LICENSE`: the SDK (`crates/plugin`) and the stand-in plugin (`crates/plugin-fixture`)."
- [x] **Step 4:** Run the same, then `test --release -p prestissimo-tui` (`prs-tui`). Expected: PASS.
- [x] **Step 5:** Commit: "A plugin told to play on hears it before its start mode opens".

### Task 2: The test kit answers some calls and waits for calls

**Files:** Modify `crates/plugin/src/testkit.rs` and the test kit paragraph of `docs/plugins.md`. Test: `crates/plugin/tests/testkit.rs`.

**Interfaces:**
- `TestHost::answer_some(&self, f: impl Fn(&HostCall) -> Option<HostAnswer> + Send + Sync + 'static)`: `None` gives the default answer, settings and secrets kept.
- `TestHost::wait_until(&self, limit: Duration, done: impl Fn(&[HostCall]) -> bool) -> bool`: wakes on each recorded call (a `Condvar`, never a sleep loop); false at the limit.

- [x] **Step 1: Write the failing tests:**
  - `an_answer_for_some_calls_keeps_the_defaults_for_the_rest`: `Play` refused, while a secret set is still read back.
  - `waiting_wakes_on_the_call_and_gives_up_at_its_limit`: a `notice` from a thread after 50 ms is seen within 200 ms; a condition never met is false after 100 to 150 ms.
- [x] **Step 2:** Run `test --release -p prestissimo-plugin --all-features` (`prs-sdk`). Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run the same. Expected: PASS.
- [x] **Step 5:** Commit: "The SDK test kit answers some calls and waits for calls".

### Task 3: The player keys in a plugin's mode, and speed and volume events

Any book-like plugin needs these keys, and Left and Right cannot be actions.

**Files:**
- Modify: `crates/plugin/src/types.rs`: `PlayerEvent::Speed { speed: f64 }`, `PlayerEvent::Volume { volume: u8 }`.
- Modify: `crates/pluginhost/src/player.rs`: each change of speed or volume, by `command` or `transport`, is told to the holder once, clamped.
- Modify: `crates/tui/src/plugins_dll.rs`: in `DllPlugin::key`, a key the view ignored (`KeyOutcome::Ignored`) goes to the service while it plays for this plugin: Space `PlayPause` (not on a repeat), Left `Back`, Right `Forward`, `n` `Next`, `p` `Previous`, `[` and `]` the speed by 0.1 (tenths, 0.5 to 3.0, through `command(index, PlayerCommand::Speed)`), `+` or `=` and `-` or `_` the volume by 5.
- Modify: `crates/tui/src/blocks_ui.rs`: `NowLine` gains `chapters: bool`; with a now line, the hints add `Space pause` (or `play`), `←/→ skip`, `n/p chapter` (with chapters), `[ ] speed`, `+/- volume`.
- Modify: `docs/plugins.md`, the SDK's crate docs.

- [x] **Step 1: Write the failing tests:**
  - `every_type_round_trips_as_json` (boundary.rs) gains both variants.
  - `speed_and_volume_changes_send_their_events_whoever_made_them` (pluginhost player.rs): `Speed(1.5)` by command and `Volume(40)` by transport are told; `Speed(1.5)` again is not; `Speed(9.0)` is told as 3.0.
  - `in_a_plugins_mode_the_player_keys_reach_its_book_when_the_screen_does_not_use_them` (dll_plugins.rs): the stand-in plays a WAV with `p`; Space pauses, Right moves on 30 s, `]` gives 1.1 (the stand-in logs the `speed` event); `p` stays the stand-in's action.
  - `the_hints_name_the_player_keys_while_the_service_plays_for_the_plugin` (blocks_tests.rs).
- [x] **Step 2:** Run `test --release -p prestissimo-plugin --all-features` (`prs-sdk`), `-p prestissimo-pluginhost --test player` (`prs-player`), `-p prestissimo-tui --test dll_plugins` (`prs-dll`), `-p prestissimo-tui --lib blocks` (`prs-blocks`). Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run all four. Expected: PASS.
- [x] **Step 5:** Commit: "Books played for a plugin answer the player keys in its mode, and it hears speed and volume".

**Deviations:**
- The stand-in's `p` gives its track a length from a new setting `length` (none when unset, as before). Without a length the player service cannot seek, so Right would do nothing and the test could not see the skip.
- The keys go to the service only while it holds what this plugin plays (playing or paused), so Space also plays a paused book on. A held Space toggles nothing; the other keys repeat.
- The hints name the player's keys after the actions, from the now line the mode draws (not only when it has room to show). `n/p chapter` shows only for a book with chapters.
- The README's Plugins section names the player's keys in a plugin's mode, as CLAUDE.md keeps the README's keys in sync with the TUI. The pluginhost test that said "Speed and volume have no event" now says where their events are tested.
- Fixed in the review (round 1): the hints leave out a player key the screen has an action on (`Space`, `n/p chapter`, `[ ] speed`, `+/- volume`), as that key stays the plugin's: the stand-in's `p` plays, so `n/p chapter` named a key that never went to a chapter. `docs/plugins.md` says so. Test: `the_hints_name_the_player_keys_while_the_service_plays_for_the_plugin`.

### Task 4: The plugin crate, with the Audiobookshelf client moved in

**Files:**
- Modify: `crates/audiobooks/Cargo.toml` (package renamed `prestissimo-audiobooks-builtin` until Task 10) and `crates/tui/Cargo.toml` (`prestissimo-audiobooks = { path = "../audiobooks", package = "prestissimo-audiobooks-builtin", optional = true }`, so no code changes).
- Create: `plugins/audiobooks/Cargo.toml`: package `prestissimo-audiobooks`, `version = "1.0.0"`, `edition = "2021"`, `license = "MIT"`, `publish = false`, `repository = "https://github.com/latticelabs-au/prestissimo-audiobooks"`; `[lib] name = "audiobooks"`, `crate-type = ["cdylib", "rlib"]` (the DLL is `audiobooks.dll`); `prestissimo-plugin = { path = "../../crates/plugin" }` and the client's own dependencies; the SDK with `testkit` as a dev-dependency.
- Create: `plugins/audiobooks/LICENSE` (MIT, Lattice Labs); `manifest.toml`: `id = "audiobooks"`, `name = "Audiobooks"`, `version = "1.0.0"`, `api = 1`, `author = "latticelabs-au"`, `description = "Audiobooks from Audiobookshelf, in step with Prologue"`, the repository above, `mode = true`.
- Copy (the old crates stay until Task 10): `crates/audiobookshelf/src/{client,credentials,error,models,util,wire}.rs` to `src/abs/` (`mod.rs` from its `lib.rs`); `tests/{client,store}.rs` and `tests/support/mod.rs` to `plugins/audiobooks/tests/`.
- In the copy, drop what the host does now: `download_file`, `part_path`, `resume_note_path`, the download agent, `CredentialStore::{default_location, save, is_private}` and `private_file.rs`. Add `Client::access_token(&self) -> anyhow::Result<String>` (renewed first under 10 minutes left, as `track_url` does) and `Client::file_url(&self, item_id: &str, ino: &str) -> String` (`<server>/api/items/<item>/file/<ino>`).
- Create: `src/lib.rs` with `pub mod abs;`. Modify: root `Cargo.toml` members.

- [x] **Step 1: Write the failing tests:** `tests/client.rs` as it is, through `audiobooks::abs`, plus `an_access_token_is_renewed_near_its_expiry_and_a_file_url_carries_none`; `tests/store.rs`: `a_damaged_file_is_an_error_that_does_not_quote_it` and `credentials_round_trip_as_json_and_load_from_a_file`. The saving tests leave: the host's storage tests keep secrets owner-only.
- [x] **Step 2:** Run `test --release -p prestissimo-audiobooks` (`prs-ab`). Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run the same, then `test --release -p prestissimo-audiobooks-builtin -p prestissimo-audiobookshelf -p prestissimo-tui` (`prs-ab-old`). Expected: PASS.
- [x] **Step 5:** Commit: "Audiobooks plugin: a crate of its own, with the Audiobookshelf client moved in".

**Deviations:**
- `tests/client.rs` used `CredentialStore::save` in four places (the sign-in keeps no password, the first call renews and the rotation is kept). With `save` gone, those tests keep the credentials' JSON form in the file with a small `save` helper of their own; what they check is unchanged.
- `CredentialStore::delete` stays with `at`, `path` and `load`: the carry-over removes the old file once the secret is kept.
- `CLIENT_VERSION` is the plugin's version now (1.0.0), sent as the session's client version and in the user agent.

### Task 5: The place rules, settings and the one-time carry-over

**Files:**
- Create: `src/places.rs`: `Ours`, `elsewhere`, `note_ours`, `newer_place_elsewhere` and their three tests, copied verbatim from `crates/audiobooks/src/worker.rs`. (The chapter rules and their test are the player service's since plan 1.)
- Create: `src/settings.rs`: `Settings { speed: f64, volume: u8, device_id: String }` over host settings (keys `speed`, `volume`, `device_id`); `Settings::load(host: &Host) -> Settings` (a device id made once); `Settings::save(&self, host: &Host)`; `clamp_speed`, `DEFAULT_SPEED` 1.0, `DEFAULT_VOLUME` 80, `MIN_SPEED` 0.5, `MAX_SPEED` 3.0.
- Create: `src/carry_over.rs`: `pub fn carry_over(host: &Host)` (public for `tests/carry_over.rs`; the worker calls it at `Started`).

**Interfaces:**
- The old files are found beside the data folder, never through `%APPDATA%`: when `host.data_dir()` ends in `plugin-data\audiobooks`, the folder two up is the old `%APPDATA%\prestissimo`. A test host with another data folder never reads the PC's real files.
- With no `credentials` secret: `audiobookshelf.json` there (`CredentialStore::at(..).load()`) is kept as the secret `credentials` (`Credentials::to_json`), read back, and only then removed (the refresh token rotates, so a second copy only goes stale). A file that does not read stays; the log says so without quoting it.
- With no `device_id` setting: `audiobooks.json` there gives `speed`, `volume` and `device_id`, then is removed.
- Each logs once: `Carried over the Audiobookshelf sign-in.`, `Carried over the speed, volume and device id.` With the secret or the setting there, nothing old is read.

- [x] **Step 1: Write the failing tests:**
  - `settings_round_trip_with_a_device_id_made_once`, `speeds_are_tenths_within_the_players_range` (ported, through `TestHost`).
  - `the_old_sign_in_and_settings_carry_over_once_and_the_old_files_go` (a temp `prestissimo\plugin-data\audiobooks` as `DataDir`; a second run reads nothing).
  - `a_secret_that_could_not_be_kept_leaves_the_old_file` (`SetSecret` refused).
  - `a_damaged_old_file_is_left_and_never_quoted`; `a_test_host_with_another_data_folder_never_reads_the_old_files`.
- [x] **Step 2:** Run `test --release -p prestissimo-audiobooks` (`prs-ab`). Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run the same. Expected: PASS, the three `Ours` tests unchanged.
- [x] **Step 5:** Commit: "Audiobooks plugin: the place rules, its settings, and the old sign-in carried over once".

**Deviations:**
- The two settings tests stay unit tests in `src/settings.rs`, through `TestHost`; the speeds test also loads a speed and a volume kept out of range by hand. The carry-over tests are `tests/carry_over.rs`.
- The old settings are read back too: the old file goes only once the host holds the carried device id. A damaged old settings file stays, and the log says so. A carried speed is put in tenths within 0.5 to 3.0, and the volume at most 100.
- `carry_over` exports `CREDENTIALS`, the secret's key, for the worker. `ID` is in `lib.rs` from this task on. Until the worker uses them (Task 6 and 7), `places` and `settings` carry `#[allow(dead_code)]`.
- `Settings::load` makes a device id when none is kept, so the worker runs `carry_over` before it (Task 6).

### Task 6: Screens as building blocks, on the plugin's worker

**Files:** Create `src/lib.rs` (the plugin), `src/worker.rs` (sign-in, library, pages, questions, notices), `src/screens.rs` (state to `Screen`; `hours` and `megabytes` from `ui.rs`). Test: `tests/screens.rs`.

**Interfaces:**
- `pub const ID: &str = "audiobooks";` `pub struct Config { pub report_every: Duration, pub recheck_after: Duration, pub quit_limit: Duration }`; `Config::standard()` is 15 s, 60 s (the old `REPORT_EVERY`, `RECHECK_AFTER`) and 1.8 s.
- `pub struct Audiobooks`; `pub fn with_config(host: Host, config: Config) -> Audiobooks` starts thread `audiobooks`; `Plugin::new` is `with_config(host, Config::standard())`; `export!(Audiobooks);`.
- `pub(crate) struct Shared { epoch: AtomicU64, other_started_ms: AtomicU64 }`. `Plugin::event` sends `Work::Event { event, epoch }` and returns; a play intent (Enter on a chapter, `P`) raises `epoch` first. `Quit` waits up to `quit_limit` for `Work::Quit(done)`. `Watch` is not passed on: another source starting to play raises `other_started_ms`.
- `Started`: settings, `carry_over`, `watch(true)`, `downloads()`; no network. The first `ModeOpened`: the `credentials` secret's sign-in, then the library (as `Restore`); later ones reload. `Client::on_renewed` keeps a rotated token with `set_secret`.
- Sign-in: `Body::Form` id `sign-in`, title "Sign in to Audiobookshelf", fields `server`, `username`, `password` (secret), submit "Sign in", `busy` while it runs, `message` the failure or the old line about the password, with the old checks.
- Library: header `<username> · <server's host>`; `Body::List` id `library`, `Search::Local`. "Continue Listening" rows are `c/<book id>` with `search: Some("")`, so a search shows each book once; "All Books" rows are `<book id>`, by title, searching title, authors, narrators and series. `detail` is the old status after the download mark (`↓`, `↓ waiting`, `↓ stopped`, `↓ downloading`); `mark` is `▶` on the book playing. Actions `P play` (on row), `r refresh`, `X sign out`.
- A book's page: `Body::Page` with the old byline, state line and download line (naming `x` for Delete), and list `book/<id>` of chapters (`detail` the length; `mark` `▶` and `cursor` at the place). Actions `P play` or `resume`; `D` download, stop or remove; `x remove` while something is here. `back: Some("library")`.
- Questions through `Host::ask` (`sign-out`, `remove`). Losing the sign-in forgets one left open, so a late yes does nothing.

- [x] **Step 1: Write the failing tests** (fake server, `TestHost`, `with_config`):
  - `nothing_reaches_the_network_before_the_mode_opens`.
  - `signing_in_keeps_the_sign_in_and_never_the_password`: the password is in no `Show`, `Log`, secret or Debug form (Review Focus 4).
  - `the_library_lists_continue_listening_first_with_places_and_searches_each_book_once`; `a_books_page_shows_its_chapters_place_and_download_line`.
  - `signing_out_is_asked_first`; `an_answer_after_the_sign_in_was_lost_does_nothing`.
  - `events_return_at_once_while_the_server_hangs` (Review Focus 2): 1,000 events each within 1 ms, the worst printed.
  - `a_library_of_5000_books_is_published_within_a_frame`: built and shown through the boundary, the worst of 20 under 16 ms.
- [x] **Step 2:** Run `test --release -p prestissimo-audiobooks --test screens` (`prs-ab-screens`). Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run the same, then `-p prestissimo-audiobooks` (`prs-ab`). Expected: PASS.
- [x] **Step 5:** Commit: "Audiobooks plugin: its screens as building blocks, on a worker of its own".

**Deviations:**
- `Started` runs `carry_over` before the settings load: `Settings::load` makes a device id when none is kept, which would stop the old settings from carrying over. `downloads()` comes with the download view (Task 8).
- The start, the library while it loads and a page while its book is read are one line of text ("Signing in...", "Loading your books...", "Opening the book..."), as before; the loading library keeps `r` and `X`. Screens are shown only while the mode is open, and the mode opening shows the current one.
- A page's download line is its `info`, and its state line its `status`. Prestissimo draws info above the status, so the download line now comes before the state line.
- `screens` is public (`Shelf`, `library`, `book_page`, `sign_in`, `hours`, `megabytes`, `clock`), so the budget test builds and shows the library itself. `Shelf` makes each row's text, status and search words once as the library loads, so a library shown again only copies them (the worst of 20 went from about 15 ms to about 9 ms with the file's other tests running). The worst of 20 is taken after one untimed pass, which also pays for the allocator's first growth while the other tests start beside it.
- Another source "starting to play" is noted only when it goes from not playing to playing: a song changing in Apple Music while it plays is no start.
- A sign-in that could not be kept says "Signed in, but the sign-in could not be kept: you will be asked again next time." (the old notice said saved).
- Dropped without a `Quit` (a test's plugin), the plugin sends its worker a `Quit` and does not wait.
- Fixed in the review (round 1): `kit::config` said it shortened the quit limit; it says what it is, the standard timings.

### Task 7: Books play through the player service, by the place rules

**Files:** Modify `src/worker.rs`; create `src/playback.rs`. The fake gains `session_delay: Option<Duration>` and a place moved "from the phone" (another time, a newer `lastUpdate`). Test: `tests/playback.rs`.

**Interfaces:**
- `Playback` keeps the old fields, plus `rechecking`.
- Playing (`P`, Enter on a chapter, `PlayOn`): `finish_playback(false)`, then `client.play(book, device_id)`. Overtaken meanwhile (a later play intent, or `other_started_ms` after the ask), the session closes without a report. Otherwise `Host::play(PlayRequest { tracks, at, speed, volume, chapters, back_secs: 15.0, forward_secs: 30.0, title, author })`, each track a `session_track_url` with its `start_offset` and `duration` until Task 8; `at`, `Ours::opened` and the baseline as before.
- The plugin stops its own book (`PlayerCommand::Stop`) before playing another, never leaving it to `Host::play`. Until the `Stopped` of each `Stop` the service took arrives, the player's events belong to the book stopped and are dropped.
- `Playing { at }`: as the old `player_event`. After a pause of `recheck_after` or more that the base ended (Space, a media key, an AI client), `rechecking` holds reports while a short thread reads the server's place; moved elsewhere, the plugin seeks there, adopts it and clears `dirty`. A lost session opens a new one. `P` on its own paused book checks first, as the old `resume`.
- `Position { at }`: a report once `report_every` has passed, while playing and not rechecking.
- `Paused { at }`: the old `pause` (count, report, `note_server_time`), whoever paused it; the session stays open.
- `Stopped`: `finish_playback(false)`. `Ended`: `finish_playback(true)`, "Finished <title>.". `Error { fatal: true }`: `lost`. `Speed`, `Volume`: kept for the next book.
- `Quit`: `Plugin::event` itself pauses at once (`PlayerCommand::Pause`), so a busy worker never holds the sound; the worker then runs the old `quit` within `quit_limit`. While playing, the setting `play_on` keeps the book's id; any other Quit removes it. `PlayOn` plays that book from the server's place.
- Reports take the place from `Host::position`. The plugin never calls `report_playing`.

- [x] **Step 1: Write the failing tests.** `answer_some` answers `Play`, `Player` and `Position` as a player would; the test sends the player's events.
  - `playing_sends_the_books_tracks_chapters_skips_speed_and_place`.
  - `a_playing_book_reports_each_report_interval_from_position_events` (200 ms).
  - `a_pause_from_anywhere_reports_the_place_and_keeps_the_session`.
  - `quitting_while_playing_always_writes_the_place`.
  - `quitting_while_paused_writes_only_when_the_servers_place_is_ours`: moved on by the phone, the session closes without a report (Review Focus 1).
  - `a_book_stopped_by_another_plugin_closes_by_the_same_rules`.
  - `a_resume_after_a_long_pause_moves_to_a_newer_place_elsewhere_before_any_report` (Review Focus 1).
  - `events_of_a_stopped_book_never_reach_the_next_one`: book A's `Position` and `Stopped` arrive after book B's `Play`; no sync of B holds A's place, and B stays open (Review Focus 1).
  - `a_finished_book_closes_at_its_end`.
  - `a_play_overtaken_while_its_session_opens_never_starts` (a second `P`, or Apple Music's `Watch`, during `session_delay`).
  - `quit_returns_within_its_limit_with_a_server_that_never_answers` (Review Focus 2).
  - `speed_and_volume_heard_from_the_player_are_kept_for_the_next_book`; `a_book_playing_at_quit_plays_on_after_play_on_from_the_servers_place`; `a_lost_session_opens_a_new_one_when_the_book_plays_on`.
- [x] **Step 2:** Run `test --release -p prestissimo-audiobooks --test playback` (`prs-ab-play`). Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run the same, then `-p prestissimo-audiobooks` (`prs-ab`). Expected: PASS.
- [x] **Step 5:** Commit: "Audiobooks plugin: books play through the player service, by the same place rules".

**Deviations:**
- `Playback` drops what the player service holds now (`player`, `chapters`, `author`) and gains `rechecking`, `generation` (what short threads bring back is for this playback only) and `sent`: the place the last report sent. A place moved from it while paused (a skip with the player's keys, which the plugin hears nothing of) counts as a move to report (`dirty`), so the paused rules apply to it, as they did to the old plugin's own skips. `local` comes with downloads (Task 8).
- A session that closes while the server's place is still being read after a long pause is not taken as playing: it writes only when the server's place is ours (in `finish_playback` and at Quit). "Rechecking holds reports" covers closing too.
- `Work::Event` carries when the event was handed over (`at_ms`), and a play is overtaken by another source that started after that, not after the worker got to it: a source started while the worker was busy is newer than the press.
- `P` on the book playing (or opening) does nothing; Enter on a chapter plays the book from there as before (its session closes by the rules and a new one opens).
- The fake gains, besides `session_delay` and the place moved from the phone: sessions of their own that start at the user's place (`fresh_sessions`), reports and closes that move the place, `lose_sessions`, and `hang`.
- `events_return_at_once_while_the_server_hangs` (Task 6) ends with Quit returning within its limit while a play holds the worker up on the server, rather than a page opening afterwards: plays wait on the server on the worker, as they did in the old worker.
- Fixed in the review (round 1):
  - A skip, a chapter or a seek while a book plays is reported at once, as the old worker's `seek` did, rather than up to 15 s later. The player service does the seek now, so the plugin tells it from the position events: a place 2 s or more (the watchers' `SEEK_SLACK`) from where playing on would have put it is a jump. Playing on is measured by when each event was handed over (`Work::Event`'s `at_ms`), not by when the worker got to it, so position events queued behind a slow report are never taken for jumps (which would report back to back). A place moved while paused is still held to the paused rules, and is reported as the book plays on (Space, a media key, an AI client, or `P`), unless that waits on the server's place after a long pause. Tests: `a_skip_while_playing_is_reported_at_once`, `a_skip_while_paused_is_reported_as_the_book_plays_on`, `a_worker_held_up_on_the_server_never_takes_playing_on_for_a_skip` (a 3 s report while 4 s of position events queue: one report).
  - A Stop the service refused while the plugin held a book counts as a stop whose `Stopped` is on the way: the service had let the book go to another plugin, whose play said `Stopped` to this one. Before, that late `Stopped` could close the next book with the old book's place. Test: `a_stopped_book_heard_late_never_closes_the_next_one_when_another_plugin_took_the_player`.
  - The page of the book playing follows it again, as the old one did from `Update::Now`: it is shown again when what it says of the place changes (the chapter marked, or the status line's minute), never for each position event. `screens::page_place` is what the page says of a place. Test: `the_page_of_the_book_playing_follows_its_chapter_and_time_left`.

### Task 8: Downloads through the download service

**Files:** Modify `src/worker.rs`; create `src/downloads.rs` (`DownloadsView`, `job()`, `tracks()`, `ino_of`, `local_name`). Test: `tests/downloads.rs`.

**Interfaces:**
- `D`: a whole download asks `remove`; one under way or waiting stops; otherwise, on a short thread, `Client::book` and `Client::access_token`, then `Host::download(DownloadJob { id: <book id>, files })`, each `DownloadFile { id: <ino>, url: file_url(..), headers: [("Authorization", "Bearer <token>")], size, name: local_name(file) }`. Each file's length in seconds goes in the setting `lengths`.
- The view: `Host::downloads()` at start, then `Event::Download`. `Progress` changes the page's line only; the library shows `↓ downloading` without a percentage, so 5,000 books are never sent four times a second.
- `Failed` with a 401: the token renewed and the job started again, once per start; a second 401 says "Sign in again." and goes to the sign-in (Review Focus 5). Other failures: "The download stopped: <message>".
- `tracks(session, local: impl Fn(&str) -> Option<PathBuf>, remote: impl Fn(u32) -> String) -> (Vec<TrackSpec>, bool)`: from this PC when `Host::local_file(<book id>, <ino>)` gives a path and its kept length is the session's within 1 s; a file replaced on the server since streams.
- Removing, answered yes: a book playing from its files gets `PlayerCommand::Stop` first, then `remove_download`; one that streams plays on.

- [x] **Step 1: Write the failing tests:**
  - `d_downloads_a_book_with_its_sign_in_header_and_d_again_stops_it`; `the_library_and_the_page_show_whole_partial_waiting_and_downloading`.
  - `a_download_refused_as_not_signed_in_renews_once_then_asks_to_sign_in` (Review Focus 5).
  - `a_downloaded_book_plays_from_this_pc_and_the_server_still_holds_the_session`; `a_file_replaced_on_the_server_since_streams`.
  - `removing_the_download_of_the_book_playing_from_it_stops_it_first_and_one_that_streams_plays_on`.
  - `no_token_reaches_a_log_a_screen_or_a_debug_form` (Review Focus 4): after a sign-in, a play and a download, no token or address in any `Log`, `Show` or Debug form.
  - `a_downloaded_book_of_500_files_resolves_its_tracks_within_budget`: 500 `local_file` calls and the request, under 50 ms, printed.
- [x] **Step 2:** Run `test --release -p prestissimo-audiobooks --test downloads` (`prs-ab-dl`). Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run the same, then `-p prestissimo-audiobooks` (`prs-ab`). Expected: PASS.
- [x] **Step 5:** Commit: "Audiobooks plugin: downloads through the download service".

**Deviations:**
- The client gains `renewed_access_token(refused)` (with a client test): a 401 means the server refused that token, whatever this PC's clock says, and `access_token` alone would hand the same one back. It renews unless another call renewed it meanwhile; an API key is a sign-in to make again.
- `tracks` takes `local: impl Fn(&str) -> Option<(PathBuf, f64)>`: the file's path and the length kept for it (0 when none was kept, which plays it, as before), so the length rule is in `tracks` itself.
- `downloads` is public (`DownloadsView`, `job`, `tracks`, `ino_of`, `local_name`, `LENGTHS`) for the 500-file budget test, which resolves the tracks through the boundary and asks to play, the worst of 5 (about 3 ms).
- The view is the service's list (`downloads()`), read at Started (moved here from Task 6) and again after a job is started, ends, stops, fails or goes; `Progress` updates it in place. A partial job with no bytes yet shows as nothing here.
- `x` asks to remove only while something of the book is here. Signing out stops the downloads under way or waiting, as before.
- The test kit gains a stand-in download service (`Store`, `answer_as_services`) that the tests move on themselves.
- Fixed in the review (round 1):
  - A renewal is limited per token, not per start: a renewed token that brought bytes (progress past where the job started again, which the service says before it asks the server) may run out in turn on a long download, and is renewed again. Refused before any bytes came with it, the plugin asks to sign in, as before, so it never retries without end. Before, a download outlasting its renewed token (about an hour) dropped a sign-in that still worked. Tests: `a_renewed_token_that_worked_is_renewed_again_when_it_runs_out_in_turn`, and `a_download_refused_as_not_signed_in_renews_once_then_asks_to_sign_in` gains the case of a refusal after only that first progress.
  - Removing the download of the book playing from it no longer fails on the file its player still holds: the player service closes a player on a thread of its own, and Media Foundation opens a file without sharing its removal. The download service's `remove` waits up to 2 s for a file still open (`IN_USE_WAIT`, `Downloads::in_use_wait` for tests). Test: `removing_a_job_waits_for_a_file_a_closing_player_still_holds` (pluginhost), with a file opened as Media Foundation opens it and let go 300 ms on, and one held past the wait.
  - A book's page and the `downloads` module docs no longer say a download makes the book open at once (Task 12 took that from the README): "D downloads it (N MB) to play from this PC."

### Task 9: The live tests, and the plugin as a whole

**Files:** Create `tests/live.rs`, all `#[ignore]`; its header names `PRESTISSIMO_ABS_SERVER`, `_USER`, `_PASSWORD`, `_BOOK` and the run (`--test live '--' --ignored --nocapture --test-threads=1`):
- `live_sign_in_libraries_books_and_places`, from `crates/audiobookshelf/tests/live.rs`.
- `live_play_a_book_and_the_server_follows`, from `crates/audiobooks/src/tests.rs`, through the plugin and a `TestHost` that plays nothing: `Playing`, `Position` every 250 ms for 20 s, `Paused`; the server's place moves on about 20 s and is put back only while the server holds the test's own. It refuses a book in progress, and prints no title.

- [x] **Step 1:** Run `test --release -p prestissimo-audiobooks` (`prs-ab`), then `test --release --workspace --no-fail-fast` (`prs-ws`), then `build --release -p prestissimo-audiobooks` (`prs-ab-dll`). Expected: 0 failed, counts printed, `target\release\audiobooks.dll` there.
- [x] **Step 2:** With the owner's server details, run the live tests on a book nobody is listening to. Expected: PASS; without them, say so.
- [x] **Step 3:** Commit: "Audiobooks plugin: live tests through the plugin".

**Results:** `prs-ab`: 90 passed, 2 ignored (the live tests), 0 failed. `prs-ws`: 1,089 passed, 22 ignored, 0 failed, in 76 test binaries. `prs-ab-dll`: `target\release\audiobooks.dll` (4.8 MB). Step 2: the live settings (`PRESTISSIMO_ABS_SERVER`, `_USER`, `_PASSWORD`, `_BOOK`) are not set on this PC, so the live tests did not run.

**Deviations:**
- `live_play_a_book_and_the_server_follows` puts the place back by the plugin's own rules rather than playing the book again: the place moved back while paused is written as the book stops, here by signing out (which also ends the session the plugin made on the server), only while the server's place is the test's own. Quit is then timed against its limit.
- `live_sign_in_libraries_books_and_places` also checks that a file's download address carries no token.

## Part B: removal from the base, the install on this PC, docs

### Task 10: The player keeps no compiled-in plugin

**Files:**
- Delete (`git rm -r`): `crates/audiobooks`, `crates/audiobookshelf`. Modify: root members; `crates/tui/Cargo.toml` (the `audiobooks` feature, `default`, the dependency).
- Modify: `crates/tui/src/main.rs`: `plugins()` and `compiled_in()` go; `start_on` comes from `dll_modes()` alone.
- Modify: `crates/tui/src/plugins_dll.rs`: `add_dll_plugins` and `start_window_plugins` lose `compiled_in` (the app's own ids still count as taken); callers and tests follow.
- Modify: comments naming the compiled-in Audiobooks (`rg -n "plan 2|compiled-in|compiled into" crates`). The test stand-ins' in-process paths stay.

- [x] **Step 1:** Make the change. `rg -n "prestissimo_audiobooks|audiobooks-builtin" crates Cargo.toml` finds nothing.
- [x] **Step 2:** Run `test --release -p prestissimo-tui` (`prs-tui`), then `--workspace --no-fail-fast` (`prs-ws`). Expected: 0 failed.
- [x] **Step 3:** Commit: "The player keeps no compiled-in plugin: Audiobooks is a DLL plugin now".

**Results:** `prs-tui`: 492 passed, 5 ignored, 0 failed. `prs-ws`: 994 passed, 20 ignored, 0 failed, in 68 test binaries (the two removed crates held 95 tests, 2 of them ignored, in 8).

**Deviations:**
- The headless test of a folder plugin with a taken id (`it_runs_the_plugins_and_what_they_send_never_holds_off_the_idle_exit`) passed the taken id as `compiled_in`. It now adds an in-process stand-in (`SlowToQuit`, id `slow`) first, as the player's own ids are what count as taken; what the stand-in publishes goes to plugin 1.
- The in-process kind stays (the DLL plugins are adapted onto it, and the tests' stand-ins use it), so comments that called it "compiled-in" now say "in-process": `plugins.rs`, `settings_plugins.rs`, the host's `Services::hosts`, the in-process crate's docs and the test stand-ins. Two test names follow: `a_watcher_hears_an_in_process_plugin` and `a_folder_skipped_for_an_in_process_plugins_id_shows_off_once_turned_off`. Comments in the plugin host that named the removed crates' paths say where the code came from without them.

### Task 11: The in-process mode interface folds into the TUI

Nothing outside the TUI implements `prestissimo-inproc`'s `Plugin` trait now, so it has no reason to be a crate.

**Files:** Move `crates/inproc/src/lib.rs` to `crates/tui/src/inproc.rs` (`pub mod inproc;`) and `look.rs` to `crates/tui/src/look.rs` (`pub mod look;`). `prestissimo_inproc::look` becomes `crate::look`, `prestissimo_inproc::` becomes `crate::inproc::` (`prestissimo_tui::inproc::` in `crates/tui/tests`). The crate leaves the members and `crates/tui/Cargo.toml`. The trait keeps its methods, the mailbox included.

- [x] **Step 1:** Make the move. `rg -n "prestissimo_inproc|prestissimo-inproc" crates Cargo.toml` finds nothing.
- [x] **Step 2:** Run `test --release -p prestissimo-tui` (`prs-tui`), then `--workspace --no-fail-fast` (`prs-ws`). Expected: 0 failed, the same count as after Task 10.
- [x] **Step 3:** Commit: "The in-process mode interface folds into the TUI".

**Results:** `prs-tui`: 495 passed, 5 ignored, 0 failed (the crate's 3 tests joined the TUI's own). `prs-ws`: 994 tests, 20 ignored, in 66 test binaries (the crate's two went), the same count as after Task 10. One failed in that run: `engine::tests::the_watchdog_kills_only_past_a_deadline_and_never_wakes_while_nothing_is_due`, a timing test of the engine watchdog (untouched here), which saw one wake more than it allows in 600 ms while the whole workspace ran beside it. Alone it passed four times out of four.

**Deviations:**
- None in what moved. `inproc.rs` no longer declares `look`, its sibling in the TUI now, and the two modules' docs say they are the TUI's own: nothing outside it implements the interface.

### Task 12: Docs

**Files:**
- `README.md`: Keys (`0`); "Audiobooks" as a plugin, its sign-in carried over, its keys (`Delete` gone), its downloads in `%APPDATA%\prestissimo\plugin-data\audiobooks\downloads` (the old folder is no longer read); the licence lines.
- `CLAUDE.md`: the commands, `plugins/audiobooks` (in the MIT list too), no compiled-in plugins, `crates/inproc` folded, user data.
- `docs/plugins.md` for anything else changed. The spec: "Changed while building (plan 2)". This plan: each task's deviations under it.

- [x] **Step 1:** Write them. `rg "\x{2014}" README.md CLAUDE.md docs plugins` finds nothing.
- [x] **Step 2:** Commit: "Docs: Audiobooks is a plugin".

**Deviations:**
- The README's Audiobooks section also names the plugin's own keys that it did not (`r` loads the library again, `X` signs out, `Esc` back from a page), says the old downloads folder can be deleted, and no longer says a downloaded book opens at once: its page still reads the book from the server.
- `docs/plugins.md` points authors at `plugins/audiobooks` as a whole plugin made through the SDK alone, and its Watching section no longer names compiled-in plugins.
- `CLAUDE.md` lists the plugin's live test with the other ignored tests, and names all three plugin plans. The development install script comes with Task 13, which adds it to the README and `CLAUDE.md`.

### Task 13: Build and install the plugin on this PC

**Files:** Create `plugins/audiobooks/install-dev.ps1`: builds through `build.ps1` and copies `manifest.toml` and `target\release\audiobooks.dll` into `%LOCALAPPDATA%\prestissimo\plugins\audiobooks\`. While a Prestissimo runs, it refuses with a sentence (Windows locks a loaded DLL).

- [x] **Step 1:** `Get-Process prestissimo -ErrorAction SilentlyContinue`. If one runs, ask the owner to quit it; never end it yourself.
- [x] **Step 2:** `powershell -NoProfile -ExecutionPolicy Bypass -File plugins\audiobooks\install-dev.ps1 > $env:TEMP\prs-ab-install.txt 2>&1`. Expected: the folder holds both files.
- [x] **Step 3:** Run `build --release -p prestissimo-tui` (`prs-tui-build`). The player in `%LOCALAPPDATA%\Programs\prestissimo` dates from 2026-12-13 and has no plugin host; replacing it (`install.ps1 -NoBuild`) is the owner's call.
- [ ] **Step 4:** Start `target\release\prestissimo.exe audiobooks` in a new Windows Terminal tab. Expected: the mode label lights Audiobooks. With `%APPDATA%\prestissimo\audiobookshelf.json` there, the library shows unasked and `plugins.log` says `Carried over the Audiobookshelf sign-in.` once; without it (none on 2026-12-16), the sign-in form shows. Settings › Plugins lists Audiobooks 1.0.0 as loaded. A second start carries nothing over.
- [x] **Step 5:** Commit: "Audiobooks plugin: a development install script".

**Results:**
- Step 1: no `prestissimo` process ran. The owner's installed player did, as `prs.exe` (two of them, started 2026-12-13 and 2026-12-15), which this check does not name.
- Step 2: exit 0. `%LOCALAPPDATA%\prestissimo\plugins\audiobooks\` holds `manifest.toml` (244 bytes) and `audiobooks.dll` (4,763,648 bytes), each the same as its source by SHA-256. Loaded as the host's loader does first, the installed DLL has `prestissimo_plugin_api` (it returns 1) and `prestissimo_plugin_start`. With a stand-in process named `prestissimo` running (a copy of `ping`, left to end by itself), the script refused with its sentence and left the DLL as it was; once it also looked for `prs`, it refused for the owner's player too.
- Step 3: exit 0, `target\release\prestissimo.exe` built. The installed player is still the one from 2026-12-13.
- Step 4 did not pass, and is left for the owner. The window started (in its own tab) in Apple Music's mode, and Settings › Plugins listed "Audiobooks · Not running here · 1.0.0 · latticelabs-au": the owner's `prs.exe` serves the control pipe and does not hand over (it has a window), so this window ran without plugins, as designed. No `plugins.log` and no `plugin-data` were written, and there was nothing to carry over (no `audiobookshelf.json` or `audiobooks.json` on this PC). The window was quit with `q`. Its start synced the library (in Apple Music's mode) and saved its view in `state.json`, which was put back to `queue` by hand. To finish Step 4: quit every Prestissimo (`prs` included), then start `target\release\prestissimo.exe audiobooks` twice.

**Deviations:**
- The script also refuses while `prs.exe` runs: the installer makes `prs.exe` a hard link to `prestissimo.exe`, so the player runs under either name, and Step 1's check missed the owner's.
- The README's Audiobooks section and `CLAUDE.md` (Running and diagnostics) name the script, as Task 12 left for this task. `CLAUDE.md` also says that another Prestissimo already open leaves a new window without plugins.
