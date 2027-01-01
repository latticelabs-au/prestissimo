//! Prestissimo started from Explorer or a shortcut belongs in a Windows Terminal window: a
//! double-click on prestissimo.exe (or prs.exe) that lands in a bare console of its own hands the
//! start over to Windows Terminal and steps aside. Started from a shell, it runs right there.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Whether to hand this start over to Windows Terminal: not already inside it, started into a
/// console of its own (a double-click, not a shell), Windows Terminal is installed, and the
/// hand-over is not turned off (`PRESTISSIMO_NO_WT=1`).
pub fn should_relaunch(in_windows_terminal: bool, own_console: bool, windows_terminal_found: bool, turned_off: bool) -> bool {
    !in_windows_terminal && own_console && windows_terminal_found && !turned_off
}

/// Whether this process is the only one on its console: Explorer started it into a new console,
/// rather than a shell (which shares its console) running it.
pub fn own_console() -> bool {
    let mut ids = [0u32; 4];
    // SAFETY: the buffer is valid for its length; the call only writes process ids into it.
    let n = unsafe { windows::Win32::System::Console::GetConsoleProcessList(&mut ids) };
    n == 1
}

/// Whether Windows Terminal is turned off for this process: `PRESTISSIMO_NO_WT=1`.
fn windows_terminal_turned_off() -> bool {
    std::env::var_os("PRESTISSIMO_NO_WT").is_some_and(|v| v == "1")
}

/// Windows Terminal's launcher (`wt.exe`, an app execution alias), when installed.
pub fn windows_terminal() -> Option<PathBuf> {
    let alias = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join(r"Microsoft\WindowsApps\wt.exe"));
    if let Some(p) = alias.filter(|p| p.exists()) {
        return Some(p);
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|d| d.join("wt.exe"))
        .find(|p| p.is_file())
}

/// Hands this start over to a new Windows Terminal window when [`should_relaunch`] says so.
/// True when Windows Terminal took over (the caller then exits).
pub fn hand_over_to_windows_terminal(args: &[String]) -> bool {
    let in_wt = std::env::var_os("WT_SESSION").is_some();
    let turned_off = windows_terminal_turned_off();
    let wt = if in_wt || turned_off { None } else { windows_terminal() };
    if !should_relaunch(in_wt, own_console(), wt.is_some(), turned_off) {
        return false;
    }
    let (Some(wt), Ok(exe)) = (wt, std::env::current_exe()) else { return false };
    let (program, wt_args) = hand_over_command(&wt, &exe, args);
    std::process::Command::new(program).args(wt_args).spawn().is_ok()
}

/// What the hand-over to Windows Terminal runs: the Start menu entry's command ([`open_command`]),
/// with the arguments of this start after it. The program and its arguments.
pub fn hand_over_command(windows_terminal: &Path, exe: &Path, args: &[String]) -> (PathBuf, Vec<OsString>) {
    let (program, mut command) = open_command(Some(windows_terminal), exe);
    command.extend(args.iter().map(OsString::from));
    (program, command)
}

/// What the Start menu entry runs (see `install.ps1`): Prestissimo in a new Windows Terminal window
/// when it is installed, and the program itself otherwise. The program and its arguments.
pub fn open_command(windows_terminal: Option<&Path>, exe: &Path) -> (PathBuf, Vec<OsString>) {
    match windows_terminal {
        Some(wt) => (wt.to_path_buf(), ["-w", "new", "--title", "Prestissimo"].map(OsString::from).into_iter().chain([exe.as_os_str().to_owned()]).collect()),
        None => (exe.to_path_buf(), Vec::new()),
    }
}

