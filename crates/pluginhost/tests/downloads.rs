//! The download service against a fake file server on localhost (tests/support): whole files,
//! resuming from what is safely on disk with a byte range and `If-Range`, a file changed on the
//! server, answers that do not fit the range asked, a server without ranges, stopping, a download
//! let go while its connection hangs or after a slow answer, a stalled download, one connection
//! for a whole job, and jobs on disk (whole, partial, damaged, removed, names kept inside the
//! folder). The budgets: 64 MB within 5 s, 500 jobs found within 500 ms, and a job of 500 files
//! scanned and resolved within 50 ms.
//!
//! Ported from the download tests of the Audiobookshelf client and of the Audiobooks plugin, as
//! they were before it was a DLL plugin, with the same assertions, through the service.
//!
//! A job's files are at `<root>\<job>\<name>`; one being fetched collects in `<name>.part`, and
//! what is safely on disk of it is noted in `<name>.part.note`.

mod support;

use prestissimo_plugin::serde_json;
use prestissimo_plugin::{DownloadEvent, DownloadFile, DownloadJob, DownloadState, DownloadStatus, Event, HostAnswer, HostCall};
use prestissimo_pluginhost::{discover, load, Bridge, Downloads, Runner, Services};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::*;

/// A folder of its own for a test, under cargo's target folder, removed when the test ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let dir = std::path::absolute(env!("CARGO_TARGET_TMPDIR")).expect("an absolute temp folder").join("pluginhost-downloads").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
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

/// A file of a job, served by `server` as `name`, with a bearer token as the plugin would send.
fn file(server: &FileServer, id: &str, name: &str, data: &[u8]) -> DownloadFile {
    DownloadFile { id: id.into(), url: server.url(id), headers: vec![("Authorization".into(), "Bearer t0ken".into())], size: Some(data.len() as u64), name: name.into() }
}

fn job(id: &str, files: Vec<DownloadFile>) -> DownloadJob {
    DownloadJob { id: id.into(), files }
}

fn part(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}

fn note(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap().to_os_string();
    name.push(".part.note");
    dest.with_file_name(name)
}

/// A partial file as an earlier try leaves it: its bytes and the note of the version they are of.
fn left_partial(dest: &Path, bytes: &[u8], version: &str) {
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(part(dest), bytes).unwrap();
    std::fs::write(note(dest), format!("{version}\n{}\n", bytes.len())).unwrap();
}

/// The service under test, rooted in a folder of its own, and what it told plugin 0.
struct Service {
    downloads: Downloads,
    heard: Receiver<(usize, DownloadEvent)>,
    log: Vec<DownloadEvent>,
    dir: TempDir,
}

fn service(name: &str) -> Service {
    service_with(name, None)
}

fn service_with(name: &str, stall_after: Option<Duration>) -> Service {
    let dir = TempDir::new(name);
    let (tx, heard) = channel();
    let tx = Mutex::new(tx);
    let mut downloads = Downloads::new(dir.0.join("downloads"), move |plugin, event| {
        let _ = tx.lock().unwrap().send((plugin, event));
    });
    if let Some(limit) = stall_after {
        downloads = downloads.stall_after(limit);
    }
    Service { downloads, heard, log: Vec::new(), dir }
}

fn job_of(event: &DownloadEvent) -> &str {
    match event {
        DownloadEvent::Progress { job, .. } | DownloadEvent::Done { job } | DownloadEvent::Stopped { job } | DownloadEvent::Failed { job, .. } => job,
    }
}

impl Service {
    fn root(&self) -> PathBuf {
        self.dir.0.join("downloads")
    }

    /// Where a job's file goes.
    fn dest(&self, job: &str, name: &str) -> PathBuf {
        self.root().join(job).join(name)
    }

    /// Waits for an event that matches.
    fn until(&mut self, within: Duration, what: impl Fn(&DownloadEvent) -> bool) -> DownloadEvent {
        let deadline = Instant::now() + within;
        loop {
            match self.heard.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok((plugin, event)) => {
                    assert_eq!(plugin, 0, "{event:?}");
                    self.log.push(event.clone());
                    if what(&event) {
                        return event;
                    }
                }
                Err(_) => panic!("never heard it; heard so far: {:?}", self.log),
            }
        }
    }

    /// How a job ended: done, stopped or failed.
    fn finished(&mut self, job: &str) -> DownloadEvent {
        self.until(Duration::from_secs(30), |e| job_of(e) == job && !matches!(e, DownloadEvent::Progress { .. }))
    }

    /// Everything heard within `d`.
    fn for_a_while(&mut self, d: Duration) -> Vec<DownloadEvent> {
        let deadline = Instant::now() + d;
        let mut got = Vec::new();
        while let Ok((_, event)) = self.heard.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            self.log.push(event.clone());
            got.push(event);
        }
        got
    }

    /// The progress heard of a job, in order.
    fn progress(&self, job: &str) -> Vec<(u64, u64)> {
        self.log
            .iter()
            .filter_map(|e| match e {
                DownloadEvent::Progress { job: j, done, total, .. } if j == job => Some((*done, *total)),
                _ => None,
            })
            .collect()
    }

    fn status(&self, job: &str) -> Option<DownloadStatus> {
        self.downloads.status(0).into_iter().find(|s| s.job == job)
    }
}

fn done(job: &str) -> DownloadEvent {
    DownloadEvent::Done { job: job.into() }
}

fn failed(event: &DownloadEvent) -> &str {
    match event {
        DownloadEvent::Failed { message, .. } => message,
        other => panic!("not a failure: {other:?}"),
    }
}

