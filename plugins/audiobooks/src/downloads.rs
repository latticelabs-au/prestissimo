//! Downloaded books, through Prestissimo's download service: a book's audio files on this PC, so
//! it plays from disk instead of streaming. Its page and its listening session still come from
//! the server, which keeps the place, as for any book.
//!
//! - `D` on a book's page downloads it as one job (its id is the book's): each audio file by its
//!   inode number, from `/api/items/<book>/file/<ino>`, with the sign-in as a bearer token in its
//!   header. Each file's length in seconds is kept in the setting `lengths`, so a file replaced on
//!   the server since (another length) streams rather than playing the old one.
//! - What is on this PC comes from the service: its list at start, then its events. Progress
//!   changes the page's line and the small Downloads table, and the library's mark only when its
//!   step of ten per cent changes (`↓ 30%`), so a library of 5,000 books is sent at most ten
//!   times a download, never four times a second.
//! - A download refused as not signed in (the token ran out partway) is renewed and started
//!   again. Refused again before any bytes came with the renewed token, the plugin asks to sign
//!   in. Once bytes came, that token may run out in turn (a long download outlasts it), and it is
//!   renewed again. So it is when the refusal comes [`crate::Config::renew_again_after`] or more
//!   after the renewed token was handed over: the job may have waited in the service's queue
//!   behind another book until the token ran out.

use crate::abs::{AudioFile, Book, PlaybackSession};
use crate::screens::{tens, OnThisPc};
use crate::worker::{spawn, Question, Work, Worker};
use prestissimo_plugin::serde_json::{json, Map, Value};
use prestissimo_plugin::{DownloadEvent, DownloadFile, DownloadJob, DownloadState, DownloadStatus, TrackSpec};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The setting that keeps each downloaded file's length in seconds, by book id and ino.
pub const LENGTHS: &str = "lengths";
/// How far a kept length may be from the server's for the file on this PC to play.
const SAME_WITHIN: f64 = 1.0;

/// What of each book is on this PC, as the download service last said.
#[derive(Clone, Debug, Default)]
pub struct DownloadsView {
    jobs: HashMap<String, DownloadStatus>,
    /// The job ids by their book's title, made when first asked and kept until a job is added
    /// or removed (or the library changes): progress never sorts.
    order: std::cell::RefCell<Option<Vec<String>>>,
}

impl DownloadsView {
    pub fn new(list: Vec<DownloadStatus>) -> DownloadsView {
        DownloadsView { jobs: list.into_iter().map(|s| (s.job.clone(), s)).collect(), order: Default::default() }
    }

    /// Adds a stopped job with nothing on disk for each of `jobs` the service does not list, so a
    /// download that failed before it wrote anything still has its row to say why.
    pub fn with_missing<'a>(mut self, jobs: impl Iterator<Item = &'a String>) -> DownloadsView {
        for job in jobs {
            self.jobs.entry(job.clone()).or_insert_with(|| DownloadStatus { job: job.clone(), state: DownloadState::Partial, done: 0, total: 0, waiting: false });
        }
        self
    }

    /// What of book `id` is on this PC.
    pub fn here(&self, id: &str) -> OnThisPc {
        match self.jobs.get(id) {
            None => OnThisPc::Nothing,
            Some(s) => match s.state {
                DownloadState::Whole => OnThisPc::Whole,
                DownloadState::Partial if s.done == 0 => OnThisPc::Nothing,
                DownloadState::Partial => OnThisPc::Partial(s.done),
                DownloadState::Active => OnThisPc::Downloading { done: s.done, total: s.total, waiting: s.waiting },
                DownloadState::Waiting => OnThisPc::Waiting,
            },
        }
    }

    /// Bytes arrived for a job under way. True when its mark in the library changes: it was not
    /// shown as under way before, or its tens step is another one. Whether it waits on the
    /// server is the page's and the Downloads tab's, not the library's.
    pub fn progress(&mut self, job: &str, done: u64, total: u64, waiting: bool) -> bool {
        let before = self.jobs.insert(job.to_owned(), DownloadStatus { job: job.to_owned(), state: DownloadState::Active, done, total, waiting });
        if before.is_none() {
            self.forget_order();
        }
        before.is_none_or(|s| s.state != DownloadState::Active || tens(s.done, s.total) != tens(done, total))
    }

    /// Makes the order again the next time it is asked for: the jobs or the titles changed.
    pub fn forget_order(&self) {
        *self.order.borrow_mut() = None;
    }

    /// Every job the service has, as it last said, by `title_key` (made once per change of the
    /// jobs, not per progress).
    pub fn statuses(&self, title_key: impl Fn(&str) -> String) -> Vec<DownloadStatus> {
        let mut order = self.order.borrow_mut();
        let ids = order.get_or_insert_with(|| {
            let mut keyed: Vec<(String, &str)> = self.jobs.keys().map(|id| (title_key(id), id.as_str())).collect();
            keyed.sort();
            keyed.into_iter().map(|(_, id)| id.to_owned()).collect()
        });
        ids.iter().filter_map(|id| self.jobs.get(id).cloned()).collect()
    }

    /// The jobs under way or waiting.
    pub fn busy(&self) -> impl Iterator<Item = &str> {
        self.jobs.values().filter(|s| matches!(s.state, DownloadState::Active | DownloadState::Waiting)).map(|s| s.job.as_str())
    }
}