/// Opens a window of Prestissimo the way the Start menu entry does (see [`open_command`]). The
/// player has no console of its own that a window could share: the plain program gets a new
/// console, as a double-click on it would, with that console's own standard handles. The player's
/// are NUL, and a window that was handed them would draw into NUL and show a blank console.
///
/// `PRESTISSIMO_NO_WT=1` leaves Windows Terminal out, as it does for the hand-over: the plain
/// program in a console of its own.
///
/// It looks for Windows Terminal (a stat of every folder on PATH, which can wait on a share that
/// is not there) and starts a program, so it waits on the file system and on Windows: not for
/// the player's loop. See [`open_window_in_background`].
#[cfg(windows)]
pub fn open_window() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let wt = if windows_terminal_turned_off() { None } else { windows_terminal() };
    let (program, args) = open_command(wt.as_deref(), &exe);
    let args = args
        .iter()
        .map(|arg| arg.to_str().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "a path that is not Unicode")))
        .collect::<Result<Vec<&str>, _>>()?;
    prestissimo_protocol::spawn::spawn_in_new_console(&program, &args).map(|_| ())
}

#[cfg(not(windows))]
pub fn open_window() -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "Prestissimo needs Windows"))
}

/// [`open_window`] on a thread of its own, so that the caller (the player's loop) never waits for
/// it. `failed` hears, on that thread, why no window could be opened.
pub fn open_window_in_background(failed: impl Fn(std::io::Error) + Send + Sync + 'static) {
    in_background(open_window, failed);
}

/// Runs `open` on a thread of its own and tells `failed` when it fails, or when the thread cannot
/// be made.
fn in_background(open: impl FnOnce() -> std::io::Result<()> + Send + 'static, failed: impl Fn(std::io::Error) + Send + Sync + 'static) {
    let failed = std::sync::Arc::new(failed);
    let on_thread = failed.clone();
    let thread = std::thread::Builder::new().name("open-window".into()).spawn(move || {
        if let Err(e) = open() {
            on_thread(e);
        }
    });
    if let Err(e) = thread {
        failed(e);
    }
}

/// How long the starter watches the player it started at sign-in: a player that cannot load (a
/// DLL it needs is missing) ends within this, and its exit code is put in `headless.log`, since
/// nobody is there to be told.
pub const SIGN_IN_WATCH: std::time::Duration = std::time::Duration::from_secs(5);

/// The player `prestissimo-start` starts: `PRESTISSIMO_PLAYER` (as for prestissimo-mcp), else
/// `prestissimo.exe` next to `starter`.
pub fn player_for_starter(player_var: Option<OsString>, starter: &Path) -> PathBuf {
    match player_var {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => starter.with_file_name(format!("prestissimo{}", std::env::consts::EXE_SUFFIX)),
    }
}

/// What `prestissimo-start` does when Windows runs it at sign-in (the Run value `prestissimo connect
/// claude-web` sets): starts the player, `prestissimo --headless --at-sign-in`, detached and with no
/// window, as a window and prestissimo-mcp start one, so the claude.ai relay inside it links. A
/// player that ends at once is told in `headless.log` in the words the window uses (one that found
/// its own build serving the pipe is no failure). Whether the player was started.
pub fn start_player_at_sign_in(player: &Path) -> bool {
    use prestissimo_protocol::failure;
    let dir = player.parent().filter(|d| !d.as_os_str().is_empty());
    let mut spawned = match prestissimo_protocol::spawn::spawn_detached(player, &["--headless", crate::control::AT_SIGN_IN], dir) {
        Ok(spawned) => spawned,
        Err(e) => {
            sign_in_log(&format!("could not start the player at sign-in: {}", failure::spawn_error_sentence(&e)));
            return false;
        }
    };
    // Asleep on the process until it ends or the watch is over.
    match prestissimo_protocol::spawn::exit_code(&mut spawned.process, SIGN_IN_WATCH) {
        Some(code) if code != 0 && code != failure::EXIT_SAME_BUILD as u32 => {
            sign_in_log(&format!("the player started at sign-in ended at once: {}", failure::player_exit_sentence(code)));
        }
        _ => {}
    }
    true
}