/// Waits until `path` holds at least `len` bytes.
fn until_holds(path: &Path, len: u64) {
    let end = Instant::now() + Duration::from_secs(10);
    while std::fs::metadata(path).map_or(0, |m| m.len()) < len {
        assert!(Instant::now() < end, "{} never held {len} bytes", path.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Held by the tests that measure time, so none of them shares the CPU with another.
fn budget_lock() -> std::sync::MutexGuard<'static, ()> {
    static BUDGET: Mutex<()> = Mutex::new(());
    BUDGET.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn a_whole_file_arrives_through_a_part_file_with_progress_to_the_end() {
    let server = FileServer::start();
    let data = bytes(1_000_000);
    server.serve("111", &data);
    let mut s = service("whole");
    s.downloads.start(0, job("li-00001", vec![file(&server, "111", "111.m4b", &data)]));
    assert_eq!(s.finished("li-00001"), done("li-00001"));
    let dest = s.dest("li-00001", "111.m4b");
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert!(!part(&dest).exists() && !note(&dest).exists(), "the part file became the file");
    let seen = s.progress("li-00001");
    assert_eq!(seen.last(), Some(&(1_000_000, 1_000_000)));
    assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "progress only grows");
    let asked = server.requests_to("111");
    assert_eq!(asked[0].header("authorization"), Some("Bearer t0ken"), "the plugin's headers go with it");
    assert!(asked[0].header("range").is_none(), "nothing to resume");
    assert_eq!(asked[0].header("accept-encoding"), Some("identity"), "the file as it is, so lengths and ranges hold");
    assert_eq!(s.status("li-00001"), Some(DownloadStatus { job: "li-00001".into(), state: DownloadState::Whole, done: 1_000_000, total: 1_000_000, waiting: false }));
}

/// A file the plugin gives no size for (a podcast episode, say) is counted at the size its server
/// gives, and its progress still comes at most four times a second, never once a read.
#[test]
fn a_file_without_a_size_counts_the_servers_and_reports_at_most_four_times_a_second() {
    let _budget = budget_lock();
    let server = FileServer::start();
    let data = bytes(32 << 20);
    let len = data.len() as u64;
    server.serve("555", &data);
    // The connection holds after 4 MiB for a while, so a report comes part way.
    let release = Arc::new(AtomicBool::new(false));
    server.with(|f| f.stall = Some(("555".into(), 4 << 20, release.clone())));
    let mut s = service("unsized");
    let mut episode = file(&server, "555", "555.mp3", &data);
    episode.size = None;
    let started = Instant::now();
    s.downloads.start(0, job("ep-1", vec![episode]));
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        release.store(true, Ordering::SeqCst);
    });
    assert_eq!(s.finished("ep-1"), done("ep-1"));
    let took = started.elapsed();
    releaser.join().unwrap();
    assert_eq!(std::fs::read(s.dest("ep-1", "555.mp3")).unwrap(), data);
    let seen = s.progress("ep-1");
    eprintln!("{} progress events for {len} bytes of unknown size in {took:?}", seen.len());
    // The first, the end, and at most one in each quarter of a second between.
    let allowed = 2 + (took.as_millis() / 250) as usize;
    assert!(seen.len() <= allowed, "{} progress events in {took:?}, at most {allowed}: {:?}", seen.len(), &seen[..seen.len().min(20)]);
    assert_eq!(seen.last(), Some(&(len, len)));
    assert!(seen.iter().any(|&(done, total)| done > 0 && done < len && total == len), "part way, the server's size is the total: {seen:?}");
    assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "progress only grows");
}

/// A file the plugin gives no size for counts as whole at the size its job's `job.json` notes:
/// a job downloaded whole and started again asks the server for nothing. A file changed on disk
/// since is fetched again.
#[test]
fn a_whole_job_of_files_without_a_size_started_again_fetches_nothing() {
    let server = FileServer::start();
    let (one, two) = (bytes(5_000), bytes(3_000));
    server.serve("111", &one);
    server.serve("222", &two);
    let mut s = service("unsized-again");
    let sizeless = |id: &str, name: &str, data: &[u8]| DownloadFile { size: None, ..file(&server, id, name, data) };
    let the_job = || job("ep-2", vec![sizeless("111", "a.mp3", &one), sizeless("222", "b.mp3", &two)]);
    s.downloads.start(0, the_job());
    assert_eq!(s.finished("ep-2"), done("ep-2"));
    assert_eq!(server.http.requests().len(), 2);
    server.clear();
    s.downloads.start(0, the_job());
    assert_eq!(s.finished("ep-2"), done("ep-2"));
    let asked: Vec<String> = server.http.requests().iter().map(|r| r.path().to_owned()).collect();
    assert!(asked.is_empty(), "a whole job fetched {asked:?} again");
    assert_eq!(s.status("ep-2"), Some(DownloadStatus { job: "ep-2".into(), state: DownloadState::Whole, done: 8_000, total: 8_000, waiting: false }));
    // A file changed on disk since is fetched again, and only that one.
    std::fs::write(s.dest("ep-2", "b.mp3"), b"cut").unwrap();
    s.downloads.start(0, the_job());
    assert_eq!(s.finished("ep-2"), done("ep-2"));
    assert!(server.requests_to("111").is_empty());
    assert_eq!(server.requests_to("222").len(), 1);
    assert_eq!(std::fs::read(s.dest("ep-2", "b.mp3")).unwrap(), two);
}

