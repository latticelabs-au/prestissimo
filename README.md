# Prestissimo

**The fastest way to play Apple Music.**

Next song in 62 ms. Seek in 10 ms. Pause in 1 ms. A native Apple Music player for Windows that
lives in the terminal. No browser engine, no
webview: audio is decrypted and played by Windows' own PlayReady through Media Foundation, with
your own Apple Music subscription.

## Why

The desktop options are web players in a wrapper (Apple's own app, Cider and friends). They take
hundreds of megabytes, wake the GPU and stutter games. prestissimo is a small terminal app and a
separate playback engine that only lives while music plays.

## How fast

Measured head to head against Apple Music on an M1 MacBook Air, same songs, same definition
(command until the playback clock is running):

| | Apple Music (M1 Mac) | prestissimo (Windows) |
|---|---|---|
| Cold start, playing at once | 4.54 s | 4.75 s |
| New song, not queued | 5.82 s | 1.55 s (63 ms if the cursor rested on it) |
| Next song (queued) | 149 / 533 / 6,063 ms | 62 to 63 ms |
| Jump to 3 s before the end, next song | 50 / 1,295 ms | 93 / 167 ms |
| Seek to 1:00 | 60 to 452 ms | 10 to 12 ms |
| Pause | 108 to 124 ms | 0 to 1 ms |
| Resume | 166 to 208 ms | 32 to 64 ms |

The Resume row is for a song the engine holds. With "Keep playback warm" on in Settings (the
default) the engine stays up as long as Prestissimo runs and holds a paused song ready at its place,
so Space resumes it without a cold start however long it was paused; after the PC slept, its
license is renewed first. With the setting off the engine exits after 10 idle minutes, and Space
after that starts a new one cold, unless you came back to the PC first (see How it works), which
gets the song ready again.

Memory while playing: about 105 MB (engine plus Windows' protected media process) against about
490 MB for Apple Music on the Mac. Search over a 50,000-song library answers in under 2 ms; the
first frame draws in about 1 ms; the app sleeps (0% CPU) when idle (what the warm engine costs is
under How it works).

## How it works

- `prestissimo` (crates/tui): the player and its terminal UI (ratatui). The player runs in the
  background and plays; the window you type in is only a screen for it (see Closing the window).
  It reads a local SQLite copy of your library
  (crates/library), so browsing and search never wait on the network. Search also shows Apple
  Music's Top Results and its artists, albums, songs, playlists, stations and radio shows, one
  request fetched in the background once you pause typing, so anything on Apple Music is one
  Enter away.
- `prestissimo-engine` (crates/engine): the playback process. It asks Apple for the AES-CTR stream of a
  song, wraps its key id in a PlayReady header, lets Windows' PlayReady module build the license
  challenge and posts it to Apple's license server, then feeds the still-encrypted samples to a
  protected Media Foundation pipeline. The key never leaves Windows' protected process. Apple's
  licenses run out 15 minutes after they are taken, so the engine renews every license it holds a
  minute and a half before it runs out: the song playing, paused or not, and the songs built ahead,
  which still start at once however long they waited.
- Speed comes from prediction: the engine warms Windows' protected path silently on launch,
  prepares the song under the cursor and the next songs in the queue, pre-builds the next one
  paused, and hands over when a song ends (about 11 ms gap).
- The engine stays warm: with "Keep playback warm" on in Settings (the default) it runs as long as
  Prestissimo does, with a paused song built at its place and the next song built too, so a paused
  song resumes at once after any pause and Next is as fast as ever. It keeps its licenses through
  the PC's sleep: when you come back (waking the PC, unlocking it, the display coming on or
  switching to the window) it renews at once what ran out, a song is never started on a license
  that ran out, and a paused song that cannot be resumed after the sleep is built again at its
  place. The cost: Windows' display-protection watchdog that comes with PlayReady runs as long as
  the engine does. With a song paused, the engine and Windows' protected media process together
  took about half of one CPU core on a desktop with a dedicated graphics card, and the engine 0.04%
  of one core in a Windows 11 virtual machine with no graphics card of its own; a laptop with
  integrated graphics is not measured yet. In the virtual machine the engine held 68 MB of memory
  while a song waited paused (14 MB with nothing held). [docs/speed.md](docs/speed.md) says how
  these were measured. Turning "Keep playback warm" off makes the engine exit after 10 idle minutes instead.
  A song you paused before it exited is then made ready again when you come back: unlocking the PC,
  waking it, the display coming on or switching to the window starts a new engine that builds the
  song at its place and the next song too, so Space resumes it as fast as a resume, not a cold
  start. If nothing plays, that engine exits again after 10 minutes.
- With no speakers or headphones connected, the engine prepares nothing ahead (no requests to
  Apple) from the moment Windows says the last one went, and gets the next song ready when Windows
  says one is connected. A song you play then waits for one, and the status line says so while it
  waits: until it plays, or you pause or stop it.

## Install

One line in PowerShell (no admin):

```powershell
irm https://github.com/latticelabs-au/prestissimo/releases/latest/download/install.ps1 | iex
```

It downloads the latest release, checks it against its published SHA-256, installs it for your
account and adds `prs` (and a Start menu entry). Then type `prs`.

To build it yourself instead (needs Rust: rustup with the MSVC toolchain):

```powershell
git clone https://github.com/latticelabs-au/prestissimo; cd prestissimo
powershell -ExecutionPolicy Bypass -File .\install.ps1   # builds, installs, adds to PATH
```

The first start opens Apple's own sign-in (music.apple.com, in a small window that only goes to
Apple's sites), picks up your sign-in from there, checks it with Apple and keeps it encrypted to
your Windows account, so a copy of the file is of no use to another account or on another PC.
Whenever Apple asks you to sign in again, the window comes back by itself. More, including AI
clients and uninstalling: docs/setup.md.

Prestissimo is an unofficial player: it uses music.apple.com's own web endpoints and the web
player's public developer token, so an Apple change can break it until it is updated.

An audio output must be active (Windows renders protected audio only to a real endpoint). The
very first song after installing or updating takes a few seconds longer: Windows checks a new
engine binary the first time it plays protected audio.

Installing again over a Prestissimo that is running updates it in place: the installer starts the
new version, which takes over from the old one and plays on from the same place after a short gap
(a plugin that was playing plays on too). An open window closes as the old player goes; `prs` or
the icon by the clock opens it again. The installer does this for a player that runs from the
install folder, and not when it runs as an administrator: then the old player keeps running beside
the new programs until you open Prestissimo (a window opened while an older build's player runs
starts a player of its own build, which takes over the same way) or quit it.

## Keys

Prestissimo starts on Home (Settings can change that). `1` Home, `2` New, `3` Radio, `4` Search, `5` Songs, `6` Albums, `7`
Artists, `8` Playlists, `9` Queue, `0` the next mode, such as a plugin's (`Alt` plus a digit also works while typing a search), `/` search,
`Enter` play (from the search box it also leaves the box), `Esc` back, `Space` pause, `n` / `p`
next and previous, `Left` / `Right` seek 5 s, `+` / `-` volume, `m` mute, `a` add to queue, `A` play
next, `s` shuffle the queue, `r` repeat, `o` Autoplay, `l` lyrics (`Shift+Up` / `Shift+Down` scroll unsynced lyrics a line, `Shift+PageUp` / `Shift+PageDown` a page,
until the next song), `.` the actions menu, `,` Settings, `?` every key, `q`
quit (`Alt+,` and `Alt+?` also while typing a search). `Ctrl+C` asks first: it shows "Press Ctrl+C
again to quit", and a second one within 2 seconds quits (any other key cancels). The play bar, the
status line, the volume and mute, the playback keys, `,`, `?`, `q` and `Ctrl+C` are the same in
every mode, and show what you hear, whichever mode is on screen. In an opened album or playlist, `P` plays
all of it in order and `S` shuffles all of it.

The status line shows, in order: a message (until the next key), the keys of an open menu or
question, a lasting problem (a fatal engine error such as a refused sign-in, in bold; it stays until
you play something that starts, sign in or sign out, and a message shows over it for a moment), then
the keys of where you are. `? keys` and `, settings` are on it in every mode, while you type too, and in Apple
Music's mode, while the list or page has the focus, `. actions` (the actions menu) is on it from 80 columns up, with an album or playlist open or not. The hints are in one
style: a named key in lower case (`enter`, `esc`, `tab`, `space`, `alt+0`) or a letter as typed,
then a verb. They follow the context: `space play` while paused, `space stop` for a live
broadcast, `r retry` on a page that did not load, the search box's own keys while you type, and
the sidebar's while it has the focus. Every yes or no question, Apple Music's and a plugin's,
is one box over the content (`y` yes; `Esc` or `n` keeps, and for a plugin any other key says no too).

On a terminal at least 100 columns wide the sidebar shows on the left, as on the web: Home, New,
Radio, Search, your Library (Recently Added, then Songs, Albums and Artists in the order of the
tabs `5` to `7`, then Made for You), the Queue and Settings, then your playlists. `Tab` moves
between it and the list (in the search box `Tab` leaves the box for the results, as `Esc` does; a
Tab inside pasted text stays a space), `Up` / `Down` and `Enter` work in it, and `b` hides or shows
it (remembered). Only the place with the focus shows a bright selection. On a narrower terminal
`Tab` or `b` opens the sidebar over the left of the screen, so every view can be reached;
`Enter` on a row or `Esc` closes it. A scroll mark on its edge shows when rows are out of view.

Search lists, under a header each: Top Results (Apple Music's best matches of any kind), then
your library's Artists, Albums, Playlists and Songs (as you type, case and accents aside), then
Apple Music's Artists, Albums, Songs, Playlists, Stations and Radio Shows. Each section stops at
5 rows with a "Show N more" row: `Enter` on it lists the rest. The cursor starts on the first
library row, so Top Results arriving above never move it. `Enter` plays a song
(the rest of its section follows), opens an album in place (`Esc` back), opens an artist (a
library artist shows what your library holds of them), a playlist or a radio show, and plays a
station; `.` works on every row. With the box empty it lists Apple Music's browse categories
(Charts among them) and the genres: `Enter` opens one (a genre shows its charts and its editorial
page); should they fail to load, `r` tries again. On an artist's page `P` plays their top songs
in order, `S` shuffles them and `F` adds the artist to your Favourites (again: removes them).

Home, New, Radio, Charts (from New), artist and album pages are rows of shelves: `Up` / `Down`
move between shelves, `Left` / `Right` along one, `PageUp` / `PageDown` a screen at a time.
`Enter` plays a song (the rest of its shelf follows it), opens an album, playlist or artist, or
plays a station; `Esc` goes back to where you came from. An album or playlist from your library
opens as a page there too (its songs from your library), so `Esc` returns to the shelf; the
sidebar opens your playlists in the Playlists view. An album page lists its tracks on top (`P` and
`S` work there), then more by the artist and what else Apple suggests. A page that could not load
says why; `r` tries again. A station starts when its first songs arrive (what plays meanwhile
plays on), then keeps playing its songs until you play something else (Autoplay waits meanwhile).
A live station (Apple Music 1 and the others) plays live: the now-playing bar says LIVE, `Left` /
`Right` do not seek, and `Space` stops it; `Space` again joins it live. A radio show opens its page
of episodes; an episode plays like a song (it seeks, the episodes after it follow). Broadcasters'
own stations (TuneIn) cannot be played. Recently Added starts with your library's pins; it, Made
for You and Artists list everything in one column with the count on the title row, and an empty
library view says to open Settings › Library › Sync now.

`.` opens the actions menu, as the web app's "more" button does, for whatever is under the cursor
(a song, album, playlist, artist or station) or, with nothing selected, for the playing song: Play
Next, Play Last, Favourite, Suggest Less, Add to Library or Delete from Library (asked first: `y`
deletes), Add to Playlist (or a new one), Go to Artist, Go to Album, Create Station, View Credits,
Copy Link, and Pin or Unpin for what is in your library. A library artist found by name goes to
what your library holds of them; a browse category or a radio show opens; an episode plays next
or last; a live station has its link. A heart marks your Favourite songs. A small `E` after a
title marks an explicit song or album in every list (search, shelves, albums, the queue, your
library), as Apple Music does. `m` mutes and unmutes.

Copy Link, and the two commands Settings copies (the update command, and the one that sets up
claude.ai), write the Windows clipboard themselves and then read it back to check. The status line
says it is copied only when it read back the same. If Windows took the text but the clipboard could
not be read back (Remote Desktop or a clipboard manager has it open), the line says it was set but
not checked, and the text is not sent to the terminal as well. If another program has the clipboard
open it says which one, and if Windows gives Prestissimo no access to the clipboard it says that.
When the clipboard cannot be set and a window is open, the window's terminal is asked to set it
instead (OSC 52), and the status line says so: Windows Terminal does it while its window has focus,
and other terminals may not. The same goes for a window in another Windows session than the player
(Remote Desktop beside a console session), which has a clipboard of its own: Prestissimo then leaves
its own clipboard alone and asks only that window's terminal. Except for that window, a copy Windows
took is never sent to the terminal as well. What went wrong with a copy is written to
`headless.log`, never the text.

Autoplay (on unless you turn it off with `o`): when the queue is about to run out, songs like its
last one (that artist's top songs and similar artists') follow it, listed under "Autoplay" in the
queue.

Settings (`,`, or the sidebar's Settings row) is one page of sections: `Up` / `Down` pick an item,
`Enter` or `Space` runs or toggles it, `Left` / `Right` change an option, `Esc` goes back.
Account: signed in or not, your storefront, Sign in again, Sign out (asked first: `y` signs
out). Playback: Autoplay, "Keep playback warm" (on by default: the playback engine stays ready, so a
song starts or resumes at once after any pause; off, it stops after 10 idle minutes), "Keep playing
when the window closes", lyrics open at start, Hide songs (one choice of three: Off, Explicit songs,
or Clean versions; the one you pick is left out of search, pages and their shelves, Autoplay and
stations, and so are albums marked the same way. Apple sells some songs and albums in an explicit
and a clean edition, and Clean versions leaves out the clean edition so the original shows; a song
with no rating stays), the audio output
(the outputs Windows has, "System default" first: the one you pick plays Apple Music and every
plugin's audio at once, is remembered, and while it is unplugged, asleep or turned off the system
default plays and the status line says so; plugged back in, it plays again at once, with the window
open or closed. A song or book that plays moves to the output you pick, or back, from where it is,
without loading the song again, and a paused song stays ready for `Space`), and Windows' sound
settings.
Library: when it last synced, how many songs, Sync now, and
Auto sync every 1, 6 or 24 hours. AI assistants: Claude Code, Codex, Claude Desktop and claude.ai,
connected or not; `Enter` connects or disconnects one (claude.ai is set up in a terminal: `Enter`
copies the command). Interface: the sidebar, and the screen Prestissimo opens on (Home, Search,
Songs or the last screen). Plugins: each plugin installed, and Browse plugins (see Plugins
below). About and help: the version, Check for updates (asked of GitHub when
you pick it or reach the section), Copy the update command, every key, and the README. Your
choices are saved.

The keyboard's media keys, headset buttons and the Windows media overlay work too, also while a
game has focus.

### Closing the window

The window is only a screen for the player, a background process that holds your queue, runs the
plugins and plays. With Settings' "Keep playing when the window closes" on, as it is by default,
closing the window (its X, its tab, the terminal) never interrupts the music: Apple Music or a
plugin plays on from the same place, with nothing skipped or restarted. `prs`, or the icon by the
clock, opens a window again, and it shows the player as it was: the same screen, queue, search
results and plugins. One window has the screen at a time: opening another takes it, and the first
says "Prestissimo opened in another window." and closes. When an update starts a new player over
the running one, an open window says "Prestissimo was replaced by a newer build. Open it again."
and stays open to be read; the music plays on in the new player.

While the player runs, an icon by the clock shows it, with a window open or not. A left click opens
a window. A right click shows a menu: Open, Play (Pause while it plays), Next, Previous and Quit.
Its tooltip names what you hear. The media keys and AI clients work with or without a window. When
something fails with no window open (the playback engine stops, a sign-in fails, a plugin stops),
the icon shows a notification once for it, and a click on that opens a window, where the status line
says the same. A program that cannot start (a DLL it needs is missing, say, or a security program
blocks it) is named in plain words, with what to do, by the window, by an AI client's answer, by the
icon's notification when the engine will not load, and by the installer, which starts each program
once. A window that opens after a failure shows it on its status line.

`q`, a second `Ctrl+C` within 2 seconds, or Quit on the icon quits Prestissimo: the music stops, the
plugins finish, the icon goes and an open window closes. Until then the player stays, so the next
open finds it warm. Idle, the player costs memory and no CPU. The playback engine stays warm with
it while "Keep playback warm" is on (see How it works for what that costs); with the setting off
it exits after 10 idle minutes, and a paused song is made ready again when you come back to the PC
or the window. With no icon (no Explorer in the session, say) a player with no window, nothing
playing and no request for 15 minutes exits.

Apple Music's queue comes back after Prestissimo is quit and opened again: its songs, the song it
was on, the station it plays from (the play bar names it again), and shuffle, repeat and Autoplay as
they were. That song waits paused at its start, made ready as any paused song is, and `Space` plays
it from the beginning, never from where you stopped. Nothing plays by itself, and no Autoplay songs
(or more of a station's) are asked for until a song of it plays. The queue is saved a second after
it last changed, and once more as the player quits, so a crash or a shutdown keeps it too. It lives
in `%LOCALAPPDATA%\prestissimo\queue.json` (on this PC only: it can be a few megabytes for a queue
of 50,000 songs). A file Prestissimo cannot read is ignored, with a line in `headless.log`. A song
that Apple has taken off the catalogue since is passed over: when Apple says it will not serve the
song, the queue moves on to the next song and plays it, with no error for a song you did not choose
(at most three in a row, so the queue is not walked to its end). Any other failure, such as a network
that is down, is shown as a playback error and the queue stays on your song. A plugin's place, such as
Audiobooks' book and position, stays with the plugin.

Settings › Playback has "Keep playing when the window closes", on by default. Off, closing the
window quits Prestissimo, as closing it did before.

### Audiobooks

The Audiobooks plugin plays audiobooks from an [Audiobookshelf](https://www.audiobookshelf.org)
server, with a mode of its own: a whole screen apart from Apple Music's. It is a plugin like any
other (see Plugins below), no longer part of Prestissimo itself: its folder goes in
`%LOCALAPPDATA%\prestissimo\plugins\audiobooks\`, and it is built from `plugins/audiobooks` in
this repository. From a checkout, with Prestissimo quit (`q`, or Quit from its icon: closing the
window leaves it running),
`powershell -ExecutionPolicy Bypass -File plugins\audiobooks\install-dev.ps1` builds it and puts it
there. `0` switches between Apple Music and Audiobooks (`Alt+0` while typing in a search
box), and `prestissimo audiobooks` starts in Audiobooks. The top right names the modes, lights
the one on screen and marks the one playing with `▶`. Sign in once with the server's address,
your username and your password; Prestissimo stays signed in and never stores the password (only
the session the server hands back, encrypted to your Windows account). If you signed in
with the Audiobooks that came with earlier versions, that sign-in carries over by itself the
first time, with your speed and volume, and you are not asked again.

At home, Audiobooks finds your server on the local network by itself, as Plex does, with nothing
to set up and no DNS to change. When the server's address is an https name that points to the
internet (a server behind Cloudflare, say), it looks for the same server among the other devices
on your network, and makes sure it is yours by its certificate before it sends it your sign-in.
From then on everything goes straight there, books playing and downloading included: a request
takes milliseconds instead of a trip out to the internet and back. When the server has no
certificate for that, it tries plain http on Audiobookshelf's own port 13378 on the same network,
but only after a book cover from there matches the one from the public address, byte for byte:
your sign-in is never sent before that. The line at the top then ends with "local network" (or
"local network, http"). Away from home, or when the server stops answering there, it goes the usual
way at once, with no error, and looks again later.

Audiobooks has five tabs, like Apple Music's, on keys `1` to `5`. Home has the server's own
shelves (Continue Listening with a progress line and the time left, Continue Series, Recently
Added, Listen Again, Discover): Left and Right move along a shelf, Up and Down between shelves.
Library is a table of every book (title, author, series, length and time left, or "finished"):
`s` goes through the sorts (title, author, series, recently added, length) and `/` searches titles,
authors and series as you type, in sections as Apple Music's search has them: Books (title
matches), Series (a matching series in reading order, as `#1 Title`) and Authors (a matching author's
books), with the counts in the title row. Series and Authors list theirs, and `Enter` opens a series' page
(its books in order, numbered) or an author's (a shelf for each series, then the other books).
Downloads lists the books on this PC, downloading or stopped, with sizes and progress.
A server with two or more book libraries names the one shown in the title row, and `L` moves to the next
(the choice is kept for the next start).

`Enter` on a book opens its page: who wrote and read it, its series and year, its length, chapters
and time left, and its chapters with the place marked. `P` plays a book from your place (a book
you finished starts again), `Enter` on a chapter plays from there, and `D` downloads it. `r`
loads the books again and `X` signs out (asked first). `Esc` goes back from a page. While a book
plays: `Space` pauses, `Left` / `Right` go back 15 s and forward 30 s, `n` / `p` move by chapter,
`[` / `]` change the speed (0.5x to 3.0x, the voice keeps its pitch), and `+` / `-` / `m` are
Prestissimo's one volume and mute, the same as for Apple Music.

On a book's page the chapter you hear is marked `▶`, or `‖` while the book is paused, and the
library marks the same book the same way. `P` is offered only when it does something: not while
the book plays here (that is `Space`). A book with no chapters is one row. A chapter named only
by its number reads "Chapter 15". If a tab or a book's page cannot be read, it says why and `r`
tries again. `/` searches a list; its count shows once you type, and says "no matches" for none.

No key waits for the server: a page opens at once with what is known and fills in, and a book's
session opens in the background. Nothing is sent again for each second of a book playing.

Opening Audiobooks again shows what it knows at once and reads only your places and the shelves
again. The book list is read again in the background when you press `r`, when you sign in, and
when you open the mode more than 10 minutes after the last read. A book you edit in the
server's web page shows within 10 minutes of opening the mode, or at once with `r`.

Switching modes never changes what you hear: a book plays on while you look through Apple Music.
One plays at a time: playing a book pauses Apple Music, and playing anything from Apple Music
pauses the book, which keeps its place and plays on from Audiobooks. The one bar shows what you
hear in every mode, like a phone's lock screen, and Space, `n`, `p`, `[` and `]` reach it: while a book
plays, Apple Music's mode shows the book and Space pauses it. The media keys, headphone buttons and AI clients' pause and skip reach whatever you
hear.

Your place is kept on the server, as Audiobookshelf's own listening sessions, every 15 seconds and
whenever you pause or skip. So the Prologue app on a phone (with the same Audiobookshelf account)
carries on where Prestissimo stopped, and Prestissimo where Prologue stopped. Prologue only takes
places from an Audiobookshelf server: with Plex it writes its place but never reads one back.

`D` on a book's page downloads it to this PC
(`%APPDATA%\prestissimo\plugin-data\audiobooks\downloads`), one book at a time, in the
background; the library marks downloaded books with `↓`. A downloaded book plays from disk
instead of streaming, which matters most for long single-file books. Playing still needs the
server, which keeps your place as it does for any book. `D` again stops a download, and `D` later
carries it on from where it stopped. `x` removes a book's download, whole or stopped part way,
asked first; `D` never removes, and does nothing on a book that is all here. While one runs, the library marks it `↓ 30%`, in steps of ten. After 5 seconds with nothing arriving,
the page says "waiting for the server". A download that gets nothing for 90 seconds
stops by itself. Books downloaded by earlier versions (in `%LOCALAPPDATA%\prestissimo\audiobooks`)
are no longer read: download them again, and delete that folder to get the space back.

Audiobookshelf counts one folder as one book: give each book its own folder, and turn on the
library's "Audiobooks only" setting when ebooks sit next to the audio.

## Plugins

Plugins add to Prestissimo without changing it: a mode of its own on `0`, something that hears
everything you play, or anything else. Prestissimo has none built in; Audiobooks is one. Each
one is a folder in
`%LOCALAPPDATA%\prestissimo\plugins\` holding its `manifest.toml` and its DLL, and Prestissimo
loads the ones that are on as it starts. In a plugin's mode, the keys its screen leaves free are
the player's, as in every mode: `Space` pauses, `Left` / `Right` skip, `n` / `p` move by chapter,
`[` / `]` change the speed (while Prestissimo's player plays a book for it), `+` / `-` / `m` are
the one volume and mute, `,` is Settings and `?` the keys. The play bar and the status line are
Prestissimo's.

Settings › Plugins lists each plugin with its version and author, and why one did not load.
`Space` turns a plugin on or off, once Prestissimo restarts (quit it with `q` or from its icon,
then open it again). `Enter` opens a plugin's own settings page
when it has one (otherwise it turns the plugin on or off too), and on the folder's row opens the
plugins folder. `u` updates a plugin when the plugin list has a newer version (its row says so),
and `x` removes it, asked first (`y` removes). A plugin that fails stops alone,
says so in its mode, and Prestissimo carries on. What plugins log goes to
`%LOCALAPPDATA%\prestissimo\plugins.log`.

Browse plugins, under the plugins, opens the marketplace: every plugin in the plugin
list, with "installed" or "update <version>" beside the ones you have. `/` searches it as you
type, `Enter` shows a plugin's description, author, repository and versions, `i` installs the
plugin under the cursor, `u` updates it, and `Esc` goes back. The command line does the same:

```powershell
prestissimo plugin list                  # what is installed, on or off, and newer versions known
prestissimo plugin install audiobooks    # from the plugin list
prestissimo plugin install owner/repo    # the latest release of any plugin's GitHub repository
prestissimo plugin update                # every plugin, or one: prestissimo plugin update <id>
prestissimo plugin remove audiobooks     # its files; its settings stay
```

A plugin installed, updated or removed takes effect once Prestissimo restarts (quit it with `q`
or from its icon, then open it again): one that runs is swapped or removed then, before any
plugin loads. Installing checks the plugin's API
version, and that its DLL is the one the plugin list names (its SHA-256). The list holds only
plugins built and attested by their own repository's release workflow; `owner/repo` installs
check the manifest and the API version alone. A plugin updates only from where it came from:
the list, or the repository named at install (a repository renamed since is still the same one).
Another repository's plugin with the same id is never offered as an update. It is put over yours
only when you ask: `i` on it asks first, and `y` replaces the plugin installed by hand, or from
another repository, with the listed one (its settings stay). The list is fetched only when the marketplace opens or a command needs it, and kept
for a day. Making a plugin starts with "Use this template" on [latticelabs-au/prestissimo-plugin](https://github.com/latticelabs-au/prestissimo-plugin).

Plugins run in the player, one per user, with a window open or not: a player an AI client started
runs them too, and a window that opens shows them as they were. Closing the window stops none
(with "Keep playing when the window closes" on, the default). An update that starts a new player
over the running one restarts them: they stop in the old player and start again in the new, and a
plugin that was playing is told to play on. A plugin is native code with the run of your PC, as
any program you install, so add only plugins you trust. Writing and publishing one:
docs/plugins.md.

## AI clients (MCP)

`prestissimo-mcp` (crates/mcp) lets Claude Code, Codex and Claude Desktop play, search and queue music:
"play something from my Chill playlist", "what's playing?", "skip this". If Prestissimo is
not running, it starts the player with no window, and its icon by the clock. Opening Prestissimo
then shows that same player in a window: the queue, the place and the plugins are as they were,
and nothing is interrupted. Measured: handshake 3 ms, library search 3 ms, next song
42 ms. Lyrics are never exposed to AI clients. Setup: `prestissimo connect claude-code` (or `codex`,
`claude-desktop`); details in crates/mcp/README.md. Access from claude.ai
(web and mobile) is experimental: `prestissimo connect claude-web`, see docs/remote-mcp.md. Its
relay runs inside the player, with no program of its own, and Windows starts the player at
sign-in, with no window, while claude.ai is connected.

## Development

`.\build.ps1 test --release --workspace` runs every test, including speed budgets at 50,000
songs. Diagnostics: `prestissimo-engine play <id or search terms> --seconds 20`, `prestissimo-engine devices`,
`PRESTISSIMO_TRACE=1` for millisecond-stamped engine traces.

## License

prestissimo is free software under the GNU Affero General Public License v3.0 (AGPL-3.0-only); see
LICENSE. The files in crates/media come from snowlark and stay under the Mozilla Public License
2.0 (see crates/media/NOTICE.md); MPL-2.0 allows them to be part of this AGPL work. The Prestissimo
mark in assets/icon (the icon by the clock, and the one `prestissimo.exe` carries) is Lattice Labs'
and all rights are reserved: it is not under the AGPL; see assets/icon/NOTICE.md, and a fork
replaces it with its own.

Plugins may use any licence: the AGPL here carries a plugin exception (PLUGIN-EXCEPTION.md) for a
plugin that talks to Prestissimo only through the plugin interface. The plugin SDK (crates/plugin)
and the Audiobooks plugin (plugins/audiobooks) are under the MIT licence, each with its own
LICENSE.

prestissimo is not affiliated with or endorsed by Apple. It plays music only for your own Apple Music
subscription, through Windows' own PlayReady; it does not remove or bypass any protection.
