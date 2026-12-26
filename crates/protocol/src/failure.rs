//! The words for why Prestissimo could not start or stopped, written once.
//!
//! Every part that reports a failure reads them from here, so the window, the icon by the clock,
//! the status line, `prestissimo-mcp` (and so an AI client) and the installer say the same thing:
//! what went wrong, and what to do.
//!
//! A program that cannot load (a DLL it needs is missing, a file is damaged) fails before any of
//! its own code runs, so it cannot explain itself. What started it explains it, from the exit
//! code Windows gives it: [`exit_sentence`]. The sentences hold no other words of their own, so
//! `install.ps1`, which is PowerShell and keeps a copy of them, can be checked against this file:
//! a test here reads `install.ps1` and `tests/install.tests.ps1` reads this file, and each fails
//! if a sentence differs.
//!
//! Some programs fail one step earlier: Windows refuses to create the process at all (the file is
//! damaged or for another kind of PC, or a security program or a policy will not let it run). That
//! is an error from the call that starts it, not an exit code, and [`spawn_sentence`] says what it
//! means in the same words, for the window, `prestissimo-mcp`, the engine link and the installer.
//!
//! Each sentence is one plain line in a constant, in the user's words. A sentence that must name a
//! code has `{code}` in it, which [`exit_sentence`] fills with the code in hex and [`spawn_sentence`]
//! with the error's number.

/// What Windows gives as the exit code of a program whose DLL it needs is not found.
pub const STATUS_DLL_NOT_FOUND: u32 = 0xC000_0135;
/// A DLL it needs is there but lacks a function it calls: the wrong version.
pub const STATUS_ENTRYPOINT_NOT_FOUND: u32 = 0xC000_0139;
/// A program file or a DLL that is damaged, or built for another kind of PC.
pub const STATUS_INVALID_IMAGE_FORMAT: u32 = 0xC000_007B;
/// The program crashed on a bad memory access.
pub const STATUS_ACCESS_VIOLATION: u32 = 0xC000_0005;
/// A DLL of the program failed as it started, so Windows could not start the program.
pub const STATUS_DLL_INIT_FAILED: u32 = 0xC000_0142;
/// Windows (or a security program) would not let the program run.
pub const STATUS_ACCESS_DENIED: u32 = 0xC000_0022;
/// Other ways a program crashes: a stack that ran out, a failed safety check, a damaged heap.
pub const STATUS_STACK_OVERFLOW: u32 = 0xC000_00FD;
pub const STATUS_STACK_BUFFER_OVERRUN: u32 = 0xC000_0409;
pub const STATUS_HEAP_CORRUPTION: u32 = 0xC000_0374;

/// A DLL the program needs is missing. Windows does not say which one, so neither do we. The C
/// runtime is linked in (`llvm-readobj --coff-imports` on the programs shows no C runtime DLL), so no
/// Visual C++ Redistributable is to blame: a file beside Prestissimo is missing, or `prestissimo`
/// cannot load `mfplat.dll` and `mfreadwrite.dll`, or `prestissimo-engine` cannot load `mfplat.dll`
/// (Windows' media features, which a Windows N edition leaves out).
pub const MISSING_DLL: &str = "A DLL that Prestissimo needs is missing. Reinstall Prestissimo. If it still will not start on a Windows N edition, install Microsoft's Media Feature Pack.";
/// A DLL the program needs is there, but it is not the version the program was made for.
pub const WRONG_DLL: &str = "A DLL that Prestissimo needs is the wrong version. Reinstall Prestissimo. If it still will not start, update Windows.";
/// A program file is damaged, or is not for this kind of PC.
pub const DAMAGED_FILE: &str = "A Prestissimo program file is damaged, or is for another kind of PC. Reinstall Prestissimo from the 64-bit Windows download.";
/// The program crashed.
pub const CRASHED: &str = "Prestissimo crashed. Open it again. If it keeps happening, report it at github.com/latticelabs-au/prestissimo/issues.";
/// Windows could not start the program.
pub const NOT_STARTED: &str = "Windows could not start Prestissimo. Restart your PC and try again. If it keeps happening, reinstall Prestissimo.";
/// Windows would not let the program run, most likely because a security program blocked it (a virus
/// alert, say). Error 5 and the exit code `0xC0000022` can also come from a file's access rights, so
/// the cause is hedged, and the steps are kept: allowing it where that program says so is what helps,
/// and a security program that removed the file makes a reinstall needed after that.
pub const ACCESS_DENIED: &str = "Windows did not let Prestissimo run. A security program likely blocked it. Allow Prestissimo in Windows Security (Protection history) or in your security program, reinstall it if it was removed, then open it again.";
/// Windows would not let the program run because of Smart App Control or a policy on the PC
/// (App Control, AppLocker, group policy). Allowing Prestissimo in Windows Security does nothing
/// here: Smart App Control cannot allow one app (Microsoft's FAQ, https://support.microsoft.com/kb/5008908),
/// so turning it off is the only way round it, and a policy is the PC's administrator's to change.
/// Signing the releases, which would let Smart App Control run them, is issue #90.
pub const POLICY_BLOCKED: &str = "Windows did not let Prestissimo run. Smart App Control or a policy on this PC blocks it. Smart App Control cannot allow one app: turn it off in Windows Security (App & browser control), or ask whoever manages this PC.";
/// Any other exit code: the code, in hex, for whoever reports it.
pub const OTHER_EXIT: &str = "Prestissimo stopped with code {code}. Open it again. If it keeps happening, report it at github.com/latticelabs-au/prestissimo/issues.";

