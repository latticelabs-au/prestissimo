# Audiobooks plugin: Audiobookshelf books, played by Prestissimo, in step with Prologue

Date: 2026-12-14 (revised the same day: Audiobookshelf instead of Plex). Branch: `feature/prologue`.

## Intent

Prestissimo becomes a harness for plugins, with Apple Music as its built-in, default source. The
first plugin is an audiobook player that does what the Prologue app does: it plays the books on
the owner's Audiobookshelf server, on the PC, and keeps the listening position on that server, so
a book paused in Prestissimo carries on in Prologue on the phone, and the other way round.

Why Audiobookshelf and not Plex (measured on 2026-12-14, see "Findings"): Prologue writes its
place to Plex but never reads one back, while with Audiobookshelf it does both. A place written as
an Audiobookshelf listening session appeared in Prologue (chapter 11, 52 h 44 min left), and a move
made in Prologue reached the server within seconds (chapter 10, 7 min).

The plugin is the owner's tool first ("not everything needs to be pretty"); the player itself is
the polished part. It lives in the open-source repository, so it uses only Audiobookshelf's public
API and asks nothing unusual of other people: an address, a username and a password.

The branch's earlier Prologue feature (a Bluetooth bridge that remote-controls the Prologue app on
a phone) is deleted. The plugin system built around it stays and is extended.

## Findings that shaped this