#[test]
fn a_stopped_download_resumes_from_what_is_safely_on_disk_and_replaces_an_older_copy() {
    let server = FileServer::start();
    let data = bytes(24 << 20);
    server.serve("222", &data);
    // The connection holds after 12 MiB, so the stop comes at a known place.
    let release = Arc::new(AtomicBool::new(false));
    let stop_at = 12usize << 20;
    server.with(|f| f.stall = Some(("222".into(), stop_at, release.clone())));
    let mut s = service("resume");
    let dest = s.dest("li-00001", "222.mp3");
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(&dest, b"an older copy").unwrap();
    let the_job = || job("li-00001", vec![file(&server, "222", "222.mp3", &data)]);
    s.downloads.start(0, the_job());
    until_holds(&part(&dest), 9 << 20);
    std::thread::sleep(Duration::from_millis(300));
    s.downloads.stop(0, "li-00001");
    assert_eq!(s.finished("li-00001"), DownloadEvent::Stopped { job: "li-00001".into() });
    let kept = std::fs::metadata(part(&dest)).unwrap().len();
    // The rest arrives on the connection let go: none of it is written.
    release.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(std::fs::metadata(part(&dest)).unwrap().len(), kept, "nothing past the stop was written");
    assert!(kept <= stop_at as u64, "{kept}");
    let text = std::fs::read_to_string(note(&dest)).unwrap();
    let (version, safe) = text.split_once('\n').unwrap();
    let safe: u64 = safe.trim().parse().unwrap();
    assert_eq!(version, etag(&data), "the version the bytes are of");
    assert!(safe >= 8 << 20 && safe <= kept, "the safe length is on disk and noted: {safe} of {kept}");
    assert_eq!(s.status("li-00001").map(|st| st.state), Some(DownloadState::Partial));

    server.clear();
    s.log.clear();
    s.downloads.start(0, the_job());
    assert_eq!(s.finished("li-00001"), done("li-00001"));
    assert_eq!(s.progress("li-00001").first(), Some(&(safe, data.len() as u64)), "counted from what was safely here");
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    let asked = server.requests_to("222");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].header("range"), Some(format!("bytes={safe}-").as_str()));
    assert_eq!(asked[0].header("if-range"), Some(etag(&data).as_str()), "only the rest of the same version");
    assert!(!part(&dest).exists() && !note(&dest).exists());
}

#[test]
fn a_file_changed_on_the_server_since_comes_whole() {
    let server = FileServer::start();
    let old = bytes(800_000);
    let new: Vec<u8> = old.iter().map(|b| b.wrapping_add(1)).collect();
    server.serve("222", &new);
    let mut s = service("changed");
    let dest = s.dest("li-00001", "222.mp3");
    left_partial(&dest, &old[..300_000], &etag(&old));
    s.downloads.start(0, job("li-00001", vec![file(&server, "222", "222.mp3", &new)]));
    assert_eq!(s.finished("li-00001"), done("li-00001"));
    assert_eq!(std::fs::read(&dest).unwrap(), new, "no old bytes joined to the new file");
    let asked = server.requests_to("222");
    assert_eq!(asked.len(), 1, "one request: the server sent the whole new version");
    assert_eq!(asked[0].header("if-range"), Some(etag(&old).as_str()));
}

#[test]
fn a_part_with_nothing_noted_starts_over() {
    let server = FileServer::start();
    let data = bytes(500_000);
    server.serve("333", &data);
    let mut s = service("unnoted");
    let dest = s.dest("li-00001", "333.m4b");
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(part(&dest), b"bytes of unknown version").unwrap();
    s.downloads.start(0, job("li-00001", vec![file(&server, "333", "333.m4b", &data)]));
    assert_eq!(s.finished("li-00001"), done("li-00001"));
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert!(server.requests_to("333")[0].header("range").is_none());
}

#[test]
fn a_server_without_ranges_starts_the_file_over() {
    let server = FileServer::start();
    let data = bytes(500_000);
    server.serve("333", &data);
    server.with(|f| f.ignore_range = true);
    let mut s = service("norange");
    let dest = s.dest("li-00001", "333.m4b");
    left_partial(&dest, b"stale bytes from another try", &etag(&data));
    s.downloads.start(0, job("li-00001", vec![file(&server, "333", "333.m4b", &data)]));
    assert_eq!(s.finished("li-00001"), done("li-00001"));
    assert_eq!(std::fs::read(&dest).unwrap(), data, "nothing stale kept");
}

#[test]
fn a_part_file_already_whole_is_taken_as_it_is() {
    let server = FileServer::start();
    let data = bytes(200_000);
    server.serve("444", &data);
    let mut s = service("whole-part");
    let dest = s.dest("li-00001", "444.m4b");
    left_partial(&dest, &data, &etag(&data));
    s.downloads.start(0, job("li-00001", vec![file(&server, "444", "444.m4b", &data)]));
    assert_eq!(s.finished("li-00001"), done("li-00001"));
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert_eq!(server.requests_to("444").len(), 1, "taken on the 416");
}

#[test]
fn an_answer_that_does_not_fit_the_range_starts_the_file_over_once() {
    // A 206 from the start of the file when the rest was asked for.
    let server = FileServer::start();
    let data = bytes(500_000);
    server.serve("555", &data);
    server.with(|f| f.wrong_range = true);
    let mut s = service("wrong-range");
    let dest = s.dest("j555", "555.m4b");
    left_partial(&dest, &data[..300_000], &etag(&data));
    s.downloads.start(0, job("j555", vec![file(&server, "555", "555.m4b", &data)]));
    assert_eq!(s.finished("j555"), done("j555"));
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    let asked = server.requests_to("555");
    assert_eq!(asked.len(), 2);
    assert!(asked[0].header("range").is_some() && asked[1].header("range").is_none(), "asked again from the start");

    // A 416 for a file shorter than the part here (its length is not what is here).
    server.with(|f| f.wrong_range = false);
    let short = bytes(200_000);
    server.serve("666", &short);
    let dest = s.dest("j666", "666.m4b");
    left_partial(&dest, &bytes(300_000), &etag(&short));
    s.downloads.start(0, job("j666", vec![file(&server, "666", "666.m4b", &short)]));
    assert_eq!(s.finished("j666"), done("j666"));
    assert_eq!(std::fs::read(&dest).unwrap(), short, "never the longer part taken as the file");
}

