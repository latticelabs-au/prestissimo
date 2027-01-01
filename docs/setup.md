# Setting up Prestissimo

Prestissimo runs on Windows 10 and 11 and plays music with your own Apple Music subscription. Setup
is install, sign in, start it, and (if you like) connect an AI client or claude.ai.

## 1. Install

You need [Rust](https://rustup.rs) (the default MSVC toolchain) to build prestissimo from source.

```powershell
git clone <this repository> prestissimo
cd prestissimo
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

`install.ps1` builds prestissimo, copies `prestissimo.exe`, `prestissimo-engine.exe`, `prestissimo-mcp.exe` and `prestissimo-start.exe`
to `%LOCALAPPDATA%\Programs\prestissimo` (with the claude.ai relay's source in a `relay` folder next to
them), and adds that folder to your user PATH. It needs no admin rights
and never changes the machine-wide PATH. At the end it checks your Apple Music token and prints
what to do next.

Then open a new terminal window. The window you installed from does not see the new PATH yet,
so `prestissimo` is not found there. If you want to stay in it, use the full path instead:

```powershell
& "$env:LOCALAPPDATA\Programs\prestissimo\prestissimo.exe" setup
```

To install what you already built, without building again:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -NoBuild
```

## 2. Sign in to Apple Music

In a new terminal window, run:

```powershell
prestissimo setup
```

`prestissimo setup` opens Apple's sign-in window: a small window titled "Sign in to Apple Music" with
music.apple.com's own sign-in. Sign in there with your Apple Account, as on the website (two-factor
codes work as usual). If the page shows Apple Music rather than the sign-in, click **Sign In**.
Once you are signed in, prestissimo picks up your `media-user-token` (the cookie music.apple.com keeps
after you sign in) by itself, checks it with Apple Music, saves it to
`%APPDATA%\prestissimo\user-token.txt`, and closes the window. The file is encrypted to your Windows
account with Windows' own data protection (DPAPI) and only your account can open it, so a copy of it
is of no use to another account or on another PC. A token saved in plain text by an earlier
version (or by hand) is encrypted the first time prestissimo reads it, with no new sign-in. Esc,
closing the window, or Ctrl+C in the terminal cancels without saving anything.

About the window:

- It is Microsoft Edge WebView2, which is part of Windows 11 (on Windows 10, install the
  WebView2 Runtime from Microsoft, or use the paste method below).
- It goes only to Apple's own sites; other links do nothing there. It has no developer tools
  and no right-click menu.
- It uses a browser profile of its own in `%LOCALAPPDATA%\prestissimo\login-webview`, never your Edge
  profile, and deletes it once the window closes: the saved token is the only thing prestissimo keeps.
- The player itself never uses a webview; the window exists only while `prestissimo setup` runs.

Treat the token like a password. When it stops working (it expires after a while, and signing
out of music.apple.com ends it), run `prestissimo setup` again.

### If the window cannot open: paste the token

Without the WebView2 Runtime, or when the window cannot be created, `prestissimo setup` says why in one
sentence and asks you to paste the token instead. `prestissimo setup --paste` does the same on purpose.
To copy the token:

1. Sign in at https://music.apple.com.
2. Open the browser's developer tools (F12).
3. Go to **Application** (Chrome, Edge) or **Storage** (Firefox, Safari), then **Cookies**,
   then `https://music.apple.com`.
4. Find `media-user-token` and copy its **Value**.

The token stays hidden while you paste it; only the number of characters received is shown.
Paste it only at the "Paste the token" prompt: a paste at a yes/no question is ignored.
`prestissimo setup` checks it with Apple Music (Ctrl+C stops a slow check), then saves it as above.

### Other ways

```powershell
prestissimo setup --paste                              # paste the token yourself (it stays hidden)
prestissimo setup --check                              # is a token set up, and does Apple accept it?
Get-Content token.txt | prestissimo setup --token-stdin   # for scripts: the token on standard input
prestissimo setup --no-check                           # save without asking Apple (when offline)
```

