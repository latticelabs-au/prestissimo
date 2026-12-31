# Writing a plugin for Prestissimo

A plugin adds to Prestissimo without changing it. It is a Rust DLL that Prestissimo loads as it
starts. It can have a mode of its own (a content area, next to Apple Music's, on `0`), play audio
through Prestissimo's player, download files, watch what plays from every source, act on the
player as AI clients do, and keep settings and secrets. It is native code, so it can also use any
crate, the network, files and Windows' own APIs. There are no permissions and no prompts: every
plugin gets the whole host API.

You build against the SDK, the `prestissimo-plugin` crate (`crates/plugin` in
[Prestissimo's repository](https://github.com/latticelabs-au/prestissimo)). The SDK is MIT, and
Prestissimo's licence carries a plugin exception
([PLUGIN-EXCEPTION.md](https://github.com/latticelabs-au/prestissimo/blob/main/PLUGIN-EXCEPTION.md)),
so your plugin may use any licence you like, closed source included.

Make yours with "Use this template" on
[latticelabs-au/prestissimo-plugin](https://github.com/latticelabs-au/prestissimo-plugin): a
working example with its tests, a manifest to fill in, and the workflows that test and release it
([Publishing a plugin](#publishing-a-plugin)). That is also how the plugin list finds it.

Prestissimo has no plugin built in. The Audiobooks plugin
([plugins/audiobooks](https://github.com/latticelabs-au/prestissimo/tree/main/plugins/audiobooks),
MIT) is made the way yours would be, through the SDK alone, and shows most of what follows at work: a mode
from building blocks, books through the player service, downloads, a secret, and tests against
`TestHost`.

Windows on x86-64 with the MSVC toolchain only.

## A plugin on disk

Prestissimo finds plugins in `%LOCALAPPDATA%\prestissimo\plugins\`, one folder each:

```
%LOCALAPPDATA%\prestissimo\plugins\
  scrobbler\
    manifest.toml
    scrobbler.dll
```

`manifest.toml`:

```toml
id = "scrobbler"            # the folder's name too, and `prestissimo <id>`
name = "Last.fm Scrobbler"  # shown in the mode label and in Settings
version = "1.0.0"
api = 1                     # the plugin API version it was built against
author = "you"
description = "Scrobbles everything you play, books too"
repository = "https://github.com/you/prestissimo-scrobbler"
mode = false                # optional: true gives it a mode of its own (default false)
# dll = "other.dll"         # optional: the DLL's file name, when it is not <id>.dll
```

- `id` is lowercase letters, digits, `-` and `_`, starting with a letter or digit, at most 64
  characters. A few are taken: `apple-music` (the source name watchers see), Prestissimo's
  subcommands (`setup`, `connect`, `signin`, `plugin`) and Windows' device names (`con`, `nul`,
  `com1` and the like).
- The folder's name must be the `id`. A folder named otherwise is skipped, with a notice naming
  both. Two folders claiming one id: the one whose name matches loads.
- `name` and `version` cannot be empty. Unknown fields are ignored, so a newer manifest still
  reads.
- `repository` is your plugin's repository on GitHub. Prestissimo installs the manifest as it
  is, the release workflow refuses one whose `repository` is not the repository it runs in, and
  the plugin list takes only a release whose manifest names its own repository.
- `api` must be the version Prestissimo speaks (1). Prestissimo checks it, and then asks the DLL
  itself (`prestissimo_plugin_api`) before starting it. A plugin built for another version is
  skipped, with a notice naming both versions.
- `dll`, when given, is a plain file name in the plugin's folder that ends in `.dll`.

A plugin's own files go in its data folder, `%APPDATA%\prestissimo\plugin-data\<id>\`
([`Host::data_dir`](#storage-and-settings-pages)). Which plugins are on is kept in Prestissimo's
own settings.

Every plugin in the plugins folder that is on loads, whoever built it. A plugin that could not
load is listed in Settings › Plugins with the reason, and Prestissimo carries on.

## The `Plugin` trait and `export!`

A plugin is a `cdylib`:

```toml
[package]
name = "prestissimo-scrobbler"
version = "1.0.0"
edition = "2021"

[lib]
name = "scrobbler"                  # cargo makes scrobbler.dll from it: the plugin's id
crate-type = ["cdylib", "rlib"]     # the DLL, and an rlib so the tests can link the plugin

[dependencies]
prestissimo-plugin = { git = "https://github.com/latticelabs-au/prestissimo", tag = "plugin-api-v1" }

[dev-dependencies]
prestissimo-plugin = { git = "https://github.com/latticelabs-au/prestissimo", tag = "plugin-api-v1", features = ["testkit"] }
```

Pin the SDK to the tag for the API version you build against: `plugin-api-v1` for version 1.

```rust
use prestissimo_plugin::{export, Body, Event, Host, Line, Plugin, Screen, Span, Tone};

struct Hello {
    host: Host,
}

impl Plugin for Hello {
    fn new(host: Host) -> Self {
        Hello { host }
    }

    fn event(&mut self, event: Event) {
        if event == Event::ModeOpened {
            let line = Line { spans: vec![Span { text: "Hello from a plugin".into(), tone: Tone::Accent }] };
            self.host.show(Screen { body: Body::Text(vec![line]), ..Screen::default() });
        }
    }
}

export!(Hello);
```

Hello does its work when its mode opens, so its manifest needs `mode = true`. Only a plugin whose
manifest says so gets a mode, and with it `Event::ModeOpened`. With `mode = false` it loads, but
never shows on `0`, and `prestissimo <id>` starts in Apple Music instead.

- `Plugin::new(host)` runs once, on the plugin's own thread, before any event. Keep the `Host`:
  it is how the plugin reaches Prestissimo, from any of its threads (it is `Clone`, `Send` and
  `Sync`).
- `Plugin::event(event)` gets each event on that same thread, one at a time, in order.
- `export!(T)`, once, at the crate root, writes the two functions Prestissimo looks for.

Each plugin runs on a thread of its own, which Prestissimo owns. Prestissimo's UI thread never
calls into a plugin and never waits on one: it draws from the last screen the plugin published.
A busy or stuck plugin only holds itself up.

## Events

| Event | When |
|---|---|
| `Started` | First, once the plugin runs. It comes at every start of the player, with a window open or not. |
| `PlayOn` | Right after `Started`, only in a player that took over from a player of another build (an update) while this plugin played there. Play on from the place you noted at `Quit`. |
| `ModeOpened` | Its mode came on screen (only for a plugin whose manifest has `mode = true`). Publish a screen with `Host::show`. A later opening needs none when nothing changed since the last screen you showed: Prestissimo draws your last screen. |
| `ModeClosed` | Another mode came on screen. What the plugin plays plays on. |
| `Row { list, row }` | Enter on a row of a list. |
| `Card { shelves, shelf, card }` | Enter on a card of a shelf: the ids of the shelves, the shelf and the card. |
| `Action { key, row }` | One of its action keys, with the row (or card) under the cursor when the action is `on_row`, or a tab's key, with no row. |
| `Form { form, values }` | A form was submitted: each field's id and value. |
| `Search { list, query }` | The query in a list that searches remotely, after each change. |
| `Answer { id, yes }` | The answer to `Host::ask`. |
| `Back` | Esc, or Backspace on a list, a page or text, on a screen with `back` set. |
| `Player(PlayerEvent)` | What the player service did for this plugin. |
| `Download(DownloadEvent)` | What the download service did for this plugin. |
| `Watch(Playing)` | What plays changed, from any source, while the plugin watches. |
| `Transport(TransportCommand)` | A media key or an AI client's transport, for a plugin that plays its own audio. |
| `Settings { values }` | Its settings page was submitted. |
| `Quit` | Prestissimo is quitting, or a player is handing over to a player of another build. Note your place and finish quickly. |

The Debug form of `Event::Form` and `Event::Settings` names the fields and never shows their
values, so a password typed on a form never reaches a log through `{:?}`.

## The host, method by method

Each `Host` method sends one call across the boundary and gets the answer on the calling thread.
Every call is answered at once, except `act`, which waits for Prestissimo's player. A call that
Prestissimo refuses (after the plugin stopped, say) comes back at once: as an `Err` where the
method returns a `Result`, and otherwise as nothing or an empty value.

Screens:

- `show(screen)`: publishes its screen. Prestissimo draws the latest one it has.
- `notice(text)`: a one-line notice on the player's status line, until the next key. While
  another mode is on screen, it shows there after the plugin's name. A notice is one sentence
  that fits 80 columns: a capital, plain words, a full stop, and no status code or address.
  State that lasts (a server that cannot be reached) belongs on the plugin's own screen, in the
  title row or the rows it concerns, until it clears. A notice is for what passes.
- `ask(id, question)`: a yes or no question in its mode, answered as `Event::Answer`.
- `settings_form(form)`: its page under Settings › Plugins, answered as `Event::Settings`.

The player service:

- `play(request) -> Result<(), String>`: plays these tracks; whatever else plays stops first.
- `player(command) -> Result<(), String>`: pause, resume, seek, speed or stop what it plays.
  `Volume` is accepted and ignored: the volume is the player's (see below).
- `position() -> Option<f64>`: where the service is in what it plays, in seconds.
- `report_playing(playing)`: for a plugin that plays its own audio, what plays now (`None` when
  it stopped).

The download service:

- `download(job) -> Result<(), String>`: starts a job, or queues it behind its running one.
- `stop_download(job)`: stops a job; what arrived stays, to carry on or remove.
- `remove_download(job) -> Result<(), String>`: deletes a job's files. A file still open (a book
  stopped just before, whose player is closing) is waited for, up to 2 seconds.
- `downloads() -> Vec<DownloadStatus>`: every job it has on disk, under way or waiting.
- `local_file(job_id, file_id) -> Option<PathBuf>`: the path of the file whose `DownloadFile` id
  is `file_id` (its id, not its name), once its job is whole on disk.

Watching and acting:

- `watch(on)`: turns `Event::Watch` on or off.
- `act(op) -> ControlAnswer`: acts on Prestissimo's own player. It waits for the player for up to
  5 seconds, so call it from a thread the plugin starts, never from `Plugin::event`.

Storage:

- `data_dir() -> Result<PathBuf, String>`: its own folder, made when asked.
- `setting(key) -> Option<Value>`: one of its settings (a `serde_json::Value`).
- `set_setting(key, value)`: keeps a setting; `Value::Null` removes it.
- `secret(key) -> Option<String>`: one of its secrets.
- `set_secret(key, value)`: keeps a secret, or removes it with `None`.

And `log(line)`: a line in Prestissimo's plugins log, `%LOCALAPPDATA%\prestissimo\plugins.log`,
stamped with the time and the plugin's id. The log moves aside to `plugins.log.old` at 4 MB.

`Host::call(&HostCall)` sends any call as it is, for what the methods do not cover.

## Building blocks

A plugin with a mode publishes whole screens, and Prestissimo draws them in its own look, in the
content area between its top row (the brand and the mode label) and its play bar. It handles the cursor, scrolling, typing into fields,
searching a loaded list as the user types, and the question. The plugin hears only what matters.

```rust
pub struct Screen {
    pub header: Option<String>,  // the title row: "Library  5,000 books", a tab, then the account
    pub tabs: Vec<Tab>,          // a row of tabs under the top row, like Apple Music's
    pub body: Body,              // List, Shelves, Page, Form or Text
    pub actions: Vec<Action>,    // single keys in the status line's hints
    pub back: Option<String>,    // where going back leads: Esc goes back and the hint reads `esc back`
    pub loading: bool,           // the body is not in yet: "Loading..." is drawn once, centred
}
```

- **The title row.** `header` is drawn as Apple Music draws "Songs  2,000 songs": the text up to
  the first two spaces is the view's title (bold), the rest is its count or state (muted, and
  "Updating..." while it refreshes). A tab character in it puts what follows at the right edge, dim:
  the account or route. A list draws a scrollbar when its rows do not all fit, and a row whose
  `mark` is `▶` (playing) or `‖` (held and paused) is lit as Apple Music lights its playing song.
- **`loading`.** While a screen's books or rows are on their way, publish it with `loading: true`
  (the title row and tabs as they will be): Prestissimo draws "Loading..." once, centred in the
  body, as it does for its own views, and draws no body.
- **`Body::List(List)`**: rows in sections. `List { id, sections, search, cursor, columns, empty, mark_width, none_found }`. Each
  `Section { title, rows }` has an optional heading ("Continue Listening"). Each
  `Row { id, text, detail, mark, dim, search }` has an id sent back in events, a right-hand
  `detail`, a short `mark` before the text (`▶`, `‖`, `↓`), a `dim` style, and `search`, the text a
  local search matches when it differs from `text`. A one-cell mark has Apple Music's mark slot and
  moves nothing. A wider mark ("↓ now") needs `mark_width` (at most 8): the rows' text then starts
  in the same column whatever marks the rows carry. A list that does not say it keeps the widest
  mark it has shown, for as long as its `id` stays.
  - While each new screen has a list with the same `id`, the cursor stays on its row and a
    search box stays open. A list with another id starts afresh: the cursor on its first row, or
    on `cursor` (a row's id), and the search box closed.
  - Going back returns to what was left. When Esc or Backspace sent `Event::Back` and the next
    screen has the id of a list (or shelves) Prestissimo left before, the cursor is on the row it
    was on, the scroll is as it was, and a local search box is open with its query, as in Apple
    Music's Albums view. Shelves return to the shelf and the card. Prestissimo keeps the last 16.
    So the plugin's back screen needs no cursor of its own. A tab key or Enter on a row is not a
    going back: there the plugin's `cursor` wins. A remote search's query is kept too: Prestissimo
    puts it back in the box and sends `Event::Search` with it once, so publish what the plugin
    showed before (the results for that query are the best back screen), or the plain list.
  - `search`: `Search::Off` (no search box), `Search::Local` (Prestissimo keeps the rows in which
    every word of the query appears, case and accents aside) or `Search::Remote` (Prestissimo
    sends each query as `Event::Search`, and the plugin publishes the results in a list with the
    same id). A remote search may publish sections, as Apple Music's search does ("Books",
    "Series", "Authors"), and say how many in the title row. `none_found` is what an empty
    result says in place of "Nothing found" ("No books match"). Publish at most a few hundred
    rows a section: a one-letter query matches nearly everything.
  - **Tables.** With `List::columns` (`Column { title, width, align }`, `width` `Width::Fill` or
    `Width::Fixed(cells)`, `align` `Align::Left` or `Align::Right`), a list is a table: a header
    row is drawn, as in Apple Music's song lists, and each `Row::cells` (one per column) is
    aligned under its column. Fill columns share what the fixed ones leave. A row with no cells
    shows its `text` in the first column and its `detail` in the last. Search, the cursor and
    scrolling work as in any list.
  - **Empty lists.** A list with no rows draws "Nothing here yet" (or "Nothing found" while a
    search finds nothing), centred and dim, with no column headings, as Apple Music's empty lists
    do. `List::empty` is the next step: short parts ("D on a book's page", "downloads it"), kept
    whole and shared over as many lines as the width needs, drawn under the message. It is not
    shown for "Nothing found".
  - **The search box.** `/` opens it. It shows no count until a character is typed; then it says
    "N found", or "no matches" when none. The count is made once as the query changes.
  - **Actions with nothing to act on.** An action with `on_row` is neither hinted nor sent while
    no row or card is under the cursor (an empty list, empty shelves, a search that found
    nothing).
- **`Body::Shelves(Shelves)`**: `Shelves { id, shelves }`, with `Shelf { id, title, cards }` and
  `Card { id, title, subtitle, detail, progress, mark }`. They are drawn as Apple Music's pages
  are: each shelf is its title with a rule and "n of N", then its cards in a row with `‹` and `›`
  where more are off either side. A card is its title (after its `mark`), its `subtitle`, and a
  third line when it has a `progress` (0 to 1: a bar, drawn before the words) or a `detail`.
  Up and Down move between shelves, Left and Right within one, PageUp, PageDown, Home and End
  between shelves, and Enter sends `Event::Card { shelves, shelf, card }`. An action with
  `on_row` is sent with the id of the card under the cursor. While each new screen has shelves
  with the same `id`, the cursor stays on its shelf and card.
- **`Screen::tabs`**: `Tab { key, label, selected }`, drawn in a row under the top row as Apple
  Music draws `1 Home  2 New`, the selected one in the accent colour and underlined. A tab's key
  sends `Event::Action { key, row: None }`, on every body but a form, and not while a search box
  is open.
- **`Body::Page(Page)`**: `Page { title, byline, info, actions, status, list }`. A title, a byline,
  a few info lines, an optional `actions` line (drawn in the accent colour as Apple Music draws an
  album's "▶ Play (P)   ⤮ Shuffle (S)"; the keys are the screen's `actions`) and a status line,
  then a list (a book's chapters, as a table). While the list's rows are still being read, publish
  the page with no sections at all: no list is drawn, not even "Nothing here yet". A section with
  no rows does draw it.
- **`Body::Form(Form)`**: `Form { id, title, fields, submit, message, busy }`, with
  `Field { id, label, value, secret, hint }`. A secret field draws as dots, and its Debug form never
  shows its value. `hint` is an optional example shown dim in an empty field ("https://abs.example.com"):
  it is not a value, is never sent, and goes at the first character typed. `message` is a line
  under the fields (why a sign-in failed). `busy` shows the form as working: typing, Tab and Enter
  do nothing, only Esc (with `back`) and the player's keys act, and `message` is shown muted (say
  what is going on, "Signing in to abs.example.com...", or a bare "Working..." is shown). A form
  that was not on screen puts the cursor in its first empty field (the password after "Sign in
  again"); the same form sent again keeps it. The form is a block at most 64 cells wide, centred
  and a third of the way down, with each field in a faint box and the labels and values in the
  columns of Settings' pages.
- **`Body::Text(Vec<Line>)`**: styled lines, for anything else (a line of one span wider than the
  screen wraps onto the lines under it, words kept whole). `Line { spans }`, with
  `Span { text, tone }` and `Tone` one of `Normal`, `Muted`, `Dim`, `Accent`, `Warn` and `Bold`.
- **`Action { key, label, on_row }`**: a key with a label in the status line's hints (`D download`). With
  `on_row`, the event carries the id of the row under the cursor. On a form screen, and while a
  search box is open, actions are neither shown nor sent: their keys are typed as text. Give a
  form `back` for a way out, and put other choices on a list screen.
- **`back`**: with it set, Esc sends `Event::Back` (once no search box is open), and so does
  Backspace on a list, a page or text. Without it, neither goes back. A form needs it to have a
  way back.

Keys, as Prestissimo handles them:

- Up, Down, PageUp, PageDown, Home and End move the cursor, and so do `j`, `k`, `g` and `G` unless
  the screen has an action on them. The cursor steps over section headings.
- `/` opens the search box of a list that searches. Esc closes it, the cursor kept on its row.
- Enter on a row sends `Event::Row`, and on a card `Event::Card`. An action's key sends `Event::Action`, on a list, a page or
  text with no search box open.
- In a form, typing goes into the focused field; Tab and Down go to the next field, Shift+Tab and
  Up to the one before; Enter sends `Event::Form` with every field's value. A secret field's
  value is dropped from the screen once sent; the next screen with the form brings back the
  plugin's value for it, unless something new was typed there meanwhile.
- With a question open, `y` answers yes and any other key no.
- A key the screen does not use is the player's, the same in every mode: Space plays or pauses
  what the plugin plays, Left and Right skip back and forward (`back_secs`, `forward_secs`), `n`
  and `p` go to the next and previous chapter, and, while the player service plays for the
  plugin, `[` and `]` change the speed by a tenth (0.5 to 3.0). `+` (or `=`), `-` (or `_`) and `m`
  are the player's one volume and mute, which the plugin does not play at. `,` opens Settings and
  `?` the list of keys, `q` quits and `0` moves to the next mode, so keep actions off them. A key
  the screen has an action on stays the plugin's. Typed into a form or a search box, these keys
  are text. Ctrl and Alt keys are Prestissimo's (`Alt+0` moves to the next mode, and `Alt+,` and
  `Alt+?` open Settings and the keys, even while typing); Ctrl and Alt together are AltGr,
  typing a plain character. Ctrl+C asks "Press Ctrl+C again to quit" first, as in every mode.

A plugin draws only its content area, between Prestissimo's top row and its play bar. The play
bar, the status line, the volume and mute, the audio output and the keys above are Prestissimo's:
one shared implementation for every mode, showing what is heard (the plugin that last started
playing, while it holds the audio; else Apple Music's song; else the mode on screen's own source, so
Space in your mode still reaches you). In Apple Music's mode the bar shows your book while it plays.
The play bar shows what
the plugin plays: the state, the title (the chapter), the detail (the author and the book), the
speed when it is not 1.0x, the volume or "muted (m)", and the progress with its times. It follows
what the player service plays for the plugin, or what the plugin reports of its own audio (see
below).

The status line, in every mode, shows a message (its notices too, until the next key), then a
lasting problem, then the key hints. A question is not on the status line: it is a box over the
content area, with the plugin's title, the question in bold and the keys `y yes` and `any other
key no`; the status line shows only those keys while it is open. The hints are one style, a named
key in lower case (`enter`, `esc`, `tab`, `space`, `alt+0`) or a letter as typed, then a lower
case verb. They are the screen's own (its actions, `/ search` on a list that searches, `esc back`,
and `0` with the next mode; on a form `tab next field`, `enter` with the submit label and `esc back`,
and with a search box open, the search's own keys) and the player's: `space pause`
(`space play` while what is heard is paused), `n/p chapter` (or `next/prev`), `←/→ seek` (`←/→ move`
where the screen's body takes the arrows, on a shelf), `[/] speed`, `+/- volume`, `m mute`,
`q quit`, `, settings` and `? keys`. A hint whose key the screen has an action on is left out. With a form or a search
box open, the player's hints are only `alt+0` with the next mode, `alt+, settings` and `alt+? keys`.

The screen's hints and the player's are fitted to the line together, by importance, so a narrow
terminal can drop a plugin's own hints too. They go in this order, the first to go first: `m
mute`, `←/→ seek` and `[/] speed`, `+/- volume`, the next-mode hint (`0` or `alt+0`), `n/p
chapter` and `q quit`, then the screen's actions and `esc`, and last `/ search`, `space
pause`, `, settings` and `? keys`. Of equal importance the later hint goes first, so the last of a plugin's actions goes
before its first. On a form, `Tab` and `Enter` stay longest. With a search box open, `type to search` and
`Enter` do, and its arrows and `Esc` go before `alt+, settings`. The last hint left always shows.

A question waits in the mode until the user answers it; while another mode is on screen, a notice
there says the plugin asks. A newer question replaces one still waiting, which then gets no
answer. A plugin without a mode, or one that asks while no window is open, gets `no` at once.

## The player service

Prestissimo's own book player, for whichever plugin played last. `Host::play` takes a
`PlayRequest`:

```rust
pub struct PlayRequest {
    pub tracks: Vec<TrackSpec>,     // one timeline: TrackSpec { source, start, length }
    pub at: f64,                    // where to start, seconds into the whole timeline
    pub speed: f64,                 // 0.5 to 3.0, the voice keeps its pitch (default 1.0)
    pub volume: u8,                 // ignored: the volume is the player's, one for every source
    pub chapters: Vec<ChapterSpec>, // ChapterSpec { title, start, end }
    pub back_secs: f64,             // what Back skips (default 10)
    pub forward_secs: f64,          // what Forward skips (default 30)
    pub title: String,              // for the play bar, the media overlay and watchers
    pub author: String,
}
```

- A track's `source` is a full path or an http or https address. An address may carry a token:
  the Debug form of `TrackSpec` shows only its scheme and host, or a path's file name.
- Give each track's `length` in seconds. Without one, a track plays from its start, and a seek
  anywhere but the start does nothing. A request that starts partway, or has more than one track,
  without lengths is refused.
- A request is checked at once: no tracks, tracks out of order, a path that is not full or a file
  that is not there is refused, in one sentence that names the track by number, never its source.
- `Host::player` takes `Pause`, `Resume`, `Seek(seconds into the timeline)`, `Speed` and `Stop`.
  `Volume` is accepted and does nothing. The player service plays at Prestissimo's one volume
  (`+`, `-` and `m` in any mode, and AI clients' volume), 0 while muted, whatever the request or
  the plugin asks for; it is the same for every plugin and Apple Music.

Events come back as `Event::Player`: `Playing { at }`, `Paused { at }`, `Position { at }` (at most
four a second while it plays), `Track { index }` (when it moves to another track), `Ended`,
`Error { message, fatal }`, `Stopped { at }`, and `Speed { speed }` and `Volume { volume }` once
for each change of speed or of the player's volume, whoever made it (the plugin's own speed
command, a key in any mode, a media key or an AI client), clamped to the range. Asking for what
the speed is already is no change. `Volume` is 0 while muted.

The audio output is the player's too: Settings › Playback lists the active outputs, "System
default" first, and the one chosen applies to every plugin's playback and to Apple Music at once,
at the place they were. It is remembered, and when the output goes away the system default plays
and the status line says so. The choice is kept, and plays again when the output is back. A
plugin has nothing to do for it.
After 10
minutes paused, the service lets go of the audio device and opens it again on resume; the plugin
hears nothing of it.

One source plays at a time. A plugin that plays pauses Apple Music and every other plugin playing.
Apple Music about to play pauses the plugin (it hears `Paused`), which keeps its place. Another
plugin playing through the service stops it (it hears `Stopped`). Prestissimo handles the media
keys, the media overlay, AI clients' transport and the `▶` in the mode label for the source that
last started. For books: Back and Forward skip `back_secs` and `forward_secs`, Next goes to the
next chapter's start, and Previous to the current chapter's start, or to the chapter before within
its first 3 seconds.

### Playing your own audio

A plugin may play audio its own way instead. It then tells Prestissimo what plays with
`Host::report_playing(Some(playing))`, so watchers and the media overlay see it, and
`report_playing(None)` when it stops. The `source` is set to the plugin's id whatever it says, and
an `at_ms` of 0 is stamped as now. Report as often as you like: only news reaches the player and
the watchers.

Media keys and AI clients' transport then reach the plugin as `Event::Transport(command)`: `Play`,
`Pause`, `PlayPause`, `Next`, `Previous`, `Back`, `Forward` and `Seek(seconds)` (a `Volume`
command is never sent: the volume is the player's). Prestissimo takes a Pause (or a Play) as done at once. Until the plugin has handled the
command, a report that says otherwise is out of date and is dropped, so a report already on its
way never undoes the pause.

## The download service

`Host::download` fetches a job's files over HTTP into the plugin's own folder,
`<data folder>\downloads\<job>\`.

```rust
pub struct DownloadJob { pub id: String, pub files: Vec<DownloadFile> }
pub struct DownloadFile {
    pub id: String,                     // the plugin's id for the file
    pub url: String,
    pub headers: Vec<(String, String)>, // sent with each request, for example a bearer token
    pub size: Option<u64>,              // the expected size in bytes, when known
    pub name: String,                   // its name on disk, made safe by Prestissimo
}
```

- One job at a time per plugin; its other jobs wait, in order. A job's files share one
  connection.
- A file resumes where an earlier try stopped, while the server's file is still the same version.
  Files already whole are not fetched again, those without a size given included.
- A job is whole once every file is there at its size. `local_file(job_id, file_id)` gives a
  file's path only then, and only while the file on disk still has that size. It looks the file
  up by its `id`, not its `name`: for `{ id: "ino-123", name: "01.mp3" }`, ask for `"ino-123"`.
- Events come as `Event::Download`: `Progress { job, done, total, waiting }` (at most four a
  second, and at the end of each file; a file without a size counts at the size its server gives),
  then `Done { job }`, `Stopped { job }` or `Failed { job, message }`. The last value before a
  pause in the bytes is sent within 250 ms, so a page never stays behind. After 5 seconds with
  nothing arriving, one more `Progress` comes with `waiting: true`; the next progress that moves
  clears it. `DownloadStatus` carries the same `waiting`.
- A job with nothing arriving for 90 seconds has stalled: it fails, saying so, and can be started
  again.
- A stopped download never touches the disk again, not even to trim its partial file.
- The plugin's headers go with each request. A redirect is reported, not followed, since the
  headers would go with it. A 401 fails the job: renewing a sign-in is the plugin's to do.
- `downloads()` lists each job with its state: `Whole`, `Partial`, `Active` or `Waiting`, with its
  bytes done and total.
- A `DownloadFile`'s Debug form shows only the headers' names and the address's scheme and host.

## Watching

`Host::watch(true)` turns on `Event::Watch(playing)`: what plays, each time it changes, from every
source: Apple Music, the plugin's own audio and every other plugin.

```rust
pub struct Playing {
    pub source: String,   // "apple-music", or a plugin's id
    pub title: String,
    pub artist: String,   // the artist or author
    pub album: String,    // the album or book
    pub length: f64,      // seconds
    pub position: f64,    // seconds, at `at_ms`
    pub state: PlaybackState, // Playing, Paused or Stopped
    pub at_ms: u64,       // milliseconds since the Unix epoch when this was true
    pub speed: f64,       // 1.0 normal, 2.0 twice as fast (missing: 1.0)
}
```

A change is another source, title, artist, album, length, state or speed, or a place more than 2
seconds from where the last one would be by now at its speed. The place is never sent as it
moves: measure listening time from the states, their times and speeds. A book is heard as the
play bar shows it: the chapter as the title, the book as the album, the author as the
artist, and the place in the chapter. When a plugin stops or quits, watchers hear what it played
stopped. Nothing carries the Apple user token or lyrics.

## Acting on the player

`Host::act(op)` does what AI clients do, with the same rules:

| `ControlOp` | Answer |
|---|---|
| `NowPlaying` | `NowPlaying(Option<Playing>)`, from whichever source has the transport |
| `Play { songs, start }` | `Ok`: the queue becomes `songs`, and `songs[start]` plays |
| `Enqueue { songs, next }` | `Ok`: after the current song (`next`), or at the end |
| `Pause`, `Resume`, `TogglePause`, `Next`, `Previous` | `Ok` |
| `Seek(seconds)`, `Volume(0 to 100)` | `Ok`; the volume is the player's one for every source |
| `Queue { limit }` | `Songs { current, songs }`: the queue from the current song on, at most 500 |
| `SearchLibrary { query, limit }` | `Songs`: the local library, at most 1,000 |
| `SearchCatalog { query, limit }` | `Songs`: the Apple Music catalogue, 1 to 25 |
| `Playlists` | `Playlists(names)` |
| `PlayPlaylist { name }` | `Ok`: picked by name as AI clients pick it, played from the top |

Songs are `SongRef { id, name, artist, album, length, rating }`, where `id` is the catalogue id (a
song without one cannot be played). `rating` is Apple's content rating, `Some(SongRating::Explicit)`
or `Some(SongRating::Clean)` (an edited version of something that has an explicit one), and `None`
for a song with no rating. Songs from a search and from the queue carry their rating (a playlist
you play by name keeps its songs' ratings in the queue), and a song you queue keeps the one you
give it: the queue marks an explicit song with an `E`, as it does for every other source. Leave it
`None` when you do not know. Anything that cannot be done is `ControlAnswer::Error(sentence)`.

- Searches and playlists are answered on the calling thread: the library is read directly and
  the catalogue asked directly, so the player never waits for them. A query is trimmed and cut at
  200 characters; an empty one is refused.
- Everything else goes to the player, which answers within 5 seconds or says it is busy. While
  Prestissimo quits, `act` is answered with an error at once.

## Storage and settings pages

- `data_dir()` gives the plugin's folder, `%APPDATA%\prestissimo\plugin-data\<id>\`, made when
  asked. Nothing is made there before something is stored or the folder is asked for.
- Settings live in `settings.json` in that folder: JSON values by key, written whole on each
  change through a new file renamed over it. A file that is not JSON (edited by hand) is moved
  aside to `.bad`, and the plugin starts with no settings.
- Secrets live in `secrets.json`, encrypted to the user's Windows account (Windows' data
  protection, DPAPI), in a file only that account can open from the moment it exists. A copy of
  it is of no use to another account or on another PC. A plain one left by an earlier release is
  encrypted as Prestissimo starts, with the same secrets. One that another account, or this
  account on another PC, encrypted is moved aside to `secrets.json.bad`, and the plugin starts
  with no secrets: ask for the sign-in again. A secret's text is never logged, and its Debug form
  never shows it.
- `settings_form(form)` gives the plugin a page under Settings › Plugins › <its name>, built from a
  form block. Enter on the plugin in Settings opens it; Enter there sends `Event::Settings` with
  every field's value, and Esc goes back. Show the form again after a submit, with a `message`
  ("Saved.") or why it failed. Space, Left and Right still turn the plugin on or off.

## Where plugins run

One player per user runs plugins: the one that serves remote control (its control pipe). The
window is only a view of it, so a plugin runs the same with a window open or with none, and
closing the window stops nothing (with Settings' "Keep playing when the window closes" on, as it is
by default). A player an AI client started when no window was open runs the same plugins, so a
plugin that watches hears what an AI client plays.

- The player loads the plugins right after its first frame, so none holds up the first draw. A
  window opened on a plugin's mode (`prestissimo <id>`) opens that mode as soon as the plugin is up.
- A plugin hears `Started` once, as the player starts it, and `Quit` once, as the player quits:
  `q`, Quit on its icon by the clock, or closing the window when Settings turns off "Keep playing
  when the window closes". Opening or closing a window sends a plugin nothing of its own.
- With no window open no mode is on screen, so every question is answered no at once.
- When a player of another build takes over from the one running, as an update does, the older
  player hands over Apple Music's queue, place and volume, and the id of the plugin playing, if
  one is. Every plugin there hears `Quit`, as at any exit, and what it plays stops. The older
  player then exits, the new one loads the plugins again, and Apple Music carries on there as it
  was. A plugin never runs twice at once.
- The plugin that was playing hears `PlayOn` in the new player, right after `Started`. On `Quit`,
  note your place (`Host::position` gives it while the player service plays for you); on
  `PlayOn`, play on from there. Nothing else means play on: `Started` comes at every start, so
  never start playing on `Started` alone. A plugin that was paused, or that played nothing, hears
  no `PlayOn`.
- Plugins load once, as the player starts. Turning one on or off in Settings › Plugins takes
  effect once Prestissimo restarts (quit it with `q` or from its icon, then open it again).

## The development loop

1. Build the DLL: `cargo build --release` (MSVC, x86-64).
2. Make the folder `%LOCALAPPDATA%\prestissimo\plugins\<id>\` and copy `manifest.toml` and
   `target\release\<id>.dll` into it. Cargo names the DLL after the crate, with `-` as `_`: name
   the crate so the DLL is `<id>.dll`, or rename it as you copy it, or set `dll` in the manifest.
   The template's `install-dev.ps1` builds the plugin and does this, and refuses while a
   Prestissimo runs.
3. Start Prestissimo, or quit it and start it again (`q`, or Quit from its icon by the clock).
   Closing the window leaves the player running, and a loaded DLL stays loaded, and Windows keeps
   it locked, until the player exits. `prestissimo <id>` starts in the plugin's mode.
4. Settings › Plugins says whether it loaded, and why not. What it logs, and its panics, are in
   `%LOCALAPPDATA%\prestissimo\plugins.log`.

Test it without Prestissimo with the SDK's test kit (the `testkit` feature). `TestHost` is a
stand-in host that records every call and answers it: with an empty answer of the right shape by
default, keeping settings and secrets in memory, or as `answer_with` says. `answer_some` answers
only the calls it has an answer for (`Play`, say, as a player would) and leaves the rest to the
default, settings and secrets included. `wait_until(limit, done)` waits until the calls so far
meet `done`, waking at each call recorded, for a plugin that calls from its own threads; it is
false once `limit` passed. `drive` builds the plugin through the same C boundary and JSON that
Prestissimo uses.

```rust
use prestissimo_plugin::testkit::{check_rules, drive, TestHost};
use prestissimo_plugin::{Event, HostCall, Plugin};

#[test]
fn its_mode_shows_a_screen() {
    let host = TestHost::new();
    let mut plugin: Hello = drive(&host);
    plugin.event(Event::ModeOpened);
    assert!(matches!(host.calls().as_slice(), [HostCall::Show(_)]));
}

#[test]
fn it_keeps_the_rules() {
    assert_eq!(check_rules::<Hello>(&TestHost::new(), true), Ok(()));
}
```

`check_rules::<P>(&host, mode)` holds a plugin to [the rules](#the-rules) Prestissimo holds every
plugin to, and says in one sentence which it broke first. It builds the plugin as `drive` does,
then sends `Started`; with `mode` (the manifest's `mode = true`) `ModeOpened` and `ModeClosed`;
`Transport(Pause)`; and `Quit`.

- Each event returns within 50 ms (`EVENT_LIMIT`).
- With a mode, `ModeOpened` brings a `Host::show` within 1 second (`SCREEN_LIMIT`).
- After `Transport(Pause)`, no `report_playing` says playing. A report stamped (`at_ms`) before
  the Pause was sent is let be, as Prestissimo lets it be.
- `Quit` and the plugin's drop take at most 2 seconds (`QUIT_LIMIT`). Quit is sent after a failed
  check too, so the plugin's threads stop.
- A panic fails it, and none of the plugin's code runs afterwards, its drop included.

The template's example keeps a test that calls it. Keep one in yours.

## Publishing a plugin

Make the plugin's repository with GitHub's "Use this template" on
[latticelabs-au/prestissimo-plugin](https://github.com/latticelabs-au/prestissimo-plugin). It
holds this guide (`GUIDE.md`), a `README.md` for people, an `AGENTS.md` for AI assistants, the
example plugin "Recently played" with its tests, a `manifest.toml` to fill in, `install-dev.ps1`,
and two workflows:

- The test workflow runs `cargo test --release` on GitHub's Windows runner, for each push and
  pull request.
- The release workflow runs when a tag `v<version>` is pushed. It checks that the tag is the
  manifest's version, that the id is one Prestissimo takes, that the manifest has a name, an
  author and a description, none of them the template's placeholders (the id `example`, the
  author `your-github-name`, its description), that `api = 1`, that `repository` is the
  repository's own address,
  that `Cargo.lock` is committed with the version `Cargo.toml` has, and that the repository was
  made from the template and has the topic `prestissimo-plugin`, each failure saying how to fix
  it. Then it builds the DLL with `cargo build --release --locked`, attests how it was built with
  GitHub's artifact attestations, and publishes a release with `manifest.toml` and the DLL.

To publish a version:

1. Add the topic `prestissimo-plugin` to the repository, once. That is how the plugin list finds
   it.
2. Set the version in `manifest.toml` and `Cargo.toml`, then run `cargo test --release`, which
   writes the new version into `Cargo.lock` too. The build with `--locked` stops when
   `Cargo.lock` is behind `Cargo.toml`.
3. Commit `manifest.toml`, `Cargo.toml` and `Cargo.lock`, and push.
4. Push the tag: `git tag v1.0.0`, then `git push origin v1.0.0`.

If the release fails, its run says why, and no release is made. Fix it, commit and push, then
move the tag to that commit with `git tag -f v1.0.0` and `git push -f origin v1.0.0`, which runs
the release again. Or release the next version instead.

The plugin list is `index.json` in
[latticelabs-au/prestissimo-plugins](https://github.com/latticelabs-au/prestissimo-plugins),
which a workflow rebuilds every hour. Within the hour, it lists the plugin when:

- its repository has the topic, was made from the template, and is not archived;
- its latest release has `manifest.toml` and the DLL;
- the manifest has an id Prestissimo takes, a name, a version, an author, a description,
  `api = 1`, its own repository as `repository`, and the version its tag names, and keeps none
  of the template's placeholders;
- the DLL has an attestation that the repository's own workflow built it from that tag, on
  GitHub's runners. A DLL uploaded by hand, or built anywhere else, is never listed;
- no other repository holds its id.

The list holds each plugin's latest release, with its DLL's SHA-256. The workflow's log says why
it left a repository out. A PC keeps the list it fetched for up to a day, so a plugin just
listed can take that long to show there.

One id belongs to one plugin. A repository holds an id once a release of it is listed, and keeps
it for good, even when it is archived, deleted or left out later. Another repository with that
id is left out. So an id never moves from one plugin to another, and a repository that never
had a plugin listed holds nothing. Choose an id nobody has.

## Installing plugins

- Settings › Plugins › Browse plugins opens the marketplace: every plugin in the list, searched
  as you type with `/`. `Enter` shows a plugin's description, author, repository and versions,
  `i` installs it and `u` updates it.
- On an installed plugin's row in Settings › Plugins, `u` updates it when the list has a newer
  version from the plugin's own repository (the row says so), and `x` removes it, asked first.
- The command line does the same:
  - `prestissimo plugin list`: each plugin installed, on or off, and a newer version when the
    list kept on this PC has one. It never reaches the network.
  - `prestissimo plugin install <id>`: from the plugin list.
  - `prestissimo plugin install <owner>/<repo>`: the latest release of any GitHub repository,
    for a plugin not (yet) in the list. Only the manifest and the API version are checked: the
    list alone requires an attested build.
  - `prestissimo plugin update [<id>]`: one plugin, or every one installed.
  - `prestissimo plugin remove <id>`: its files. Its data folder, and whether it is on, stay.

Installing downloads the release's `manifest.toml` and DLL. The manifest's id, version, API and
repository must be the list's, and the DLL's SHA-256 the list's, or nothing is installed. A
download goes to the plugins folder's `.incoming` folder first, and comes in whole or not at all.
One Prestissimo at a time installs, updates or removes plugins; another says so and changes
nothing.

Each plugin installed this way records where it came from (`source.toml` in its folder), and an
update comes only from there:

- installed from the list: from the list, while the list has it from the same repository. A
  plugin the list no longer has is not updated;
- installed by `owner/repo`: from the list when it has the plugin from that repository,
  otherwise from that repository's latest release;
- copied in by hand: from the list, when it has the plugin from the repository its manifest
  names, and from nowhere else.

The same repository is GitHub's: the list gives GitHub's number for each plugin's repository
(`repo_id`), which a rename or a move to another owner keeps, and installing from the list
records it. So a plugin whose repository was renamed, or moved, still updates from the list
under its new address. Without that number (installed by `owner/repo` or by hand), the address
must be the same.

The list's plugin with the same id from another repository is never an update. In the
marketplace, `i` on it asks "Replace <name>, installed by hand, with the listed one?" (or "from
another repository"), and `y` removes yours and installs the listed one in one step. Its
settings stay, so what you type there reaches the new plugin: answer yes only for a plugin you
trust. A plugin folder that is a link to one elsewhere (your build folder, say)
is never written to: removing it removes the link alone.

Plugins load once, as the player starts, so what is installed, updated or removed takes effect
once Prestissimo restarts (quit it with `q` or from its icon, then open it again), and Settings
says so. Windows keeps a loaded DLL locked, so a plugin updated or removed while Prestissimo
runs is finished as the player next starts, before any plugin loads.

The list is fetched only when the marketplace opens or a command needs it, never in the
background, and kept for a day in `%LOCALAPPDATA%\prestissimo\plugin-index.json`. When a fetch
fails, the list kept is used, and the marketplace says from when. Prestissimo reads only the
list itself and the releases' files, never GitHub's API, so it never meets GitHub's rate limits.
Every address is `https`.

## What crosses the boundary

Nothing Rust-specific: a C interface, and JSON. Each side frees its own memory. You never touch
this layer: `export!` and `Host` do. It is here for the curious, and for checking a plugin built
some other way.

- The DLL exports `prestissimo_plugin_api() -> u32` (the API version, 1) and
  `prestissimo_plugin_start(host: *const HostVtable) -> PluginVtable`.
- `HostVtable { api, ctx, call }`: `call(ctx, request, len, out, write) -> u8` takes a JSON
  `HostCall` and writes the JSON `HostAnswer` back through `write(out, bytes, len)`, into a buffer
  the plugin owns. It returns 0 (done) or 1 (refused; the answer, `Refused`, says why). The table
  lives as long as the process.
- `PluginVtable { api, instance, event, drop }`: `event(instance, bytes, len) -> u8` takes a JSON
  `Event` and returns 0 (taken), 1 (unread: bad JSON, too long, or a kind it does not know) or 2
  (panicked). `drop(instance)` ends the plugin, once, last. A plugin that panicked runs none of its
  code again, its drop included.
- Every function body runs inside `catch_unwind`, so a panic never crosses the boundary. A
  plugin's DLL has its own copy of the standard library; `export!` sends its panics to the
  plugins log as one line each, never to the console over Prestissimo's screen.
- A message is at most 16 MiB either way. A longer one is refused with an error the plugin sees,
  and the host logs it once.
- Enums carry their variant in `kind` and its data, if any, in `value`:
  `{"kind":"mode_opened"}`, `{"kind":"seek","value":61.5}`,
  `{"kind":"row","value":{"list":"books","row":"b1"}}`.
- Within one API version, fields may be added. An unknown field is ignored, and a field left out
  takes its default, so an older plugin keeps working with a newer Prestissimo and the other way
  round.

## The rules

- Return from `Plugin::event` quickly. Work that waits (the network, files, `Host::act`) belongs
  on threads the plugin starts itself.
- Prestissimo never blocks on you: it draws your last screen, and a plugin that is busy only
  holds itself up. Keep it that way: no call the host makes into you should wait on anything.
- Reflect a Pause at once, from `Event::Transport` or from the player service's `Paused`.
- On `Event::Quit`, finish quickly: note your place, stop your threads. Every plugin hears Quit at
  once, and Prestissimo waits at most 2 seconds in all, then exits anyway. After Quit, `act` is
  refused, and what the player service plays for you stops once you have handled Quit.
- A panic stops your plugin: its mode says so until Prestissimo restarts, and Prestissimo carries on.
  Anything worse (an access violation) ends Prestissimo, as with any native code.
- Messages are at most 16 MiB.
- The host API never hands out the Apple user token or lyrics. Do not go looking for them.
- Keep secrets with `set_secret`, never in settings or the log.