#[test]
fn no_more_than_the_file_holds_is_written() {
    let server = FileServer::start();
    server.serve("777", &bytes(3 << 20));
    let mut s = service("bounded");
    let mut f = file(&server, "777", "777.m4b", &[]);
    f.size = Some(1 << 20);
    s.downloads.start(0, job("li-00001", vec![f]));
    let ended = s.finished("li-00001");
    assert!(failed(&ended).contains("more than the file holds"), "{ended:?}");
    let dest = s.dest("li-00001", "777.m4b");
    assert!(!dest.exists());
    assert!(std::fs::metadata(part(&dest)).map_or(0, |m| m.len()) <= 1 << 20);
}

#[test]
fn a_missing_file_is_a_server_error_and_nothing_is_left_behind() {
    let server = FileServer::start();
    server.serve("other", &[1]);
    let mut s = service("missing");
    let mut f = file(&server, "999", "999.m4b", &[]);
    f.size = Some(10);
    s.downloads.start(0, job("li-00001", vec![f]));
    let ended = s.finished("li-00001");
    assert!(failed(&ended).contains("did not have the file"), "{ended:?}");
    assert!(!failed(&ended).contains("127.0.0.1"), "the address is never in a message: {ended:?}");
    let dest = s.dest("li-00001", "999.m4b");
    assert!(!dest.exists() && !part(&dest).exists(), "nothing written");
}

/// A download let go while its connection hangs holds nothing open: the file another download
/// then finishes opens for reading with no writer allowed, as Media Foundation opens it.
#[test]
fn a_download_let_go_while_its_connection_hangs_holds_no_file_open() {
    use std::os::windows::fs::OpenOptionsExt;
    let server = FileServer::start();
    let data = bytes(3 << 20);
    server.serve("888", &data);
    let release = Arc::new(AtomicBool::new(false));
    server.with(|f| f.stall = Some(("888".into(), 3 << 19, release.clone())));
    let mut s = service("hung");
    let dest = s.dest("li-00001", "888.m4b");
    let the_job = || job("li-00001", vec![file(&server, "888", "888.m4b", &data)]);
    s.downloads.start(0, the_job());
    // Let go once it has written and hangs.
    until_holds(&part(&dest), 1);
    std::thread::sleep(Duration::from_millis(200));
    s.downloads.stop(0, "li-00001");
    assert_eq!(s.finished("li-00001"), DownloadEvent::Stopped { job: "li-00001".into() });
    s.downloads.start(0, the_job());
    assert_eq!(s.finished("li-00001"), done("li-00001"));
    const FILE_SHARE_READ: u32 = 1;
    let opened = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&dest);
    assert!(opened.is_ok(), "a write handle is still open on the finished file: {opened:?}");
    drop(opened);
    // The hung connection now sends the rest: the download let go writes none of it, and says
    // nothing more.
    release.store(true, Ordering::SeqCst);
    let later = s.for_a_while(Duration::from_millis(500));
    assert!(later.is_empty(), "{later:?}");
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert!(!part(&dest).exists());
}

/// A stopped download never touches the disk again when a slow answer comes after the stop, and
/// one stopped as it began makes no file. That a stopped download never trims its partial file
/// is the fetch's own unit test (`a_stopped_fetch_never_trims_its_partial_file`): here the trim
/// is done before the request the stop waits for.
#[test]
fn a_stopped_download_never_touches_the_disk_again_even_after_a_slow_answer() {
    let server = FileServer::start();
    let data = bytes(2 << 20);
    server.serve("slow", &data);
    server.with(|f| f.slow = Some(("slow".into(), Duration::from_secs(1))));
    let mut s = service("slow");
    let dest = s.dest("li-00001", "slow.m4b");
    // An earlier try left more bytes than it noted as safe. The fetch trims them before it asks,
    // so the length taken below is after the trim; the slow answer would add to it.
    left_partial(&dest, &data[..300_000], &etag(&data));
    std::fs::write(note(&dest), format!("{}\n200000\n", etag(&data))).unwrap();
    s.downloads.start(0, job("li-00001", vec![file(&server, "slow", "slow.m4b", &data)]));
    let end = Instant::now() + Duration::from_secs(5);
    while server.requests_to("slow").is_empty() {
        assert!(Instant::now() < end, "never asked");
        std::thread::sleep(Duration::from_millis(5));
    }
    s.downloads.stop(0, "li-00001");
    let before = std::fs::metadata(part(&dest)).unwrap();
    assert_eq!(s.finished("li-00001"), DownloadEvent::Stopped { job: "li-00001".into() });
    // The answer comes a second after it was asked for.
    std::thread::sleep(Duration::from_millis(1_500));
    let after = std::fs::metadata(part(&dest)).unwrap();
    assert_eq!((after.len(), after.modified().unwrap()), (before.len(), before.modified().unwrap()), "the partial file was touched after the stop");
    assert!(!dest.exists());
    assert!(s.for_a_while(Duration::from_millis(100)).is_empty());

    // Stopped as it began: no file of it is made.
    let fresh = s.dest("li-00002", "slow.m4b");
    server.with(|f| f.slow = Some(("slow".into(), Duration::from_secs(1))));
    s.downloads.start(0, job("li-00002", vec![file(&server, "slow", "slow.m4b", &data)]));
    s.downloads.stop(0, "li-00002");
    assert_eq!(s.finished("li-00002"), DownloadEvent::Stopped { job: "li-00002".into() });
    std::thread::sleep(Duration::from_millis(1_500));
    assert!(!part(&fresh).exists() && !fresh.exists());
}

