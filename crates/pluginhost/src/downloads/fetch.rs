//! One file over HTTP, into its place on disk. Moved from the Audiobookshelf client's
//! `download_file` (before Audiobooks was a DLL plugin), with the plugin's own headers in place
//! of the Audiobookshelf sign-in.
//!
//! - The bytes collect in `<file>.part` and take the file's name once whole and on disk.
//! - A download cut short (or stopped) resumes with a byte range from what `<file>.part.note`
//!   notes as safely on disk, and only while the server's file is the same version (`If-Range`
//!   with its ETag, or else its Last-Modified); a file changed since starts over.
//! - The partial file is forced to disk, and its length noted, every 8 MiB; bytes go to it a
//!   MiB at a time, the file open only for the write, never while the network is waited on.
//! - The file comes as it is (`Accept-Encoding: identity`), so its length and ranges hold, and
//!   no more than it holds is ever written.
//! - The server has 30 seconds to start answering, and each read 60 seconds.
//! - A redirect is reported, not followed: the plugin's headers would go with it.
//! - Stopped, it never touches the disk again: `progress` is asked before every write, the
//!   trimming of a partial file included.
//! - It holds its job's files ([`Hold`]) except while it waits on the network, so a job stopped
//!   and started again never has two threads writing one file: the new one waits for a write of
//!   the old one already under way, and the old one finds out it was stopped before its next.
//!
//! An error is one plain sentence that never names the address (it may carry a token).

use prestissimo_plugin::DownloadFile;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// A job's thread's hold on the job's files on disk, taken from the job's own lock (one per job
/// id, shared by every thread fetching it). The thread holds it from its start, lets go of it
/// only while it waits on the network ([`Hold::away`]), and takes it again before it goes on.
/// A thread stopped in the middle of a write so finishes it before a new thread of the job reads
/// or trims the file, and asks whether it was stopped before it writes again.
pub(crate) struct Hold<'a> {
    files: &'a Mutex<()>,
    held: Option<MutexGuard<'a, ()>>,
}

fn take(files: &Mutex<()>) -> MutexGuard<'_, ()> {
    files.lock().unwrap_or_else(|e| e.into_inner())
}

