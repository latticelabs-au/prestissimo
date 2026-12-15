//! Downloading a book's audio files against the fake Audiobookshelf (tests/support): whole files,
//! resuming from what is safely on disk with a byte range and `If-Range`, a file changed on the
//! server, answers that do not fit the range asked, a server without ranges, stopping, a download
//! let go while its connection hangs, and a large file against the clock.

mod support;

use prestissimo_audiobookshelf::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::*;

/// A folder of its own for a test, removed when the test ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("prestissimo-dl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn bytes(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 % 251) as u8).collect()
}

fn serving(abs: &FakeAbs, ino: &str, data: &[u8]) {
    abs.with(|s| {
        s.files.insert(ino.into(), data.to_vec());
    });
}

fn client(abs: &FakeAbs) -> Client {
    Client::sign_in(abs.url(), USER, PASSWORD).unwrap()
}

/// A partial file as an earlier try leaves it: its bytes and the note of the version they are of.
fn left_partial(dest: &Path, part: &[u8], version: &str) {
    std::fs::write(part_path(dest), part).unwrap();
    std::fs::write(resume_note_path(dest), format!("{version}\n{}\n", part.len())).unwrap();
}

fn size(data: &[u8]) -> Option<u64> {
    Some(data.len() as u64)
}

#[test]
fn a_whole_file_arrives_through_a_part_file_with_progress_to_the_end() {
    let abs = FakeAbs::start();
    let data = bytes(1_000_000);
    serving(&abs, "111", &data);
    let dir = TempDir::new("whole");
    let dest = dir.join("111.m4b");
    let mut seen = Vec::new();
    let done = client(&abs).download_file("li-00001", "111", size(&data), &dest, |d, t| {
        seen.push((d, t));
        true
    });
    assert!(done.unwrap());
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert!(!part_path(&dest).exists() && !resume_note_path(&dest).exists(), "the part file became the file");
    assert_eq!(seen.last(), Some(&(1_000_000, Some(1_000_000))));
    assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "progress only grows");
    let asked = abs.requests_to("/api/items/li-00001/file/111");
    assert!(asked[0].header("authorization").is_some_and(|a| a.starts_with("Bearer ")));
    assert!(asked[0].header("range").is_none(), "nothing to resume");
    assert_eq!(asked[0].header("accept-encoding"), Some("identity"), "the file as it is, so lengths and ranges hold");
}

#[test]
fn a_stopped_download_resumes_from_what_is_safely_on_disk_and_replaces_an_older_copy() {
    let abs = FakeAbs::start();
    let data = bytes(24 << 20);
    serving(&abs, "222", &data);
    let dir = TempDir::new("resume");
    let dest = dir.join("222.mp3");
    std::fs::write(&dest, b"an older copy").unwrap();
    let stop_at = 12u64 << 20;
    let stopped = client(&abs).download_file("li-00001", "222", size(&data), &dest, |d, _| d < stop_at).unwrap();
    assert!(!stopped, "stopped");
    let kept = std::fs::metadata(part_path(&dest)).unwrap().len();
    assert!(kept < stop_at, "nothing past the stop was written: {kept}");
    let note = std::fs::read_to_string(resume_note_path(&dest)).unwrap();
    let (version, safe) = note.split_once('\n').unwrap();
    let safe: u64 = safe.trim().parse().unwrap();
    assert_eq!(version, etag(&data), "the version the bytes are of");
    assert!(safe >= 8 << 20 && safe <= kept, "the safe length is on disk and noted: {safe} of {kept}");

    abs.http.clear();
    let mut first = None;
    assert!(client(&abs).download_file("li-00001", "222", size(&data), &dest, |d, t| {
        first.get_or_insert((d, t));
        true
    })
    .unwrap());
    assert_eq!(first, Some((safe, size(&data))), "counted from what was safely here");
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    let asked = abs.requests_to("/api/items/li-00001/file/222");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].header("range"), Some(format!("bytes={safe}-").as_str()));
    assert_eq!(asked[0].header("if-range"), Some(etag(&data).as_str()), "only the rest of the same version");
    assert!(!part_path(&dest).exists() && !resume_note_path(&dest).exists());
}