/// The exit code of a player that started and found its own build serving the pipe: nothing went
/// wrong, and whoever started it attaches to the player that serves.
pub const EXIT_SAME_BUILD: i32 = 2;
/// The exit code of a player that started and found a window of its own holding the pipe (an older
/// one: it refuses to hand over).
pub const EXIT_OLDER_WINDOW: i32 = 3;
/// The exit code of a player whose start failed in its own code (its library would not open, say):
/// it said why in `headless.log` first.
pub const EXIT_FAILED: i32 = 1;

/// What the window and `prestissimo-mcp` say when a window from before the window became a view of
/// the player holds the control pipe ([`EXIT_OLDER_WINDOW`]).
pub const OLDER_WINDOW: &str = "An older Prestissimo window is open. Close it and open Prestissimo again.";
/// What they say when the player ended with [`EXIT_FAILED`]: its own words are in the log.
pub const PLAYER_FAILED: &str = r"Prestissimo's player could not start. See %LOCALAPPDATA%\prestissimo\headless.log for why.";
/// What the window and `prestissimo-mcp` say when a player they started was not ready in time.
pub const DID_NOT_START: &str = r"Prestissimo did not start in time. See %LOCALAPPDATA%\prestissimo\headless.log.";
/// What the window says when the player's end of the connection went with no goodbye.
pub const STOPPED_UNEXPECTEDLY: &str = r"Prestissimo stopped unexpectedly. See %LOCALAPPDATA%\prestissimo\headless.log.";

/// The sentences for the exit codes that have one, as (code, sentence). Several codes share one
/// (the ways a program crashes). The installer's copy has the same list.
pub const NAMED_EXITS: [(u32, &str); 9] = [
    (STATUS_DLL_NOT_FOUND, MISSING_DLL),
    (STATUS_ENTRYPOINT_NOT_FOUND, WRONG_DLL),
    (STATUS_INVALID_IMAGE_FORMAT, DAMAGED_FILE),
    (STATUS_ACCESS_VIOLATION, CRASHED),
    (STATUS_STACK_OVERFLOW, CRASHED),
    (STATUS_STACK_BUFFER_OVERRUN, CRASHED),
    (STATUS_HEAP_CORRUPTION, CRASHED),
    (STATUS_DLL_INIT_FAILED, NOT_STARTED),
    (STATUS_ACCESS_DENIED, ACCESS_DENIED),
];

