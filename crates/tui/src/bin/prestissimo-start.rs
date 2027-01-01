//! prestissimo-start: starts the player (`prestissimo --headless --at-sign-in`) with no window, and
//! exits. Windows runs it when the person signs in while claude.ai is connected (the Run value
//! `prestissimo connect claude-web` sets), so the player, and the claude.ai relay inside it, are up
//! with no window. prestissimo.exe is a console program, and a console program Windows starts from
//! the Run key gets a console window of its own (or a Windows Terminal window); this program has
//! no console, and starts the player detached, as a window and prestissimo-mcp do. It runs for a
//! moment at sign-in and never at rest.
//!
//! `prestissimo-start --check` starts nothing and exits with 0: the installer's check that it loads.

#![windows_subsystem = "windows"]

use std::process::ExitCode;

fn main() -> ExitCode {
    // A player that cannot load a DLL then ends at once with its exit code, which says why,
    // instead of waiting behind a box of the system's that nobody is there to close.
    prestissimo_protocol::spawn::fail_critical_errors();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => {}
        ["--check"] => return ExitCode::SUCCESS,
        _ => return ExitCode::from(2),
    }
    let starter = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(_) => return ExitCode::FAILURE,
    };
    let player = prestissimo_tui::launch::player_for_starter(std::env::var_os("PRESTISSIMO_PLAYER"), &starter);
    if prestissimo_tui::launch::start_player_at_sign_in(&player) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
