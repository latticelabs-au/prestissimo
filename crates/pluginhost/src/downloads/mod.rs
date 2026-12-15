//! The download service: a plugin's files fetched over HTTP into its own downloads folder, as
//! jobs. Moved from the Audiobooks plugin as it was before it was a DLL plugin (its downloads and
//! its worker's queue) and its Audiobookshelf client (one file over HTTP).
//!
//! - One job at a time per plugin, on a thread of its own; the plugin's other jobs wait, in
//!   order. A job's files share one connection ([`fetch::agent`], made once per job).
//! - Each file resumes where an earlier try left off, while the server's file is the same
//!   version (see [`fetch`]). A job is whole once its `job.json` is written, last (see [`store`]).
//! - Progress goes to the plugin at most four times a second, and at the end of each file. Its
//!   total counts a file without a size given at the size its server gives. Then
//!   [`DownloadEvent::Done`], [`DownloadEvent::Stopped`] (the plugin stopped it) or
//!   [`DownloadEvent::Failed`] with one sentence that never names an address.
//! - A job with nothing arriving for [`STALL_AFTER`] has stalled (a connection that died without
//!   closing, after sleep or a network change): it is let go, fails, and can be started again. A
//!   working download reports at least once a minute (each read waits at most that long). The
//!   watchdog wakes only while a job runs, at most once per limit.
//! - Removing a job waits up to 2 seconds for a file of it that is still open: a book stopped just
//!   before its download goes may be closing on the player service's own thread.
//! - A stopped download never touches the disk again: not even to trim its partial file. Its
//!   thread may still be waiting on the network; when the answer comes, it writes nothing. A
//!   job stopped and started again at once never has two threads writing its files: each thread
//!   holds them but while it waits on the network ([`fetch::Hold`]), so the new one waits only
//!   for a write the old one has under way, never for its network.
//!
//! Each plugin has its own [`Downloads`], rooted in its data folder. The plugin's number names it
//! in the events and keeps its queue.

mod fetch;
mod store;

use prestissimo_plugin::{DownloadEvent, DownloadJob, DownloadState, DownloadStatus};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use store::{LocalJob, Store};

/// A download with nothing arriving for this long has stalled, and is let go.
pub const STALL_AFTER: Duration = Duration::from_secs(90);

/// Progress goes to the plugin at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// One plugin's downloads. See the module's documentation.
pub struct Downloads {
    shared: Arc<Shared>,
}

struct Shared {
    store: Store,
    /// Called with the state locked, so a plugin never hears of a job after it was stopped. It
    /// must return at once and never call the service.
    events: Box<dyn Fn(usize, DownloadEvent) + Send + Sync>,
    stall_after: Duration,
    /// How long removing a job waits for a file of it still open elsewhere.
    in_use_wait: Duration,
    state: Mutex<State>,
    /// Each whole job's files, read once and dropped whenever the job changes here.
    local: Mutex<HashMap<String, Arc<LocalJob>>>,
    /// Each job's lock on its files on disk, by its id, shared by every thread that fetches it
    /// and by removing it (see [`fetch::Hold`]).
    files: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

#[derive(Default)]
struct State {
    queues: HashMap<usize, Queue>,
    /// Tells a job's thread from those of jobs stopped earlier.
    serial: u64,
}

#[derive(Default)]
struct Queue {
    active: Option<Active>,
    waiting: VecDeque<DownloadJob>,
}

/// The job being fetched.
struct Active {
    job: String,
    serial: u64,
    /// Its whole size, when every file's is known.
    total: u64,
    stop: Arc<AtomicBool>,
    progress: Arc<Progress>,
}

/// How far a job has come, written by its thread.
struct Progress {
    done: AtomicU64,
    total: AtomicU64,
    /// Milliseconds since `since` when bytes last arrived, or the job last asked the server.
    heard: AtomicU64,
    since: Instant,
}

impl Progress {
    fn new(total: u64) -> Progress {
        Progress { done: AtomicU64::new(0), total: AtomicU64::new(total), heard: AtomicU64::new(0), since: Instant::now() }
    }

    fn note(&self) {
        self.heard.store(self.since.elapsed().as_millis() as u64, Ordering::Release);
    }