/// The errors the call that starts a program gives when Windows refuses to create the process, as
/// Win32 error numbers (what `std::io::Error::raw_os_error` holds, and what the installer's
/// PowerShell reads from the exception, `NativeErrorCode`).
///
/// The file is not a program for this PC: damaged, or built for another kind of PC.
pub const ERROR_BAD_EXE_FORMAT: i32 = 193;
/// The same, for the file's kind of PC (`ERROR_EXE_MACHINE_TYPE_MISMATCH`).
pub const ERROR_EXE_MACHINE_TYPE_MISMATCH: i32 = 216;
/// Windows would not give access to the file.
pub const ERROR_ACCESS_DENIED: i32 = 5;
/// A security program found the file to be a virus and blocked it.
pub const ERROR_VIRUS_INFECTED: i32 = 225;
/// A security program found the file to be a virus or unwanted software, and removed it.
pub const ERROR_VIRUS_DELETED: i32 = 226;
/// Windows cannot verify the file's signature or hash, and code integrity (a policy) will not load it.
pub const ERROR_INVALID_IMAGE_HASH: i32 = 577;
/// A Software Restriction Policies or AppLocker rule (set by group policy) blocks the file. Not Smart
/// App Control, which gives the 45xx errors below.
pub const ERROR_ACCESS_DISABLED_BY_POLICY: i32 = 1260;
/// Smart App Control or an App Control (WDAC) policy does not let the file run.
pub const ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION: i32 = 4551;
/// Smart App Control or App Control found by its reputation check that the file is malicious.
pub const ERROR_SYSTEM_INTEGRITY_REPUTATION_MALICIOUS: i32 = 4556;
/// The same, for a file that is potentially unwanted software.
pub const ERROR_SYSTEM_INTEGRITY_REPUTATION_PUA: i32 = 4557;
/// The same, for a file of a kind that is dangerous to run.
pub const ERROR_SYSTEM_INTEGRITY_REPUTATION_DANGEROUS_EXT: i32 = 4558;
/// The same, because the reputation check could not be done (the PC is offline).
pub const ERROR_SYSTEM_INTEGRITY_REPUTATION_OFFLINE: i32 = 4559;
/// The same, for a file with no good reputation yet (an unfamiliar one).
pub const ERROR_SYSTEM_INTEGRITY_REPUTATION_UNFRIENDLY_FILE: i32 = 4580;
/// The same, because the reputation could not be had for the file.
pub const ERROR_SYSTEM_INTEGRITY_REPUTATION_UNATTAINABLE: i32 = 4581;
/// The same, for a file that a policy denies by name or hash.
pub const ERROR_SYSTEM_INTEGRITY_REPUTATION_EXPLICIT_DENY_FILE: i32 = 4582;

/// Windows would not start a program for a reason that has no sentence of its own: the error's
/// number, for whoever reports it. Reinstalling comes first, as a missing or damaged file is the
/// likeliest cause.
pub const SPAWN_REFUSED: &str = "Windows would not start Prestissimo (error {code}). Reinstall Prestissimo. If it still will not start, check that a security program has not blocked it.";

/// The sentences for the errors that have one, as (error number, sentence). The installer's copy has
/// the same list.
pub const NAMED_SPAWN_ERRORS: [(i32, &str); 15] = [
    (ERROR_BAD_EXE_FORMAT, DAMAGED_FILE),
    (ERROR_EXE_MACHINE_TYPE_MISMATCH, DAMAGED_FILE),
    (ERROR_ACCESS_DENIED, ACCESS_DENIED),
    (ERROR_VIRUS_INFECTED, ACCESS_DENIED),
    (ERROR_VIRUS_DELETED, ACCESS_DENIED),
    (ERROR_INVALID_IMAGE_HASH, POLICY_BLOCKED),
    (ERROR_ACCESS_DISABLED_BY_POLICY, POLICY_BLOCKED),
    (ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION, POLICY_BLOCKED),
    (ERROR_SYSTEM_INTEGRITY_REPUTATION_MALICIOUS, POLICY_BLOCKED),
    (ERROR_SYSTEM_INTEGRITY_REPUTATION_PUA, POLICY_BLOCKED),
    (ERROR_SYSTEM_INTEGRITY_REPUTATION_DANGEROUS_EXT, POLICY_BLOCKED),
    (ERROR_SYSTEM_INTEGRITY_REPUTATION_OFFLINE, POLICY_BLOCKED),
    (ERROR_SYSTEM_INTEGRITY_REPUTATION_UNFRIENDLY_FILE, POLICY_BLOCKED),
    (ERROR_SYSTEM_INTEGRITY_REPUTATION_UNATTAINABLE, POLICY_BLOCKED),
    (ERROR_SYSTEM_INTEGRITY_REPUTATION_EXPLICIT_DENY_FILE, POLICY_BLOCKED),
];

