# The plugin marketplace, the template and the index (plan 3 of 3) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking. In this repo the owner's standing rule replaces the per-task agent loop with a Workflow: implement, then a separate Opus FIND, FIX and fresh VERIFY per task.

**Goal:** Anyone can find, install, update and remove plugins from Settings or the command line, and anyone can make one with "Use this template". The template repo and the index repo are authored and tested in this repo. Publishing them, the SDK tag and the Audiobooks repo are listed last, for the owner's go-ahead.

**Architecture:**
- A `market` module in `prestissimo-pluginhost` reads the index (fetched when asked, cached for a day) and installs, updates and removes plugins. It checks the DLL's SHA-256 and the API version, and swaps a DLL a running Prestissimo holds at its next start, never half way (`tidy`, as the player starts).
- The command line (`plugin_cli.rs`) and Settings (a marketplace page of building blocks, `settings_market.rs`) use it off the UI thread.
- `templates/prestissimo-plugin/` and `templates/prestissimo-plugins/` hold the template and index repos' content, checked locally (the template against the SDK by path).

**Tech Stack:**
- Rust (MSVC, x86-64): `ureq` 3, `sha2` 0.11 (already in `Cargo.lock`), `serde_json`.
- GitHub Actions with bash, `git`, `gh`, `jq` and `cargo`; no checkout or setup action, and no JavaScript written.

**Spec:** `docs/superpowers/specs/2026-12-15-plugin-system-design.md`, "Settings and the marketplace", "The template repo" and "The index". Plans 1 and 2 as built: `docs/superpowers/plans/2026-12-15-plugin-host.md`, `2026-12-16-audiobooks-plugin.md`. The API: `docs/plugins.md`.

## Global Constraints