#[test]
fn a_file_changed_on_the_server_since_comes_whole() {
    let abs = FakeAbs::start();
    let old = bytes(800_000);
    let new: Vec<u8> = old.iter().map(|b| b.wrapping_add(1)).collect();
    serving(&abs, "222", &new);
    let dir = TempDir::new("changed");
    let dest = dir.join("222.mp3");
    left_partial(&dest, &old[..300_000], &etag(&old));
    assert!(client(&abs).download_file("li-00001", "222", size(&new), &dest, |_, _| true).unwrap());
    assert_eq!(std::fs::read(&dest).unwrap(), new, "no old bytes joined to the new file");
    let asked = abs.requests_to("/api/items/li-00001/file/222");
    assert_eq!(asked.len(), 1, "one request: the server sent the whole new version");
    assert_eq!(asked[0].header("if-range"), Some(etag(&old).as_str()));
}

#[test]
fn a_part_with_nothing_noted_starts_over() {
    let abs = FakeAbs::start();
    let data = bytes(500_000);
    serving(&abs, "333", &data);
    let dir = TempDir::new("unnoted");
    let dest = dir.join("333.m4b");
    std::fs::write(part_path(&dest), b"bytes of unknown version").unwrap();
    assert!(client(&abs).download_file("li-00001", "333", size(&data), &dest, |_, _| true).unwrap());
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert!(abs.requests_to("/api/items/li-00001/file/333")[0].header("range").is_none());
}

#[test]
fn a_server_without_ranges_starts_the_file_over() {
    let abs = FakeAbs::start();
    let data = bytes(500_000);
    serving(&abs, "333", &data);
    abs.with(|s| s.ignore_range = true);
    let dir = TempDir::new("norange");
    let dest = dir.join("333.m4b");
    left_partial(&dest, b"stale bytes from another try", &etag(&data));
    assert!(client(&abs).download_file("li-00001", "333", size(&data), &dest, |_, _| true).unwrap());
    assert_eq!(std::fs::read(&dest).unwrap(), data, "nothing stale kept");
}

#[test]
fn a_part_file_already_whole_is_taken_as_it_is() {
    let abs = FakeAbs::start();
    let data = bytes(200_000);
    serving(&abs, "444", &data);
    let dir = TempDir::new("whole-part");
    let dest = dir.join("444.m4b");
    left_partial(&dest, &data, &etag(&data));
    assert!(client(&abs).download_file("li-00001", "444", size(&data), &dest, |_, _| true).unwrap());
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert_eq!(abs.requests_to("/api/items/li-00001/file/444").len(), 1, "taken on the 416");
}

#[test]
fn an_answer_that_does_not_fit_the_range_starts_the_file_over_once() {
    // A 206 from the start of the file when the rest was asked for.
    let abs = FakeAbs::start();
    let data = bytes(500_000);
    serving(&abs, "555", &data);
    abs.with(|s| s.wrong_range = true);
    let dir = TempDir::new("wrong-range");
    let dest = dir.join("555.m4b");
    left_partial(&dest, &data[..300_000], &etag(&data));
    assert!(client(&abs).download_file("li-00001", "555", size(&data), &dest, |_, _| true).unwrap());
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    let asked = abs.requests_to("/api/items/li-00001/file/555");
    assert_eq!(asked.len(), 2);
    assert!(asked[0].header("range").is_some() && asked[1].header("range").is_none(), "asked again from the start");

    // A 416 for a file shorter than the part here (its length is not what is here).
    abs.with(|s| s.wrong_range = false);
    let short = bytes(200_000);
    serving(&abs, "666", &short);
    let dest = dir.join("666.m4b");
    left_partial(&dest, &bytes(300_000), &etag(&short));
    assert!(client(&abs).download_file("li-00001", "666", size(&short), &dest, |_, _| true).unwrap());
    assert_eq!(std::fs::read(&dest).unwrap(), short, "never the longer part taken as the file");
}