/// The exit code as a Windows program reports it: Rust gives an `i32` where a `u32` is meant, and a
/// failure code such as `0xC0000135` is negative then.
pub fn code_from_i32(code: i32) -> u32 {
    code as u32
}

/// The code in hex as it is written in the sentences: `0xC0000135`, always eight digits.
pub fn hex(code: u32) -> String {
    format!("{code:#010X}")
}

/// What to tell someone about a program that ended with `code`, in plain words: what went wrong
/// and what to do. A code that has no sentence of its own gets [`OTHER_EXIT`] with the code in it.
pub fn exit_sentence(code: u32) -> String {
    match NAMED_EXITS.iter().find(|(named, _)| *named == code) {
        Some((_, sentence)) => (*sentence).to_owned(),
        None => OTHER_EXIT.replace("{code}", &hex(code)),
    }
}

/// What to tell someone about a program that Windows would not start at all, from the Win32 error
/// number of the call that started it (None when the error has none): what went wrong and what to
/// do. An error with no sentence of its own gets [`SPAWN_REFUSED`] with the number in it.
pub fn spawn_sentence(error: Option<i32>) -> String {
    match error.and_then(|number| NAMED_SPAWN_ERRORS.iter().find(|(named, _)| *named == number)) {
        Some((_, sentence)) => (*sentence).to_owned(),
        None => SPAWN_REFUSED.replace("{code}", &error.map_or_else(|| "unknown".to_owned(), |number| number.to_string())),
    }
}

/// [`spawn_sentence`] for the error a call that starts a program gave.
pub fn spawn_error_sentence(error: &std::io::Error) -> String {
    spawn_sentence(error.raw_os_error())
}

/// What to tell someone about the player they started, which ended with `code` before it served
/// the control pipe (or as it did): [`exit_sentence`] for the codes Windows gives, and the words
/// for the player's own codes. [`EXIT_SAME_BUILD`] is no failure, and is never asked about: the
/// player that serves the pipe is the one to attach to.
pub fn player_exit_sentence(code: u32) -> String {
    match i32::try_from(code) {
        Ok(0) => STOPPED_UNEXPECTEDLY.to_owned(),
        Ok(EXIT_FAILED) => PLAYER_FAILED.to_owned(),
        Ok(EXIT_OLDER_WINDOW) => OLDER_WINDOW.to_owned(),
        _ => exit_sentence(code),
    }
}

/// What to tell someone about a player that a window was attached to, which ended with `code` and no
/// goodbye (it crashed, say): [`player_exit_sentence`], except that a player that ended by its own
/// choice (0) or with its own failure ([`EXIT_FAILED`]) is no start that failed, and is told
/// as [`STOPPED_UNEXPECTEDLY`], which points to the log where the player says why.
pub fn lost_player_sentence(code: u32) -> String {
    match i32::try_from(code) {
        Ok(0 | EXIT_FAILED) => STOPPED_UNEXPECTEDLY.to_owned(),
        _ => player_exit_sentence(code),
    }
}

/// Whether a program ended with `code` because it could not start at all, so that starting it
/// again changes nothing until something is repaired: a DLL is missing or the wrong version, a
/// file is damaged, Windows could not start it or would not let it run. A crash is not one.
pub fn cannot_start(code: u32) -> bool {
    matches!(code, STATUS_DLL_NOT_FOUND | STATUS_ENTRYPOINT_NOT_FOUND | STATUS_INVALID_IMAGE_FORMAT | STATUS_DLL_INIT_FAILED | STATUS_ACCESS_DENIED)
}

/// The longest text a balloon from the icon by the clock holds, in UTF-16 units (Windows keeps 256
/// including the end mark). Every sentence here fits, which a test here holds; the icon's code
/// (`tray.rs`) reads the number from here, so it is written once.
pub const BALLOON_UNITS: usize = 255;

#[cfg(test)]
mod tests {
    use super::*;