#[test]
fn one_connection_serves_every_file_of_a_job() {
    let server = FileServer::start();
    let files: Vec<Vec<u8>> = (0..3).map(|i| bytes(100_000 + i)).collect();
    for (i, data) in files.iter().enumerate() {
        server.serve(&format!("f{i}"), data);
    }
    let mut s = service("keep-alive");
    let list = files.iter().enumerate().map(|(i, data)| file(&server, &format!("f{i}"), &format!("f{i}.mp3"), data)).collect();
    s.downloads.start(0, job("li-00001", list));
    assert_eq!(s.finished("li-00001"), done("li-00001"));
    assert_eq!(server.http.requests().len(), 3);
    assert_eq!(server.accepts(), 1, "one connection for the job's three files");
    for (i, data) in files.iter().enumerate() {
        assert_eq!(&std::fs::read(s.dest("li-00001", &format!("f{i}.mp3"))).unwrap(), data);
    }
}

/// A download with nothing arriving for the stall limit is let go and says so; the next job
/// waiting starts.
#[test]
fn a_download_with_nothing_arriving_is_let_go_after_the_stall_limit() {
    let server = FileServer::start();
    let data = bytes(1 << 20);
    server.serve("stuck", &data);
    server.serve("next", &data);
    let release = Arc::new(AtomicBool::new(false));
    server.with(|f| f.stall = Some(("stuck".into(), 1000, release.clone())));
    let mut s = service_with("stall", Some(Duration::from_millis(400)));
    s.downloads.start(0, job("stuck", vec![file(&server, "stuck", "stuck.m4b", &data)]));
    s.downloads.start(0, job("next", vec![file(&server, "next", "next.m4b", &data)]));
    let waiting = s.status("next").unwrap();
    assert_eq!((waiting.state, waiting.total), (DownloadState::Waiting, 1 << 20), "one job at a time");
    let started = Instant::now();
    let ended = s.finished("stuck");
    assert!(failed(&ended).contains("stalled"), "{ended:?}");
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    assert_eq!(s.finished("next"), done("next"));
    release.store(true, Ordering::SeqCst);
}

/// The last progress of a download reaches the plugin even when the server stops sending, and
/// after a few quiet seconds the plugin is told the server is slow. It clears when bytes come.
#[test]
fn the_last_progress_arrives_when_the_bytes_stop_and_a_quiet_server_is_said_to_be_waiting() {
    let server = FileServer::start();
    let data = bytes(20 << 20);
    server.serve("slow", &data);
    let release = Arc::new(AtomicBool::new(false));
    let held_at = 7 << 20;
    server.with(|f| f.stall = Some(("slow".into(), held_at, release.clone())));
    let mut s = service("waiting");
    s.downloads = s.downloads.waiting_after(Duration::from_millis(700));
    s.downloads.start(0, job("w1", vec![file(&server, "slow", "slow.m4b", &data)]));
    // The first report comes with the first bytes; the rest of the 7 MB follow within moments,
    // and the server then holds the connection.
    s.until(Duration::from_secs(5), |e| matches!(e, DownloadEvent::Progress { .. }));
    let first = Instant::now();
    let last = s.until(Duration::from_secs(5), |e| matches!(e, DownloadEvent::Progress { done, .. } if *done == held_at as u64));
    assert!(first.elapsed() < Duration::from_millis(400), "the last value came {:?} after the first; heard {:?}", first.elapsed(), s.log);
    eprintln!("the last progress came {:?} after the first bytes", first.elapsed());
    assert!(matches!(last, DownloadEvent::Progress { .. }));
    // Then it is said to be waiting, once, and nothing more comes until bytes do.
    let said = s.until(Duration::from_secs(3), |e| matches!(e, DownloadEvent::Progress { waiting: true, .. }));
    assert!(matches!(said, DownloadEvent::Progress { done, .. } if done == held_at as u64), "{said:?}");
    assert!(s.status("w1").unwrap().waiting, "the listing says so too");
    assert!(s.for_a_while(Duration::from_millis(600)).is_empty(), "nothing more while the bytes are held");
    // Bytes again: the next progress clears it.
    release.store(true, Ordering::SeqCst);
    let cleared = s.until(Duration::from_secs(10), |e| matches!(e, DownloadEvent::Progress { waiting: false, done, .. } if *done > held_at as u64));
    assert!(matches!(cleared, DownloadEvent::Progress { .. }));
    assert_eq!(s.finished("w1"), done("w1"));
    assert!(!s.status("w1").unwrap().waiting);
}

/// The largest plausible input: a long single-file book. 64 MB through localhost (the fake holds
/// it in memory) must arrive well within the budget, and progress must not slow it down.
#[test]
fn a_large_file_downloads_within_budget() {
    let server = FileServer::start();
    let data = bytes(64 * 1024 * 1024);
    server.serve("big", &data);
    let mut s = service("big");
    let _budget = budget_lock();
    let t = Instant::now();
    s.downloads.start(0, job("li-00001", vec![file(&server, "big", "big.m4b", &data)]));
    assert_eq!(s.finished("li-00001"), done("li-00001"));
    let took = t.elapsed();
    eprintln!("64 MB downloaded in {took:?} ({} progress events)", s.progress("li-00001").len());
    assert_eq!(std::fs::metadata(s.dest("li-00001", "big.m4b")).unwrap().len(), data.len() as u64);
    assert!(took < Duration::from_secs(5), "{took:?}");
}