/// The ino in a track's content address (`/api/items/<id>/file/<ino>`).
pub fn ino_of(content_url: &str) -> Option<&str> {
    let path = content_url.split('?').next()?;
    let mut parts = path.split('/');
    parts.by_ref().find(|p| *p == "file")?;
    parts.next().filter(|s| !s.is_empty())
}

/// A file's name on this PC: its ino, with its own extension (or `m4b`).
pub fn local_name(file: &AudioFile) -> String {
    let extension = Path::new(&file.filename)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "m4b".into());
    format!("{}.{extension}", safe(&file.ino))
}

/// A name safe as a single path segment: letters, digits, `-` and `_` kept, the rest `_`. A
/// Windows device name (`CON`, `NUL`, `COM1` and the like) gets a `_` in front.
fn safe(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if s.is_empty() || s.chars().all(|c| c == '_') {
        return "_".into();
    }
    let upper = s.to_ascii_uppercase();
    let numbered = |stem: &str| upper.strip_prefix(stem).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit());
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT") {
        format!("_{s}")
    } else {
        s
    }
}

/// A book's download job: its audio files in play order, each from `url(ino)` with `token` as
/// its bearer token.
pub fn job(book: &Book, token: &str, url: impl Fn(&str) -> String) -> DownloadJob {
    let mut files: Vec<&AudioFile> = book.audio_files.iter().collect();
    files.sort_by_key(|f| f.index);
    let header = vec![("Authorization".to_owned(), format!("Bearer {token}"))];
    DownloadJob {
        id: book.summary.id.clone(),
        files: files.iter().map(|f| DownloadFile { id: f.ino.clone(), url: url(&f.ino), headers: header.clone(), size: (f.size > 0).then_some(f.size), name: local_name(f) }).collect(),
    }
}

/// The player service's tracks for a session: each from this PC when `local(ino)` gives the
/// file's path and the length kept for it (0 when none was kept), and that length is the
/// session's within a second (a file replaced on the server since streams); otherwise the
/// session's own address, `remote(index)`, which needs no token while the session is open. True
/// when any plays from this PC.
pub fn tracks(session: &PlaybackSession, local: impl Fn(&str) -> Option<(PathBuf, f64)>, remote: impl Fn(u32) -> String) -> (Vec<TrackSpec>, bool) {
    let mut from_disk = false;
    let tracks = session
        .audio_tracks
        .iter()
        .map(|t| {
            let path = ino_of(&t.content_url).and_then(&local).filter(|(_, kept)| *kept <= 0.0 || t.duration <= 0.0 || (kept - t.duration).abs() < SAME_WITHIN).map(|(path, _)| path);
            from_disk |= path.is_some();
            TrackSpec { source: path.map_or_else(|| remote(t.index), |p| p.to_string_lossy().into_owned()), start: t.start_offset, length: t.duration }
        })
        .collect();
    (tracks, from_disk)
}

/// Whether a download's failure is the server refusing its sign-in.
fn not_signed_in(message: &str) -> bool {
    message.contains("not signed in")
}