    /// The five codes the issue names, and what each says to do.
    #[test]
    fn each_named_exit_code_has_its_own_sentence() {
        assert_eq!(exit_sentence(0xC000_0135), MISSING_DLL);
        assert!(MISSING_DLL.contains("DLL") && MISSING_DLL.contains("missing") && MISSING_DLL.contains("Reinstall Prestissimo"), "{MISSING_DLL}");
        // Prestissimo carries its own C runtime, so the likeliest DLL a PC lacks is Windows' own media
        // features, which a Windows N edition leaves out.
        assert!(MISSING_DLL.contains("Media Feature Pack") && !MISSING_DLL.contains("Redistributable"), "{MISSING_DLL}");

        assert_eq!(exit_sentence(0xC000_0139), WRONG_DLL);
        assert!(WRONG_DLL.contains("DLL") && WRONG_DLL.contains("wrong version") && WRONG_DLL.contains("Reinstall Prestissimo"), "{WRONG_DLL}");

        assert_eq!(exit_sentence(0xC000_007B), DAMAGED_FILE);
        assert!(DAMAGED_FILE.contains("damaged") && DAMAGED_FILE.contains("another kind of PC") && DAMAGED_FILE.contains("Reinstall Prestissimo"), "{DAMAGED_FILE}");

        assert_eq!(exit_sentence(0xC000_0005), CRASHED);
        assert!(CRASHED.contains("crashed") && CRASHED.contains("Open it again"), "{CRASHED}");

        assert_eq!(exit_sentence(0xC000_0142), NOT_STARTED);
        assert!(NOT_STARTED.contains("Windows could not start Prestissimo") && NOT_STARTED.contains("Restart your PC"), "{NOT_STARTED}");

        assert_eq!(exit_sentence(0xC000_0022), ACCESS_DENIED);
        // It says who blocked it and what to do about it: reinstalling alone does nothing for a block.
        assert!(ACCESS_DENIED.contains("security program") && ACCESS_DENIED.contains("Allow Prestissimo in Windows Security") && ACCESS_DENIED.contains("Protection history"), "{ACCESS_DENIED}");
        assert!(ACCESS_DENIED.contains("reinstall it if it was removed"), "{ACCESS_DENIED}");
        // The cause is only the likeliest one (a file's access rights give error 5 too), so it is hedged.
        assert!(ACCESS_DENIED.contains("A security program likely blocked it."), "{ACCESS_DENIED}");
        assert!(!ACCESS_DENIED.contains("Smart App Control"), "a security program is not Smart App Control: {ACCESS_DENIED}");
    }

    /// The other ways a program crashes read as a crash.
    #[test]
    fn the_other_ways_to_crash_say_it_crashed() {
        for code in [STATUS_STACK_OVERFLOW, STATUS_STACK_BUFFER_OVERRUN, STATUS_HEAP_CORRUPTION] {
            assert_eq!(exit_sentence(code), CRASHED, "{}", hex(code));
        }
    }

    /// A code with no sentence of its own is given in hex, eight digits, and says what to do.
    #[test]
    fn any_other_code_is_given_in_hex() {
        for (code, shown) in [(1, "0x00000001"), (0xC000_0094, "0xC0000094"), (0xFFFF_FFFF, "0xFFFFFFFF"), (101, "0x00000065")] {
            let said = exit_sentence(code);
            assert!(said.starts_with(&format!("Prestissimo stopped with code {shown}. ")), "{said}");
            assert!(said.contains("Open it again."), "{said}");
            assert!(!said.contains("{code}"), "{said}");
        }
    }

    /// The code reaches the words as Windows gives it: Rust reads a program's exit code as an `i32`,
    /// so `0xC0000135` arrives as -1073741515.
    #[test]
    fn an_exit_code_that_is_negative_in_rust_is_the_code_windows_gave() {
        assert_eq!(code_from_i32(-1_073_741_515), 0xC000_0135);
        assert_eq!(exit_sentence(code_from_i32(-1_073_741_515)), MISSING_DLL);
        assert_eq!(code_from_i32(2), 2);
        assert_eq!(code_from_i32(-1), 0xFFFF_FFFF);
        assert_eq!(hex(0xC000_0135), "0xC0000135");
        assert_eq!(hex(0), "0x00000000");
    }

