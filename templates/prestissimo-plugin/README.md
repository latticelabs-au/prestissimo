# A plugin for Prestissimo

This is the template for [Prestissimo](https://github.com/latticelabs-au/prestissimo) plugins.
Prestissimo is a native Apple Music player for Windows that runs in the terminal. A plugin adds to
it without changing it: a mode of its own, audio through its player, downloads, watching what
plays, acting on the player, settings and secrets. A plugin is a Rust DLL.

The example here is "Recently played". It watches what plays, from every source, and its mode
lists the last 50 things heard, newest first. `/` searches the list, and `c` clears it.

`GUIDE.md` is the whole plugin API. `AGENTS.md` is the short version, for AI assistants.

## Use this template

1. Press "Use this template" on GitHub, and make your repository from it. The plugin list finds
   plugins by the template they were made from, so make it this way, not as a fork or a copy.
2. Clone your repository. You need Windows on x86-64, and Rust with the MSVC toolchain
   ([rustup](https://rustup.rs)).

## Make it yours

Choose an id: lowercase letters, digits, `-` and `_`, starting with a letter or digit. It is
the plugin's folder name and `prestissimo <id>`, and one id belongs to one plugin in the plugin
list. Then:

- `manifest.toml`: set `id`, `name` (what Prestissimo shows), `version`, `author`,
  `description` (one line) and `repository` (this repository's address,
  `https://github.com/<you>/<repo>`). The release refuses the template's placeholders: the id
  `example`, the author `your-github-name`, its description and its repository. Keep
  `api = 1`. Set `mode = false` if your plugin has no screen of its own. Each value goes on one
  line, in quotes.
- `Cargo.toml`: set the package's `name` and `version`, and set `[lib] name` to your id, so
  cargo makes `<id>.dll`. An id with `-` cannot be a lib name: use `_` in its place there, and set
  `dll = "<lib name>.dll"` in `manifest.toml`.
- `src/lib.rs` and `tests/example.rs`: rename `RecentlyPlayed` and `example`, then make the
  plugin yours.
- `LICENSE`: the template is MIT. Your plugin may use any licence you like, closed source
  included, so put yours here.

## Develop

```powershell
cargo build --release
powershell -NoProfile -ExecutionPolicy Bypass -File install-dev.ps1
```

`install-dev.ps1` builds the plugin and copies `manifest.toml` and the DLL into
`%LOCALAPPDATA%\prestissimo\plugins\<id>\`. Quit Prestissimo first (`q`, or Quit from its icon by
the clock: closing the window leaves it running): Windows keeps a loaded DLL locked until
Prestissimo exits, and the script refuses while one runs.

Then start Prestissimo. `prestissimo <id>` starts in your plugin's mode, and `0` moves between
modes. Settings › Plugins says whether it loaded, and why not, and turns it on or off.
`%LOCALAPPDATA%\prestissimo\plugins.log` has what it logs (`Host::log`) and its panics.

## Test

```powershell
cargo test --release
```

The tests use the SDK's test kit: `TestHost` stands in for Prestissimo and records every call,
and `drive` builds the plugin through the same boundary Prestissimo uses. `check_rules` holds the
plugin to the rules every plugin keeps: each event returns within 50 ms, a mode shows a screen
within a second of opening, a Pause is reflected at once, and Quit takes at most 2 seconds. Keep
`it_keeps_the_rules` in your tests.

The test workflow runs them on GitHub's Windows runner for each push and pull request.

## Release

1. Add the topic `prestissimo-plugin` to your repository (the gear beside About, on its GitHub
   page), once. That is how the plugin list finds it.
2. Set the same version in `manifest.toml` and `Cargo.toml`.
3. Run `cargo test --release`. Cargo writes the new version into `Cargo.lock` as well. The release
   builds with `--locked`, so it builds just what you tested, and it stops when `Cargo.lock` is
   behind `Cargo.toml`.
4. Commit `manifest.toml`, `Cargo.toml` and `Cargo.lock`, push, and push a tag `v<version>`:

   ```powershell
   git add manifest.toml Cargo.toml Cargo.lock
   git commit -m "Version 1.0.0"
   git push
   git tag v1.0.0
   git push origin v1.0.0
   ```

The release workflow then checks the manifest, the tag, the topic, that `Cargo.lock` has the
version `Cargo.toml` has, and that the repository was made from this template (each failure says
how to fix it), builds the DLL on GitHub's runner, attests how it was built, and publishes a
release with `manifest.toml` and the DLL. Within the hour, the plugin list picks it up, and people
find it in Settings › Plugins › Browse plugins and with `prestissimo plugin install <id>`. A PC
keeps the list it fetched for up to a day, so one that fetched it earlier sees your plugin once
that day is out.

If the release fails, its run on GitHub says why, and no release is made. Fix it, commit and push,
then move the tag to that commit, which runs the release again:

```powershell
git tag -f v1.0.0
git push -f origin v1.0.0
```

Or set the next version and release that instead.

The plugin list takes only releases built and attested by the repository's own release workflow.
Before your plugin is listed, anyone can install it with `prestissimo plugin install
<owner>/<repo>`.

## Licences

The template is MIT (`LICENSE`). The SDK is MIT too, and Prestissimo's licence lets a plugin that
uses only the plugin API have any licence. Your plugin's licence is yours to choose.