    fn heard(&self) -> Instant {
        self.since + Duration::from_millis(self.heard.load(Ordering::Acquire))
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn total_of(job: &DownloadJob) -> u64 {
    job.files.iter().fold(0, |sum, f| sum.saturating_add(f.size.unwrap_or(0)))
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn forget_local(&self, job: &str) {
        lock(&self.local).remove(job);
    }

    /// Job `job`'s lock on its files on disk.
    fn files(&self, job: &str) -> Arc<Mutex<()>> {
        Arc::clone(lock(&self.files).entry(job.to_owned()).or_default())
    }

    /// Whether `serial` is plugin `plugin`'s job still being fetched.
    fn current(st: &State, plugin: usize, serial: u64) -> bool {
        st.queues.get(&plugin).and_then(|q| q.active.as_ref()).is_some_and(|a| a.serial == serial)
    }

    /// Starts plugin `plugin`'s next waiting job, when none runs. Called with the state locked.
    fn next(self: &Arc<Self>, st: &mut State, plugin: usize) {
        let queue = st.queues.entry(plugin).or_default();
        if queue.active.is_some() {
            return;
        }
        let Some(job) = queue.waiting.pop_front() else { return };
        st.serial += 1;
        let serial = st.serial;
        let total = total_of(&job);
        let stop = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Progress::new(total));
        self.forget_local(&job.id);
        st.queues.entry(plugin).or_default().active = Some(Active { job: job.id.clone(), serial, total, stop: Arc::clone(&stop), progress: Arc::clone(&progress) });
        let (alive, watched) = channel::<()>();
        let shared = Arc::clone(self);
        let files = self.files(&job.id);
        let started = std::thread::Builder::new().name("plugin-download".into()).spawn(move || {
            let result = shared.run(plugin, serial, &job, &stop, &progress, &files);
            // Its watchdog rests once the job is over.
            drop(alive);
            shared.finished(plugin, serial, &job.id, result);
        });
        if let Err(e) = started {
            let job = st.queues.entry(plugin).or_default().active.take().map(|a| a.job).unwrap_or_default();
            (self.events)(plugin, DownloadEvent::Failed { job, message: format!("Prestissimo could not start the download: {e}.") });
            return self.next(st, plugin);
        }
        let shared = Arc::clone(self);
        let _ = std::thread::Builder::new().name("plugin-download-watch".into()).spawn(move || shared.watch(plugin, serial, watched));
    }

    /// Fetches one job's files, on its own thread, with one connection for them all, holding the
    /// job's `files` but while it waits on the network.
    fn run(&self, plugin: usize, serial: u64, job: &DownloadJob, stop: &AtomicBool, progress: &Progress, files: &Mutex<()>) -> Result<bool, String> {
        let agent = fetch::agent();
        // Before anything is read or written: a thread of this job stopped meanwhile may be in
        // the middle of a write.
        let mut hold = fetch::Hold::new(files);
        let stopped = || stop.load(Ordering::Acquire);
        let mut last: Option<(Instant, u64, u64)> = None;
        // The first, then at most one each PROGRESS_EVERY, and the end of each file at once:
        // never once a read, whatever the sizes known.
        let mut report = |done: u64, total: u64, end: bool| -> bool {
            if stopped() {
                return false;
            }
            progress.note();
            progress.done.store(done, Ordering::Release);
            progress.total.store(total, Ordering::Release);
            let due = match last {
                None => true,
                Some((at, d, t)) => (d, t) != (done, total) && (end || at.elapsed() >= PROGRESS_EVERY),
            };
            if due {
                last = Some((Instant::now(), done, total));
                let st = self.lock();
                if Self::current(&st, plugin, serial) {
                    (self.events)(plugin, DownloadEvent::Progress { job: job.id.clone(), done, total });
                }
            }
            !stopped()
        };
        let mut fetch_one = |file: &prestissimo_plugin::DownloadFile, dest: &std::path::Path, on_bytes: &mut dyn FnMut(u64, Option<u64>) -> bool| fetch::fetch(&agent, file, dest, &mut hold, on_bytes);
        self.store.download(job, &stopped, &mut report, &mut fetch_one)
    }

    /// A job's thread is done: what became of it goes to the plugin, and the next job starts.
    /// Nothing is said of a job stopped or let go meanwhile.
    fn finished(self: &Arc<Self>, plugin: usize, serial: u64, job: &str, result: Result<bool, String>) {
        let mut st = self.lock();
        if !Self::current(&st, plugin, serial) {
            return;
        }
        if let Some(queue) = st.queues.get_mut(&plugin) {
            queue.active = None;
        }
        self.forget_local(job);
        let event = match result {
            Ok(true) => DownloadEvent::Done { job: job.to_owned() },
            Ok(false) => DownloadEvent::Stopped { job: job.to_owned() },
            Err(message) => DownloadEvent::Failed { job: job.to_owned(), message },
        };
        (self.events)(plugin, event);
        self.next(&mut st, plugin);
    }

    /// Lets a job go when nothing arrives for the stall limit. Wakes at each deadline while the
    /// job runs, and ends with it.
    fn watch(self: &Arc<Self>, plugin: usize, serial: u64, alive: Receiver<()>) {
        loop {
            let deadline = {
                let st = self.lock();
                let Some(active) = st.queues.get(&plugin).and_then(|q| q.active.as_ref()).filter(|a| a.serial == serial) else { return };
                active.progress.heard() + self.stall_after
            };
            match alive.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Err(RecvTimeoutError::Timeout) if Instant::now() >= deadline => {
                    let mut st = self.lock();
                    let Some(queue) = st.queues.get_mut(&plugin) else { return };
                    let Some(active) = queue.active.take_if(|a| a.serial == serial && a.progress.heard() + self.stall_after <= Instant::now()) else { continue };
                    active.stop.store(true, Ordering::Release);
                    let secs = self.stall_after.as_secs().max(1);
                    let message = format!("The download stalled: nothing arrived for {secs} second{}. Start it again to carry on.", if secs == 1 { "" } else { "s" });
                    (self.events)(plugin, DownloadEvent::Failed { job: active.job, message });
                    self.next(&mut st, plugin);
                    return;
                }
                Err(RecvTimeoutError::Timeout) | Ok(()) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

impl Downloads {
    /// The downloads of a plugin, in `root` (Prestissimo gives each plugin
    /// `%APPDATA%\prestissimo\plugin-data\<id>\downloads`). `events` hears what becomes of each
    /// job, with the plugin's number; it is called with the service's state locked, so it must
    /// return at once and never call the service.
    pub fn new(root: PathBuf, events: impl Fn(usize, DownloadEvent) + Send + Sync + 'static) -> Downloads {
        let shared = Shared {
            store: Store::at(root),
            events: Box::new(events),
            stall_after: STALL_AFTER,
            in_use_wait: store::IN_USE_WAIT,
            state: Mutex::new(State::default()),
            local: Mutex::new(HashMap::new()),
            files: Mutex::new(HashMap::new()),
        };
        Downloads { shared: Arc::new(shared) }
    }

    /// Lets a job go after `limit` with nothing arriving rather than [`STALL_AFTER`], for tests.
    pub fn stall_after(mut self, limit: Duration) -> Downloads {
        match Arc::get_mut(&mut self.shared) {
            Some(shared) => shared.stall_after = limit,
            None => unreachable!("no job runs before the service is built"),
        }
        self
    }

    /// Waits up to `limit` for a file still open elsewhere when removing a job, rather than 2
    /// seconds, for tests.
    pub fn in_use_wait(mut self, limit: Duration) -> Downloads {
        match Arc::get_mut(&mut self.shared) {
            Some(shared) => shared.in_use_wait = limit,
            None => unreachable!("no job runs before the service is built"),
        }
        self
    }

    /// Starts a job for plugin `plugin`, or queues it behind the plugin's job under way. A job
    /// already under way or waiting is left as it is. Files already whole on disk are not
    /// fetched again.
    pub fn start(&self, plugin: usize, job: DownloadJob) {
        let mut st = self.shared.lock();
        let queue = st.queues.entry(plugin).or_default();
        if queue.active.as_ref().is_some_and(|a| a.job == job.id) || queue.waiting.iter().any(|w| w.id == job.id) {
            return;
        }
        queue.waiting.push_back(job);
        self.shared.next(&mut st, plugin);
    }

    /// Stops a job of plugin `plugin`, under way or waiting: it hears
    /// [`DownloadEvent::Stopped`], and what arrived stays, to carry on or remove. Its thread
    /// writes nothing more, and the next job starts.
    pub fn stop(&self, plugin: usize, job: &str) {
        let mut st = self.shared.lock();
        let Some(queue) = st.queues.get_mut(&plugin) else { return };
        let before = queue.waiting.len();
        queue.waiting.retain(|w| w.id != job);
        let mut stopped = queue.waiting.len() != before;
        if let Some(active) = queue.active.take_if(|a| a.job == job) {
            active.stop.store(true, Ordering::Release);
            stopped = true;
        }
        if stopped {
            (self.shared.events)(plugin, DownloadEvent::Stopped { job: job.to_owned() });
            self.shared.next(&mut st, plugin);
        }
    }

    /// Stops every job of plugin `plugin` without a word: it has stopped, or quit.
    pub fn stop_all(&self, plugin: usize) {
        let mut st = self.shared.lock();
        if let Some(queue) = st.queues.get_mut(&plugin) {
            queue.waiting.clear();
            if let Some(active) = queue.active.take() {
                active.stop.store(true, Ordering::Release);
            }
        }
    }

    /// Removes a job's files, whole or not, stopping it first if it is under way or waiting
    /// (without a word: the plugin asked). A file of it still open elsewhere (a player closing on
    /// a thread of its own) is waited for, up to 2 seconds, on the plugin's thread.
    pub fn remove(&self, plugin: usize, job: &str) -> Result<(), String> {
        {
            let mut st = self.shared.lock();
            if let Some(queue) = st.queues.get_mut(&plugin) {
                queue.waiting.retain(|w| w.id != job);
                let active = queue.active.take_if(|a| a.job == job);
                if let Some(active) = active {
                    active.stop.store(true, Ordering::Release);
                    self.shared.next(&mut st, plugin);
                }
            }
        }
        self.shared.forget_local(job);
        // Once a write of the job's thread under way is done: stopped, it writes nothing more.
        let files = self.shared.files(job);
        let _held = lock(&files);
        self.shared.store.remove(job, self.shared.in_use_wait).map_err(|e| format!("The download could not be removed: {e}"))
    }

    /// Plugin `plugin`'s jobs: the one under way, those waiting, and those on disk, whole or
    /// partly downloaded. One listing of each job's folder. Ordered by the job's id.
    pub fn status(&self, plugin: usize) -> Vec<DownloadStatus> {
        let found = self.shared.store.scan();
        let mut list: HashMap<String, DownloadStatus> = HashMap::new();
        for (job, bytes) in found.whole {
            list.insert(job.clone(), DownloadStatus { job, state: DownloadState::Whole, done: bytes, total: bytes });
        }
        for (job, (bytes, total)) in found.partial {
            list.insert(job.clone(), DownloadStatus { job, state: DownloadState::Partial, done: bytes, total: total.max(bytes) });
        }
        let st = self.shared.lock();
        if let Some(queue) = st.queues.get(&plugin) {
            for waiting in &queue.waiting {
                let done = list.get(&waiting.id).map_or(0, |s| s.done);
                list.insert(waiting.id.clone(), DownloadStatus { job: waiting.id.clone(), state: DownloadState::Waiting, done, total: total_of(waiting) });
            }
            if let Some(active) = &queue.active {
                let done = active.progress.done.load(Ordering::Acquire);
                let total = active.progress.total.load(Ordering::Acquire).max(active.total);
                list.insert(active.job.clone(), DownloadStatus { job: active.job.clone(), state: DownloadState::Active, done, total });
            }
        }
        let mut list: Vec<DownloadStatus> = list.into_values().collect();
        list.sort_by(|a, b| a.job.cmp(&b.job));
        list
    }

    /// The path of file `file` of job `job` when the job is wholly on disk and the file is there
    /// at its size. The job's list of files is read once and kept until the job changes here, so
    /// resolving a job's 500 files is one look at each file.
    pub fn local_file(&self, plugin: usize, job: &str, file: &str) -> Option<PathBuf> {
        {
            let st = self.shared.lock();
            let busy = st.queues.get(&plugin).is_some_and(|q| q.active.as_ref().is_some_and(|a| a.job == job) || q.waiting.iter().any(|w| w.id == job));
            if busy {
                return None;
            }
        }
        let cached = lock(&self.shared.local).get(job).cloned();
        let local = match cached {
            Some(local) => local,
            None => {
                let local = Arc::new(self.shared.store.local_job(job)?);
                lock(&self.shared.local).insert(job.to_owned(), Arc::clone(&local));
                local
            }
        };
        local.file(file)
    }
}

impl Drop for Downloads {
    /// Every job stops without a word: none writes again.
    fn drop(&mut self) {
        let mut st = self.shared.lock();
        for queue in st.queues.values_mut() {
            queue.waiting.clear();
            if let Some(active) = queue.active.take() {
                active.stop.store(true, Ordering::Release);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prestissimo_plugin::DownloadFile;

    /// A job started again while a thread of it stopped earlier is in the middle of a write (here,
    /// the test holding the job's files) reads, trims and writes nothing until that write is done.
    #[test]
    fn a_job_touches_nothing_while_another_thread_of_it_writes() {
        let root = std::env::temp_dir().join(format!("prestissimo-downloads-hold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (tx, heard) = channel();
        let tx = Mutex::new(tx);
        let downloads = Downloads::new(root.clone(), move |_, event| {
            let _ = lock(&tx).send(event);
        });
        let files = downloads.shared.files("j1");
        let writing = lock(&files);
        // Nothing listens there: once the job may go on, it asks and fails.
        let file = DownloadFile { id: "a".into(), url: "http://127.0.0.1:9/a".into(), headers: Vec::new(), size: Some(10), name: "a.m4b".into() };
        downloads.start(0, DownloadJob { id: "j1".into(), files: vec![file] });
        std::thread::sleep(Duration::from_millis(300));
        assert!(!root.join("j1").exists(), "the job wrote while another thread of it held its files");
        assert!(heard.try_recv().is_err(), "nor did it ask the server");
        drop(writing);
        let ended = loop {
            match heard.recv_timeout(Duration::from_secs(30)) {
                Ok(DownloadEvent::Progress { .. }) => {}
                other => break other,
            }
        };
        assert!(matches!(ended, Ok(DownloadEvent::Failed { .. })), "{ended:?}");
        assert!(root.join("j1").join("job.txt").exists(), "it went on once the files were free");
        drop(downloads);
        let _ = std::fs::remove_dir_all(&root);
    }
}