- Prologue keeps its truth in its own iCloud database (CloudKit), reachable only by its developer.
  Its Plex support is one-way: it reports its place (Plex's `viewOffset`, hidden unless the
  library's "Store track progress" is on) and ignores places other players write.
- With Audiobookshelf, Prologue reads the server's place when a book is opened, and sends every
  listening session to the server (prologueapp/Prologue issues #89, #350, #391; confirmed live).
- Audiobookshelf counts one folder as one book, and in a book library also counts ebooks as books
  unless the library's "Audiobooks only" setting is on. The owner's library was reorganised to one
  folder per book (undo log kept on the NAS) and that setting is on.
- Places are kept per account: Prologue and Prestissimo sign in as the same account
  (`prestissimo` on the owner's server).

## Goals (first version)

1. Sign in once with the server address, username and password; stay signed in. An API key may be
   given instead of a password.
2. Browse: Continue Listening first, then all books and authors; search as you type.
3. Play a book: resume from the server's place, pause, skip back 15 s and forward 30 s, previous and
   next chapter, speed 0.5x to 3.0x with the voice at its normal pitch, volume.
4. Keep the place on the server, as listening sessions, so Prologue and Prestissimo follow each
   other.
5. Behave like the rest of Prestissimo: the media keys, the Windows media overlay and AI clients
   control the book while it plays, and the now-playing bar shows it.

## Downloads

`D` on a book's page keeps a local copy of its audio files in
`%LOCALAPPDATA%\prestissimo\audiobooks\<item id>\`, so the book opens at once and plays from disk.
Local copies only: playing still opens an Audiobookshelf listening session, so the place is saved
live as for a streamed book, and nothing plays with the server out of reach. Files arrive through a
`.part` file, written a megabyte at a time and open only while it is written, so a download let go
while its connection hangs holds nothing open. Every 8 MB the part is forced to disk and noted with
the version of the server's file (its ETag, or its Last-Modified). A later try resumes from there
with a byte range and `If-Range`, so a file changed on the server comes whole. A finished file is on
disk before it takes its name, and `book.json`, written last the same way, marks a whole download.
A local file whose length differs from the server's streams instead. A download stopped part way
stays until `D` carries it on or `Delete` removes it; `item.txt` names its book after a restart.

## Non-goals (later)

Offline listening, sleep timer, bookmarks, smart rewind, per-book speed, podcasts, more than one
server, Plex as a book source.

## Anti-goals

- Remote-controlling Prologue or a phone. The plugin is the player.
- Books going through Apple Music's engine (`prestissimo-engine`) or its queue.
- Any place kept where Prologue cannot see it. The server is the one record of where a book is.
- Anything in the player (crates/tui, crates/engine) that names Audiobookshelf or a plugin. Only
  `main.rs` registers plugins, behind cargo features (the audiobooks one on by default).
- A stored password.

## Constraints

- Windows 10 and 11, no admin, the same one-folder install.
- The player's rules hold for the plugin: the UI thread never waits on the network or a device;
  idle means no timers and 0% CPU (audio threads exist only while a book plays); wall-clock budgets
  in tests, including a largest-plausible-input case.
- Credentials are secrets like the Apple Music token: kept readable only by the user's account,
  never printed, logged or sent anywhere but the server.
- Plain, short UI sentences; no em dashes anywhere.

## Approaches

Book server:
1. **Audiobookshelf (chosen).** Places and listening sessions are first-class in its API, and
   Prologue reads them back.
2. Plex. Rejected: Prologue never reads a place another player writes to Plex.
3. Writing into Prologue's iCloud data. Rejected: only Prologue's developer can reach it.

Playback:
1. **Plugin-owned player: Media Foundation decodes, Sonic changes speed, WASAPI plays (chosen).**
   A Media Foundation source reader opens the track from the server over HTTPS (seeking with byte
   ranges) and decodes whatever Windows decodes (AAC including HE-AAC in m4b and m4a, MP3, FLAC).
   The PCM goes through Sonic, the speech speed-change algorithm Android's ExoPlayer uses for
   audiobooks, which keeps the pitch. A WASAPI shared-mode stream plays it, event-driven, on the
   plugin's own thread.
2. Media Foundation Media Engine (one object fetches, decodes, plays and changes rate). Least code,
   but no control over how speech sounds at 1.5x to 3x. Rejected unless a spike shows clean pitch.
3. Pure Rust decoding (symphonia). No HE-AAC and a hand-written range reader; Prestissimo is
   Windows-only, so the portability buys nothing.
Also rejected: `prestissimo-engine`, which exists for PlayReady's watchdog and Apple's streams.

## The design

### Player harness (crates/plugin, crates/tui)

The plugin API from the first pass stays (screen, keys, mailbox, transport, now playing, look),
with these changes (revised 2026-12-15: modes, decided with the owner):

- **Modes.** Prestissimo is the harness and has modes: Apple Music's, the default, and one per
  plugin. Each is a whole screen of its own under the player's top row (brand and mode label);
  nothing of Apple Music shows in a plugin's mode, and nothing of a plugin in Apple Music's: no
  plugin tab, sidebar row or now-playing bar. `0` moves to the next mode (`Alt+0` while typing).
- **Switching modes never changes what is heard** (as phones do with apps). The mode label marks
  the mode playing with ▶.
- **One source plays at a time.** A plugin that starts playing pauses Apple Music (as Space would;
  nothing of Apple Music starts by itself meanwhile). Anything of Apple Music about to play first
  sends the plugin playing `Command::Pause`: it pauses, keeps its place and plays on in its mode.
- **Each mode's keys and bar are its own;** the media keys, the media overlay and AI clients'
  transport reach the source that last started playing, in any mode. Two transport commands are
  added, `Back` and `Forward` (the plugin's own skip intervals).
- A plugin also gives the speakers back when its book ends, on sign out, and when it cannot play.
  After 10 minutes paused it closes its audio stream (no CPU) and reopens it on resume.
- **Quitting** calls `Plugin::close` then drops the plugin; a playing book saves its place first,
  under a short time limit, so quitting never hangs on the network.
- Kept from the first pass: Apple Music pages and warm-up deferred while a plugin's mode is on
  screen, `prestissimo <id>` starting in a plugin's mode without the Apple Music sign-in.

### The plugin (crates/audiobooks, package prestissimo-audiobooks)

Title "Audiobooks", id `audiobooks`. Modules: server client, credentials store, player, Sonic,
screen. All network and audio work on the plugin's threads, answers through its mailbox.

**Signing in.** First open shows a sign-in screen: server address, username, password (or an API
key). `POST /login` with `x-return-tokens: true` returns an access token and a refresh token. The
plugin keeps the refresh token, never the password, and renews access tokens with
`POST /auth/refresh` (`x-refresh-token`). A refused refresh means signing in again. With an API key,
the key is the token. Sign out lives on the plugin's screen and forgets the stored session.

**Store.** `%APPDATA%\prestissimo\audiobookshelf.json`: the server address, the username, the
refresh token or API key. Written readable only by the user, as `user-token.txt` is.

**Finding the books.** The first book library on the server (or the one the user picks if there
are several). Continue Listening from the personalized shelves
(`/api/libraries/{id}/personalized`), all books and authors from `/api/libraries/{id}/items`, search
from the list the plugin holds (titles and authors, as you type). Each book: title, author,
narrator, series, duration, chapters (`media.chapters`), the user's place (`/api/me` media
progress).

**Screens.** Sign in; Library (Continue Listening, then Books and Authors; `/` searches); a book's
page (its chapters, `Enter` plays from one, `P` resumes the book); the bottom of the screen shows
what plays. `Esc` goes back a level, and from the top closes the screen (the book plays on).

**Playing.** `POST /api/items/{id}/play` (client name "Prestissimo", direct play, the formats
Windows decodes) opens a listening session at the server's place and lists the audio tracks with
their offsets in the book. The player streams the track that holds the place from its content URL
(the access token in the URL, as Audiobookshelf allows; when it expires mid-book the player reopens
the track at the same point with a fresh one) and moves to the next track at a track's end without
a gap the ear notices. Skip back 15 s, forward 30 s. Previous chapter goes to the start of the
current chapter, or the one before within its first 3 s. Speed is one setting for all books,
saved, 0.5x to 3.0x in steps of 0.1. Volume is the plugin's own, saved.

**Keeping the place.** While playing, every 15 s, and on pause, skip, chapter change,
letting go, close and quit, the plugin reports `POST /api/session/{id}/sync` (current time in
the book, seconds actually listened, duration); stopping closes the session
(`/api/session/{id}/close`). Resuming after a pause longer than a minute reads the place from the
server again first, so a place moved on in Prologue meanwhile wins. This is the mechanism proven
live with Prologue on 2026-12-14.

**Errors.** Offline, server unreachable, sign-in refused (back to sign in), a track Windows cannot
decode, no audio output: one plain sentence on the plugin's screen; nothing crashes the player.

### Removed

The Bluetooth phone bridge (`crates/prologue`): the AMS, A2DP and phone-picker code, its tests and
the README section about a paired phone.

## Testing

- The server client against a fake Audiobookshelf on localhost: sign in, refresh, refused refresh,
  API key, libraries, items, personalized shelves, progress, play, sync, close.
- Sonic: a sine at 1.5x and 2x keeps its frequency and shortens by the factor.
- Player: a local file decodes, seeks and changes speed; the next track follows at a track's end.
- Harness tests with a stand-in plugin: modes and `0`, audio untouched by switching, each source
  pausing the other as it starts, media keys and AI clients following what is heard, the mode
  label.
- Budgets: a library of 5,000 books lists and searches within a frame (16 ms per keystroke with the
  frame); decoding plus speed change of a 10-minute file at 3x runs at least 20 times faster than
  real time.
- Live (ignored by default, run by hand): sign in to the owner's server, play 10 s of a book, see the
  server's place move; then Prologue on the phone opens the book at that place, and a move in
  Prologue shows up in Prestissimo.

## Left to the builder

Exact keys inside the plugin's screens beyond those above, the layout within the player's look,
retry and timeout values, the WASAPI buffer size, how the Sonic code is brought in (a port of the
reference implementation is expected), and module boundaries inside the plugin crate.