/// Why a download failed, from the service's sentence, to follow a colon: lower case, no full
/// stop, one clause.
fn reason(message: &str) -> String {
    if message.starts_with("The download stalled") {
        return "nothing came from the server for a while".to_owned();
    }
    let first = message.split(". ").next().unwrap_or(message).trim().trim_end_matches('.');
    let mut chars = first.chars();
    let text = match (chars.next(), chars.next()) {
        (Some(a), Some(b)) if a.is_uppercase() && !b.is_uppercase() => format!("{}{}", a.to_lowercase(), &first[a.len_utf8()..]),
        _ => first.to_owned(),
    };
    if text.is_empty() || text.chars().count() > 50 || text.contains("://") {
        "something went wrong".to_owned()
    } else {
        text
    }
}

/// The few words the Downloads tab shows after "failed:".
fn short_reason(why: &str) -> String {
    match why {
        "the server did not have the file" => "no file on the server".to_owned(),
        "this account may not have that file" => "not allowed".to_owned(),
        "nothing came from the server for a while" => "stalled".to_owned(),
        other => other.chars().take(25).collect(),
    }
}

/// The one sentence for a download that failed, within 80 columns: one that never began says so,
/// and one that was under way says it stopped.
fn failure_notice(title: Option<&str>, why: &str, bytes_came: bool) -> String {
    let (before, after) = if bytes_came { ("The download of ", " stopped: ") } else { ("Could not start downloading ", ": ") };
    let room = 80usize.saturating_sub(before.chars().count() + after.chars().count() + why.chars().count() + 1);
    let title = match title {
        Some(t) if t.chars().count() <= room => t.to_owned(),
        Some(t) if room >= 8 => format!("{}…", t.chars().take(room - 1).collect::<String>()),
        _ => "this book".to_owned(),
    };
    format!("{before}{title}{after}{why}.")
}

impl Worker {
    /// The service's list, again: after a job ended, stopped or went.
    pub(crate) fn refresh_downloads(&mut self) {
        self.downloads = DownloadsView::new(self.host.downloads()).with_missing(self.download_failed.keys());
    }

    /// The tracks to play a session with: from this PC for a book downloaded whole.
    pub(crate) fn tracks_for(&self, session: &PlaybackSession, remote: impl Fn(u32) -> String) -> (Vec<TrackSpec>, bool) {
        let book = session.item_id.as_str();
        if self.downloads.here(book) != OnThisPc::Whole {
            return tracks(session, |_| None, remote);
        }
        let kept = self.host.setting(LENGTHS).and_then(|v| v.get(book).cloned()).unwrap_or(Value::Null);
        tracks(session, |ino| self.host.local_file(book, ino).map(|path| (path, kept.get(ino).and_then(Value::as_f64).unwrap_or(0.0))), remote)
    }

    /// `D` on a book's page: one under way or waiting stops, and anything else starts or carries
    /// on. It never removes: a whole download has nothing for `D` to do, and `x` removes
    /// (asked first).
    pub(crate) fn download_key(&mut self, id: &str) {
        match self.downloads.here(id) {
            OnThisPc::Whole => {}
            OnThisPc::Downloading { .. } | OnThisPc::Waiting => self.host.stop_download(id),
            OnThisPc::Nothing | OnThisPc::Partial(_) => self.start_download(id),
        }
    }

    /// Reads the book and a token on a short thread, then hands the job to the service.
    fn start_download(&mut self, id: &str) {
        let Some(client) = self.client.clone() else { return };
        // A start by the user: its sign-in may be renewed again.
        self.renewed.remove(id);
        let (me, gen, id) = (self.me.clone(), self.client_gen, id.to_owned());
        spawn("audiobooks-download", move || {
            let ready = (|| -> anyhow::Result<Work> {
                let book = client.book(&id)?;
                if book.audio_files.is_empty() {
                    anyhow::bail!("This book has no audio to download.");
                }
                let token = client.access_token()?;
                let lengths = book.audio_files.iter().map(|f| (f.ino.clone(), f.duration)).collect();
                Ok(Work::DownloadReady { gen, job: job(&book, &token, |ino| client.file_url(&id, ino)), lengths })
            })();
            let _ = me.send(ready.unwrap_or_else(|error| Work::Failed { gen, error }));
        });
    }

    /// A job ready to go: each file's length kept, then the job handed to the service.
    pub(crate) fn download_ready(&mut self, job: DownloadJob, lengths: Vec<(String, f64)>) {
        let mut all = self.host.setting(LENGTHS).and_then(|v| if let Value::Object(map) = v { Some(map) } else { None }).unwrap_or_default();
        all.insert(job.id.clone(), Value::Object(lengths.into_iter().map(|(ino, secs)| (ino, json!(secs))).collect::<Map<String, Value>>()));
        self.host.set_setting(LENGTHS, Value::Object(all));
        self.start_job(job);
    }

