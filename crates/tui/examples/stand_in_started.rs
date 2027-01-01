//! A stand-in for the player `prestissimo-start` starts, for `tests/start.rs` only: it writes its
//! arguments, one a line, to the file named by `PRESTISSIMO_STAND_IN_ARGS`, and exits with the code
//! in `PRESTISSIMO_STAND_IN_EXIT` (0 when it is not set), as a player that cannot load would exit
//! with 0xC0000135. It serves no pipe and plays nothing. `cargo test` builds it next to the test
//! programs, under `examples`.

fn main() {
    if let Some(path) = std::env::var_os("PRESTISSIMO_STAND_IN_ARGS").map(std::path::PathBuf::from) {
        let text: String = std::env::args().skip(1).map(|a| a + "\n").collect();
        // Written aside and renamed, so the test never reads half of it.
        let partial = path.with_extension("partial");
        if std::fs::write(&partial, text).is_ok() {
            let _ = std::fs::rename(&partial, &path);
        }
    }
    let code = std::env::var("PRESTISSIMO_STAND_IN_EXIT").ok().and_then(|c| c.parse::<u32>().ok()).unwrap_or(0);
    std::process::exit(code as i32);
}