If Apple Music cannot be reached to check the token, `prestissimo setup` asks whether to save it anyway.
The `PRESTISSIMO_USER_TOKEN` environment variable, when set, is used instead of the file.
`prestissimo setup --check` also says whether the saved token is encrypted and only your account can
open it. If the plain file it was in before could be opened by other accounts on this PC (a file
saved by hand or restored from a backup takes its folder's access list), it says the token may
have been seen: sign in again with `prestissimo setup` to replace it. Until then a note,
`user-token.txt.exposed`, sits beside the file.

A token saved by another Windows account, or on another PC (a copied `%APPDATA%` folder, say),
cannot be read here: prestissimo says so, and the next sign-in replaces it. So does a token file
your account may not open, such as one in a profile moved or restored with another account's
access lists. A file that cannot be read only for a moment (another program holding it) is still
your token: nothing asks you to sign in again for it.

### Sign out

```powershell
prestissimo setup --sign-out
```

This deletes the saved token (`%APPDATA%\prestissimo\user-token.txt`) and the sign-in window's
browser data (`%LOCALAPPDATA%\prestissimo\login-webview`, normally already gone once the window
closes), and says so in one line. Nothing else changes: your settings and the local copy of your
library stay. A player that is running keeps the token it read until you quit it (`q`, or Quit on its icon by
the clock). If
`PRESTISSIMO_USER_TOKEN` is set, prestissimo still uses it, and the command says so: remove the
variable to sign out fully. The next `prestissimo setup` (or the next start of the player) signs you
in again.

## 3. First run

```powershell
prs            # or: prestissimo
```

The first start syncs your library in the background (progress shows in the status line). An
audio output must be active. The very first song after installing takes a few seconds longer
while Windows checks the new playback engine.

Keys: `/` search, `Enter` play, `Space` pause, `n` / `p` next and previous, `q` quit. The
README lists them all.

## 4. Connect an AI client (optional)

`prestissimo-mcp` lets Claude Code, Codex and Claude Desktop play, search and queue your music. Connect
each client once:

```powershell
prestissimo connect claude-code
prestissimo connect codex
prestissimo connect claude-desktop
prestissimo connect --list        # which clients are found, and connected
```

What each one does:

- **Claude Code**: runs `claude mcp add --scope user prestissimo -- "<folder>\prestissimo-mcp.exe"`, so prestissimo
  is there in every project. If `claude` is not on your PATH it prints that command for later.
  Start a new Claude Code session afterwards.
- **Codex**: adds a `[mcp_servers.prestissimo]` table to `~\.codex\config.toml` (or
  `%CODEX_HOME%\config.toml`). Start a new Codex session afterwards.
- **Claude Desktop**: adds `prestissimo` under `mcpServers` in
  `%APPDATA%\Claude\claude_desktop_config.json` (and in the Microsoft Store version's own copy
  of that file, when there is one). Quit Claude Desktop from the tray icon and open it again.

`prestissimo connect` changes only prestissimo's own entry: your other servers, settings, comments and
formatting stay exactly as they were. Before changing a file it saves a copy next to it
(`config.toml.prestissimo-backup-<time>`), and it writes the new file in one step, so a crash never
leaves half a file. Running it again changes nothing. A config that is a symbolic link (from a
dotfile manager, say) is changed where the link points, and the link stays. A file it cannot
read safely (broken JSON, for example) is left alone, and it tells you what to add by hand.

If you move prestissimo to another folder, run `prestissimo connect` again for each client.

## 5. Use it from claude.ai, web and mobile (optional, experimental)

This part is new: it is tested locally but has not yet run on a real Cloudflare account. Expect
rough edges, and please report them.

claude.ai calls connectors from Anthropic's servers, so it cannot start a program on your PC. prestissimo
solves that with a small relay you deploy to your own Cloudflare account (the free plan is
enough): claude.ai talks to the relay, and Prestissimo on your PC keeps a link to it open (the player runs
it on threads of its own, with no program or window of its own). The link
goes out from your PC, so no router ports are opened, and there is no server run by the prestissimo
project in between. Only tool calls and their results cross it (now playing, the queue, search
results, playlists, playback commands): never your Apple Music token, never audio, never lyrics.

You need [Node.js](https://nodejs.org) (the LTS version) and a Cloudflare account (free; you can
create it during setup). Then run:

```powershell
prestissimo connect claude-web
```

It does everything in one go:

1. Installs the relay's packages, Cloudflare's Wrangler among them (`npm ci` in the `relay`
   folder next to `prestissimo.exe`; only the first time and after updates).
2. Signs you in to Cloudflare in your browser (`npx wrangler login`), unless you are already.
3. Makes two secrets on your PC with Windows' cryptographic generator: the relay secret, which
   links your PC to the relay, and the approval code, which you type once for each AI client you
   connect. Both go to Cloudflare as Worker secrets through Wrangler's standard input, never on a
   command line, and are kept in `%APPDATA%\prestissimo\relay.json`, encrypted to your Windows
   account in a file only your account can open.
4. Deploys the relay as `prestissimo-relay-` plus six random letters (`npx wrangler deploy`).
5. Starts the relay in the player (the one that runs, or one it starts with no window) and has
   Windows start the player when you sign in (the `prestissimo` value under
   `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, which runs `prestissimo-start.exe`: it
   starts the player with no window, quietly, and exits). A `prestissimo-relay` value an older
   version left there is replaced.
6. Prints the connector URL and the approval code.

Then, in claude.ai: **Settings**, **Connectors**, **Add custom connector**. Name it `prestissimo` and
paste the connector URL (`https://prestissimo-relay-<letters>.<your subdomain>.workers.dev/mcp`). claude.ai
sends you to the relay's sign-in page, which shows which client is asking; enter the approval code
there. The connector then works in claude.ai on the web and in the Claude mobile apps, whenever
your PC is on and Prestissimo runs, which it does from the time you sign in to Windows. A window
you open shows that same player. After you quit Prestissimo (`q`, or Quit on its icon), claude.ai
cannot reach it until you open Prestissimo again or next sign in.

```powershell
prestissimo connect claude-web --code       # show the approval code (and the connector URL) again
prestissimo connect claude-web --revoke     # sign out every AI client; each must enter the code again
prestissimo connect claude-web --new-code   # make a new approval code (the old one stops working) and sign everyone out
prestissimo connect claude-web --remove     # sign everyone out, stop the relay (the player plays on), remove it from sign-in and forget relay.json
prestissimo connect --list                  # includes a claude.ai line: linked or not, how many sign-ins, and that the relay runs inside Prestissimo
```

Running `prestissimo connect claude-web` again (after a prestissimo update, say) updates the relay in place: the
same name, secret and approval code, so connected clients keep working. If a first setup stops
part way (no workers.dev subdomain yet, say), it says which Worker it was setting up, and running
it again finishes that same Worker instead of making another.

The approval code is like a password: anyone with it and your connector URL can connect an AI
client to your music. A wrong code is refused, and after five wrong codes in ten minutes the
sign-in page locks for ten minutes. Sign-ins last up to 30 days; `--revoke` ends them all at
once, but the code stays the same, so whoever knows it can sign in again. If someone else may have
seen the code (on a shared screen, say), run `--new-code`: the relay gets a new code at once (it
needs Node.js and the Cloudflare sign-in, as the setup does), every AI client is signed out, and
only the new code signs one in again.

`--remove` leaves the relay in your Cloudflare account (it costs nothing). To delete it, run
`npx wrangler delete --name prestissimo-relay-<letters>` in the `relay` folder, or delete it under
Workers & Pages in the Cloudflare dashboard. Remove the connector in claude.ai too. After a setup
that did not finish, `--remove` names the Worker it may have left.

The relay writes a short log to `%LOCALAPPDATA%\prestissimo\relay.log` (when it linked, why a link
dropped, when it tries again; never a message, a song or a secret). It reconnects by itself after
a dropped link, waiting 1 second, then 2, 4 and so on up to a minute. `prestissimo setup --check`
also says whether claude.ai is connected and whether its relay runs now.

## Uninstall

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Uninstall
```

Quit Prestissimo first (`q`, or Quit on its icon by the clock: closing the window leaves the player
running), as Windows does not remove a program that runs. This removes the sign-in entry for
claude.ai, the programs, the `relay` folder and the PATH entry. Your token, settings and library stay in
`%APPDATA%\prestissimo` and `%LOCALAPPDATA%\prestissimo`; add `-RemoveData` to delete them too:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Uninstall -RemoveData
```

To disconnect AI clients:

```powershell
claude mcp remove prestissimo --scope user
```

For Codex, delete the `[mcp_servers.prestissimo]` table from `config.toml`; for Claude Desktop,
delete the `"prestissimo"` entry under `mcpServers`. For claude.ai, run `prestissimo connect claude-web --remove`
before uninstalling, and remove the connector in claude.ai.

## Troubleshooting

- **Prestissimo will not start, and says why**: a program that cannot load fails before it can say
  anything itself, so what started it (the window, an AI client through `prestissimo-mcp`, the
  player when it starts the engine, or `install.ps1`) reads the exit code Windows gave it and says
  what it means, in the same words each time. "A DLL that Prestissimo needs is missing" is
  `0xC0000135`: reinstall Prestissimo, and if it still will not start on a Windows N edition, install
  Microsoft's Media Feature Pack (`prestissimo` loads Windows' own media features, `mfplat.dll` and
  `mfreadwrite.dll`, and `prestissimo-engine` loads `mfplat.dll`; an N edition leaves them out.
  Prestissimo carries its own C runtime, so nothing else needs installing). "The wrong version" is
  `0xC0000139`: reinstall, and update Windows if that does not help. "A program file is damaged, or
  is for another kind of PC" is `0xC000007B`: reinstall from the 64-bit Windows download. "Crashed"
  is `0xC0000005`: open it again, and report it if it keeps happening. "Windows could not start
  Prestissimo" is `0xC0000142`: restart the PC. "Windows did not let Prestissimo run. A security
  program likely blocked it" is `0xC0000022`: allow Prestissimo in Windows Security (Protection
  history) or in your security program, reinstall it if it was removed, and open it again. Any other
  code is given in hex.