// Jobs on disk, from the Audiobooks plugin's downloads.

#[test]
fn a_job_downloads_whole_then_gives_its_local_files() {
    let server = FileServer::start();
    let (one, two) = (bytes(500), bytes(300));
    server.serve("111", &one);
    server.serve("222", &two);
    let mut s = service("job-whole");
    s.downloads.start(0, job("li-1", vec![file(&server, "111", "Part 1.MP3", &one), file(&server, "222", "Part 2.mp3", &two)]));
    assert_eq!(s.finished("li-1"), done("li-1"));
    let seen = s.progress("li-1");
    assert_eq!(seen.last(), Some(&(800, 800)));
    assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "progress only grows, across files");
    assert_eq!(s.downloads.status(0), [DownloadStatus { job: "li-1".into(), state: DownloadState::Whole, done: 800, total: 800, waiting: false }]);
    let first = s.downloads.local_file(0, "li-1", "111").unwrap();
    assert!(first.ends_with("Part_1.mp3") && first.exists(), "{}", first.display());
    assert!(s.downloads.local_file(0, "li-1", "999").is_none());
    assert!(s.downloads.local_file(0, "li-2", "111").is_none());
    // A file changed on disk since is not given.
    std::fs::write(s.dest("li-1", "Part_2.mp3"), b"changed").unwrap();
    assert!(s.downloads.local_file(0, "li-1", "222").is_none());
    s.downloads.remove(0, "li-1").unwrap();
    assert!(s.downloads.status(0).is_empty() && s.downloads.local_file(0, "li-1", "111").is_none());
    s.downloads.remove(0, "li-1").unwrap();
}

/// Opens a file as Media Foundation opens one it plays: shared for reading only, so Windows
/// refuses to remove it while it is open.
fn open_as_a_player(path: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path).unwrap()
}

#[test]
fn removing_a_job_waits_for_a_file_a_closing_player_still_holds() {
    let server = FileServer::start();
    let (one, two) = (bytes(500), bytes(300));
    server.serve("111", &one);
    server.serve("222", &two);
    let mut s = service("job-held");
    s.downloads.start(0, job("li-1", vec![file(&server, "111", "Part 1.mp3", &one), file(&server, "222", "Part 2.mp3", &two)]));
    assert_eq!(s.finished("li-1"), done("li-1"));
    let playing = s.downloads.local_file(0, "li-1", "111").unwrap();
    // The book stopped a moment ago: its player closes on a thread of its own, 300 ms on.
    let held = open_as_a_player(&playing);
    assert!(std::fs::remove_file(&playing).is_err(), "Windows refuses while it is open");
    let closer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(held);
    });
    let started = Instant::now();
    s.downloads.remove(0, "li-1").unwrap();
    let took = started.elapsed();
    closer.join().unwrap();
    println!("removed once the file was let go, in {took:?}");
    assert!(took >= Duration::from_millis(250), "it waited for the file: {took:?}");
    assert!(!playing.exists() && !s.root().join("li-1").exists());
    assert!(s.downloads.status(0).is_empty());

    // Held past the wait: it fails with why, and what is still held stays to remove later.
    let mut s = service("job-held-long");
    s.downloads = s.downloads.in_use_wait(Duration::from_millis(200));
    s.downloads.start(0, job("li-1", vec![file(&server, "111", "Part 1.mp3", &one)]));
    assert_eq!(s.finished("li-1"), done("li-1"));
    let playing = s.downloads.local_file(0, "li-1", "111").unwrap();
    let held = open_as_a_player(&playing);
    let started = Instant::now();
    let refused = s.downloads.remove(0, "li-1").unwrap_err();
    let took = started.elapsed();
    assert!(refused.starts_with("The download could not be removed:"), "{refused}");
    assert!(took >= Duration::from_millis(200) && took < Duration::from_secs(2), "{took:?}");
    assert!(playing.exists());
    drop(held);
    s.downloads.remove(0, "li-1").unwrap();
    assert!(!playing.exists());
}

#[test]
fn an_unfinished_or_damaged_download_never_counts_and_resumes() {
    let server = FileServer::start();
    let (one, two) = (bytes(1000), bytes(1000));
    server.serve("111", &one);
    server.serve("222", &two);
    // Stopped halfway through the second file.
    let release = Arc::new(AtomicBool::new(false));
    server.with(|f| f.stall = Some(("222".into(), 500, release.clone())));
    let mut s = service("job-partial");
    let the_job = || job("li-2", vec![file(&server, "111", "a.m4b", &one), file(&server, "222", "b.m4b", &two)]);
    s.downloads.start(0, the_job());
    let end = Instant::now() + Duration::from_secs(10);
    while server.requests_to("222").is_empty() || !s.dest("li-2", "a.m4b").exists() {
        assert!(Instant::now() < end, "the second file was never asked for");
        std::thread::sleep(Duration::from_millis(5));
    }
    s.downloads.stop(0, "li-2");
    assert_eq!(s.finished("li-2"), DownloadEvent::Stopped { job: "li-2".into() });
    release.store(true, Ordering::SeqCst);
    assert_eq!(s.status("li-2"), Some(DownloadStatus { job: "li-2".into(), state: DownloadState::Partial, done: 1000, total: 2000, waiting: false }), "the bytes held, known after a restart");
    assert!(s.downloads.local_file(0, "li-2", "111").is_none(), "no manifest yet");
    // The next try only fetches what is missing.
    server.clear();
    s.downloads.start(0, the_job());
    assert_eq!(s.finished("li-2"), done("li-2"));
    assert!(server.requests_to("111").is_empty(), "the first file was already whole");
    assert_eq!(server.requests_to("222").len(), 1);
    assert_eq!(s.status("li-2").map(|st| st.state), Some(DownloadState::Whole));
    // A file cut short on disk afterwards: no longer whole.
    let path = s.downloads.local_file(0, "li-2", "222").unwrap();
    std::fs::write(&path, b"cut").unwrap();
    assert!(s.downloads.local_file(0, "li-2", "222").is_none());
    assert_eq!(s.status("li-2").map(|st| (st.state, st.done)), Some((DownloadState::Partial, 1003)), "a damaged download is a partial one");
    s.downloads.remove(0, "li-2").unwrap();
    assert!(s.status("li-2").is_none());
}

