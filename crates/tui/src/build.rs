//! Which build of Prestissimo this is.
//!
//! A build is the program's version plus its file's size and write time:
//! `{version}+{size}-{write time in nanoseconds since 1970}`. The version alone is not enough:
//! it stays the same across many builds, every development install included. `prs.exe` is a hard
//! link to the same file, so it has the same build. A window and a player pair only when their
//! builds are equal.

use std::io;
use std::path::Path;
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

/// The build of the running program. Worked out once, from `current_exe()`, so it never changes
/// while this process runs (even if the file is replaced under it).
///
/// If the file cannot be read, the id carries this process's id instead of the size and time: it
/// equals no other process's build, so such a process never pairs with another.
pub fn id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        std::env::current_exe()
            .and_then(|exe| id_of(&exe))
            .unwrap_or_else(|_| format!("{}+unreadable-{}", env!("CARGO_PKG_VERSION"), std::process::id()))
    })
}

/// The build id of the program file `exe`.
pub(crate) fn id_of(exe: &Path) -> io::Result<String> {
    let meta = std::fs::metadata(exe)?;
    let written = meta.modified()?.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
    Ok(format!("{}+{}-{}", env!("CARGO_PKG_VERSION"), meta.len(), written.as_nanos()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    /// A folder beside the running test program (the same volume, so a hard link works), removed
    /// when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let exe = std::env::current_exe().unwrap();
            let dir = exe.parent().unwrap().join(format!("prestissimo-build-test-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_build_id_names_the_version_and_stays_the_same() {
        assert!(id().starts_with(concat!(env!("CARGO_PKG_VERSION"), "+")));
        assert_eq!(id(), id());
        let exe = std::env::current_exe().unwrap();
        assert_eq!(id(), id_of(&exe).unwrap(), "the id is the running program's own");
    }

    #[test]
    fn a_hard_link_has_the_same_build_and_a_rebuilt_file_another() {
        let exe = std::env::current_exe().unwrap();
        let scratch = Scratch::new("link");
        let link = scratch.0.join("link.exe");
        std::fs::hard_link(&exe, &link).unwrap();
        assert_eq!(id_of(&link).unwrap(), id_of(&exe).unwrap(), "prs.exe is a hard link to prestissimo.exe");

        let copy = scratch.0.join("copy.exe");
        std::fs::copy(&exe, &copy).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&copy).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(1)).unwrap();
        drop(file);
        assert_ne!(id_of(&copy).unwrap(), id_of(&exe).unwrap(), "the same bytes written later are another build");
    }

    #[test]
    fn the_build_id_is_the_version_the_size_and_the_write_time_in_nanoseconds() {
        let scratch = Scratch::new("shape");
        let path = scratch.0.join("some.exe");
        std::fs::write(&path, b"12345").unwrap();
        // A time Windows keeps exactly (it counts in 100 ns steps).
        let when = UNIX_EPOCH + Duration::new(1_000_000_000, 700);
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(when).unwrap();
        drop(file);
        assert_eq!(id_of(&path).unwrap(), format!("{}+5-1000000000000000700", env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn a_file_that_is_not_there_has_no_build_id() {
        let scratch = Scratch::new("missing");
        assert!(id_of(&scratch.0.join("gone.exe")).is_err());
    }
}
