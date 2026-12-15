# Plugin host and SDK (plan 1 of 3) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking. In this repo the owner's standing rule replaces the per-task agent loop with a Workflow: implement, then a separate Opus FIND, FIX and fresh VERIFY per task.

**Goal:** Prestissimo loads native Rust plugin DLLs at start and gives them modes drawn from building blocks, the player, downloads, watching, acting, storage and settings, with the window taking over from a headless player. A stand-in plugin proves all of it.

**Architecture:**
- A new MIT SDK crate (`prestissimo-plugin`) defines a JSON-over-C-ABI boundary, the `Plugin` trait and the `export!` macro.
- A new host crate (`prestissimo-pluginhost`) finds, loads and runs plugins on their own threads and owns the services.
- The TUI adapts each DLL plugin onto its existing in-process mode interface, so the modes logic in `crates/tui/src/plugins.rs` stays as it is.
- Audiobooks stays compiled in until plan 2.

**Tech Stack:**
- Rust (MSVC, Windows x86-64).
- `libloading` for DLLs, `serde_json` across the boundary, `toml` for manifests.
- ratatui and crossterm for drawing.
- Existing crates: `prestissimo-bookplayer`, `prestissimo-library`, `prestissimo-apple`, `prestissimo-protocol`.

**Spec:** `docs/superpowers/specs/2026-12-15-plugin-system-design.md`. Read it with this plan.

Plans 2 (Audiobooks as a DLL plugin) and 3 (marketplace, template and index repos) are written after this one lands, against the interfaces it fixes.

## Global Constraints