    /// Only a program that could not load, or start, or run, says "reinstall" or "restart": a crash
    /// and an ordinary exit are not that.
    #[test]
    fn only_a_start_that_cannot_work_again_is_one_that_cannot_start() {
        for code in [STATUS_DLL_NOT_FOUND, STATUS_ENTRYPOINT_NOT_FOUND, STATUS_INVALID_IMAGE_FORMAT, STATUS_DLL_INIT_FAILED, STATUS_ACCESS_DENIED] {
            assert!(cannot_start(code), "{}", hex(code));
        }
        for code in [0, 1, 2, 3, STATUS_ACCESS_VIOLATION, STATUS_STACK_OVERFLOW, STATUS_STACK_BUFFER_OVERRUN, STATUS_HEAP_CORRUPTION, 0xC000_013A, u32::MAX] {
            assert!(!cannot_start(code), "{}", hex(code));
        }
    }

    /// The words follow the house style: plain sentences, no em dash, no placeholder left, each
    /// short enough for a balloon from the icon by the clock, and each ending in a full stop.
    #[test]
    fn every_sentence_is_plain_and_fits_a_balloon() {
        let em_dash = '\u{2014}';
        for sentence in [MISSING_DLL, WRONG_DLL, DAMAGED_FILE, CRASHED, NOT_STARTED, ACCESS_DENIED, POLICY_BLOCKED, OTHER_EXIT, SPAWN_REFUSED, DID_NOT_START, STOPPED_UNEXPECTEDLY, OLDER_WINDOW, PLAYER_FAILED] {
            assert!(!sentence.contains(em_dash), "{sentence}");
            assert!(sentence.ends_with('.'), "{sentence}");
            assert!(sentence.is_ascii(), "{sentence}");
            assert!(sentence.encode_utf16().count() <= BALLOON_UNITS, "{} units: {sentence}", sentence.encode_utf16().count());
        }
        // The ones that have a code in them fit with the longest code filled in.
        assert!(exit_sentence(0xFFFF_FFFF).encode_utf16().count() <= BALLOON_UNITS);
        assert!(spawn_sentence(Some(i32::MIN)).encode_utf16().count() <= BALLOON_UNITS);
        // A sentence that names a place to look names one that is there for what it reports: a
        // program that could not load wrote no log, so none of its sentences points to one.
        for sentence in [MISSING_DLL, WRONG_DLL, DAMAGED_FILE, CRASHED, NOT_STARTED, ACCESS_DENIED, POLICY_BLOCKED, OTHER_EXIT, SPAWN_REFUSED] {
            assert!(!sentence.contains("headless.log"), "{sentence}");
        }
    }

    /// The player's own codes: it started and ended with 0 (it quit as it started), 1 (its start
    /// failed, and `headless.log` says why), or 3 (an older window holds the pipe). Windows' codes
    /// are the ones above.
    #[test]
    fn the_players_own_exit_codes_have_their_own_words() {
        assert_eq!(player_exit_sentence(0), STOPPED_UNEXPECTEDLY);
        assert_eq!(player_exit_sentence(1), PLAYER_FAILED);
        assert!(PLAYER_FAILED.contains("headless.log"), "{PLAYER_FAILED}");
        assert_eq!(player_exit_sentence(3), OLDER_WINDOW);
        assert_eq!(player_exit_sentence(0xC000_0135), MISSING_DLL);
        assert_eq!(player_exit_sentence(0xC000_0005), CRASHED);
        assert!(player_exit_sentence(101).starts_with("Prestissimo stopped with code 0x00000065. "), "a panic");
        assert_eq!((EXIT_SAME_BUILD, EXIT_OLDER_WINDOW, EXIT_FAILED), (2, 3, 1), "the codes a starter has always read");
        // The installer's quick command has code 1 of its own, and says why itself: `exit_sentence`,
        // which it uses, has no log to point to for it.
        assert!(exit_sentence(1).starts_with("Prestissimo stopped with code 0x00000001. "));
    }