- Windows on x86-64 with MSVC only. Run every build and test from the repo root as `powershell -NoProfile -File .\build.ps1 <args> > $env:TEMP\prs-<name>.txt 2>&1`, then read the file. Steps give `<args>` and `<name>`. Quote `'--'` before test-binary arguments.
- These budget tests flake on a busy machine; rerun one alone before counting it as a failure: `setup::tests::budget_codex_edit_of_a_1mb_config_under_100ms`, the library's big_library and read_only budgets, the 50k tests in `crates/tui/tests/ui.rs`, the `dll_plugins` flood test, and this plan's own budgets.
- The index is `https://raw.githubusercontent.com/latticelabs-au/prestissimo-plugins/main/index.json`; `owner/repo` installs take `https://github.com/<owner>/<repo>/releases/latest/download/<file>`. Prestissimo never calls GitHub's API, so users never meet its rate limits.
- The index is fetched when the marketplace opens, or a command needs it, and cached for a day in `%LOCALAPPDATA%\prestissimo\plugin-index.json`. Never in the background, never on the UI thread.
- Every address fetched is `https`, or on this PC (`127.0.0.1`, `localhost`: the tests). Redirects (GitHub's release links) are followed, at most 5, each held to the same rule.
- Limits: the index 8 MiB, a manifest 64 KiB, a DLL 256 MiB.
- Budgets: an index of 2,000 plugins reads within 50 ms; searching it in the marketplace, a key and a frame within 16 ms; a 32 MB plugin from localhost installs within 2 s; start with 20 plugins, `tidy` included, within 150 ms.
- The UI thread never waits on the network or the disk for this. Idle CPU stays 0%.
- A call for the owner: the release workflow attests with `actions/attest-build-provenance`, GitHub's own action, written in JavaScript by GitHub. Nothing else can make an attestation (`gh attestation` only verifies). Nothing else here runs JavaScript.
- Outward steps (pushes, tags, repos, releases, topics, workflows run on GitHub) are only in Task 8, each with the owner's go-ahead. Nothing else in this plan reaches GitHub.
- Prose in code, docs, UI text, scripts and commits: plain short sentences, no em dashes. Commit subjects are plain sentences, with no "Co-Authored-By" and no mention of Claude or AI. No `reset --hard`, no force, no stash. Do not touch `C:\Users\me\src\prs-modes-scratch`.

## Review Focus

1. **A DLL that does not match the index is installed anyway, or a half-downloaded one is left where it loads.** Tests in Task 2.
2. **Updating or removing a plugin that a running Prestissimo holds:** Windows refuses to overwrite or delete a loaded DLL, and a half-done swap leaves a new manifest beside an old DLL. Tests in Task 2.
3. **A hostile or broken index reaches the disk or the screen:** an id like `..\x`, an address that is not `https`, a repository off GitHub, a short SHA-256, two entries with one id, an index too big. Tests in Tasks 1 and 2.
4. **The marketplace waits on the network on the UI thread, or fetches in the background.** Test in Task 4.
5. **The index lists a build it should not:** not made from the template, not attested, its tag not its manifest's version, or the later of two repos claiming one id. And a release published without the topic. Dry runs in Tasks 5 and 6.

---

### Task 1: The index, fetched and cached

**Files:**
- Create: `crates/pluginhost/src/market/mod.rs` (`pub mod market;` in `lib.rs`).
- Modify: `crates/pluginhost/src/manifest.rs`: `pub fn check_id(id: &str) -> Result<(), String>`, the id rules `Manifest::parse` uses now (`valid_id`, `reserved_id`), so the market applies the same ones.
- Modify: `crates/pluginhost/Cargo.toml` (`sha2 = "0.11"`, for Task 2).
- Test: `crates/pluginhost/tests/market.rs` (the fake HTTP server in `tests/support/mod.rs`).

**Interfaces:**
- `pub const INDEX_URL: &str`, `pub const CACHE_FOR: Duration` (24 h), `pub const INDEX_MAX: u64` (8 MiB).
- `#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)] pub struct Index { pub version: u32, #[serde(default)] pub generated: String, pub plugins: Vec<IndexEntry> }`.
- `pub struct IndexEntry { pub id, pub name, pub author, pub description, pub repository, pub version: String, pub api: u32, pub manifest: String, pub dll: String, pub sha256: String }`: `manifest` and `dll` are the release's download addresses. Unknown fields are ignored.
- `Index::parse(bytes: &[u8]) -> Result<Index, String>`:
  - An index `version` other than 1 is refused: "The plugin list is made for a newer Prestissimo."
  - An entry that is not sound is dropped: an id `check_id` refuses, an address that breaks the address rule, a `repository` that is not `https://github.com/<owner>/<repo>`, a `sha256` that is not 64 hex digits, a second entry with an id already taken.
  - `Index::get(&self, id: &str) -> Option<&IndexEntry>`.
- `pub struct Market` with `pub fn new(index_url: String, github: String, root: PathBuf, cache: PathBuf) -> Market` and `pub fn standard() -> Option<Market>` (`INDEX_URL`, `https://github.com`, `plugins_dir()`, `%LOCALAPPDATA%\prestissimo\plugin-index.json`; None without a full `%LOCALAPPDATA%`).
- `#[derive(Clone, Debug, PartialEq)] pub struct Fetched { pub index: Index, pub at: SystemTime, pub stale: bool }`.
- `Market::index(&self, now: SystemTime) -> Result<Fetched, String>`: the cache while younger than `CACHE_FOR`; otherwise fetched, kept, and given. A failed fetch with a cache gives the cache with `stale: true`; without one, why in a sentence.
- `Market::cached(&self) -> Option<Fetched>`: never the network.

- [x] **Step 1: Write the failing tests:**
  - `an_index_reads_and_drops_what_is_not_sound` (Review Focus 3): ids `..\x`, `Con`, `apple-music`; an `http` DLL off this PC; a repository on another host; a short SHA-256; a second `fixture` (the first kept); an unknown field (ignored); `version: 2` (refused whole).
  - `the_index_is_fetched_once_a_day_and_a_failed_fetch_falls_back_to_the_cache`: the fake counts requests; a second `index` within the day makes none; a day later with the fake down gives the cache, `stale`.
  - `an_index_over_its_limit_is_refused_without_reading_it_all`.
  - `an_index_of_2000_plugins_reads_within_budget`: under 50 ms, printed.
- [x] **Step 2:** Run `test --release -p prestissimo-pluginhost --test market` (`prs-market`). Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run the same, then `test --release -p prestissimo-pluginhost` (`prs-host`). Expected: PASS.
- [x] **Step 5:** Commit: "Plugin host: the plugin list, fetched when asked and kept for a day".

**Deviations (Task 1):**
- An entry with an empty name or version is dropped too, and control characters in an entry's
  text (a line break, an escape) become spaces, so nothing in the list can reach the terminal as
  a control sequence (Review Focus 3).
- `check_id` gives its own sentences (`"Con" is not a plugin id: ...`). `Manifest::parse` keeps
  its messages, from the same two rules.
- The kept list is `{"at": <seconds>, "index": {...}}`, checked again as it is read. `cached()`
  marks it `stale` when it is a day old or more; `index` marks it stale when a fetch failed.
- `Market` also gives `root()` and `github()`, and the module gives `GITHUB`, `MAX_REDIRECTS`,
  `sound_address`, `github_repo` and `owner_repo`, for Tasks 2 and 3.
- The fake HTTP server's `Response` gained `no_length` (no Content-Length, the body ends as the
  connection closes) and `bytes()`, so the limit test covers an answer of unknown length.

### Task 2: Installing, updating and removing, and tidying at start