- Windows on x86-64 with MSVC only. Build and test only through `.\build.ps1` (for example `.\build.ps1 test --release -p prestissimo-pluginhost`). Quote `'--'` when passing test-binary arguments. Its output goes to the console, so redirect with `*> file` to read it.
- `API_VERSION = 1`. Exported symbols: `prestissimo_plugin_api` and `prestissimo_plugin_start`.
- Plugin code lives in `%LOCALAPPDATA%\prestissimo\plugins\<id>\` (`manifest.toml` and the DLL). Plugin data lives in `%APPDATA%\prestissimo\plugin-data\<id>\`.
- `manifest.toml` fields: `id`, `name`, `version`, `api`, `author`, `description`, `repository`. Optional: `dll` (default `<id>.dll`) and `mode` (default `false`).
- The UI thread never calls into plugin code or waits on it. Idle CPU stays 0%: no polling timers. Every new hot path gets a wall-clock budget test at the largest plausible size.
- Budgets:
  - Start with 20 plugins: within 150 ms of start without them.
  - A 5,000-row list block: scroll and search within 16 ms per key, frame included.
  - A key in a plugin's mode to the redrawn screen: within 16 ms.
  - A watch event reaches 20 watchers: within 16 ms.
  - A downloaded book of 500 files: its tracks resolve within 50 ms.
- No permission system and no prompts: every plugin gets the whole host API.
- The plugin API never hands out the Apple user token or lyrics.
- `prestissimo_protocol::control` changes land in the same commit as both ends.
- Licences:
  - `crates/plugin` and `crates/plugin-fixture` are MIT.
  - Everything else stays AGPL-3.0-only, with the plugin exception added in Task 14.
- Prose in docs, comments, UI text and commit messages: plain short sentences, no em dashes. No AI attribution in commits. Commit only once the owner has said commits on this branch are fine.
- Messages across the boundary are at most 16 MiB (the control pipe's `MAX_LINE`). Larger ones are refused with an error.

## Review Focus

1. **A plugin that blocks its thread forever when Prestissimo quits.** Quitting must still finish: the host waits at most 2 s per plugin, then exits anyway. Every plugin hears Quit at once, so the 2 s are shared, not added up. Tests in Tasks 4 and 7.
2. **A plugin publishing screens in a tight loop.** The UI keeps only the latest screen per plugin and redraws at most once per input batch; memory stays flat. Test in Task 7.
3. **A plugin sending a malformed or oversized message** (bad JSON, over 16 MiB). The call fails with an error the plugin sees, the host logs once, and nothing crashes. Test in Task 4.
4. **Two folders whose manifests claim one id, or a folder name that differs from its manifest id.** The folder whose name matches loads; the other is skipped with a notice naming both. Test in Task 3.
5. **A plugin calling the host after it was stopped (panic) or during shutdown.** After a stop, every call returns an error at once. During shutdown, a call acting on the player (the only call that waits on the UI) returns an error at once, including one already waiting; other calls are served at once until `quit` returns, then refused. Nothing deadlocks. Test in Task 4.

---

### Task 1: Free the SDK's name: the in-process interface becomes `prestissimo-inproc`

**Files:**
- Move: `crates/plugin/` to `crates/inproc/` (package `prestissimo-inproc`; the `look` module, `Plugin` trait, `Mailbox`, `Command`, `Reply`, `open_target` and `MIN_AREA` unchanged)
- Modify: root `Cargo.toml` members; `crates/tui/Cargo.toml`, `crates/audiobooks/Cargo.toml` (dependency renamed)
- Modify: every `use prestissimo_plugin::` in `crates/tui/src/**` and `crates/audiobooks/src/**` to `prestissimo_inproc::`
- Modify: `CLAUDE.md` (the Plugins section names `prestissimo-inproc` as the TUI's in-process mode interface)

**Interfaces:**
- Produces: crate `prestissimo_inproc` with the same items `prestissimo_plugin` has today.

- [x] **Step 1:** Move the folder with `git mv crates/plugin crates/inproc` and rename the package. Update the members list and both dependents.
- [x] **Step 2:** Replace the imports. Run: `.\build.ps1 test --release --workspace --no-fail-fast`. Expected: the same 840 passed, 0 failed as before the move.
- [x] **Step 3:** Commit: "Plugins: the in-process mode interface becomes prestissimo-inproc".

### Task 2: The SDK: types, the boundary, `Plugin`, `export!` and the test kit

**Files:**
- Create: `crates/plugin/Cargo.toml` (package `prestissimo-plugin`, `license = "MIT"`; deps `serde` with derive, `serde_json`; features `testkit` and `host`)
- Create: `crates/plugin/LICENSE` (MIT, copyright Lattice Labs)
- Create: `crates/plugin/src/lib.rs` (crate docs: the rules, a minimal plugin example; re-exports)
- Create: `crates/plugin/src/types.rs` (every type below)
- Create: `crates/plugin/src/host.rs` (`Host`)
- Create: `crates/plugin/src/abi.rs` (C-ABI structs, `export!`, the host-side `LoadedPlugin` behind feature `host`)
- Create: `crates/plugin/src/testkit.rs` (feature `testkit`)
- Test: `crates/plugin/tests/boundary.rs`
- Modify: root `Cargo.toml` (member `crates/plugin`)

**Interfaces:**
- Produces:
  - `pub const API_VERSION: u32 = 1;`
  - `pub trait Plugin: Send + 'static { fn new(host: Host) -> Self where Self: Sized; fn event(&mut self, event: Event); }`
  - `export!(T)` generates:
    - `#[no_mangle] extern "C" fn prestissimo_plugin_api() -> u32`
    - `#[no_mangle] unsafe extern "C" fn prestissimo_plugin_start(host: *const HostVtable) -> PluginVtable`
  - Every function that takes raw pointers across the boundary is an `unsafe extern "C" fn` (the ABI is the same), so safe code cannot call one with a bad pointer. `Host` and `LoadedPlugin` are the safe wrappers.
  - `#[repr(C)] pub struct HostVtable { pub api: u32, pub ctx: *const c_void, pub call: CallFn }`, with `CallFn = unsafe extern "C" fn(ctx: *const c_void, req: *const u8, len: usize, out: *mut c_void, write: WriteFn) -> u8` and `WriteFn = unsafe extern "C" fn(*mut c_void, *const u8, usize)`. The status is 0 ok, 1 refused (the answer explains).
  - `#[repr(C)] pub struct PluginVtable { pub api: u32, pub instance: *mut c_void, pub event: EventFn, pub drop: DropFn }`, with `EventFn = unsafe extern "C" fn(*mut c_void, *const u8, usize) -> u8` and `DropFn = unsafe extern "C" fn(*mut c_void)`. The status from `event` is 0 ok, 1 unread, 2 panicked. After a panic the plugin runs none of its code, `drop` included. Every `extern "C"` body runs inside `catch_unwind`.
  - A plugin DLL carries its own copy of the standard library. When the host is in another module, `start` sets that copy's panic hook to send each panic to the plugin's log as one line, never to the console.
  - Feature `host`: `pub struct LoadedPlugin` with:
    - `unsafe fn start(start: StartFn, host: &'static HostVtable) -> Result<LoadedPlugin, String>`
    - `fn event(&mut self, e: &Event) -> Result<(), Panicked>`
    - `Drop` calls the plugin's `drop`, unless the plugin panicked.
  - `#[derive(Clone)] pub struct Host` (Send + Sync). Every method sends one JSON `HostCall` through `HostVtable::call` and parses a `HostAnswer`:
    - Screens:
      - `show(&self, screen: Screen)`
      - `notice(&self, text: &str)`
      - `ask(&self, id: &str, question: &str)`
      - `settings_form(&self, form: Form)`
    - Player:
      - `play(&self, request: PlayRequest) -> Result<(), String>`
      - `player(&self, command: PlayerCommand) -> Result<(), String>`
      - `position(&self) -> Option<f64>`
      - `report_playing(&self, playing: Option<Playing>)`
    - Downloads:
      - `download(&self, job: DownloadJob) -> Result<(), String>`
      - `stop_download(&self, job: &str)`
      - `remove_download(&self, job: &str) -> Result<(), String>`
      - `downloads(&self) -> Vec<DownloadStatus>`
      - `local_file(&self, job: &str, file: &str) -> Option<PathBuf>`
    - Watching and acting:
      - `watch(&self, on: bool)`
      - `act(&self, op: ControlOp) -> ControlAnswer`. The only call that waits: for the player, up to 5 s. It belongs on a thread the plugin starts, not in `Plugin::event`.
    - Storage:
      - `data_dir(&self) -> Result<PathBuf, String>` (a refusal is an error, never an empty path that would point at the current folder)
      - `setting(&self, key: &str) -> Option<serde_json::Value>`
      - `set_setting(&self, key: &str, value: serde_json::Value)`
      - `secret(&self, key: &str) -> Option<String>`
      - `set_secret(&self, key: &str, value: Option<&str>)`
    - `log(&self, line: &str)`
  - Types in `types.rs` (all `Serialize`, `Deserialize`, `Clone`, `Debug`, `PartialEq`; every optional field `#[serde(default)]`; enums adjacently tagged `#[serde(tag = "kind", content = "value", rename_all = "snake_case")]`, so a variant's name is in `kind` and its data, if any, in `value`. Internal tagging cannot carry variants such as `Seek(f64)`, `Text(Vec<Line>)` or `Refused(String)`. For example `{"kind":"seek","value":61.5}` and `{"kind":"row","value":{"list":"books","row":"b1"}}`):
    - `Event`:
      - `Started`, `ModeOpened`, `ModeClosed`
      - `Row { list: String, row: String }`
      - `Action { key: char, row: Option<String> }`
      - `Form { form: String, values: BTreeMap<String, String> }`
      - `Search { list: String, query: String }`
      - `Answer { id: String, yes: bool }`, `Back`
      - `Player(PlayerEvent)`, `Download(DownloadEvent)`, `Watch(Playing)`
      - `Transport(TransportCommand)`, `Settings { values: BTreeMap<String, String> }`, `Quit`
    - `Screen { header: Option<String>, body: Body, actions: Vec<Action>, back: Option<String> }` (`back` names where Esc goes back to; added in the phase 2 review, since a form needs a way back); `Body`: `List(List)`, `Page(Page)`, `Form(Form)`, `Text(Vec<Line>)`
    - `Action { key: char, label: String, on_row: bool }`
    - `List { id: String, sections: Vec<Section>, search: Search, cursor: Option<String> }`
    - `Search`: `Off`, `Local`, `Remote`
    - `Section { title: Option<String>, rows: Vec<Row> }`
    - `Row { id: String, text: String, detail: Option<String>, mark: Option<String>, dim: bool, search: Option<String> }`
    - `Page { title: String, byline: Option<String>, info: Vec<String>, status: Option<String>, list: List }`
    - `Form { id: String, title: String, fields: Vec<Field>, submit: String, message: Option<String>, busy: bool }`
    - `Field { id: String, label: String, value: String, secret: bool }`
    - `Line { spans: Vec<Span> }`, `Span { text: String, tone: Tone }`; `Tone`: `Normal`, `Muted`, `Dim`, `Accent`, `Warn`, `Bold`
    - `PlayRequest { tracks: Vec<TrackSpec>, at: f64, speed: f64, volume: u8, chapters: Vec<ChapterSpec>, back_secs: f64, forward_secs: f64, title: String, author: String }`
    - `TrackSpec { source: String, start: f64, length: f64 }`, `ChapterSpec { title: String, start: f64, end: f64 }`
    - `PlayerCommand`: `Pause`, `Resume`, `Seek(f64)`, `Speed(f64)`, `Volume(u8)`, `Stop`
    - `PlayerEvent`: `Playing { at: f64 }`, `Paused { at: f64 }`, `Position { at: f64 }`, `Track { index: usize }`, `Ended`, `Error { message: String, fatal: bool }`, `Stopped { at: f64 }`
    - `TransportCommand`: `Play`, `Pause`, `PlayPause`, `Next`, `Previous`, `Back`, `Forward`, `Seek(f64)`, `Volume(u8)`
    - `DownloadJob { id: String, files: Vec<DownloadFile> }`
    - `DownloadFile { id: String, url: String, headers: Vec<(String, String)>, size: Option<u64>, name: String }`
    - `DownloadEvent`: `Progress { job: String, done: u64, total: u64 }`, `Done { job: String }`, `Stopped { job: String }`, `Failed { job: String, message: String }`
    - `DownloadStatus { job: String, state: DownloadState, done: u64, total: u64 }`; `DownloadState`: `Whole`, `Partial`, `Active`, `Waiting`
    - `Playing { source: String, title: String, artist: String, album: String, length: f64, position: f64, state: PlaybackState, at_ms: u64 }`; `PlaybackState`: `Playing`, `Paused`, `Stopped`
    - `SongRef { id: Option<String>, name: String, artist: String, album: String, length: f64 }`
    - `ControlOp`:
      - `NowPlaying`, `Play { songs: Vec<SongRef>, start: usize }`, `Enqueue { songs: Vec<SongRef>, next: bool }`
      - `Pause`, `Resume`, `TogglePause`, `Next`, `Previous`, `Seek(f64)`, `Volume(u8)`
      - `Queue { limit: usize }`, `SearchLibrary { query: String, limit: usize }`, `SearchCatalog { query: String, limit: usize }`
      - `Playlists`, `PlayPlaylist { name: String }`
    - `ControlAnswer`: `Ok`, `NowPlaying(Option<Playing>)`, `Songs { current: Option<usize>, songs: Vec<SongRef> }`, `Playlists(Vec<String>)`, `Error(String)`
    - `HostCall` and `HostAnswer`: one variant per `Host` method and per answer shape.
  - Feature `testkit`:
    - `pub struct TestHost` with `fn new() -> TestHost`, `fn host(&self) -> Host`, `fn calls(&self) -> Vec<HostCall>` and `fn answer_with(&self, f: impl Fn(&HostCall) -> HostAnswer + Send + Sync + 'static)`.
    - `pub fn drive<P: Plugin>(host: &TestHost) -> P` builds the plugin through the same JSON path the real host uses.

- [x] **Step 1: Write the failing tests** in `crates/plugin/tests/boundary.rs`:
  - `every_type_round_trips_as_json`: one value of every `Event`, `HostCall`, `HostAnswer`, `Screen` body, `ControlOp` and `ControlAnswer` variant; `serde_json::from_str(&to_string(x)) == x`.
  - `a_newer_field_is_ignored_and_a_missing_optional_field_defaults`: `Row` JSON with an extra `"badge":"x"` parses; `Row` JSON without `detail`, `mark`, `dim` or `search` parses with `None`/`false`.
  - `an_exported_plugin_answers_events_through_the_c_boundary`: a test plugin `Echo` exported with `export!`; call the generated `prestissimo_plugin_start` directly with a `TestHost` vtable; send `Event::ModeOpened`; assert `TestHost::calls()` holds one `HostCall::Show` whose `Screen.header == Some("echo".into())`.
  - `a_panic_in_event_is_caught_and_reported`: `Echo` panics on `Event::Action { key: '!', .. }`; `LoadedPlugin::event` returns `Err(Panicked)` and the test process lives.
  - `a_message_over_16_mib_is_refused`: `Host::show` with a screen whose JSON exceeds 16 MiB returns without calling the vtable; the `TestHost` records `HostCall::Log` naming the refusal.
- [x] **Step 2:** Run `.\build.ps1 test --release -p prestissimo-plugin --all-features`. Expected: FAIL (items do not exist).
- [x] **Step 3:** Implement the types, `Host`, the vtables, `export!` and `LoadedPlugin` with the signatures above.
  - Answers come back through the `write` callback into a `Vec<u8>` owned by the caller, so no memory crosses sides.
  - `Host` keeps the vtable pointer, which stays valid for the process lifetime (the host leaks one `HostVtable` per plugin).
- [x] **Step 4:** Run the same command. Expected: PASS, 5 tests.
- [x] **Step 5:** Commit: "Plugin SDK: types, the C boundary, Plugin, export and a test kit (MIT)".

### Task 3: The stand-in plugin, manifests, discovery and loading

**Files:**
- Create: `crates/plugin-fixture/` (package `prestissimo-plugin-fixture`, `publish = false`, `crate-type = ["cdylib", "rlib"]`, MIT). It is built as a DLL as a dependency of the host's tests. Behaviour:
  - `ModeOpened`: shows a list screen of `n` rows, with `n` from `setting("rows")`, default 3.
  - `Action '!'`: panics.
  - `Action 's'`: shows 10,000 screens in a loop.
  - `Action 'w'`: calls `watch(true)`.
  - `Action 'p'`: calls `play` with one track from `setting("track")`.
  - `Watch(p)`: logs `watched <title>`.
  - `Quit` with `setting("hang") == true`: sleeps forever.
  - Every event is logged with `log`.
- Create: `crates/plugin-fixture-api2/` (package `prestissimo-plugin-fixture-api2`, `publish = false`, AGPL): a hand-written DLL whose `prestissimo_plugin_api` reports 2 and whose start function ends the process, for the loader's own version check.
- Create: `crates/pluginhost/Cargo.toml` (package `prestissimo-pluginhost`, AGPL; deps `prestissimo-plugin` with feature `host`, `libloading`, `toml`, `serde`, `serde_json`; dev-deps `prestissimo-plugin-fixture` and `prestissimo-plugin-fixture-api2`)
- Create: `crates/pluginhost/src/lib.rs`, `manifest.rs`, `loader.rs`
- Test: `crates/pluginhost/tests/load.rs` (finds the fixture DLL beside the test binary: `std::env::current_exe()?.parent()` joined with `prestissimo_plugin_fixture.dll`)

**Interfaces:**
- Produces:
  - `pub struct Manifest { pub id: String, pub name: String, pub version: String, pub api: u32, pub author: String, pub description: String, pub repository: String, pub dll: Option<String>, pub mode: bool }` with `Manifest::parse(text: &str) -> Result<Manifest, String>`.
  - `pub struct Found { pub dir: PathBuf, pub manifest: Result<Manifest, String> }` and `pub fn discover(root: &Path) -> Vec<Found>`, sorted by folder name.
  - `pub struct PluginDll { pub manifest: Manifest, lib: libloading::Library, start: StartFn }` and `pub fn load(found: &Found) -> Result<PluginDll, LoadError>`.
  - `pub enum LoadError { Manifest(String), FolderMismatch { folder: String, id: String }, Api { plugin: u32, host: u32 }, MissingDll(PathBuf), Symbol(String), Load(String) }`, whose `Display` is one plain sentence each.
  - `pub fn plugins_dir() -> PathBuf` (`%LOCALAPPDATA%\prestissimo\plugins`) and `pub fn data_dir(id: &str) -> PathBuf` (`%APPDATA%\prestissimo\plugin-data\<id>`).

- [x] **Step 1: Write the failing tests** in `crates/pluginhost/tests/load.rs` (each builds a temp plugins folder with the fixture DLL copied in and a manifest):
  - `the_stand_in_loads_and_reports_api_1`.
  - `a_plugin_built_for_another_api_is_refused_naming_both_versions`: manifest `api = 2`; `LoadError::Api { plugin: 2, host: 1 }`, and its message contains "2" and "1".
  - `a_dll_that_reports_another_api_is_refused_whatever_its_manifest_says`: the API 2 DLL with a manifest saying 1 gives `LoadError::Api { plugin: 2, host: 1 }`, and its start function is never called.
  - `a_missing_dll_and_a_bad_manifest_are_errors_not_crashes`.
  - `a_folder_named_differently_from_its_id_is_skipped_and_the_matching_one_loads` (Review Focus 4): folders `fixture` (id `fixture`) and `copy` (id `fixture`). `copy` gives `FolderMismatch { folder: "copy", id: "fixture" }`, and `fixture` loads.
  - `twenty_plugins_are_found_and_loaded_within_budget`: 20 folders, each a copy of the fixture with a distinct id; `discover` plus `load` of all 20 under 150 ms; prints the time.
- [x] **Step 2:** Run `.\build.ps1 test --release -p prestissimo-pluginhost --test load`. Expected: FAIL.
- [x] **Step 3:** Implement the manifest, `discover`, `load` and the fixture plugin with the signatures above. `load` checks `prestissimo_plugin_api()` before resolving `prestissimo_plugin_start`.
- [x] **Step 4:** Run the same command. Expected: PASS, 5 tests.
- [x] **Step 5:** Commit: "Plugin host: manifests, discovery and loading DLLs, with a stand-in plugin".

### Task 4: Running plugins: one thread each, host calls, panics and quitting

**Files:**
- Create: `crates/pluginhost/src/runner.rs`, `crates/pluginhost/src/calls.rs`
- Test: `crates/pluginhost/tests/run.rs`

**Interfaces:**
- Consumes: `PluginDll` (Task 3), `LoadedPlugin`, `HostVtable`, `HostCall`, `HostAnswer` (Task 2).
- Produces:
  - `pub trait Bridge: Send + Sync`. The UI side implements it; every method returns at once.
    - `fn screen(&self, plugin: usize, screen: Screen)`
    - `fn notice(&self, plugin: usize, text: String)`
    - `fn ask(&self, plugin: usize, id: String, question: String)`
    - `fn settings_form(&self, plugin: usize, form: Form)`
    - `fn act(&self, plugin: usize, op: ControlOp, reply: Sender<ControlAnswer>)`
    - `fn stopped(&self, plugin: usize, why: String)`
  - `pub struct Services` holds the bridge plus the services added in Tasks 8 to 12; until then they answer `HostAnswer::Refused("not yet")`. `Services::answer(&self, plugin: usize, call: HostCall) -> HostAnswer` is the single dispatch.
  - `pub struct Runner` with:
    - `pub fn start(index: usize, dll: PluginDll, services: Arc<Services>) -> Runner`, which spawns thread `plugin-<id>`, calls `prestissimo_plugin_start`, then sends `Event::Started`
    - `pub fn send(&self, event: Event)`
    - `pub fn state(&self) -> RunState` (`Running`, `Stopped(String)`)
    - `pub fn quit(self, limit: Duration)`, which answers the plugin's waiting acts with an error and refuses later ones, sends `Event::Quit` and waits up to `limit` for the plugin to finish (never for its thread to end), then returns regardless
    - its two halves, for quitting every plugin within one limit: `pub fn begin_quit(&self)` and `pub fn finish_quit(self, deadline: Instant)`
  - `act` waits on its reply channel for at most 5 s, then answers `ControlAnswer::Error("the player is busy")`.

- [x] **Step 1: Write the failing tests** in `crates/pluginhost/tests/run.rs` with a `RecordingBridge`:
  - `a_mode_opening_shows_the_stand_ins_screen`: `send(ModeOpened)`; the bridge receives one `Screen` with 3 rows within 1 s.
  - `a_panic_stops_only_that_plugin` (part of Review Focus 5): `send(Action '!')`; `state()` becomes `Stopped(..)`, `bridge.stopped` is called once, and a second runner keeps answering.
  - `calls_after_a_stop_fail_at_once_and_never_deadlock` (Review Focus 5): after the panic, a host call from a thread the plugin spawned earlier returns `HostAnswer::Refused` within 10 ms.
  - `quitting_a_plugin_that_hangs_takes_at_most_its_limit` (Review Focus 1): fixture with `hang = true`; `quit(Duration::from_secs(2))` returns within 2.2 s.
  - `a_malformed_or_oversized_message_is_refused_without_a_crash` (Review Focus 3): call `HostVtable::call` directly with invalid JSON and then with a 17 MiB buffer; both return status 1, and the runner keeps running.
  - `a_key_to_a_new_screen_takes_well_under_a_frame`: 1,000 `Action` round trips through the fixture to `bridge.screen`; the worst one is under 16 ms, printed.
- [x] **Step 2:** Run `.\build.ps1 test --release -p prestissimo-pluginhost --test run`. Expected: FAIL.
- [x] **Step 3:** Implement `Runner`, `Services::answer` and the `extern "C"` call trampoline (`ctx` is `Arc<Services>` plus the plugin index, leaked once per plugin). Refuse requests over 16 MiB before parsing.
- [x] **Step 4:** Run the same command. Expected: PASS, 6 tests.
- [x] **Step 5:** Commit: "Plugin host: a thread per plugin, host calls, panics stop one plugin, bounded quit".

### Task 5: Building blocks in the TUI

**Files:**
- Create: `crates/tui/src/blocks.rs` (state per published screen: the cursor by row id, the search query, the form's field values and focus, the open question; key handling; child module of `app` like `plugins.rs`)
- Create: `crates/tui/src/blocks_ui.rs` (drawing with the `prestissimo_inproc::look` helpers)
- Modify: `crates/tui/src/app.rs` (declare both modules)
- Test: `crates/tui/src/blocks_tests.rs`

**Interfaces:**
- Consumes: `Screen`, `Body`, `List`, `Row`, `Page`, `Form`, `Line`, `Tone`, `Action`, `Event` (Task 2); `prestissimo_library::fold`.
- Produces:
  - `pub struct BlockView { screen: Screen, list: ListState, form: FormState, question: Option<(String, String)>, notice: Option<String> }`
  - `impl BlockView`:
    - `pub fn new() -> BlockView`
    - `pub fn set(&mut self, screen: Screen)`: keeps the cursor on the same row id when it still exists, else on `List.cursor`, else on the first row.
    - `pub fn key(&mut self, key: KeyEvent) -> KeyOutcome`
    - `pub fn notice(&mut self, text: String)`
    - `pub fn ask(&mut self, id: String, question: String)`
  - `pub enum KeyOutcome { Handled, Ignored, Send(Event) }`.
  - Keys:
    - Up, Down, PageUp, PageDown, Home and End move the cursor.
    - `/` opens a `Search::Local` or `Search::Remote` box. Local filtering matches every query word against `fold(row.search.unwrap_or(row.text))`. Remote sends `Event::Search` on each change.
    - Esc closes the search box, the cursor kept on its row. Otherwise, with `Screen::back` set, Esc gives `Send(Event::Back)`, and so does Backspace outside a form; without it, `Ignored`. Enter on a row gives `Send(Event::Row)`.
    - An action key gives `Send(Event::Action { key, row })`, with `row` set when `on_row`.
    - In a form: typed text, Backspace, Tab and Shift+Tab; Enter gives `Send(Event::Form)`.
    - With a question open, `y` gives `Send(Event::Answer { yes: true })` and any other key `yes: false`.
    - AltGr (Ctrl and Alt together) is a plain character.
  - `pub fn draw(buf: &mut Buffer, area: Rect, view: &BlockView, now_playing: Option<&NowLine>)`:
    - the header on row 0, a rule on row 1, the body,
    - the now-playing line and progress above the hints when `now_playing` is set,
    - the hints row built from the actions plus `/ search`, `Esc <back>` and `0 <the next mode>` (the player gives each plugin the next mode's title as its mode opens),
    - the notice or question replacing the hints.
  - `pub struct NowLine { pub title: String, pub detail: String, pub playing: bool, pub position: f64, pub length: f64 }`, filled in by Task 8.

- [x] **Step 1: Write the failing tests** in `blocks_tests.rs`:
  - `a_list_moves_searches_locally_and_sends_the_row_on_enter`: two sections; `/`, then type `bran`; Enter gives `Event::Row` with the id of the only folded match ("Brandon").
  - `the_cursor_stays_on_its_row_when_a_new_screen_arrives`.
  - `a_form_types_hides_secrets_and_sends_its_values`: a secret field draws as dots and never shows its text in the buffer.
  - `actions_send_their_key_and_row_and_appear_in_the_hints`.
  - `a_question_takes_the_next_key`.
  - `every_body_draws_in_the_smallest_area` (24 by 7).
  - `five_thousand_rows_scroll_and_search_within_a_frame`: 5,000 rows; 1,000 Down and Up keys plus 200 search keystrokes, each with a full draw at 200 by 60; worst under 16 ms, printed.
- [x] **Step 2:** Run `.\build.ps1 test --release -p prestissimo-tui --lib blocks`. Expected: FAIL.
- [x] **Step 3:** Implement with the signatures above. Draw only visible rows.
- [x] **Step 4:** Run the same command. Expected: PASS, 7 tests.
- [x] **Step 5:** Commit: "Building blocks: lists, pages, forms and text drawn by the player".

### Task 6: A shared lookups crate for library and catalogue search

**Files:**
- Move: `crates/mcp/src/sources.rs` to `crates/sources/src/lib.rs` (package `prestissimo-sources`, AGPL). Nothing else changes in it.
- Modify: `crates/mcp/Cargo.toml` and `crates/mcp/src/*.rs` (`use prestissimo_sources::…`); root members
- Test: the existing MCP tests, unchanged

**Interfaces:**
- Produces: the same traits and types `crates/mcp/src/sources.rs` has today, at `prestissimo_sources::*`.

- [x] **Step 1:** Move the file and fix the imports.
- [x] **Step 2:** Run `.\build.ps1 test --release -p prestissimo-mcp -p prestissimo-sources`. Expected: every MCP test passes as before (`parity.rs` included).
- [x] **Step 3:** Commit: "Library and catalogue lookups move to prestissimo-sources for plugins to share".

Changed since (phase 2 review): `AppleCatalogue` no longer opens Apple's sign-in window itself, since only a program that can show one knows how. It is built with `AppleCatalogue::new(open_sign_in)`, which it calls when the catalogue needs a sign-in. `prestissimo-mcp` passes `player::open_sign_in`; the player passes its own sign-in trigger.

### Task 7: DLL plugins as modes, loaded at start, with a Plugins section in Settings

**Files:**
- Create: `crates/tui/src/plugins_dll.rs` (`DllPlugin`, which implements `prestissimo_inproc::Plugin` over a `Runner` and a `BlockView`)
- Create: `crates/tui/src/plugin_bridge.rs` (`TuiBridge`, which implements `prestissimo_pluginhost::Bridge` by posting inbox updates)
- Create: `crates/tui/src/settings_plugins.rs` (the Plugins section: each found plugin with on/off, version and author, load errors as dim rows, "changes take effect at the next start")
- Modify:
  - `crates/tui/src/inbox.rs`: `Update::PluginScreen { plugin, screen }`, `Update::PluginNotice`, `Update::PluginAsk`, `Update::PluginStopped`, `Update::PluginAct { plugin, op, reply }`.
  - `crates/tui/src/main.rs`: after `add_plugin` for the compiled-in ones, discover and load the folder's plugins that are on, wrapping each in `DllPlugin`. Since the phase 2 review (round 2), a `--headless` player loads them too, as the spec says, through the same `plugins_dll::add_dll_plugins`. The compiled-in ones stay out of it, and a folder plugin with one of their ids is still skipped there. What plugins send never holds off its idle exit (`Inbox::take_activity`).
  - `crates/tui/src/settings.rs`: `Section::Plugins`, rows, and saving the on/off list.
  - `crates/tui/src/lib.rs`: coalesce screens.
- Test: `crates/tui/tests/dll_plugins.rs` (copies the fixture DLL into a temp plugins folder; uses `App` with `FakeCatalog` and `RecordingEngine`)

**Interfaces:**
- Consumes: `Runner`, `Services`, `Bridge` (Task 4); `BlockView`, `draw` (Task 5); `App::add_plugin` and the modes in `plugins.rs`.
- Produces:
  - `impl DllPlugin`:
    - `pub fn new(manifest: Manifest, runner: Runner) -> DllPlugin`
    - `title()` is `manifest.name` and `id()` is `manifest.id`
    - `open()` sends `ModeOpened` and `close()` sends `ModeClosed`
    - `key()` goes to `BlockView::key`; a `Send(e)` goes to `runner.send(e)`, and `Ignored` gives `Reply::Ignored`
    - `draw()` calls `blocks_ui::draw`
    - `message()` applies `Update::Plugin*` payloads to its `BlockView`
  - Settings stores the on/off list in the settings file under `plugins_off: Vec<String>` (plugins are on unless listed).
  - `App::set_plugin_status(found: Vec<(Found, LoadState)>)` feeds the Settings section, with `LoadState` one of `Loaded`, `Off`, `Failed(why)` and `NotHere` (a player without the control pipe lists the plugins without loading them).

- [x] **Step 1: Write the failing tests** in `crates/tui/tests/dll_plugins.rs`:
  - `a_dll_plugin_is_a_mode_on_zero_and_draws_its_screen`: `0`, then the screen shows the fixture's 3 rows under the player's top row, and the mode label names the fixture.
  - `turning_a_plugin_off_is_saved_and_it_is_not_loaded_next_start`.
  - `a_plugin_that_failed_to_load_is_listed_with_its_reason`.
  - `a_plugin_that_panics_shows_it_stopped_and_the_player_carries_on`.
  - `screens_published_in_a_tight_loop_keep_only_the_latest` (Review Focus 2): fixture action `s` publishes 10,000 screens; after the inbox drains, the view holds the last one, at most one redraw per batch, and the time from the first to the drawn last is under 1 s.
- [x] **Step 2:** Run `.\build.ps1 test --release -p prestissimo-tui --test dll_plugins`. Expected: FAIL.
- [x] **Step 3:** Implement with the interfaces above. The inbox keeps one pending `PluginScreen` per plugin, replacing an older one in place (and, since the phase 2 review, one `PluginNotice` and one `PluginAsk`; each pass of the loop takes only what was queued as it started).
- [x] **Step 4:** Run the same command, then `.\build.ps1 test --release -p prestissimo-tui`. Expected: PASS, and the existing tests are unchanged.
- [x] **Step 5:** Commit: "DLL plugins load at start as modes, with a Plugins section in Settings".

### Task 8: The player service

**Files:**
- Create: `crates/pluginhost/src/player.rs` (wraps `prestissimo_bookplayer::Player`)
- Modify: `crates/pluginhost/src/calls.rs` (`Play`, `Player`, `Position`, `ReportPlaying`)
- Modify: `crates/tui/src/plugins_dll.rs`:
  - `holds_audio()`: the service is held by this plugin, or it reported playing.
  - `now_playing()` and `command()`: from the service, or `Event::Transport` for a plugin that reported its own audio.
  - The `NowLine` comes from the service.
- Test: `crates/pluginhost/tests/player.rs` (`NullOutput::paced(1.0)` and `unpaced()`, WAV files written by the test as in `crates/audiobooks/src/tests.rs` `wav()`)

**Interfaces:**
- Produces:
  - `pub struct PlayerService` with:
    - `pub fn new(output: Arc<dyn Fn() -> Box<dyn AudioOutput> + Send + Sync>, events: impl Fn(usize, PlayerEvent) + Send + Sync + 'static) -> PlayerService`
    - `pub fn play(&self, plugin: usize, request: PlayRequest) -> Result<(), String>`, which stops another plugin's playback first
    - `pub fn command(&self, plugin: usize, c: PlayerCommand) -> Result<(), String>`
    - `pub fn transport(&self, c: TransportCommand) -> Result<(), String>`
    - `pub fn holder(&self) -> Option<usize>`
    - `pub fn now(&self) -> Option<(usize, NowState)>`
    - `pub fn position(&self, plugin: usize) -> Option<f64>`
  - `NowState { title, chapter, playing, position, chapter_start, chapter_length, volume }`.
  - Transport rules (from `crates/audiobooks/src/worker.rs` `next_chapter` and `previous_chapter`):
    - `Back` and `Forward` skip `back_secs` and `forward_secs`.
    - `Next` goes to the next chapter's start.
    - `Previous` goes to the current chapter's start, or the one before within its first 3 s.
  - After 10 minutes paused, the service closes the device stream and reopens it on resume. The holding plugin sees no event for this.

- [x] **Step 1: Write the failing tests** in `crates/pluginhost/tests/player.rs`:
  - `play_pause_resume_seek_speed_and_volume_send_their_events`.
  - `chapters_follow_the_usual_rules_for_next_previous_back_and_forward` (port the cases of `worker::tests::next_and_previous_chapter_follow_the_usual_rules`).
  - `a_second_plugin_playing_stops_the_first_with_a_stopped_event`.
  - `a_paused_book_closes_its_stream_after_ten_minutes_and_plays_on` (the limit is injected as a parameter in the test).
  - `a_request_of_500_local_tracks_starts_within_budget`: 500 one-second WAVs; `play` returns and the first `Playing` arrives, with the time to resolve the tracks under 50 ms, printed.
- [x] **Step 2:** Add to `crates/tui/tests/dll_plugins.rs`:
  - `a_plugin_playing_pauses_apple_music_and_the_media_keys_reach_it`: the fixture's `p` action plays a WAV; the engine gets `Pause`; `handle_media_key(PlayPause)` pauses the service.
- [x] **Step 3:** Run `.\build.ps1 test --release -p prestissimo-pluginhost --test player`, then `-p prestissimo-tui --test dll_plugins`. Expected: FAIL.
- [x] **Step 4:** Implement with the interfaces above.
- [x] **Step 5:** Run both again. Expected: PASS.
- [x] **Step 6:** Commit: "Plugin host: the player service, with chapters, skips and the speakers rule".

Built as planned, with these differences:

- `NowState` also has `author`, `length` (the whole timeline) and `speed`: the now-playing line, AI clients and the tests need them. `PlayerService::release_after(limit)` injects the pause limit for the test; `forget(plugin)` stops a plugin's playback without an event.
- `Bridge` gains `audio_changed(plugin)` (a default that does nothing, so other bridges are unchanged). The services call it on each player event but `Position`, and on each `Play`, `Player` and `ReportPlaying` call; the TUI turns it into `Update::PluginAudio`, which waits one per plugin in the inbox like screens. The UI then reads the state from `Services::player()` and `Services::reported()`, so one source at a time holds for plugins out of sight too.
- `Services::with_output(bridge, log, output)` makes the services with another output (silent in tests); `Services::new` plays to the default device. `Runner::index()` and `Runner::services()` let `DllPlugin` read the service's state for its own number.
- Whether it plays is the book player's own paused flag, never an event: a `Playing` event still in flight after a Pause can never make the player think a plugin plays again.
- The transport's `Seek` is into the chapter heard (the whole timeline without chapters), as the now-playing line and AI clients count it. `PlayerCommand::Seek` stays a place on the whole timeline.
- Speed and volume have no player event; the first test checks them in `NowState`.
- After the device is let go and opened again, the same track is not announced again (`Track` comes only when the track changes).
- A request is checked at once: no tracks, starts out of order, a path that is not full, or a file that is not there is refused with one sentence that names the track by number, never its source. `TrackSpec`'s Debug form shows only an address's scheme and host, or a path's file name (a test in `boundary.rs`).
- A plugin that stops after a panic, or quits, stops what it plays (after Quit, once it had its chance to note its place). A headless player counts a plugin playing as busy, so it does not exit after 15 minutes under a book.
- Position events go to the plugin at most four a second while it plays, always; the spec's "only while its mode shows or it asked" is left for later.
- Measured: 500 local tracks resolved and handed to the player in 10.6 ms (budget 50 ms), the first `Playing` 11.7 ms after the call.
- Fixed in the phase 3 review (round 1):
  - One source at a time holds between plugins too. A plugin that starts playing pauses Apple Music and every other plugin playing, and takes the transport. Which one started is told by whose update made it play, not by its number. Apple Music about to play pauses every plugin playing.
  - The place moving into another chapter is news. Watchers hear it, and the UI looks again through `PlayerService::changed_by` (the services turn it into `Bridge::audio_changed`), so the media overlay shows each chapter of a one-file book as it starts.
  - A request that starts partway, or has more than one track, without track lengths is refused in one sentence. Without a length, a seek anywhere but the start does nothing, since the book player would take it for the start. `TrackSpec::length` says so.
  - The TUI library's tight budget tests take a budget lock (`budget_lock` in `lib.rs`), as the integration suites do.

### Task 9: The download service

**Files:**
- Create: `crates/pluginhost/src/downloads/mod.rs` (jobs, queue, stall watchdog), `fetch.rs` (one file over HTTP), `store.rs` (folders, `job.json` written last, scan)
  - These move the logic of `crates/audiobookshelf/src/client.rs` `download_file` and `crates/audiobooks/src/downloads.rs` into the base: resume with `Range` and `If-Range`, the ETag note, checkpoints every 8 MiB, sync before rename, safe names (Windows device names prefixed), `Accept-Encoding: identity`, size limits, and the 90 s stall limit with a 60 s read limit.
  - The audiobooks crate keeps its own copy until plan 2 removes it.
- Create: `crates/pluginhost/tests/support/mod.rs` (copy of the Audiobookshelf fake's HTTP server, plus keep-alive)
- Test: `crates/pluginhost/tests/downloads.rs`

**Interfaces:**
- Produces:
  - `pub struct Downloads` with:
    - `pub fn new(root: PathBuf, events: impl Fn(usize, DownloadEvent) + Send + Sync + 'static) -> Downloads`, where the root is `data_dir(id)\downloads`
    - `pub fn start(&self, plugin: usize, job: DownloadJob)`, one job at a time per plugin, others waiting
    - `pub fn stop(&self, plugin: usize, job: &str)`
    - `pub fn remove(&self, plugin: usize, job: &str) -> Result<(), String>`
    - `pub fn status(&self, plugin: usize) -> Vec<DownloadStatus>`
    - `pub fn local_file(&self, plugin: usize, job: &str, file: &str) -> Option<PathBuf>`
  - A job's files are fetched with one `ureq::Agent` built once per job, so connections are reused.

- [x] **Step 1: Write the failing tests:**
  - Port every test in `crates/audiobookshelf/tests/download.rs` and `crates/audiobooks/src/downloads.rs` `mod tests` to the service API (same assertions).
  - Add `a_stopped_download_never_touches_the_disk_again_even_after_a_slow_answer`: the fake answers the first request after 1 s; `stop` arrives during the wait; the `.part` file's length and modified time are unchanged afterwards.
  - Add `one_connection_serves_every_file_of_a_job`: a keep-alive fake counts TCP accepts; a 3-file job makes 1.
  - Keep the budgets: 64 MB within 5 s, and 500 files scanned and resolved within 50 ms.
- [x] **Step 2:** Run `.\build.ps1 test --release -p prestissimo-pluginhost --test downloads`. Expected: FAIL.
- [x] **Step 3:** Implement by moving the code; add the stop check before every write (truncation included) and the per-job agent.
- [x] **Step 4:** Run the same command. Expected: PASS.
- [x] **Step 5:** Commit: "Plugin host: downloads move into the base, with the last review's two fixes".

Built as planned, with these differences:

- A `Downloads` serves one plugin's folder, the root it is given. `Services` makes one per plugin at its first download call, in `<its data folder>\downloads`; the plugin's number names it in events and keeps its queue. So `Services` now learns each plugin's id as its runner starts (`attach(plugin, id, inbox)`), and `Services::with_data_root(root)` puts the data folders elsewhere for tests. `Downloads::stall_after(limit)` injects the stall limit for a test, and `stop_all(plugin)` stops a plugin's jobs without a word when it stops or quits.
- On disk: `<root>\<job>\<name>`, with `job.txt` (the job's id and total bytes) written as it starts and `job.json` written last. A job's id is made safe as the Audiobooks plugin made a book's; a file's name keeps a short extension (one to eight letters and digits, in lower case) after its safe stem, a name the store uses itself gets a `_` in front, and a job with two files of one name is refused.
- The Audiobookshelf sign-in stays the plugin's: a file is fetched with the plugin's own headers, a 401 fails the job (no renewal), and a redirect is reported, not followed, since the headers would go with it.
- `DownloadFile` has no length in seconds, so "a file replaced on the server streams" became "a file changed on disk since is not given": `local_file` checks the file's size with one look, against the job's list of files read once and kept until the job changes here. It gives nothing while the job is under way or waiting. A partial job's total comes from `job.txt`.
- Progress goes to the plugin at most four times a second, always the first and the end of each file, never the same twice; then `Done`, `Stopped` or `Failed` (a stalled job fails, saying so).
- The ported tests stop through the service, so they stop at a place the fake file server sets (a stall, or a slow answer) rather than at a byte count. Ten books of 500 files became one job of 500 files, since a setup through the service forces every file to disk; its scan and the resolving of its 500 files are measured together against the 50 ms.
- Added: `a_download_with_nothing_arriving_is_let_go_after_the_stall_limit`, `a_plugin_downloads_through_the_host_into_its_own_data_folder` (the stand-in gains action `d`, so `run.rs` leaves `d` out of its plain keys), a unit test that a stopped fetch never trims its partial file (it fails with the trim before the check), a unit test for the names, and a test that `DownloadFile`'s Debug form shows only the headers' names and the address's scheme and host.
- Removing a job whose files the player service plays is not stopped first, as the Audiobooks plugin did: on Windows the removal then fails with a sentence. Plan 2 decides where that belongs.
- Measured: 64 MB in 0.41 s (budget 5 s); a job of 500 files scanned in 1 ms, and scanned with its 500 files resolved in 15.4 ms (budget 50 ms); 500 jobs found in 132 ms (budget 500 ms).
- Fixed in the phase 3 review (round 1):
  - A job stopped and started again at once never has two threads writing its files. Each thread of a job holds the job's files (one lock per job id) except while it waits on the network. The new thread waits only for a write the old one has under way, never for its network, and the old one, stopped, writes nothing after. Removing a job takes the same lock. The note after a checkpoint asks about the stop again.
  - A job's folder is one to one with its id. An id that is a safe name already, with no capital letters, keeps it (an Audiobookshelf book's id does). Any other id gets its safe name with a fingerprint of the whole id after a dot (FNV-1a, 16 hex digits).
- Fixed in the phase 3 review (round 2): progress keeps to four a second when a file has no size given. Only the first event and the end of each file skip the limit, and the store now says when a file ends. Before, a total that always equalled the bytes done made every read due. Such a file counts at the size its server gives (`Content-Length`, or a range's total), so a part way shows how far it has come. Test: `a_file_without_a_size_counts_the_servers_and_reports_at_most_four_times_a_second` (32 MB with no size, held part way; before the fix, 259 events in 0.77 s).
- Fixed after the phase 3 review: a file without a size given that came whole is not fetched again. Its size is the one the job's `job.json` notes, when the file is there at that size. Test: `a_whole_job_of_files_without_a_size_started_again_fetches_nothing` (before the fix, both files were fetched again).

### Task 10: Watching what plays, from every source

**Files:**
- Create: `crates/pluginhost/src/watch.rs`
- Modify: `crates/tui/src/lib.rs`: after each input batch, compare `app.now_playing()` with the last one published (song, state, or a seek of more than 2 s) and publish to the hub.
- Modify: `crates/pluginhost/src/player.rs`: publish on every player event except `Position`.
- Modify: `crates/pluginhost/src/calls.rs`: `ReportPlaying` and `Watch`.
- Test: `crates/pluginhost/tests/watch.rs`; add to `crates/tui/tests/dll_plugins.rs`

**Interfaces:**
- Produces: `pub struct WatchHub` with `pub fn set(&self, plugin: usize, on: bool)` and `pub fn publish(&self, playing: Playing)`, which sends `Event::Watch` to every plugin that is on, including the one playing.

- [x] **Step 1: Write the failing tests:**
  - `a_watcher_sees_apple_music_and_another_plugins_book` (in `dll_plugins.rs`): two fixture copies; one turns watching on with `w`; Apple Music plays a song, then the other copy plays a WAV; the watcher logs `watched <song>` then `watched <book title>`. Neither event carries a token or lyrics; assert the JSON has no `token` or `lyrics` field.
  - `twenty_watchers_hear_an_event_within_a_frame` (in `watch.rs`): under 16 ms, printed.
- [x] **Step 2:** Run both. Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run both. Expected: PASS.
- [x] **Step 5:** Commit: "Plugins can watch what plays, from Apple Music and every plugin".

Built as planned, with these differences:

- The player publishes Apple Music through `App::publish_playing()`, which both loops call after each pass, beside the media overlay: the window's (`lib.rs`) and the headless one's, since a headless player runs plugins too. It compares Apple Music's own state, not `app.now_playing()` (that is the plugin's while a plugin has the transport): what plugins play the host publishes itself. A song still loading is said once it plays or fails, and with nothing current the watchers hear the last song stopped. Its place while playing is the engine's last report moved on by the clock, not the progress bar, which moves only with the tick. `App::set_plugin_host(services)` wires it; `add_dll_plugins` calls it.
- One rule decides what is news, for every source: `prestissimo_pluginhost::changed` (another source, title, artist, album or length, another state, or a place more than `SEEK_SLACK` = 2 s from where the last one would be by now). The host keeps what the watchers last heard of each plugin and passes on only changes. So `WatchHub::publish` itself always sends, as planned.
- The player service tells the host after each event but `Position`, and also after each play, command, transport call and stop (`PlayerService::watched_by`), so a pause or a seek reaches watchers at once rather than at the next event. A book with chapters is heard as the media overlay shows it: the chapter as the title, the book as the album, the author as the artist, the place in the chapter.
- A report (`ReportPlaying`) is named by the plugin's id whatever its `source` says, stamped now when its `at_ms` is 0, and passed on only when it is news, so a plugin that reports each second does not flood watchers. `None` is heard as the last report stopped.
- A plugin that stops or quits watches no more, and watchers hear what it played stopped.
- The stand-in logs `watching` after it turns watching on, so a test knows the call was made. `watch.rs` also checks that a plugin that never turned watching on, or turned it off, hears nothing.
- Measured: a change reached 20 watchers in at worst 0.331 ms over 200 changes (budget 16 ms).
- Fixed in the phase 3 review (round 1):
  - Watchers hear the plugins compiled into the player too (Audiobooks until plan 2). `App::publish_playing` tells them what each one says it plays for AI clients, by its id, by the same rule, after each pass. `Services::hosts(plugin)` tells a DLL plugin from a compiled-in one.
  - A report of a plugin's own audio wakes the UI only when it is news by the same rule (a first or last report, another state, song or place). A plugin's mode redraws for the player service's now-playing line, never for a report, which it does not draw.
- Fixed in the phase 3 review (round 2):
  - `Playing` has a `speed` (1.0 when missing), and the rule moves the last place at that speed: a book at 2x playing on is no seek, and another speed is news. The player service gives its speed, a plugin's report its own, and a compiled-in plugin `prestissimo_inproc::Plugin::speed` (1.0 unless it says; the Audiobooks plugin gives its book's). Tests: `watch::tests::playing_on_at_speed_is_no_news_and_another_speed_is`, `a_watcher_hears_a_book_reported_at_2x_play_on_without_a_seek` (`watch.rs`, 10 extra events before the fix) and `a_watcher_hears_a_book_at_speed_play_on_without_a_seek` (`dll_plugins.rs`, at 3x).
  - A report sent before the plugin handled a transport command is out of date. The player sends a plugin playing its own audio its transport through `Services::send_transport`, which takes the state a Pause or Play gives at once, as before. That now stands until the plugin's thread has handled the command (the runner says so after each `Event::Transport`): a report that says otherwise and was sent before then, or stamped before the command, is dropped. So a report in flight as Apple Music takes the speakers back no longer pauses Apple Music again. Tests: `a_report_sent_before_the_plugin_handled_a_pause_never_undoes_it` (`watch.rs`) and `a_report_sent_before_a_plugin_handled_its_pause_never_pauses_apple_music_again` (`dll_plugins.rs`).
- Fixed after the phase 3 review: two reports from two threads of one plugin reach the watchers in the order they were kept. A report is told to the watchers before the lock on what is kept is let go, and `watched` is held while publishing; the locks go in one order (what is kept, `watched`, the hub, the inboxes). Test: `calls::tests::reports_from_two_threads_reach_the_watchers_in_the_order_they_were_kept` (2,000 rounds to 20 watchers; before the fix, 278 times a watcher ended on the older report).

### Task 11: Acting on the player

**Files:**
- Modify: `crates/pluginhost/src/calls.rs`:
  - `Act` with a search or playlist op is answered on the calling thread through `prestissimo_sources`, using the same paths `prestissimo-mcp` uses (`library.db` read-only per call, the Apple catalogue).
  - Any other op goes to `Bridge::act`.
- Modify: `crates/tui/src/plugin_bridge.rs` and `crates/tui/src/app.rs`: `Update::PluginAct` maps `ControlOp` onto `App::handle_control` (`NowPlaying`, `Play`, `Enqueue`, `Pause`, `Resume`, `TogglePause`, `Next`, `Previous`, `Seek`, `SetVolume`, `Queue`) and `PlayPlaylist` onto the app's playlist play. It replies on the channel.
- Test: add to `crates/tui/tests/dll_plugins.rs` and `crates/pluginhost/tests/run.rs`

**Interfaces:**
- Consumes: `prestissimo_sources` (Task 6), `App::handle_control`.
- Note: the catalogue is `AppleCatalogue::new(open_sign_in)` (see Task 6). The host is given the player's own sign-in trigger to pass to it, as `prestissimo-mcp` passes `player::open_sign_in`.

- [x] **Step 1: Write the failing tests:**
  - `a_plugin_can_play_queue_and_pause_apple_music` (TUI): `Play` of two `SongRef`s makes the `RecordingEngine` see `Play` of the first, and `Pause` makes it see `Pause`.
  - `a_plugin_searching_the_library_gets_songs_without_the_ui_thread` (host): a temp `library.db` with 50,000 songs; `SearchLibrary { query: "love", limit: 20 }` returns 20 within 100 ms; the bridge saw no call.
- [x] **Step 2:** Run. Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run. Expected: PASS.
- [x] **Step 5:** Commit: "Plugins can act on the player: play, queue, transport, search and playlists".

Built as planned, with these differences:

- `PlayPlaylist` is read on the plugin's thread through `prestissimo_sources`, as prestissimo-mcp's `play_playlist` reads it, and reaches the UI as `Play` of its songs from the first. `pick_playlist` moved from the MCP tools into `prestissimo-sources`, which both use now, so a name means the same to a plugin and to an AI client, and the UI thread never reads a playlist for a plugin. The TUI answers a search or playlist operation that reaches it anyway with an error.
- `Services::with_sources(library, catalogue)` gives the host its library and catalogue; without them, a search is refused with a sentence. `add_dll_plugins` passes `LocalLibrary` on `prestissimo_library::default_path()` and `AppleCatalogue::new` with the player's own sign-in trigger (`signin::request(Trigger::Background, ...)`, whose outcome comes back as `Update::SignInFinished`).
- A library search gives at most 1,000 songs (`SEARCH_MAX`), the catalogue its own 1 to 25. A query is trimmed and cut at 200 characters, and an empty one is refused.
- `NowPlaying` names its source: `apple-music`, or the id of the plugin that has the transport. A song still loading counts as playing.
- The stand-in's `A` acts with the operation in its setting `act` (now playing when unset), and its screen lists `A act`, so a test can press it in its mode.
- `run.rs` gained a budget lock, held by the key test and the search test, whose 50,000-song sync is heavy. Both tests check a little more: the host test also lists the playlists, refuses an empty query, and sends a playlist to the UI as `Play`; the TUI test also reads the queue and what plays, and gets an error for a volume of 101.
- Measured: 20 searches of a 50,000-song library through the host, the worst 2.12 ms (budget 100 ms).
- Fixed after the phase 3 review: `Queue` asks the player for at most `QUEUE_MAX` (500) songs, as prestissimo-mcp does. The constant moved to `prestissimo_protocol::control`, which both use. Test: `app::plugins::tests::a_plugin_asking_for_the_whole_of_a_huge_queue_gets_the_cap_within_a_frame` (`usize::MAX` on a 50,000-song queue; 500 songs, the worst of 20 0.19 ms, budget 16 ms).

### Task 12: Storage, secrets and settings pages

**Files:**
- Create: `crates/pluginhost/src/storage.rs`:
  - `settings.json` in the plugin's data folder.
  - Secrets in `secrets.json`, created owner-only with the code moved from `crates/audiobookshelf/src/private_file.rs` into `crates/pluginhost/src/private_file.rs`. The audiobookshelf copy stays until plan 2.
- Modify: `crates/pluginhost/src/calls.rs` (`DataDir`, `Setting`, `SetSetting`, `Secret`, `SetSecret`, `SettingsForm`)
- Modify: `crates/tui/src/settings_plugins.rs`: Enter on a loaded plugin opens Settings › Plugins › <name> with its form (`BlockView` in form mode); submitting sends `Event::Settings`.
- Test: `crates/pluginhost/tests/storage.rs`; add to `crates/tui/tests/dll_plugins.rs`

- [x] **Step 1: Write the failing tests:**
  - `settings_round_trip_and_secrets_are_owner_only` (host): after `set_secret`, `private_file::is_owner_only(secrets.json) == true`; the secret's value never appears in any `log` output or `Debug` string.
  - `a_plugin_settings_page_shows_its_form_and_sends_the_values` (TUI).
- [x] **Step 2:** Run. Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run. Expected: PASS.
- [x] **Step 5:** Commit: "Plugins get a data folder, settings, owner-only secrets and a settings page".

Built as planned, with these differences:

- `settings.json` is read at the first call and kept; each change writes the whole file to a new file beside it, then renames that over it. A `null` value removes a setting. A file that is not JSON (edited by hand, say) is moved aside to `.bad`, the store starts empty, and the plugins' log says so once.
- `secrets.json` is rewritten the same way, through a new file made owner-only with `private_file::create_new`, so it is owner-only from the moment it exists, each rewrite included. `None` removes a secret.
- `DataDir` makes the folder when asked. Nothing is made on disk before something is stored or the folder is asked for. A plugin with no data folder (`%APPDATA%` not a full path) has no settings: a read gives nothing, a write is refused with a sentence. Settings were kept in memory before; a host test that needs a setting as its plugin starts (`panic_in_new`, `drop_report`) now writes it into the plugin's `settings.json` first.
- Every host test that starts plugins has a data folder of its own, never `%APPDATA%`, since settings are files now. The TUI's tests that load plugins through `add_dll_plugins` (the headless ones and one start test) still look in `%APPDATA%` for the stand-in's settings, and never write there. `quit.rs` finds its plugin by name, as its data folder sits beside it.
- `Storage` is public, and its Debug form shows only how many settings and secrets it keeps. `Services` gains `send(plugin, event)`, which the settings page sends through, and a Debug form that shows only the plugins' ids, the watchers and what plays.
- The settings page: Enter on a loaded plugin opens Settings › Plugins › <name> only when the plugin has given a page (`Host::settings_form`); without one, Enter turns it on or off as before. Space, Left and Right always do. The page shows the form under the plugin's version and author, and takes every key but Ctrl and Alt ones, so `q`, digits and `,` type. Enter sends `Event::Settings` with the values, and Esc goes back to the section. Its keys are on its own last line, where the footer's Settings hint makes way, and they name no mode (a `BlockView` told no next mode names none). The form waits one per plugin in the inbox, as screens do (`Update::PluginSettingsForm`). A plugin that stops loses its page.
- The stand-in shows its page as it starts when its setting `settings_form` is true. Submitted, it keeps `password` as a secret and the rest as settings, logs `settings <the field ids>` (never the event, which holds the secret), and shows its page again with "Saved.".
- Added: `a_plugin_without_an_app_data_folder_keeps_no_settings_and_says_why`, `a_thousand_settings_read_and_write_within_budget`, and two unit tests of the storage (a file that is not JSON, and nothing made before something is stored).
- Measured: a setting written with up to 1,000 kept, p95 4.90 ms (budget 25 ms) and worst 26.3 ms; a setting read, the worst of 10,000 0.097 ms (budget 5 ms).
- Fixed after the commit, found in a read of the change: with a plugin's page open, the keys overlay (Alt+?) opened over it, but the next key went to the page, so Esc closed the page under the overlay. The overlay and Settings' questions now take keys first; the TUI test checks it.
- Fixed in the phase 3 review (round 1): the Debug forms of `Event::Form` and `Event::Settings` name the fields and never show their values, and a secret `Field` shows dots, so a password typed on a page never reaches a log through `{:?}` (a test in `boundary.rs`).

### Task 13: The window takes over from a headless player

**Files:**
- Modify: `crates/protocol/src/control.rs`: `ControlRequest::HandOver` and `ControlResponse::HandedOver { songs: Vec<SongInfo>, current: Option<usize>, position: f64, playing: bool, volume: u8 }`. Both ends change in this commit.
- Modify: `crates/tui/src/control.rs`: `pub fn hand_over(name: &str) -> Result<Option<HandedOver>>`. It connects as a client, sends one line and reads one line. `Ok(None)` means the player did not know the request.
- Modify: `crates/tui/src/app.rs` (headless side; it runs the folder's plugins since Task 7):
  - `HandOver` answers with the queue and position.
  - Then plugins quit (2 s limit each, through `Runner::quit`), and the process exits after the reply is flushed.
- Modify: `crates/tui/src/main.rs` (window side):
  - When `control::serve` fails with the pipe taken and this is the window, call `hand_over`.
  - On `Some`: wait up to 3 s for the pipe to free, serve it, load plugins, replace the queue and play from `position` when `playing`.
  - On `None` or an error: run without the pipe and without DLL plugins; the status line says "Another Prestissimo is running and could not hand over, so plugins are off."
  - Plugins load only after the pipe is served.
- Test: `crates/tui/tests/hand_over.rs` (a stand-in headless serving a test pipe name through `control::serve_on`)

- [x] **Step 1: Write the failing tests:**
  - `a_window_takes_the_queue_and_position_from_a_headless_player_and_plugins_load_once`.
  - `a_headless_player_that_does_not_know_hand_over_leaves_the_window_without_plugins`.
  - `requests_and_responses_round_trip`: extend the test in `crates/protocol/src/control.rs` with the new variants.
- [x] **Step 2:** Run `.\build.ps1 test --release -p prestissimo-tui --test hand_over` and `-p prestissimo-protocol`. Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run. Expected: PASS.
- [x] **Step 5:** Commit: "The window takes over from a headless player: queue, place and plugins".

Built as planned, with these differences:

- Consistent with Task 7: the headless player runs the folder's plugins as the player serving the pipe, and the window loads them only once it serves the pipe itself, so after the headless player's plugins have quit. Nothing loads a plugin twice at once.
- The window's side is a library function, so the test runs it: `control::take_over(notifier) -> TakeOver { off, handed, serving }` (and `take_over_on(name, ...)`). `main.rs` serves, loads plugins when `off` is None, plays on with `App::take_handed_over`, and puts `off` on the status line. `hand_over` and `HandedOver` (a struct with the response's fields) are in `crate::control`. `hand_over` runs its one exchange on a thread of its own and gives up after 5 s, so a player that never answers cannot hold the window.
- `serve` and `serve_on` return `Serving`. Dropped, the pipe is served until the process ends, as before; `Serving::stop` lets it go, which the test's stand-in headless player does where its process would exit. A taken pipe is the error `Taken`, so the window tells it from other failures.
- The headless side (`crates/tui/src/hand_over.rs`, a child module of `app`): `App::set_headless` marks the player; a window's player refuses `HandOver` with an error (the user is in it), which the window treats as "could not hand over". The answer is the queue in the order it plays (at most 50,000 songs; of a longer queue, the 50,000 from 1,000 before the current song), the current index, the place (the engine's last report moved on by the clock), whether it plays (a song still loading counts) and the volume.
- After answering, the headless player goes quiet at once (its engine shuts down, so the music never plays in two players), and every plugin hears Quit at once. They share the 2 s limit, as at any quit (`Plugin::quitting`, then the drop's `finish_quit`), rather than `Runner::quit` with 2 s each in turn (Review Focus 1). Its loop ends; it exits once the answer has reached the window: the pipe server flushes the answer (`FlushFileBuffers` waits until the window has read it) and sends `Update::HandOverSent`, waited for at most 2 s. A request that comes meanwhile is refused with a sentence. A player that handed over saves no state: the window keeps it now.
- `hand_over` gives `Ok(None)` for an error answer that starts "malformed request", which is what an older player's server says to a line it cannot read. When the ask fails, the window tries to serve once more, as the other player may have just exited.
- After a hand-over, the window waits for the pipe in steps of 10 ms, up to 3 s. If it never frees, the window still plays on what was handed over, without the pipe and plugins, with the same status line.
- The window takes the queue in the order heard (shuffle off), on the current song, at the volume handed over. A song that was playing plays on from its place; one that was paused waits paused there, and Space plays it from there. It is applied before the warm-up, so the engine starts once.
- `prestissimo_tui::Inbox::try_recv` is public, so the test's older player can read its inbox. The TUI gains `serde` as a dev-dependency: the test reads the request with the request enum as it was before, to get an older player's words exactly.
- Added: `only_a_headless_player_hands_over_and_once_it_has_it_takes_no_more_requests`, `a_paused_song_handed_over_waits_paused_and_space_plays_it_from_its_place`, `a_queue_of_fifty_thousand_songs_hands_over_within_budget` (budgets 500 ms for the answer through the pipe, 100 ms to play on) and, in `control.rs`, `a_second_server_on_the_same_name_is_refused_until_the_first_lets_it_go`.
- Measured: a window took over from a headless player with the stand-in plugin in 10.8 ms. 50,000 songs were handed over through the pipe in 71.7 ms and played on in 7.5 ms.
- Fixed in the phase 4 review (round 1):
  - A hand-over the headless player's loop came to only after its pipe server had told the window it was busy still ran: the music stopped, the plugins quit and the player exited with nobody taking over, while the window ran without the pipe. A hand-over now goes to the loop as `Update::HandOver` with a `HandOverClaim`. The loop carries it out only if it takes the claim before the server gives up on the answer (`REPLY_TIMEOUT`); otherwise it drops it and plays on, and the window is told `NOT_HANDED_OVER`. A claim the loop took is answered however long that takes, and the window's wait for the answer (`HAND_OVER_ANSWER`, now 8 s) outlasts the connecting and the server's wait. Tests: `a_hand_over_the_headless_player_comes_to_too_late_is_dropped_and_it_plays_on` (the stand-in's loop starts only after the window had its answer; before the fix, its NowPlaying through the pipe said the player was shutting down) and, in `control.rs`, `a_hand_over_the_loop_comes_to_too_late_is_dropped_and_one_it_took_on_is_answered`.
  - A window that got no answer to go by tried the pipe once only, so a headless player on its way out (idle, say) kept it at that instant, and the window ran without it. A headless player now closes its inbox as its loop ends (`App::close_inbox`), so a request is told at once that it is shutting down. The window tells a no (`Refused`: a window of its own, another window taking over, too busy, or an older player) from no answer at all; after a no it tries once more, and otherwise it waits for the pipe as after a hand-over. Tests: `control::tests::a_window_waits_for_a_player_on_its_way_out_to_let_the_pipe_go` (before the fix, the window ran without the pipe), `a_player_that_says_no_is_not_waited_for`, and `headless::tests::a_request_that_comes_as_it_exits_is_told_at_once_that_it_is_shutting_down` (before the fix, 403 ms, until the slow plugin had quit).
  - `HAND_OVER_WAIT` was 3 s, under the headless player's exit after a hand-over. It is now that exit's bound with a second to spare: `QUIT_LIMIT` + `EXIT_GRACE` + `DROP_MARGIN` + `STOP_WAIT` + 1 s, 4.75 s. When the pipe never frees after a hand-over, the status line says the window took over but the other player kept remote control (`TOOK_OVER_WITHOUT_PIPE`), not that it could not hand over. Test: `control::tests::a_hand_over_whose_pipe_never_frees_says_so`.
  - The wait for the answer to reach the window before the headless player exits had no test. `a_headless_player_that_handed_over_exits_only_once_the_window_has_read_its_answer` holds off reading for 600 ms and checks the player went only after that; with the wait removed, it fails.
  - The words of the hand-over (`HAS_A_WINDOW`, `HANDING_OVER`, `NOT_HANDED_OVER`, `SHUTTING_DOWN`) live in `control.rs`, which both sides use. The older player's stand-in in `a_headless_player_that_does_not_know_hand_over_leaves_the_window_without_plugins` answers `Update::HandOver` too, and the test checks the window did not wait for the pipe.
- Fixed in the phase 4 review (round 2): the guide told a plugin to note at Quit whether it was playing and to decide at Started whether to play on, but Started and Quit carry nothing, so the only rule a plugin could build played its book at every start, in a headless player too. The plugin now hears it from the host. `ControlResponse::HandedOver` gains `plugin` (missing from an older player's answer, so None): the id of the plugin with the transport while it plays or is about to (`App::plugin_playing`). The window's `take_handed_over` sends that plugin `Event::PlayOn` (`App::play_on`), after the Started it heard as it loaded, since the runner sends Started before its inbox. A new SDK event: a plugin built without it reads it as a kind it does not know. Tests: `a_plugin_playing_in_the_headless_player_hears_play_on_in_the_window` (through the pipe: Started and Quit in the headless player, then Started and PlayOn in the window, once), `a_plugin_paused_in_the_headless_player_is_not_told_to_play_on`, the first hand-over test (Apple Music playing: no plugin named, no PlayOn heard), `control::tests::a_hand_over_whose_pipe_never_frees_says_so` (the name reaches the window), and the round trips in `boundary.rs` and `prestissimo_protocol::control`.

### Task 14: Licensing and documentation

**Files:**
- Create: `PLUGIN-EXCEPTION.md`, the additional permission under AGPL-3.0 section 7, worded:

  > As a special exception, the copyright holders of Prestissimo give you permission to combine Prestissimo with a plugin, and to distribute that plugin under terms of your choice, provided that the plugin communicates with Prestissimo only through the plugin interface defined by the `prestissimo-plugin` crate (the `Plugin` trait, the `export!` macro and the functions it exports, and the host functions it calls). This exception applies to the plugin and not to Prestissimo: Prestissimo itself, and any modified version of it, remains under the GNU Affero General Public License version 3.

  The owner checks this wording before the SDK tag is published (plan 3).
- Create: `docs/plugins.md`, the authoring guide for the template (plan 3 copies it):
  - the manifest,
  - the `Plugin` trait and `export!`,
  - each `Host` method in a line,
  - building blocks,
  - the development loop (build the DLL and copy it with its manifest into `%LOCALAPPDATA%\prestissimo\plugins\<id>\`),
  - the rules (no blocking on calls the host makes into you; a Pause is reflected at once).
- Modify: `README.md`: a "Plugins" section for users (Settings › Plugins, the plugins folder) and a "Licence" line naming the exception.
- Modify: `CLAUDE.md`: architecture for `crates/plugin` (SDK, MIT), `crates/plugin-fixture`, `crates/pluginhost`, `crates/sources` and `crates/inproc`; how plugins load; the budgets.
- Modify: `docs/superpowers/specs/2026-12-15-plugin-system-design.md`: none, unless something changed while building; note it there if so.

- [x] **Step 1:** Write the files. Check for em dashes: `rg "\x{2014}" README.md CLAUDE.md docs/plugins.md PLUGIN-EXCEPTION.md crates/plugin crates/pluginhost` finds nothing.
- [x] **Step 2:** Run `.\build.ps1 test --release --workspace --no-fail-fast`. Expected: 0 failed; the count printed.
- [x] **Step 3:** Commit: "Plugins: the SDK is MIT, Prestissimo gains a plugin exception, and an authoring guide".

Built as planned, with these differences:

- `PLUGIN-EXCEPTION.md` holds the wording as given, under a heading naming AGPL section 7, with a few plain lines after it on what it means. The owner still checks the wording before the SDK tag is published (plan 3).
- `crates/plugin` was already MIT with its own `LICENSE` (Task 2), as is `crates/plugin-fixture`.
- `docs/plugins.md` describes the API as built: the manifest and its id rules, `Plugin` and `export!`, every event, each `Host` method in a line, the building blocks (with `Screen::back` and `Event::Back`) and the keys the player handles, the player service (and playing one's own audio), downloads, watching, acting, storage and settings pages, where plugins run (the headless player and the hand-over), the development loop with the test kit, the wire shape across the boundary, and the rules. Its SDK dependency names the tag `plugin-api-v1`, which plan 3 publishes.
- The README's "Plugins" section is for users (the folder, Settings › Plugins, the log, where plugins run); the licence line went into its existing "License" section.
- `CLAUDE.md` also gained two conventions: no lyrics and no secrets through the plugin API or its Debug forms, and the plugin API changes only by adding optional fields within a version.
- The spec gained a section, "Changed while building", for what this plan changed in it.
- The whole workspace: 984 passed, 0 failed, 20 ignored.
- Fixed in the phase 4 review (round 1), in `docs/plugins.md`: the Hello example says it needs `mode = true`, and the events table says `ModeOpened` comes only to a plugin with a mode. `local_file(job_id, file_id)` names its parameters, here and on `Host::local_file` and `HostCall::LocalFile`, and says it takes the file's `id`, not its `name`. Building blocks say that on a form, and while a search box is open, actions are neither shown nor sent, their keys typed as text. "Where plugins run" says only Apple Music's queue, place and volume cross over in a hand-over: a plugin playing in the headless player hears Quit, so it notes its place and whether it played, and decides on Started whether to play on. The README says the plugins stop in the headless player and start again in the window.
- Fixed in the phase 4 review (round 2), in `docs/plugins.md`: "Where plugins run" no longer asks a plugin to decide on Started, which comes at every start. The events table has `PlayOn`, and `Quit` says it also comes as a headless player hands over. The guide says to note the place at Quit and play on only at `PlayOn` (see Task 13). The SDK's crate docs say the same, and the README says a plugin that was playing is told to play on.