    /// A program Windows will not create at all (a damaged or wrong-architecture file; a security
    /// program or a policy refusing it) is an error from the call that starts it, not an exit code,
    /// and has the sentences for the same causes: each error the issue's causes give says what to do.
    #[test]
    fn a_program_windows_would_not_start_is_named_for_the_error() {
        for error in [ERROR_BAD_EXE_FORMAT, ERROR_EXE_MACHINE_TYPE_MISMATCH] {
            assert_eq!(spawn_sentence(Some(error)), DAMAGED_FILE, "{error}");
        }
        // A security program that refuses a file (access denied, a virus found or removed) is told to be
        // allowed in Windows Security or the program.
        let security = [ERROR_ACCESS_DENIED, ERROR_VIRUS_INFECTED, ERROR_VIRUS_DELETED];
        for error in security {
            assert_eq!(spawn_sentence(Some(error)), ACCESS_DENIED, "{error}");
        }
        assert_eq!(security, [5, 225, 226], "the numbers Windows gives");
        // Smart App Control or a policy that refuses it (a signature or hash that does not check,
        // group policy or AppLocker, Smart App Control or App Control: the policy violation and each
        // reputation check that said no) is not something Windows Security can allow one app
        // through.
        let policy = [
            ERROR_INVALID_IMAGE_HASH,
            ERROR_ACCESS_DISABLED_BY_POLICY,
            ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION,
            ERROR_SYSTEM_INTEGRITY_REPUTATION_MALICIOUS,
            ERROR_SYSTEM_INTEGRITY_REPUTATION_PUA,
            ERROR_SYSTEM_INTEGRITY_REPUTATION_DANGEROUS_EXT,
            ERROR_SYSTEM_INTEGRITY_REPUTATION_OFFLINE,
            ERROR_SYSTEM_INTEGRITY_REPUTATION_UNFRIENDLY_FILE,
            ERROR_SYSTEM_INTEGRITY_REPUTATION_UNATTAINABLE,
            ERROR_SYSTEM_INTEGRITY_REPUTATION_EXPLICIT_DENY_FILE,
        ];
        for error in policy {
            assert_eq!(spawn_sentence(Some(error)), POLICY_BLOCKED, "{error}");
        }
        assert_eq!(policy, [577, 1260, 4551, 4556, 4557, 4558, 4559, 4580, 4581, 4582], "the numbers Windows gives");
        assert_eq!((ERROR_BAD_EXE_FORMAT, ERROR_EXE_MACHINE_TYPE_MISMATCH), (193, 216), "the numbers Windows gives");
        // Any other error says so, with its number, and what to do.
        for (error, shown) in [(2, "2"), (3, "3"), (87, "87"), (-1, "-1")] {
            let said = spawn_sentence(Some(error));
            assert!(said.starts_with(&format!("Windows would not start Prestissimo (error {shown}). ")), "{said}");
            assert!(said.contains("Reinstall Prestissimo.") && said.contains("security program"), "{said}");
            assert!(!said.contains("{code}"), "{said}");
        }
        assert!(spawn_sentence(None).starts_with("Windows would not start Prestissimo (error unknown). "));
    }

    /// A block by Smart App Control or a policy is told truthfully: Smart App Control cannot allow one
    /// app (turning it off is the only way), and a policy is for whoever manages the PC. So it does
    /// not say to allow Prestissimo in Windows Security, which would do nothing, and it is not the
    /// sentence for a security program.
    #[test]
    fn a_block_by_smart_app_control_or_a_policy_says_what_is_true_and_doable() {
        assert!(POLICY_BLOCKED.starts_with("Windows did not let Prestissimo run."), "{POLICY_BLOCKED}");
        assert!(POLICY_BLOCKED.contains("Smart App Control or a policy on this PC blocks it"), "{POLICY_BLOCKED}");
        assert!(POLICY_BLOCKED.contains("Smart App Control cannot allow one app"), "{POLICY_BLOCKED}");
        assert!(POLICY_BLOCKED.contains("turn it off in Windows Security (App & browser control)"), "{POLICY_BLOCKED}");
        assert!(POLICY_BLOCKED.contains("ask whoever manages this PC"), "{POLICY_BLOCKED}");
        assert!(!POLICY_BLOCKED.contains("Allow Prestissimo") && !POLICY_BLOCKED.contains("reinstall"), "{POLICY_BLOCKED}");
        assert_ne!(POLICY_BLOCKED, ACCESS_DENIED);
        // The exit code Windows gives for a refused start is told as a security program's block.
        assert_eq!(exit_sentence(STATUS_ACCESS_DENIED), ACCESS_DENIED);
    }

