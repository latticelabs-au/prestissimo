# For AI assistants

This repository is a plugin for Prestissimo, a native Apple Music player for Windows that runs in
the terminal. A plugin is a Rust DLL that Prestissimo loads as it starts. `GUIDE.md` is the whole
plugin API: read it before changing the plugin. `README.md` says how a person renames, develops,
tests and releases it.

## The rules, in short

- The plugin implements `prestissimo_plugin::Plugin` and is exported once with `export!`.
  `Plugin::new` gets a `Host`: keep it. It is how the plugin reaches Prestissimo, from any thread.
- `Plugin::event` gets one event at a time, on the plugin's own thread. Return within 50 ms.
  Anything that waits (the network, files, `Host::act`) goes on a thread the plugin starts.
  Never sleep, poll or block in `event`.
- A plugin with `mode = true` in `manifest.toml` shows a screen with `Host::show` when it hears
  `ModeOpened`, built from blocks: `Body::List`, `Body::Page`, `Body::Form` or `Body::Text`.
  Prestissimo draws it, moves the cursor, scrolls and searches a local list. The plugin hears
  `Row`, `Action`, `Form`, `Search` and `Back`. Keep action keys off `q` and `0`.
- Reflect a Pause at once: `Event::Transport(Pause)`, or the player service's `Paused`.
- On `Event::Quit`, finish within 2 seconds: note your place, stop your threads.
- Play audio through the player service (`Host::play`), or report your own with
  `Host::report_playing`. Download through `Host::download`.
- Keep settings with `Host::set_setting` and secrets with `Host::set_secret`. Never put a
  secret, a password or a token in a setting, a log line, a screen or an error.
- The id is lowercase letters, digits, `-` and `_`. The DLL must be `<id>.dll` (the `[lib]
  name` in `Cargo.toml`), or the name `dll` gives in `manifest.toml`.
- Keep `api = 1` and the SDK on the `plugin-api-v1` tag.

## Commands

```powershell
cargo build --release                                                       # the DLL, in target\release
cargo test --release                                                        # every test
powershell -NoProfile -ExecutionPolicy Bypass -File install-dev.ps1         # build and install on this PC
```

Prestissimo must be quit before `install-dev.ps1` (`q`, or Quit from its icon by the clock: closing
the window leaves it running): Windows keeps a loaded DLL locked. What the
plugin logs is in `%LOCALAPPDATA%\prestissimo\plugins.log`.

## What done means

- `cargo test --release` passes, `it_keeps_the_rules` (`check_rules`) included, with a test for
  each thing the plugin does, written with `TestHost` and `drive`.
- Nothing waits in `Plugin::event`, and no thread polls on a timer when nothing happens.
- No secret, password or token reaches a log, a screen, an error or a setting.
- `manifest.toml`'s version matches `Cargo.toml`'s, its `repository` is this repository's
  address, it has an id, an author and a description of its own (none of the template's
  placeholders: the id `example`, the author `your-github-name`, its description), and
  `Cargo.lock` is committed, written by a build after the last change to `Cargo.toml`. The
  release builds with `--locked`, and stops when `Cargo.lock` is behind `Cargo.toml`, a new
  version included.