/// One line in `%LOCALAPPDATA%\prestissimo\headless.log`, from the starter.
fn sign_in_log(what: &str) {
    let log = crate::state::local_dir().join("headless.log");
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    crate::engine::log_line(&log, &format!("{now} prestissimo-start (pid {}): {what}", std::process::id()));
}

#[cfg(test)]
mod tests {
    use super::{hand_over_command, in_background, open_command, player_for_starter, should_relaunch};
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn the_starter_starts_the_prestissimo_next_to_it_unless_told_another() {
        let starter = Path::new(r"C:\Programs\prestissimo\prestissimo-start.exe");
        let next_to = PathBuf::from(r"C:\Programs\prestissimo\prestissimo.exe");
        assert_eq!(player_for_starter(None, starter), next_to);
        assert_eq!(player_for_starter(Some(OsString::new()), starter), next_to, "an empty variable is none");
        assert_eq!(player_for_starter(Some(r"D:\build\prestissimo.exe".into()), starter), PathBuf::from(r"D:\build\prestissimo.exe"));
    }

    #[test]
    fn the_hand_over_is_the_start_menu_command_with_the_start_arguments_after_it() {
        let wt = Path::new(r"C:\Apps\wt.exe");
        let exe = Path::new(r"C:\Programs\prestissimo.exe");
        let start = ["audiobooks".to_string(), "--headless".to_string()];
        let (program, args) = hand_over_command(wt, exe, &start);
        let (menu_program, menu_args) = open_command(Some(wt), exe);
        assert_eq!(program, menu_program, "the same Windows Terminal");
        let expected: Vec<OsString> = menu_args.into_iter().chain(start.iter().map(OsString::from)).collect();
        assert_eq!(args, expected, "the Start menu's own arguments, then this start's");
    }

    #[test]
    fn a_window_is_opened_on_a_thread_of_its_own_and_a_failure_is_told() {
        let caller = std::thread::current().id();
        // The opening waits for the test: the caller must be back before it ends.
        let (release, held) = mpsc::channel::<()>();
        let (started, running) = mpsc::channel();
        let (told, hears) = mpsc::channel();
        in_background(
            move || {
                started.send(std::thread::current().id()).unwrap();
                let _ = held.recv();
                Err(std::io::Error::other("no such program"))
            },
            move |e| told.send(e.to_string()).unwrap(),
        );
        let ran_on = running.recv_timeout(Duration::from_secs(5)).expect("the opening ran");
        assert_ne!(ran_on, caller, "not on the caller's thread");
        assert!(hears.try_recv().is_err(), "nothing is told before the opening ends");
        release.send(()).unwrap();
        assert_eq!(hears.recv_timeout(Duration::from_secs(5)).as_deref(), Ok("no such program"), "the failure is told");
    }

    #[test]
    fn a_window_that_opened_tells_nothing() {
        let (opened, done) = mpsc::channel();
        let (told, hears) = mpsc::channel();
        in_background(
            move || {
                opened.send(()).unwrap();
                Ok(())
            },
            move |e| told.send(e.to_string()).unwrap(),
        );
        done.recv_timeout(Duration::from_secs(5)).expect("the opening ran");
        assert!(hears.recv_timeout(Duration::from_millis(200)).is_err(), "no failure to tell");
    }

    #[test]
    fn only_a_double_click_outside_windows_terminal_is_handed_over() {
        // A double-click into a bare console, Windows Terminal installed: hand over.
        assert!(should_relaunch(false, true, true, false));
        // Already in Windows Terminal (its own tab, or Windows hands consoles to it by default).
        assert!(!should_relaunch(true, true, true, false));
        // Typed in a shell: the shell shares the console, so it runs right there.
        assert!(!should_relaunch(false, false, true, false));
        // No Windows Terminal: runs in the console it has.
        assert!(!should_relaunch(false, true, false, false));
        // Turned off with PRESTISSIMO_NO_WT=1.
        assert!(!should_relaunch(false, true, true, true));
    }
}