#[test]
fn no_more_than_the_file_holds_is_written() {
    let abs = FakeAbs::start();
    serving(&abs, "777", &bytes(3 << 20));
    let dir = TempDir::new("bounded");
    let dest = dir.join("777.m4b");
    let err = client(&abs).download_file("li-00001", "777", Some(1 << 20), &dest, |_, _| true).unwrap_err();
    assert!(matches!(AbsError::of(&err), Some(AbsError::BadAnswer(_))), "{err:#}");
    assert!(!dest.exists());
    assert!(std::fs::metadata(part_path(&dest)).map_or(0, |m| m.len()) <= 1 << 20);
}

#[test]
fn a_missing_file_is_a_server_error_and_nothing_is_left_behind() {
    let abs = FakeAbs::start();
    serving(&abs, "other", &[1]);
    let dir = TempDir::new("missing");
    let dest = dir.join("999.m4b");
    let err = client(&abs).download_file("li-00001", "999", Some(10), &dest, |_, _| true).unwrap_err();
    assert!(matches!(AbsError::of(&err), Some(AbsError::Server { status: 404, .. })), "{err:#}");
    assert!(!dest.exists() && !part_path(&dest).exists(), "nothing written");
}

/// A download let go while its connection hangs holds nothing open: the file another download
/// then finishes opens for reading with no writer allowed, as Media Foundation opens it.
#[test]
fn a_download_let_go_while_its_connection_hangs_holds_no_file_open() {
    use std::os::windows::fs::OpenOptionsExt;
    let abs = FakeAbs::start();
    let data = bytes(3 << 20);
    serving(&abs, "888", &data);
    let release = Arc::new(AtomicBool::new(false));
    abs.with(|s| s.stall = Some(("888".into(), 3 << 19, release.clone())));
    let dir = TempDir::new("hung");
    let dest = dir.join("888.m4b");
    let stop = Arc::new(AtomicBool::new(false));
    let first = {
        let (c, dest, stop, size) = (client(&abs), dest.clone(), stop.clone(), size(&data));
        std::thread::spawn(move || c.download_file("li-00001", "888", size, &dest, |_, _| !stop.load(Ordering::SeqCst)))
    };
    // Let go once it has written and hangs.
    let end = Instant::now() + Duration::from_secs(10);
    while std::fs::metadata(part_path(&dest)).map_or(0, |m| m.len()) == 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(200));
    stop.store(true, Ordering::SeqCst);
    assert!(client(&abs).download_file("li-00001", "888", size(&data), &dest, |_, _| true).unwrap());
    const FILE_SHARE_READ: u32 = 1;
    let opened = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&dest);
    assert!(opened.is_ok(), "a write handle is still open on the finished file: {opened:?}");
    drop(opened);
    // The hung connection now sends the rest: the download let go writes none of it.
    release.store(true, Ordering::SeqCst);
    assert!(!first.join().unwrap().unwrap(), "stopped");
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert!(!part_path(&dest).exists());
}

/// The largest plausible input: a long single-file book. 64 MB through localhost (the fake holds
/// it in memory) must arrive well within the budget, and progress must not slow it down.
#[test]
fn a_large_file_downloads_within_budget() {
    let abs = FakeAbs::start();
    let data = bytes(64 * 1024 * 1024);
    serving(&abs, "big", &data);
    let dir = TempDir::new("big");
    let dest = dir.join("big.m4b");
    let mut calls = 0usize;
    let t = Instant::now();
    assert!(client(&abs).download_file("li-00001", "big", size(&data), &dest, |_, _| {
        calls += 1;
        true
    })
    .unwrap());
    let took = t.elapsed();
    eprintln!("64 MB downloaded in {took:?} ({calls} progress calls)");
    assert_eq!(std::fs::metadata(&dest).unwrap().len(), data.len() as u64);
    assert!(took < Duration::from_secs(5), "{took:?}");
}