    /// Hands a job to the service, kept to start it again should its sign-in run out.
    fn start_job(&mut self, job: DownloadJob) {
        let id = job.id.clone();
        self.download_failed.remove(&id);
        self.bytes_from.remove(&id);
        self.jobs.insert(id.clone(), job.clone());
        self.handed.insert(id.clone(), Instant::now());
        if let Err(message) = self.host.download(job) {
            self.host.notice(&message);
        }
        self.refresh_downloads();
        self.show_downloads(&id, true);
    }

    /// What the download service did.
    pub(crate) fn download_event(&mut self, event: DownloadEvent) {
        match event {
            DownloadEvent::Progress { job, done, total, waiting } => {
                self.arrived(&job, done);
                let seen = self.bytes_from.entry(job.clone()).or_insert((done, false));
                seen.1 |= done > seen.0;
                self.download_failed.remove(&job);
                let marked = self.downloads.progress(&job, done, total, waiting);
                self.show_downloads(&job, marked);
            }
            DownloadEvent::Done { job } | DownloadEvent::Stopped { job } => {
                self.renewed.remove(&job);
                self.bytes_from.remove(&job);
                self.download_failed.remove(&job);
                self.refresh_downloads();
                self.show_downloads(&job, true);
            }
            DownloadEvent::Failed { job, message } if not_signed_in(&message) => self.renew_download(&job),
            DownloadEvent::Failed { job, message } => {
                self.refresh_downloads();
                let bytes_came = self.bytes_from.remove(&job).is_some_and(|(_, grew)| grew);
                let title = self.library.as_ref().and_then(|l| l.book(&job)).map(|b| b.title.clone());
                let why = reason(&message);
                self.download_failed.insert(job.clone(), short_reason(&why));
                self.host.notice(&failure_notice(title.as_deref(), &why, bytes_came));
                self.show_downloads(&job, true);
            }
        }
    }

    /// Bytes heard of job `id` at `done`. For a job started again with a renewed token: the
    /// first progress after the renewal is where it started again (the service says it before it
    /// asks the server), and more than that came with the renewed token, which then worked.
    fn arrived(&mut self, id: &str, done: u64) {
        match self.renewed.get_mut(id) {
            Some(from @ None) => *from = Some(done),
            Some(Some(from)) if done > *from => {
                self.renewed.remove(id);
            }
            _ => {}
        }
    }

    /// A download refused as not signed in: the token renewed on a short thread and the job
    /// started again. Refused again before any bytes came with the renewed token: the sign-in.
    /// A renewed token that worked and ran out in turn (a long download) is renewed again, and
    /// so is one refused long after it was handed over: the job may have waited in the queue
    /// until it ran out.
    fn renew_download(&mut self, id: &str) {
        let refused = self.jobs.get(id).and_then(|j| j.files.first()).and_then(|f| f.headers.iter().find(|(name, _)| name == "Authorization")).and_then(|(_, v)| v.strip_prefix("Bearer ").map(str::to_owned));
        let (Some(client), Some(refused)) = (self.client.clone(), refused) else {
            self.refresh_downloads();
            return self.show_downloads(id, true);
        };
        let waited = self.handed.get(id).is_some_and(|at| at.elapsed() >= self.config.renew_again_after);
        if self.renewed.insert(id.to_owned(), None).is_some() && !waited {
            self.renewed.remove(id);
            self.refresh_downloads();
            return self.lost_sign_in("Sign in again.");
        }
        let (me, gen, id) = (self.me.clone(), self.client_gen, id.to_owned());
        spawn("audiobooks-download-sign-in", move || {
            let _ = me.send(match client.renewed_access_token(&refused) {
                Ok(token) => Work::DownloadRenewed { gen, job: id, token },
                Err(error) => Work::Failed { gen, error },
            });
        });
    }

    /// The job started again with a renewed token.
    pub(crate) fn download_renewed(&mut self, id: &str, token: &str) {
        let Some(mut job) = self.jobs.get(id).cloned() else { return };
        for file in &mut job.files {
            file.headers = vec![("Authorization".to_owned(), format!("Bearer {token}"))];
        }
        self.start_job(job);
    }