- **Windows would not start a program at all**: a program file that is damaged or built for another
  kind of PC (errors 193 and 216) says the same as `0xC000007B`. Two kinds of block say "Windows did
  not let Prestissimo run", and each says what is true of it:
  - **A security program** (5 access denied, 225 and 226 a virus or unwanted software found, and the
    file removed; a file's access rights give 5 too, so the sentence says "likely"): allow
    Prestissimo in Windows Security (Protection history) or in the security program, and reinstall
    it if it was removed. Reinstalling alone does not help.
  - **Smart App Control or a policy on the PC**: 577 (a signature or hash that does not check), 1260
    (group policy or AppLocker) and, from Smart App Control or an App Control policy, 4551 (the
    policy does not allow it) and the reputation checks 4556 (malicious), 4557 (unwanted software),
    4558 (a dangerous kind of file), 4559 (the check could not be done offline), 4580 (an unfamiliar
    file), 4581 (no reputation could be had) and 4582 (denied by name). Allowing Prestissimo in
    Windows Security does nothing here. Smart App Control cannot allow one app (Microsoft's answer
    is at https://support.microsoft.com/kb/5008908): the only way round it is to turn it off in
    Windows Security (App & browser control), and a policy is for whoever manages the PC to change.
    Smart App Control refuses the releases because their programs are not signed and have no
    reputation yet; signing them is tracked in issue #90.

  Any other error is given with its number: reinstall Prestissimo, and if it still will not start,
  check that a security program has not blocked it. The installer starts each program once, and stops
  with the words for the first that will not start.
- **A notification from the icon by the clock**: when no window is open, a failure nobody would see
  (the engine failing, a sign-in Apple refuses, a plugin that stopped) shows once as a notification
  from the icon, and is written to `%LOCALAPPDATA%\prestissimo\headless.log`. Click it, or open a
  window, to read the same words on the status line.
- **"Apple Music refused this token"**: the token is wrong or has expired. Run `prestissimo setup` and
  sign in again (with `--paste`: sign out of music.apple.com, sign in again, and copy the new
  `media-user-token`).
- **The sign-in window does not open**: `prestissimo setup` says why and asks for the token instead (see
  "If the window cannot open"). Installing the Microsoft Edge WebView2 Runtime brings the window
  back.
- **"prestissimo-mcp.exe is not next to prestissimo.exe"** (or prestissimo-start.exe): keep the four programs (`prestissimo`,
  `prestissimo-engine`, `prestissimo-mcp`, `prestissimo-start`) in one folder; reinstall with `install.ps1`.
- **`prestissimo` is not found**: open a new terminal window (the one you installed from keeps its old
  PATH), or check that `%LOCALAPPDATA%\Programs\prestissimo` is on your user PATH.
- **The install says a file is in use**: quit prestissimo (`q`, or Quit on its icon by the clock:
  closing the window leaves the player running) and any AI client using it, then run `install.ps1`
  again.
- **`prestissimo connect claude-web` says Node.js is needed**: install the LTS version from
  https://nodejs.org, open a new terminal, and run it again.
- **"More than one account available"** (when setting a secret or deploying): your Cloudflare
  login reaches several accounts. Set `$env:CLOUDFLARE_ACCOUNT_ID` to the one to use
  (`npx wrangler whoami` in the `relay` folder lists them) and run `prestissimo connect claude-web` again.
- **"no workers.dev subdomain"**: a new Cloudflare account has none until you choose one. Open
  Workers & Pages in the Cloudflare dashboard once, then run `prestissimo connect claude-web` again; it
  finishes the Worker it started.
- **An update with `install.ps1` failed**: fix what the install said and run it again. An older
  version's `prestissimo-relay` it stopped is started again when the programs could not be copied.
- **claude.ai says prestissimo is not running on your PC**: the PC is off, Prestissimo is not running
  (it was quit: open it, and the relay inside it links again), or the relay is not linked.
  `prestissimo connect --list` shows the claude.ai link; `%LOCALAPPDATA%\prestissimo\relay.log` says why it is
  down. `prestissimo connect claude-web` repairs a broken setup.
- **The relay's log says relay.json "can be read by other accounts"**: the relay refuses such a file.
  Run `prestissimo connect claude-web` to write it again, readable only by you.
- **The relay's log says relay.json "was kept in plain text that other accounts on this PC could open"**:
  an earlier version left it in plain text where others could read it. prestissimo encrypted it,
  but its secrets may have been seen, so the relay does not use them. Run
  `prestissimo connect claude-web`, which makes new ones (the note `relay.json.exposed` beside it
  then goes).
- **The relay's log says "another relay runs for this account"**: a `prestissimo-relay` from an
  older version still runs (from another folder than the install's, say). End it in Task Manager,
  then open Prestissimo again.
- **The relay's log says relay.json "was encrypted by another Windows account or on another PC"**:
  it came from another account or PC, and this one cannot read it. Run `prestissimo connect claude-web`
  to set the relay up again with new secrets.