impl<'a> Hold<'a> {
    /// Takes the job's files, waiting for a write another thread of the job has under way.
    pub(crate) fn new(files: &'a Mutex<()>) -> Hold<'a> {
        Hold { files, held: Some(take(files)) }
    }

    /// Runs `wait`, a wait on the network, with the files let go, and takes them again after.
    fn away<T>(&mut self, wait: impl FnOnce() -> T) -> T {
        drop(self.held.take());
        let out = wait();
        self.held = Some(take(self.files));
        out
    }
}

/// How long a download may wait for the server to start answering. The transfer itself has no
/// overall limit: a 700 MB book takes minutes.
const ANSWER_WITHIN: Duration = Duration::from_secs(30);
/// A download that gets nothing for this long has lost its connection, and its read fails.
pub(crate) const READ_WITHIN: Duration = Duration::from_secs(60);
/// Bytes a download holds in memory before they go to its partial file.
const WRITE_EVERY: usize = 1 << 20;
/// How often a partial file is forced to disk and its length noted. A download resumes from the
/// noted length, since bytes not yet on disk when the power went can read back as zeros.
const SAFE_EVERY: u64 = 8 << 20;

/// The agent for one job's files: one connection kept for all of them. It trusts what Windows
/// trusts, follows no redirect, and asks for each file as it is.
pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_resolve(Some(Duration::from_secs(10)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(ANSWER_WITHIN))
        .timeout_per_read(Some(READ_WITHIN))
        .accept_encoding("identity")
        .user_agent(format!("Prestissimo/{}", env!("CARGO_PKG_VERSION")))
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .build()
        .into()
}

/// Where a download collects until it is whole: `dest` with `.part` added.
pub(crate) fn part_path(dest: &Path) -> PathBuf {
    with_suffix(dest, ".part")
}

/// Where a download notes what it may resume from: the version of the server's file its partial
/// file holds on the first line, and how many of its bytes are safely on disk on the second.
pub(crate) fn note_path(dest: &Path) -> PathBuf {
    with_suffix(dest, ".part.note")
}

fn with_suffix(dest: &Path, suffix: &str) -> PathBuf {
    let mut name = dest.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(suffix);
    dest.with_file_name(name)
}

/// A `Content-Range` header: where the part sent starts (none for `bytes */N`), and the file's
/// whole length when given.
fn content_range(value: &str) -> Option<(Option<u64>, Option<u64>)> {
    let (range, total) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let start = match range.trim() {
        "*" => None,
        range => Some(range.split('-').next()?.trim().parse().ok()?),
    };
    Some((start, total.trim().parse().ok()))
}

/// What an earlier try left to resume from: the version its partial file holds, the length
/// noted as safely on disk, and the file's length now. Read only: nothing is changed here.
struct Resume {
    version: String,
    safe: u64,
    len: u64,
}

fn resumable(part: &Path, note: &Path) -> Option<Resume> {
    let text = std::fs::read_to_string(note).ok()?;
    let mut lines = text.lines();
    let version = lines.next()?.trim().to_owned();
    let safe: u64 = lines.next()?.trim().parse().ok()?;
    let len = std::fs::metadata(part).ok()?.len();
    (!version.is_empty() && safe > 0 && len >= safe).then_some(Resume { version, safe, len })
}

/// Adds bytes to a partial file, opening it only for the write. `sync` forces them to disk.
fn append(part: &Path, bytes: &[u8], sync: bool) -> std::io::Result<()> {
    use std::io::Write;
    // Never created here: a partial file removed meanwhile (its download removed) stays gone.
    let mut file = std::fs::OpenOptions::new().append(true).open(part)?;
    file.write_all(bytes)?;
    if sync {
        file.sync_all()?;
    }
    Ok(())
}

/// Writes a file whole and forces it to disk.
pub(crate) fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn remove_if_there(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Moves a finished file into place (replacing an older copy).
pub(crate) fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if to.exists() {
        std::fs::remove_file(to)?;
    }
    std::fs::rename(from, to)
}

fn disk(e: std::io::Error) -> String {
    format!("The download could not be written to disk: {e}")
}

/// A download's read that failed: the connection was cut, or nothing arrived for a minute.
fn cut(e: std::io::Error) -> String {
    let timed_out = e.kind() == std::io::ErrorKind::TimedOut
        || e.get_ref().and_then(|inner| inner.downcast_ref::<ureq::Error>()).is_some_and(|inner| matches!(inner, ureq::Error::Timeout(_)));
    if timed_out {
        "The server stopped sending: nothing arrived for a minute.".into()
    } else {
        format!("The download was cut ({e}).")
    }
}

/// What a failed connection means, in one sentence that never names the address.
fn transport_error(e: ureq::Error) -> String {
    use std::io::ErrorKind;
    // A certificate refusal in the TLS handshake arrives wrapped in an I/O error.
    if let ureq::Error::Io(io) = &e {
        if let Some(rustls::Error::InvalidCertificate(why)) = io.get_ref().and_then(|inner| inner.downcast_ref::<rustls::Error>()) {
            return format!("The server's certificate is not trusted on this PC ({why:?}).");
        }
    }
    match e {
        ureq::Error::Io(io) => match io.kind() {
            ErrorKind::ConnectionRefused => "Nothing answers at the download's address (connection refused).".into(),
            ErrorKind::TimedOut => "The server did not answer in time.".into(),
            ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::UnexpectedEof => "The connection was cut.".into(),
            _ => format!("The connection failed ({io})."),
        },
        ureq::Error::HostNotFound => "The server's name cannot be found (no network, or a typing mistake).".into(),
        ureq::Error::Timeout(_) => "The server did not answer in time.".into(),
        ureq::Error::ConnectionFailed => "The connection failed.".into(),
        ureq::Error::BadUri(_) => "The download's address is not a web address.".into(),
        ureq::Error::Http(_) => "A header of the download cannot be sent.".into(),
        ureq::Error::Protocol(_) => "The server does not speak HTTP the way a web server does (is http:// and https:// mixed up?).".into(),
        ureq::Error::Rustls(rustls::Error::InvalidCertificate(why)) => format!("The server's certificate is not trusted on this PC ({why:?})."),
        ureq::Error::Rustls(other) => format!("A secure connection could not be made ({other})."),
        other => format!("A secure connection could not be made ({other})."),
    }
}

/// A plain description of an HTTP status the download cannot use.
fn status_text(status: u16) -> String {
    match status {
        300..=399 => "The server moved the file, and a download follows no redirect.",
        400 => "The server did not understand the request.",
        401 => "The server says you are not signed in.",
        403 => "This account may not have that file.",
        404 => "The server did not have the file.",
        429 => "The server had too many requests; wait a little and try again.",
        500 => "The server had a problem.",
        502..=504 => "The server could not be reached behind its proxy.",
        _ => "The server refused the request.",
    }
    .to_owned()
}

/// Downloads `file` (blocking) to `dest` with the job's `agent`, holding the job's files through
/// `hold` but while it waits on the network. `progress(done, total)` runs as bytes arrive
/// (`total` when known), and before each wait on the server, so a working download reports at
/// least once a minute; it is asked before every write, and returning false stops the download
/// with nothing more written. True once `dest` holds the whole file, false when stopped.
pub(crate) fn fetch(agent: &ureq::Agent, file: &DownloadFile, dest: &Path, hold: &mut Hold<'_>, progress: &mut dyn FnMut(u64, Option<u64>) -> bool) -> Result<bool, String> {
    let size = file.size;
    let part = part_path(dest);
    let note = note_path(dest);
    let mut restarted = false;
    loop {
        let resume = resumable(&part, &note);
        let have = resume.as_ref().map_or(0, |r| r.safe);
        // Asked before each wait on the server, and before trimming what is past the safe
        // length: a download stopped meanwhile touches nothing.
        if !progress(have, size) {
            return Ok(false);
        }
        if let Some(r) = resume.as_ref().filter(|r| r.len > r.safe) {
            std::fs::OpenOptions::new().write(true).open(&part).and_then(|f| f.set_len(r.safe)).map_err(disk)?;
        }
        let mut request = agent.get(&file.url);
        for (name, value) in &file.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        if let Some(r) = &resume {
            // The rest, but only of the same version: a file changed since comes whole.
            request = request.header("Range", &format!("bytes={have}-")).header("If-Range", r.version.as_str());
        }
        let response = hold.away(move || request.call()).map_err(transport_error)?;
        let status = response.status().as_u16();
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let range = header("content-range").and_then(|r| content_range(&r));
        match status {
            200 => {}
            // A range answer must start where the partial file ends.
            206 if resume.is_some() && range.is_some_and(|(start, _)| start == Some(have)) => {}
            // Asked from the end: the partial file holds all of this version.
            416 if resume.is_some() && range.and_then(|(_, total)| total) == Some(have) => {
                if !progress(have, Some(have)) {
                    return Ok(false);
                }
                replace_file(&part, dest).map_err(disk)?;
                remove_if_there(&note).map_err(disk)?;
                return Ok(true);
            }
            // A part that was not asked for, or a file shorter than the part here: once, the
            // file starts over.
            206 | 416 if !restarted => {
                if !progress(0, size) {
                    return Ok(false);
                }
                remove_if_there(&note).map_err(disk)?;
                remove_if_there(&part).map_err(disk)?;
                restarted = true;
                continue;
            }
            206 | 416 => return Err("The server sent a part of the file that was not asked for.".into()),
            _ => return Err(status_text(status)),
        }
        let length = header("content-length").and_then(|v| v.parse::<u64>().ok());
        let (start, total) = if status == 206 { (have, range.and_then(|(_, t)| t).or(length.map(|l| have + l))) } else { (0, length) };
        // Never more than the file holds: a server that sends without end does not fill the disk.
        let limit = size.or(total);
        // Asked before every write, so a download stopped while it waited on the network never
        // writes again (another may have taken the file over meanwhile).
        if !progress(start, total) {
            return Ok(false);
        }
        let mut version = resume.map(|r| r.version);
        if status == 200 {
            // A new start: the old note goes first, so it never stands for new bytes. The version
            // the server names lets a later try resume.
            remove_if_there(&note).map_err(disk)?;
            std::fs::File::create(&part).map_err(disk)?;
            version = header("etag").or_else(|| header("last-modified")).filter(|v| !v.trim().is_empty());
        }
        // Bytes in the partial file, and how many of them are noted as safely on disk.
        let (mut written, mut safe) = (start, start);
        // What arrived before a cut goes to disk, noted, for the next try.
        let keep = |pending: &[u8], written: u64| -> std::io::Result<()> {
            append(&part, pending, true)?;
            match &version {
                Some(v) => std::fs::write(&note, format!("{v}\n{}\n", written + pending.len() as u64)),
                None => Ok(()),
            }
        };
        let mut done = start;
        let mut pending: Vec<u8> = Vec::with_capacity(WRITE_EVERY);
        let mut reader = response.into_body().into_reader();
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = match hold.away(|| reader.read(&mut buf)) {
                Ok(n) => n,
                Err(e) => {
                    if progress(done, total) {
                        let _ = keep(&pending, written);
                    }
                    return Err(cut(e));
                }
            };
            if n == 0 {
                break;
            }
            if limit.is_some_and(|l| done + n as u64 > l) {
                return Err("The server sent more than the file holds.".into());
            }
            if !progress(done + n as u64, total) {
                return Ok(false);
            }
            pending.extend_from_slice(&buf[..n]);
            done += n as u64;
            if pending.len() >= WRITE_EVERY {
                let checkpoint = version.is_some() && written + pending.len() as u64 - safe >= SAFE_EVERY;
                append(&part, &pending, checkpoint).map_err(disk)?;
                written += pending.len() as u64;
                pending.clear();
                if let (true, Some(v)) = (checkpoint, &version) {
                    // Asked again: forcing the bytes to disk can take a while. Stopped, the note
                    // stays at the length safe before, and a later try trims back to it.
                    if !progress(done, total) {
                        return Ok(false);
                    }
                    std::fs::write(&note, format!("{v}\n{written}\n")).map_err(disk)?;
                    safe = written;
                }
            }
        }
        // The end came after a wait on the network: a download stopped meanwhile writes nothing
        // more.
        if !progress(done, total) {
            return Ok(false);
        }
        if total.is_some_and(|t| done != t) {
            let _ = keep(&pending, written);
            return Err("The download stopped before the end of the file.".into());
        }
        // On disk before it takes the file's name, so a whole file never holds bytes a power cut
        // lost.
        append(&part, &pending, true).map_err(disk)?;
        replace_file(&part, dest).map_err(disk)?;
        remove_if_there(&note).map_err(disk)?;
        return Ok(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range_reads_a_part_or_the_whole_length() {
        assert_eq!(content_range("bytes 100-199/1000"), Some((Some(100), Some(1000))));
        assert_eq!(content_range("bytes */1000"), Some((None, Some(1000))));
        assert_eq!(content_range("bytes 0-9/*"), Some((Some(0), None)));
        assert_eq!(content_range("items 1-2/3"), None);
    }

    /// Stopped before it asked the server, a download leaves its partial file as it was, bytes
    /// past the safe length included: nothing is trimmed once stopped.
    #[test]
    fn a_stopped_fetch_never_trims_its_partial_file() {
        let dir = std::env::temp_dir().join(format!("prestissimo-fetch-trim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("a.m4b");
        std::fs::write(part_path(&dest), vec![7u8; 300]).unwrap();
        std::fs::write(note_path(&dest), "v1\n200\n").unwrap();
        let file = DownloadFile { id: "a".into(), url: "http://127.0.0.1:9/never-asked".into(), headers: Vec::new(), size: Some(1000), name: "a.m4b".into() };
        let mut asked = 0;
        let files = Mutex::new(());
        let got = fetch(&agent(), &file, &dest, &mut Hold::new(&files), &mut |_, _| {
            asked += 1;
            false
        });
        assert_eq!(got, Ok(false));
        assert_eq!(asked, 1);
        assert_eq!(std::fs::metadata(part_path(&dest)).unwrap().len(), 300, "trimmed after the stop");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_status_the_download_cannot_use_is_one_sentence_without_an_address() {
        assert_eq!(status_text(404), "The server did not have the file.");
        assert!(status_text(302).contains("follows no redirect"));
        for status in [302, 400, 401, 403, 404, 429, 500, 503, 418] {
            let text = status_text(status);
            assert!(text.starts_with(char::is_uppercase) && text.ends_with('.') && text.chars().count() <= 80, "{text}");
            assert!(!text.chars().any(|c| c.is_ascii_digit()), "a plain sentence has no status code: {text}");
        }
    }
}