    /// Asks before removing a book's download.
    pub(crate) fn ask_remove(&mut self, id: &str) {
        if self.downloads.here(id) == OnThisPc::Nothing {
            return;
        }
        self.question = Some(Question::Remove(id.to_owned()));
        self.host.ask("remove", "Remove this book's download from this PC?");
    }

    /// Removes a book's download, answered yes. A book playing from its files stops first (its
    /// place reported by the rules); one that streams plays on.
    pub(crate) fn remove_download(&mut self, id: &str) {
        if self.playback.as_ref().is_some_and(|p| p.session.item_id == id && p.local) {
            self.finish_playback(false, false);
        }
        if let Err(message) = self.host.remove_download(id) {
            self.host.notice(&message);
        }
        self.jobs.remove(id);
        self.handed.remove(id);
        self.download_failed.remove(id);
        self.bytes_from.remove(id);
        if let Some(Value::Object(mut all)) = self.host.setting(LENGTHS) {
            if all.remove(id).is_some() {
                self.host.set_setting(LENGTHS, Value::Object(all));
            }
        }
        self.refresh_downloads();
        self.show();
    }

    /// Stops every download under way or waiting: signing out.
    pub(crate) fn stop_downloads(&mut self) {
        let busy: Vec<String> = self.downloads.busy().map(str::to_owned).collect();
        for job in busy {
            self.host.stop_download(&job);
        }
    }

    /// Shows what changed: the page of `job` when it is on screen, a screen of books when the
    /// book's mark changed (`marked`), and the Downloads tab for every step.
    fn show_downloads(&self, job: &str, marked: bool) {
        if self.page_of(job) || (marked && self.on_books()) || self.on_downloads() {
            self.show();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(index: u32, ino: &str, filename: &str, size: u64) -> AudioFile {
        AudioFile { index, ino: ino.into(), filename: filename.into(), duration: 60.0, mime_type: None, codec: None, size }
    }

    #[test]
    fn names_stay_inside_the_folder_and_inos_come_from_addresses() {
        assert_eq!(safe("../../evil"), "______evil");
        assert_eq!(local_name(&audio(1, "../9", "track.exe!!", 1)), "___9.m4b", "odd extensions become m4b");
        assert_eq!(local_name(&audio(1, "111", "Part 1.MP3", 1)), "111.mp3");
        for (name, kept) in [("CON", "_CON"), ("nul", "_nul"), ("Com1", "_Com1"), ("LPT9", "_LPT9"), ("aux", "_aux"), ("CONSOLE", "CONSOLE"), ("COM10", "COM10")] {
            assert_eq!(safe(name), kept);
        }
        assert_eq!(ino_of("/api/items/li-1/file/12345"), Some("12345"));
        assert_eq!(ino_of("/api/items/li-1/file/12345?token=x"), Some("12345"));
        assert_eq!(ino_of("/public/session/s/track/1"), None);
        assert!(not_signed_in("The server answered 401: not signed in."));
        assert!(!not_signed_in("The server answered 404: not found."));
    }

    #[test]
    fn the_view_reads_the_services_list() {
        let status = |job: &str, state, done| DownloadStatus { job: job.into(), state, done, total: 100, waiting: false };
        let mut view = DownloadsView::new(vec![status("a", DownloadState::Whole, 100), status("b", DownloadState::Partial, 40), status("c", DownloadState::Partial, 0), status("d", DownloadState::Waiting, 0)]);
        assert_eq!(view.here("a"), OnThisPc::Whole);
        assert_eq!(view.here("b"), OnThisPc::Partial(40));
        assert_eq!(view.here("c"), OnThisPc::Nothing, "nothing arrived yet");
        assert_eq!(view.here("e"), OnThisPc::Nothing);
        assert!(view.progress("d", 10, 100, false), "waiting, then under way: its mark changes");
        assert!(!view.progress("d", 19, 100, false), "under way still, in the same step of ten: only its bytes");
        assert!(view.progress("d", 20, 100, false), "the next step of ten changes the mark");
        assert!(!view.progress("d", 20, 100, true), "waiting on the server is not the library's");
        assert_eq!(view.here("d"), OnThisPc::Downloading { done: 20, total: 100, waiting: true });
        assert_eq!(view.busy().collect::<Vec<_>>(), ["d"]);
    }
}