**Files:**
- Create: `crates/pluginhost/src/market/install.rs`.
- Modify: `crates/pluginhost/src/loader.rs`: `discover` skips folders whose names start with `.`.
- Modify: `crates/tui/src/plugins_dll.rs`: `add_dll_plugins` calls `tidy(&root)` before loading, in a player that runs plugins (never in `Runs::Elsewhere`).
- Test: `crates/pluginhost/tests/install.rs` (fake releases on the fake HTTP server, serving the stand-in's DLL); `crates/pluginhost/tests/load.rs`.

**Interfaces:**
- `pub const MANIFEST_MAX: u64` (64 KiB), `pub const DLL_MAX: u64` (256 MiB).
- `pub struct Installed { pub id: String, pub name: String, pub version: String, pub before: Option<String> }`; `pub enum Removed { Gone, AtNextStart }`.
- `Market::install(&self, entry: &IndexEntry) -> Result<Installed, String>`, in this order:
  1. `entry.api` must be `API_VERSION`: "<name> is made for plugin API <n>; this Prestissimo speaks 1."
  2. The manifest (at most `MANIFEST_MAX`) is read with `Manifest::parse`; its id, API and version must be the entry's.
  3. The DLL is fetched to `<root>\.incoming\<id>\<dll>.part` (at most `DLL_MAX`), its SHA-256 counted as it arrives. A mismatch deletes it: "The download did not match the plugin list, so nothing was installed."
  4. Placing: `<root>\<id>\` made; an old DLL renamed to `<dll>.old` (Windows renames a loaded DLL, but never overwrites or deletes one); the new DLL renamed in; `manifest.toml.new` written and renamed over `manifest.toml`. A failure on the way puts the old DLL back.
- `Market::install_repo(&self, owner_repo: &str) -> Result<Installed, String>`: `owner/repo` in letters, digits, `-`, `_` and `.`; the latest release's `manifest.toml`, then its DLL (`Manifest::dll_name`), from `<github>/<owner>/<repo>/releases/latest/download/`. Only the manifest and the API are checked, as the spec says; placed the same way.
- `Market::update(&self, id: &str, index: &Index) -> Result<Option<Installed>, String>`: from the index when it lists a newer version (`newer`), else from the manifest's `repository` when that is on GitHub; None when it is the newest.
- `Market::remove(&self, id: &str) -> Result<Removed, String>`: the folder deleted; with its DLL loaded, the DLL renamed `.old`, the manifest deleted and a `removed` file left: `AtNextStart`.
- `pub fn tidy(root: &Path)`: a `manifest.toml.new` beside its DLL is renamed over the manifest (an install cut off between the two); `.old` and `.part` files are deleted (one still loaded stays, quietly); a folder with `removed` and no manifest is deleted; `.incoming` is emptied.
- `pub fn newer(a: &str, b: &str) -> bool`: `a` is a newer version than `b`, comparing dotted numbers.

- [x] **Step 1: Write the failing tests** in `install.rs`:
  - `installing_checks_the_sha256_the_api_and_the_id_before_anything_is_placed` (Review Focus 1): each wrong one leaves no `<id>` folder and says why.
  - `an_interrupted_download_leaves_nothing_that_loads` (Review Focus 1): the fake cuts the DLL off; an installed earlier version still loads, unchanged.
  - `updating_a_plugin_whose_dll_is_loaded_swaps_it_for_the_next_start` (Review Focus 2): the installed DLL is held with `load`; `update` gives the new manifest and DLL, the old one as `.old`; `tidy` leaves it while held, deletes it once dropped.
  - `removing_a_loaded_plugin_finishes_at_the_next_start` (Review Focus 2).
  - `an_install_cut_off_between_the_dll_and_the_manifest_is_finished_by_tidy`.
  - `installing_by_owner_and_repo_takes_the_latest_release_and_checks_the_manifest_and_api`.
  - `addresses_that_are_not_https_and_unsound_names_are_refused` (Review Focus 3): an `http` address that is not local, `owner/repo` with `..`.
  - `a_32_mb_plugin_installs_within_budget`: under 2 s from localhost, printed.
  - In `load.rs`, `twenty_plugins_are_found_and_loaded_within_budget` runs `tidy` first and stays under 150 ms.
- [x] **Step 2:** Run `test --release -p prestissimo-pluginhost --test install` (`prs-install`). Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run the same, then `test --release -p prestissimo-pluginhost` (`prs-host`) and `-p prestissimo-tui --test dll_plugins` (`prs-dll`). Expected: PASS.
- [x] **Step 5:** Commit: "Plugin host: install, update and remove plugins, checked, and never half swapped".

**Deviations (Task 2):**
- Placing writes `manifest.toml.new` after the old DLL goes aside and before the new DLL comes
  in, not after. So a `.new` beside its DLL always means the new DLL came in, and `tidy` can
  finish it; a `.new` whose DLL is missing means the install stopped before the DLL came in, and
  `tidy` undoes it (the `.new` deleted, the old DLL renamed back from `.old`). A `.new` that does
  not read as a manifest is deleted.
- The old DLL goes aside as `<dll>.old`, or `<dll>.<n>.old` while an older one is still held. An
  aside DLL nothing holds is deleted at once; `tidy` deletes the rest.
- `remove` leaves the `removed` file first, then deletes the manifest and the DLL (renamed `.old`
  when it is loaded), then the rest. `discover` skips a folder with a `removed` file and no
  manifest, so a plugin removed while it ran is not listed. Installing it again in the same run
  deletes the `removed` file (and `tidy` deletes one beside a manifest).
- `Market::installed(id)` gives the installed manifest, for `update` and the command line.
- `update` takes a plugin the list has from the list alone. For one the list lacks it reads the
  repository's latest manifest first, and fetches the DLL only when that version is newer.
- `install` also checks the entry's id with `check_id`, for an entry made by hand.
- A download whose length is known and that ends short is refused as cut off, whether or not a
  SHA-256 was given (an `owner/repo` install has none).
- The fake HTTP server's `Response` gained `cut_after`. The test versions of the stand-in differ
  by bytes after the DLL's end, which Windows loads as before.
- `crates/tui/tests/dll_plugins.rs` gained
  `the_player_that_runs_the_plugins_tidies_their_folder_first_and_another_leaves_it`, and
  `load.rs` gained `folders_starting_with_a_dot_and_plugins_removed_while_they_ran_are_not_listed`.

### Task 3: The command line

**Files:**
- Create: `crates/tui/src/plugin_cli.rs` (`pub mod plugin_cli;`).
- Modify: `crates/tui/src/main.rs`: `Some("plugin")` branches off before Windows Terminal is involved, as `setup` does.
- Test: `crates/tui/tests/plugin_cli.rs` (the fake server from `crates/pluginhost/tests/support/mod.rs`, by `#[path]`).

**Interfaces:**
- `pub fn run(args: &[String]) -> i32` (the standard market and state file, printing to stdout) and `pub fn run_with(args: &[String], market: &Market, state: &Path, out: &mut dyn Write) -> i32`.
- Commands, each answered in plain lines:
  - `list`: each installed plugin from `discover`, with its version, on or off (`load_plugins_off`), and a newer version from the cached index only. Never the network.
  - `install <id>`: from the index (fetched or cached). `install <owner/repo>`: by `install_repo`. "Installed Audiobooks 1.0.0. It starts the next time Prestissimo starts."
  - `update [<id>]`: one plugin, or every installed one.
  - `remove <id>`: "Removed Audiobooks." or "Audiobooks goes the next time Prestissimo starts."
  - Anything else prints the usage and gives 2. A failure gives 1 and its sentence.

- [x] **Step 1: Write the failing tests:**
  - `install_list_update_and_remove_through_the_command_line`.
  - `list_never_reaches_the_network`: the fake sees no request.
  - `an_unknown_command_prints_the_usage_and_fails`.
- [x] **Step 2:** Run `test --release -p prestissimo-tui --test plugin_cli` (`prs-cli`). Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run the same. Expected: PASS.
- [x] **Step 5:** Commit: "prestissimo plugin install, update, remove and list".

**Deviations (Task 3):**
- `run` and `run_with` take the words after `plugin`.
- `list` says "No plugins are installed." for an empty folder, and lists a folder that is not a
  plugin with why ("broken: The folder has no manifest.toml.").
- `update` says "Updated <name> from <old> to <new>. It starts the next time Prestissimo
  starts." or "<name> <version> is the newest." Without an id it runs for every plugin, a line
  each, and a failure gives 1 after the others ran. With an id it checks the plugin is installed
  before it fetches anything.
- When the plugin list cannot be fetched and none is kept, `install <id>` and `update` fail with
  why: they never fall back to the repositories, so a plugin in the list is never updated around
  the list's checks.
- `install <id>` and `remove <id>` check the id with `check_id` first. `remove` leaves the
  plugin's data and whether it is on or off.
- `sha2` is a dev-dependency of `prestissimo-tui`, for the fake plugin list's SHA-256s.

### Task 4: The marketplace in Settings

**Files:**
- Create: `crates/tui/src/settings_market.rs` (a child of settings, like `settings_plugins.rs`).
- Modify: `crates/tui/src/settings.rs`:
  - `Request::PluginIndex { fetch: bool }`, `Request::InstallPlugin(String)`, `Request::UpdatePlugin(String)`, `Request::RemovePlugin(String)`;
  - `Outcome::PluginIndex(Result<Fetched, String>)` and `Outcome::PluginChanged { id: String, said: Result<String, String>, found: Vec<(Found, LoadState)> }`;
  - `Jobs` gains `plugin_index(&mut self, fetch: bool) -> Result<Fetched, String>`, `install_plugin`, `update_plugin` and `remove_plugin(&mut self, id: &str) -> Result<String, String>`, with `SystemJobs` on `Market::standard()`.
- Modify: `crates/tui/src/settings_plugins.rs`: a "Browse plugins" row; on a plugin's row, `u` updates when the cached index has a newer version (its value says so) and `x` removes, asked first.
- Modify: `crates/tui/src/plugins_dll.rs`: `LoadState::NextStart`, a plugin installed, updated or removed here, which takes effect at the next start.
- Test: unit tests in `settings_market.rs`, with the fake `Jobs` of `settings.rs`'s tests.

**Interfaces:**
- `pub struct MarketPage { pub view: BlockView, fetched: Option<Fetched>, detail: Option<String> }`. Keys go to the view as on a plugin's page, all but Ctrl and Alt ones.
- Opening Settings › Plugins asks `PluginIndex { fetch: false }` once, for the Update marks. "Browse plugins" asks `PluginIndex { fetch: true }`. Nothing else asks.
- The list: `Body::List` with id `market` and `Search::Local`; a row per plugin (`text` its name, `detail` "installed", "update <version>" or its author, `search` its name, id, author and description). Actions `i install` and `u update`, on the row. `back: Some("plugins")`. Before the list: `Body::Text` "Fetching the list of plugins...". A stale list says from when.
- Enter: the details as `Body::Page` (description, author, repository, its version and the one installed, its API), `back: Some("marketplace")`.
- Installing shows "Installing <name>..." as a notice, then what the worker said. Settings lists the folder anew (`found`).

- [x] **Step 1: Write the failing tests:**
  - `the_plugin_list_is_fetched_only_when_the_marketplace_opens` (Review Focus 4): Settings and its frames ask only `fetch: false`; Browse asks `fetch: true` once; no `Jobs` call runs on the UI thread (the fake records the thread).
  - `i_installs_and_u_updates_the_plugin_under_the_cursor_and_settings_lists_it_for_the_next_start`.
  - `removing_is_asked_first`.
  - `a_list_that_could_not_be_fetched_says_why_and_a_stale_one_says_when`.
  - `a_marketplace_of_2000_plugins_searches_within_a_frame`: 200 keystrokes, each with a full draw at 200 by 60; the worst under 16 ms, printed.
- [x] **Step 2:** Run `test --release -p prestissimo-tui --lib settings_market` (`prs-market-ui`). Expected: FAIL.
- [x] **Step 3:** Implement.
- [x] **Step 4:** Run the same, then `test --release -p prestissimo-tui` (`prs-tui`). Expected: PASS.
- [x] **Step 5:** Commit: "Settings: browse, install, update and remove plugins".

**Deviations (Task 4):**
- The module is `crate::app::settings::market` (the file `settings_market.rs`), so its tests run
  with `--lib settings::market`; `--lib settings_market` matches none.
- `Outcome::PluginChanged` carries `found: Option<Vec<Found>>`: the plugins folder as the worker
  found it after the change (None when the job failed unexpectedly). The worker cannot know what
  became of each plugin at this run's start, so Settings keeps that for every folder but the one
  changed (and any new one), which is `LoadState::NextStart`. `Jobs` also gains
  `plugins_found()`.
- `SystemJobs` installs, updates and removes through `plugin_cli`'s `install_plugin`,
  `update_plugin` and `remove_plugin` (made public), so Settings and the command line say the
  same sentences.
- `MarketPage` also holds `failed`, why the list could not be fetched. `PluginsInfo` holds the
  list for the update marks, whether the kept list was asked for, the list answers awaited in
  order (the worker answers in order, so the quiet ask's answer never fills the marketplace), and
  the plugins being changed (one change at a time per plugin).
- Settings is one page, so the kept list is asked for the first time Settings opens with its
  Plugins section, not as a Plugins page opens.
- `PluginEntry` gained `removed`: a plugin removed while it ran here (or in another Prestissimo)
  stays listed, "Removed: it goes at the next start". One removed that was not running goes from
  the list at once.
- A plugin's row names a newer version as "update <version> (u)", and its line under the page
  says `u` updates it. `i` on an installed plugin, and `u` on one not installed or already the
  newest, say so instead of asking the worker.
- `settings_ui.rs` draws the marketplace in the page's place, with its title row, and the
  question before removing a plugin (`Confirm::RemovePlugin`). The marketplace's keys go through
  `plugin_page_key`, so `app.rs` is unchanged.
- The keys overlay lists `u` and `x` on a plugin and the marketplace's keys. The README's Keys and
  Plugins sections are left for Task 7.
- The tests use a fake `Jobs` of their own (`MarketJobs`): it holds a plugin list and a plugins
  folder and notes the thread of each call. `settings.rs`'s `FakeJobs` gained the new methods.

### Task 5: The template repo's content

**Files** under `templates/prestissimo-plugin/`:
- `README.md` for people: "Use this template", renaming (id, name, the lib name that makes `<id>.dll`), developing (`install-dev.ps1`, Settings › Plugins, `plugins.log`), testing, releasing (a `v<version>` tag, the `prestissimo-plugin` topic, the index within the hour), and licences (the template is MIT; a plugin may use any).
- `AGENTS.md` for AI assistants: the rules of `GUIDE.md` in short, the commands, and what done means (the tests pass, nothing waits in `event`, no secret in a log). `CLAUDE.md`: "Read AGENTS.md."
- `GUIDE.md`: a copy of `docs/plugins.md`.
- `LICENSE` (MIT), `.gitignore` (`target/`), `.gitattributes` (`*.sh text eol=lf`).
- `Cargo.toml`: package `prestissimo-example`, `version = "0.1.0"`, `edition = "2021"`, `license = "MIT"`; `[lib] name = "example"`, `crate-type = ["cdylib", "rlib"]`; `prestissimo-plugin = { git = "https://github.com/latticelabs-au/prestissimo", tag = "plugin-api-v1" }`, with `testkit` in dev-dependencies; an empty `[workspace]`.
- `manifest.toml`: `id = "example"`, `name = "Example"`, `version = "0.1.0"`, `api = 1`, `author`, `description`, `repository` as placeholders to replace, `mode = true`.
- `src/lib.rs`: "Recently played". It watches what plays (`watch(true)` at `Started`), and its mode lists the last 50 things heard, newest first, searchable (`Search::Local`); action `c` clears it.
- `tests/example.rs`: through `drive` and `TestHost`: `Started` turns watching on; three `Watch` events, then `ModeOpened`, show three rows newest first; `c` empties them; and `check_rules` (below) passes.
- `install-dev.ps1`: as `plugins/audiobooks/install-dev.ps1`, the id read from the manifest.
- `.github/scripts/check-release.sh` (bash): the manifest's `version` is the tag less its `v`; its `id` passes the id rules; `api = 1`; the repo has the `prestissimo-plugin` topic (`gh api repos/$GITHUB_REPOSITORY --jq '.topics[]'`). Each failure is a sentence that says the fix ("Add the topic prestissimo-plugin to this repository, so the plugin list finds it."). It writes `id` and `dll` to `$GITHUB_OUTPUT`.
- `.github/workflows/release.yml`, on `v*` tags, `windows-latest`, permissions `contents: write`, `id-token: write`, `attestations: write`: clone with `git` (no checkout action); `check-release.sh`; `cargo build --release --locked`; `actions/attest-build-provenance@v2` on the DLL; `gh release create <tag> manifest.toml <id>.dll`.
- `.github/workflows/test.yml`, on push and pull requests: clone with `git`, `cargo test --release`.

Also:
- Modify: `crates/plugin/src/testkit.rs` gains `pub fn check_rules<P: Plugin>(host: &TestHost, mode: bool) -> Result<(), String>`, the spec's conformance test: each event returns within 50 ms; with a mode, `ModeOpened` brings a `Show` within 1 s; after `Transport(Pause)`, no `ReportPlaying` says playing; `Quit` returns within 2 s. `plugins/audiobooks/tests/screens.rs` calls it too.
- Create: `crates/plugin/tests/guide.rs`: `the_templates_guide_is_docs_plugins_md` (byte for byte).
- Create: `crates/pluginhost/examples/probe_plugin.rs`: loads each plugin in a folder with silent services, sends `Started` and `ModeOpened`, waits up to 1 s for a screen, prints `loaded <id> <version>, first screen <kind>`, and quits within 2 s.
- Create: `templates/check.ps1`: copies the template to `%TEMP%\prs-template\`, points the SDK dependency at this repo's `crates/plugin` by path, runs `build.ps1 test --release --manifest-path ...` and `build --release`, probes the DLL with `probe_plugin`, runs `bash -n` on the scripts, and runs `check-release.sh` against fixture manifests with a stub `gh` (a good release; the tag not the version; a bad id; API 2; no topic).

- [x] **Step 1: Write the failing tests:** `check_rules` tests in `crates/plugin/tests/testkit.rs`, with plugins written in the test (one that keeps the rules passes; one that blocks in `event`, and one with a mode that shows nothing, each fail with a sentence), and `the_templates_guide_is_docs_plugins_md`.
- [x] **Step 2:** Run `test --release -p prestissimo-plugin --all-features` (`prs-sdk`). Expected: FAIL.
- [x] **Step 3:** Write the template and the rest.
- [x] **Step 4:** Run the same, `test --release -p prestissimo-audiobooks` (`prs-ab`), then `powershell -NoProfile -ExecutionPolicy Bypass -File templates\check.ps1 > $env:TEMP\prs-template.txt 2>&1`. Expected: PASS; the template's tests pass; `loaded example 0.1.0, first screen list`; the five `check-release.sh` cases pass or fail as they should (Review Focus 5).
- [x] **Step 5:** Commit: "The plugin template: instructions, an example plugin with a test, and the release workflow".

**Deviations (Task 5):**
- `check_rules` also sends `ModeClosed` after the screen came (a plugin with a mode), and sends
  `Quit` after a failed check too, so the plugin's threads stop; the first failure is the one
  given. A panic fails it, and none of the plugin's code runs after it, its drop included. It
  watches 250 ms after the Pause for a report of playing, and lets be a report stamped before the
  Pause was sent, as Prestissimo does. Quit's 2 seconds include the plugin's drop. The limits are
  public: `EVENT_LIMIT`, `SCREEN_LIMIT` and `QUIT_LIMIT`. `drive` and `check_rules` share how a
  plugin is started.
- `crates/plugin/tests/testkit.rs` also has a plugin that plays on after a Pause, one slow to
  quit and one that panics, each failing with its sentence, and checks a plugin without a mode
  never hears `ModeOpened`.
- The template's `Cargo.toml` also has `publish = false`, and comments on what to rename. Its
  tests add `ten_thousand_songs_keep_the_newest_50_within_budget` (a budget at the largest
  plausible size: under 500 ms in all, each event within `EVENT_LIMIT`; 1.6 ms measured).
- The template has no `Cargo.lock`: one cannot be made until the `plugin-api-v1` tag exists.
  Task 8 Step 4 makes it (`cargo generate-lockfile` once the tag is pushed) and commits it in the
  template repo, since the release builds with `--locked`.
- `check-release.sh` also checks that `name` is set, that the DLL's name (the manifest's `dll`,
  or `<id>.dll`) is a plain name of letters, digits, `.`, `-` and `_` (as the index requires), and
  that `Cargo.lock` is committed (the release builds with `--locked`). It reads `gh` from `GH`
  when set, as the index script does, and prints each failure as a `::error::` line, which GitHub
  shows on the run.
- `release.yml` checks the build made the DLL the manifest names before attesting it, and
  publishes with `gh release create --verify-tag --generate-notes`. Both workflows clone with the
  job's token in an `http.extraheader`, as GitHub's checkout does, so a private repository
  works while it is developed. `test.yml` runs on pushes to branches, since a tag's push is the
  release's.
- The template's `install-dev.ps1` builds with `cargo build --release` in the plugin's folder (the
  template has no `build.ps1`) and reads `dll` from the manifest as well as `id`.
- `templates/check.ps1` finds Git for Windows' bash beside `git`: the `bash` on PATH in
  PowerShell here is WSL's. It also reads each `.ps1` with PowerShell's parser, checks the `.sh`
  files have LF endings, and checks the workflows use no action but attest-build-provenance,
  once. Its `check-release.sh` cases add an id Windows uses and a missing `Cargo.lock` to the
  five. It keeps the copy's `target` between runs.
- `probe_plugin` sends no `ModeOpened` to a plugin without a mode (Prestissimo never does) and
  says "no mode". It exits 1 when a plugin did not load, showed no screen in time or did not
  quit within 2 seconds, and writes the plugins' log lines to stderr.

### Task 6: The index repo's content

**Files** under `templates/prestissimo-plugins/`:
- `README.md`: how a plugin gets listed, the shape of `index.json`, and one id per plugin.
- `index.json`: `{"version":1,"generated":"","plugins":[]}`.
- `scripts/build-index.sh` (bash, `gh`, `jq`; `GH` names the `gh` to use, for the dry run). It writes the index to stdout and a line per plugin left out to stderr ("left out <repo>: <why>"):
  1. `gh api -X GET search/repositories -f q='topic:prestissimo-plugin' --paginate`.
  2. Keeps repos whose `template_repository.full_name` is `latticelabs-au/prestissimo-plugin` and that are not archived.
  3. Their latest release (`gh api repos/<repo>/releases/latest`) with `manifest.toml` and the DLL among its assets.
  4. The manifest (flat `key = "value"` lines, read with `sed`): the id rules, `api = 1`, the tag is `v<version>`.
  5. `gh release download`, then `gh attestation verify <dll> --repo <repo>`; a DLL that fails it is left out.
  6. `sha256sum`, and the entry made with `jq -n --arg`.
  7. Two repos claiming one id: the earlier-created keeps it.
  8. Entries sorted by id, `generated` the time.
- `.github/workflows/index.yml`: hourly (`cron: '17 * * * *'`) and `workflow_dispatch`, on `ubuntu-latest`, permissions `contents: write`. It clones with `git` (no checkout action), runs the script, and commits and pushes `index.json` only when something but `generated` changed.
- `test/gh-stub.sh`, `test/fixture/` and `test/expected-index.json`: the stub answers each `gh` call from the fixture (an attestation passes only where the fixture says so). Cases: listed; not from the template; archived; no attestation; API 2; a tag that is not the version; a later repo with a taken id.
- `test/dry-run.sh`: runs the script with `GH=test/gh-stub.sh`, compares the output with `expected-index.json` (`jq -S 'del(.generated)'`), and checks a stderr line for each case left out.
- `.gitattributes` (`*.sh text eol=lf`).

- [x] **Step 1:** Write `test/` first and run `bash templates/prestissimo-plugins/test/dry-run.sh > $env:TEMP\prs-index.txt 2>&1`. Expected: FAIL (no script). `jq` was not on this PC on 2026-12-16: `scoop install jq` first (a local tool, nothing outward).
- [x] **Step 2:** Write the script and the workflow.
- [x] **Step 3:** Run the dry run again, and `bash -n` on every script. Expected: PASS, one entry listed, six cases left out with their reasons (Review Focus 5).
- [x] **Step 4:** Commit: "The plugin index: an hourly workflow in bash, gh and jq, with a dry run".

**Deviations (Task 6):**
- `jq` 1.8.2 was installed on this PC with `scoop install jq`, a local tool. The dry run runs in
  Git for Windows' bash: in PowerShell here, `bash` is WSL's. `jq.exe` on Windows ends lines
  with CRLF, so the scripts call it with `-b` under MSYS or Cygwin, and as it is elsewhere.
- GitHub's search results carry no `template_repository`, so each repository found is read with
  `gh api repos/<repo>` for it. The search asks 100 a page (`-f per_page=100`), and a repository
  that comes twice across pages is read once. The archived ones are left out before that call.
- The manifest is downloaded first (`gh release download <tag> --pattern manifest.toml
  --output ...`), since the DLL's name comes from it. Then the DLL, as `--pattern <dll>`, which
  must be a plain name of letters, digits, `.`, `-` and `_`.
- `gh attestation verify` also gets `--source-ref refs/tags/<tag>` and
  `--deny-self-hosted-runners`: the DLL was built from the tag the release names, on GitHub's
  runners, by the repository's own workflow (`--repo`). The stub passes an attestation only for
  the file's SHA-256 and that ref, and refuses a call without these flags.
- A repository holds an id once a release of it is listed, and keeps it for good: the script
  records it in `held-ids.json` by GitHub's number for the repository, so archived, deleted,
  renamed or left out later, it still holds it, and another repository with that id is left
  out. A repository whose release was never listed holds nothing; of two that pass every check
  in one run, the one made earlier is listed. So an id never moves from one plugin to another,
  and an update from the list never swaps one plugin for someone else's. In the fixture, erin's
  earlier repository names `clock` but is left out for API 2, so ivan's later one is listed and
  holds it from then on. (Review round 1 made it so: at first, the earliest repository whose
  latest release merely named an id held it, and only within one run.)
- The entry's `repository` is the repository the release came from, not the manifest's field.
  The manifest must give an author (review round 1; at first the repository's owner stood in).
- Review round 3: each entry also carries `repo_id`, GitHub's number for the repository, which
  Prestissimo records at install, so a plugin whose repository was renamed still updates from
  the list under its new address. The script and the template's release check refuse the
  template's placeholders (the id `example`, the author `your-github-name`, its description),
  each with a sentence saying what to change. The dry run lists two and leaves eleven out, each
  with its reason.
- The search reads at most 1,000 repositories (GitHub's search limit), and each listed plugin
  costs a few API calls an hour, within the workflow token's 1,000 an hour for some 150 plugins.
  Keeping unchanged entries without reading their releases again is left for when the list grows.
- The workflow has a `concurrency` group, so a run never pushes over another's, and a 30-minute
  timeout. It clones and pushes with the job's token in an `http.extraheader`.
- `.gitattributes` also marks `*.dll` binary, so the fixture DLLs keep their SHA-256s.
- `crates/pluginhost/tests/market.rs` gained
  `the_index_repos_lists_read_as_prestissimo_reads_them`: `index.json` and
  `test/expected-index.json` read with `Index::parse`, the expected entry kept whole, field for
  field.

### Task 7: Docs

**Files:**
- Modify: `docs/plugins.md`: "Publishing a plugin" (the template, the topic, the release and its attestation, the index within the hour, one id per plugin), "Installing" (Settings › Plugins › Browse plugins, `prestissimo plugin ...`, by `owner/repo`, the cache), and `check_rules` in the test kit. Then copy it to `templates/prestissimo-plugin/GUIDE.md` (the guide test holds them equal).
- Modify: `README.md` (Plugins: browsing, the command line, updates and removal at the next start), `CLAUDE.md` (commands, `templates/`, the `market` module, `tidy`, the new budgets).
- Modify: the spec, a section "Changed while building (plan 3)"; this plan, each task's deviations under it.

- [x] **Step 1:** Write them. `rg "\x{2014}" README.md CLAUDE.md docs templates crates/pluginhost crates/tui/src` finds nothing.
- [x] **Step 2:** Run `test --release --workspace --no-fail-fast` (`prs-ws`). Expected: 0 failed, the count printed.
- [x] **Step 3:** Commit: "Docs: installing and publishing plugins".

**Deviations (Task 7):**
- `docs/plugins.md` also points at the template at its top, gives the Cargo example a `[lib]
  name` and `crate-type = ["cdylib", "rlib"]` (the tests link the plugin, as the template's do),
  and names the template's `install-dev.ps1` in the development loop. "Publishing a plugin" and
  "Installing plugins" come after the development loop.
- The README's Plugins section gains the keys Task 4 left for it (`u` and `x` on a plugin's row,
  the marketplace's `/`, `Enter`, `i`, `u` and `Esc`), and the Settings paragraph names the
  Plugins section.
- `CLAUDE.md` also gives the two checks of `templates/` (`templates\check.ps1` and the index's
  dry run, in Git for Windows' bash with `jq`), `settings_market.rs` and `plugin_cli.rs`, and the
  user data (`plugin-index.json`, `plugins\.incoming`).
- The em dash search also covered `crates/plugin` and `plugins`, and found none.
- The workspace run (2026-12-16): 1,036 passed, 20 ignored, and 1 failed:
  `twenty_plugins_are_found_and_loaded_within_budget` took 246 ms while the whole workspace ran.
  Run alone, as the constraints say for that budget, it passed in 24 ms.

### Task 8: Publish (each step needs the owner's go-ahead)

Every step reaches outside this PC, and none is done without the owner's go-ahead for it. Record what was done, and when, under each.

- [ ] **Step 1:** The owner checks the wording in `PLUGIN-EXCEPTION.md`.
- [ ] **Step 2:** Push `feature/prologue`, open a pull request and merge it into `main`.
- [ ] **Step 3:** Tag `plugin-api-v1` on that commit of `main`, and push the tag. From here, API version 1 only gains optional fields.
- [ ] **Step 4:** Create `latticelabs-au/prestissimo-plugin` (public) from `templates/prestissimo-plugin/`, mark it a template (`gh api -X PATCH repos/latticelabs-au/prestissimo-plugin -F is_template=true`), and check its test workflow passes.
- [ ] **Step 5:** Create `latticelabs-au/prestissimo-plugins` (public) from `templates/prestissimo-plugins/`, and run its workflow by hand once: `index.json` stays empty.
- [ ] **Step 6:** Create `latticelabs-au/prestissimo-audiobooks` from the template (`gh repo create latticelabs-au/prestissimo-audiobooks --public --template latticelabs-au/prestissimo-plugin`). Put `plugins/audiobooks` in place of the example, with the SDK on the `plugin-api-v1` tag, an empty `[workspace]` and a `Cargo.lock`. Add the `prestissimo-plugin` topic, push, and check the test workflow passes.
- [ ] **Step 7:** Tag `v1.0.0` there and push it. Expected: the release workflow publishes `manifest.toml` and `audiobooks.dll`, with an attestation.
- [ ] **Step 8:** Run the index workflow. Expected: `index.json` lists `audiobooks` 1.0.0 with the DLL's SHA-256.
- [ ] **Step 9:** On this PC, with Prestissimo quit: `prestissimo plugin install audiobooks` replaces the development install; `prestissimo audiobooks` starts in its mode, still signed in.
- [ ] **Step 10:** In this repo: `plugins/audiobooks` leaves (`git rm -r`, the members list); the docs say where it lives now. Run the workspace's tests, commit "Audiobooks lives in its own repo now", and push with the owner's go-ahead.