#[test]
fn a_file_of_the_wrong_size_is_refused_and_names_stay_inside_the_folder() {
    let server = FileServer::start();
    server.serve("1", b"short");
    let mut s = service("job-wrong");
    let mut f = file(&server, "1", "x.m4b", &[]);
    f.size = Some(100);
    s.downloads.start(0, job("li-3", vec![f]));
    let ended = s.finished("li-3");
    assert!(matches!(ended, DownloadEvent::Failed { .. }), "{ended:?}");
    assert_ne!(s.status("li-3").map(|st| st.state), Some(DownloadState::Whole));

    // Windows device names, as a job and as a file, and a job whose id climbs out of the folder.
    // A job whose id is not a safe name as it is gets a fingerprint after its safe name.
    let folder = |local: &Path| local.parent().unwrap().file_name().unwrap().to_string_lossy().into_owned();
    server.serve("PRN", &bytes(16));
    s.downloads.start(0, job("NUL", vec![file(&server, "PRN", "PRN", &bytes(16))]));
    assert_eq!(s.finished("NUL"), done("NUL"));
    let local = s.downloads.local_file(0, "NUL", "PRN").unwrap();
    assert!(local.exists() && local.ends_with("_PRN") && folder(&local).starts_with("_NUL."), "{}", local.display());
    s.downloads.start(0, job("../../evil", vec![file(&server, "PRN", "../../evil.exe", &bytes(16))]));
    assert_eq!(s.finished("../../evil"), done("../../evil"));
    let local = s.downloads.local_file(0, "../../evil", "PRN").unwrap();
    assert!(local.starts_with(s.root()) && local.ends_with("______evil.exe") && folder(&local).starts_with("______evil."), "{}", local.display());
    assert_eq!(local.parent().unwrap().parent(), Some(s.root().as_path()), "{}", local.display());
    assert!(s.downloads.status(0).iter().any(|st| st.job == "../../evil" && st.state == DownloadState::Whole));
}

/// Two jobs whose ids would make one safe name (a podcast's episodes by title, say) keep their
/// own folders: neither overwrites the other's files, and removing one leaves the other.
#[test]
fn jobs_whose_ids_make_one_safe_name_keep_their_own_folders() {
    let server = FileServer::start();
    let (one, two) = (bytes(500), bytes(700));
    server.serve("1", &one);
    server.serve("2", &two);
    let mut s = service("job-names");
    let ids = ["ep.1", "ep 1", "ep_1", "EP_1"];
    for (n, id) in ids.iter().enumerate() {
        let data = if n % 2 == 0 { &one } else { &two };
        s.downloads.start(0, job(id, vec![file(&server, if n % 2 == 0 { "1" } else { "2" }, "episode.mp3", data)]));
        assert_eq!(s.finished(id), done(id));
    }
    let paths: Vec<PathBuf> = ids.iter().enumerate().map(|(n, id)| s.downloads.local_file(0, id, if n % 2 == 0 { "1" } else { "2" }).unwrap()).collect();
    for (n, path) in paths.iter().enumerate() {
        assert_eq!(std::fs::read(path).unwrap(), if n % 2 == 0 { one.clone() } else { two.clone() }, "{}", path.display());
    }
    let folders: std::collections::HashSet<String> = paths.iter().map(|p| p.parent().unwrap().to_string_lossy().to_lowercase()).collect();
    assert_eq!(folders.len(), ids.len(), "{paths:?}");
    assert_eq!(paths[2].parent().unwrap().file_name().unwrap(), "ep_1", "an id that is a safe name keeps it");
    let whole: Vec<String> = s.downloads.status(0).into_iter().filter(|st| st.state == DownloadState::Whole).map(|st| st.job).collect();
    assert_eq!(whole, ["EP_1", "ep 1", "ep.1", "ep_1"]);
    s.downloads.remove(0, "ep.1").unwrap();
    assert!(s.downloads.local_file(0, "ep.1", "1").is_none());
    for (n, id) in ids.iter().enumerate().skip(1) {
        assert!(paths[n].exists(), "removing ep.1 removed {id}'s file");
    }
}

/// The largest plausible collection: 500 downloaded jobs, read at start within budget.
#[test]
fn five_hundred_downloaded_jobs_are_found_within_budget() {
    let server = FileServer::start();
    server.serve("1", &bytes(16));
    let mut s = service("job-many");
    for n in 0..500 {
        s.downloads.start(0, job(&format!("li-{n}"), vec![file(&server, "1", "a.m4b", &bytes(16))]));
    }
    s.until(Duration::from_secs(120), |e| *e == done("li-499"));
    assert_eq!(s.log.iter().filter(|e| matches!(e, DownloadEvent::Done { .. })).count(), 500);
    let _budget = budget_lock();
    let t = Instant::now();
    let found = s.downloads.status(0);
    let took = t.elapsed();
    eprintln!("500 downloaded jobs found in {took:?}");
    assert_eq!(found.iter().filter(|st| st.state == DownloadState::Whole).count(), 500);
    assert!(took < Duration::from_millis(500), "{took:?}");
}