    /// The error of a call that started a program (an `io::Error`) is read by its OS error number; one
    /// with none is the unknown error.
    #[test]
    fn the_error_of_a_start_is_read_by_its_number() {
        assert_eq!(spawn_error_sentence(&std::io::Error::from_raw_os_error(225)), ACCESS_DENIED);
        assert_eq!(spawn_error_sentence(&std::io::Error::from_raw_os_error(4551)), POLICY_BLOCKED);
        assert_eq!(spawn_error_sentence(&std::io::Error::from_raw_os_error(193)), DAMAGED_FILE);
        assert_eq!(spawn_error_sentence(&std::io::Error::from_raw_os_error(2)), spawn_sentence(Some(2)));
        assert_eq!(spawn_error_sentence(&std::io::Error::other("no number")), spawn_sentence(None));
    }

    /// The list of named errors and the match agree, and no error is listed twice.
    #[test]
    fn the_list_of_named_errors_is_what_spawn_sentence_reads() {
        let mut seen = std::collections::HashSet::new();
        for (error, sentence) in NAMED_SPAWN_ERRORS {
            assert!(seen.insert(error), "{error} is listed twice");
            assert_eq!(spawn_sentence(Some(error)), sentence);
        }
    }

    /// A player that was attached and ended with no goodbye is told by how it ended: a crash or a
    /// Windows code by its own words, and an ordinary end (0, or its own failure) by the log to read.
    #[test]
    fn a_player_that_was_attached_and_ended_is_told_by_how_it_ended() {
        assert_eq!(lost_player_sentence(0), STOPPED_UNEXPECTEDLY);
        assert_eq!(lost_player_sentence(1), STOPPED_UNEXPECTEDLY);
        assert_eq!(lost_player_sentence(STATUS_ACCESS_VIOLATION), CRASHED);
        assert_eq!(lost_player_sentence(STATUS_STACK_BUFFER_OVERRUN), CRASHED);
        assert_eq!(lost_player_sentence(STATUS_DLL_NOT_FOUND), MISSING_DLL);
        assert!(lost_player_sentence(101).starts_with("Prestissimo stopped with code 0x00000065. "), "a panic");
    }

    /// The list and the match agree: each code in the list gives its own sentence.
    #[test]
    fn the_list_of_named_codes_is_what_exit_sentence_reads() {
        let mut seen = std::collections::HashSet::new();
        for (code, sentence) in NAMED_EXITS {
            assert!(seen.insert(code), "{} is listed twice", hex(code));
            assert_eq!(exit_sentence(code), sentence);
        }
    }

    /// `install.ps1` keeps its own copy of the sentences (PowerShell cannot read this crate), and
    /// the two must not drift: every sentence here is in it word for word, and every code in
    /// [`NAMED_EXITS`] and [`NAMED_SPAWN_ERRORS`] too. `tests/install.tests.ps1` checks the other
    /// way, that its functions give each of these.
    #[test]
    fn the_installers_copy_of_the_words_is_the_same() {
        let script = include_str!("../../../install.ps1");
        for sentence in [MISSING_DLL, WRONG_DLL, DAMAGED_FILE, CRASHED, NOT_STARTED, ACCESS_DENIED, POLICY_BLOCKED, OTHER_EXIT, SPAWN_REFUSED] {
            assert!(script.contains(&format!("'{}'", sentence.replace('\'', "''"))), "install.ps1 has no copy of: {sentence}");
        }
        for (code, _) in NAMED_EXITS {
            assert!(script.contains(&format!("0x{code:08X}")), "install.ps1 does not name {}", hex(code));
        }
        // The errors that refuse a start are keys of its table, as `'193' = ...`.
        for (error, _) in NAMED_SPAWN_ERRORS {
            assert!(script.contains(&format!("'{error}' = ")), "install.ps1 does not name error {error}");
        }
    }
}