/// The largest plausible job: a CD rip of 500 files. Finding it, and resolving every one of its
/// files to play it, list its folder once rather than open every file.
#[test]
fn a_job_of_five_hundred_files_is_scanned_and_resolved_within_budget() {
    let server = FileServer::start();
    server.serve("t", &bytes(16));
    let mut s = service("job-files");
    let files: Vec<DownloadFile> = (1..=500).map(|i| DownloadFile { id: format!("{i}"), name: format!("track {i:03}.mp3"), ..file(&server, "t", "", &bytes(16)) }).collect();
    s.downloads.start(0, job("li-3", files.clone()));
    assert_eq!(s.until(Duration::from_secs(60), |e| !matches!(e, DownloadEvent::Progress { .. })), done("li-3"));
    let _budget = budget_lock();
    let t = Instant::now();
    let found = s.downloads.status(0);
    let scanned = t.elapsed();
    let local: Vec<PathBuf> = files.iter().filter_map(|f| s.downloads.local_file(0, "li-3", &f.id)).collect();
    let both = t.elapsed();
    eprintln!("a job of 500 files found in {scanned:?}; scanned and its files resolved in {both:?}");
    assert_eq!(found, [DownloadStatus { job: "li-3".into(), state: DownloadState::Whole, done: 8000, total: 8000, waiting: false }]);
    assert_eq!(local.len(), 500);
    assert!(both < Duration::from_millis(50), "{both:?}");
}

// Through the host: a plugin's calls reach the service, its folder is its own, and the events
// come back to it.

/// A UI side that takes nothing.
struct NoUi;

impl Bridge for NoUi {
    fn screen(&self, _plugin: usize, _screen: prestissimo_plugin::Screen) {}
    fn notice(&self, _plugin: usize, _text: String) {}
    fn ask(&self, _plugin: usize, _id: String, _question: String) {}
    fn settings_form(&self, _plugin: usize, _form: prestissimo_plugin::Form) {}
    fn act(&self, _plugin: usize, _op: prestissimo_plugin::ControlOp, _reply: std::sync::mpsc::Sender<prestissimo_plugin::ControlAnswer>) {}
    fn stopped(&self, _plugin: usize, _why: String) {}
}

#[test]
fn a_plugin_downloads_through_the_host_into_its_own_data_folder() {
    let server = FileServer::start();
    let data = bytes(100_000);
    server.serve("111", &data);
    let dir = TempDir::new("host");
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&logs);
    let services = Arc::new(Services::new(Arc::new(NoUi), move |_, line: &str| sink.lock().unwrap().push(line.to_string())).with_data_root(dir.0.join("plugin-data")));
    // The stand-in, as a plugin in a folder of its own.
    let plugin = dir.0.join("plugins").join("fixture");
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(plugin.join("manifest.toml"), "id = \"fixture\"\nname = \"Stand-in\"\nversion = \"1.0.0\"\napi = 1\nauthor = \"latticelabs-au\"\ndescription = \"A stand-in\"\nrepository = \"https://github.com/latticelabs-au/prestissimo\"\nmode = true\n").unwrap();
    let dll = std::env::current_exe().unwrap().parent().unwrap().join("prestissimo_plugin_fixture.dll");
    std::fs::copy(&dll, plugin.join("fixture.dll")).unwrap();
    let found = discover(&dir.0.join("plugins")).into_iter().next().unwrap();
    let runner = Runner::start(0, load(&found).unwrap(), Arc::clone(&services));

    let the_job = job("j1", vec![file(&server, "111", "111.m4b", &data)]);
    assert_eq!(services.answer(0, HostCall::SetSetting { key: "download".into(), value: serde_json::to_value(&the_job).unwrap() }), HostAnswer::Ok);
    runner.send(Event::Action { key: 'd', row: None });
    let done_line = format!("event {}", serde_json::to_string(&Event::Download(done("j1"))).unwrap());
    let end = Instant::now() + Duration::from_secs(10);
    while !logs.lock().unwrap().contains(&done_line) {
        assert!(Instant::now() < end, "the plugin never heard it was done: {:?}", logs.lock().unwrap());
        std::thread::sleep(Duration::from_millis(10));
    }
    let local = dir.0.join("plugin-data").join("fixture").join("downloads").join("j1").join("111.m4b");
    assert_eq!(services.answer(0, HostCall::LocalFile { job: "j1".into(), file: "111".into() }), HostAnswer::LocalFile(Some(local.clone())));
    assert_eq!(std::fs::read(&local).unwrap(), data);
    let HostAnswer::Downloads(status) = services.answer(0, HostCall::Downloads) else { panic!("not a list") };
    assert_eq!(status, [DownloadStatus { job: "j1".into(), state: DownloadState::Whole, done: 100_000, total: 100_000, waiting: false }]);
    assert_eq!(services.answer(0, HostCall::RemoveDownload { job: "j1".into() }), HostAnswer::Ok);
    assert!(!local.exists());
    assert_eq!(services.answer(0, HostCall::StopDownload { job: "j1".into() }), HostAnswer::Ok);
    // The plugin's headers never reach its log.
    assert!(!logs.lock().unwrap().iter().any(|l| l.contains("t0ken")), "{:?}", logs.lock().unwrap());
    runner.quit(Duration::from_secs(2));
}
