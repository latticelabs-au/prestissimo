//! Jobs on disk: one folder per job under the plugin's downloads folder, the files in it, and
//! what makes a job whole. Moved from the Audiobooks plugin's downloads, before it was a DLL
//! plugin.
//!
//! A job's folder is `<root>\<job>` (its id made safe as one folder name, and one to one: see
//! [`folder_name`]). It holds the job's
//! files under their names (made safe too), `job.txt` (the job's id and its total bytes, written
//! as the download starts, so a job left unfinished is known after a restart) and `job.json`,
//! written last: a folder without it, or with a file of the wrong size, is an unfinished download
//! and gives no file to play.
//!
//! Nothing here writes once the download is stopped: each write is preceded by a check.

use super::fetch;
use prestissimo_plugin::{DownloadFile, DownloadJob};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Written last: the job is whole when every file it names is there at its size.
const MANIFEST: &str = "job.json";
/// The job's id and total bytes, written as the download starts.
const STARTED: &str = "job.txt";

/// How long removing a job waits for a file of it that is still open: the player service closes
/// a player on a thread of its own, so a book stopped just before its download goes may hold its
/// file a moment longer (Media Foundation opens a file it plays without sharing its removal).
pub(crate) const IN_USE_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub id: String,
    pub files: Vec<LocalFile>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct LocalFile {
    /// The plugin's id for the file.
    pub id: String,
    /// Its name in the job's folder.
    pub name: String,
    pub size: u64,
}

/// What the downloads folder holds.
#[derive(Debug, Default)]
pub(crate) struct Found {
    /// Jobs downloaded whole, with their bytes.
    pub whole: HashMap<String, u64>,
    /// Jobs partly downloaded: the bytes they hold here, and their total when known (0 when not).
    pub partial: HashMap<String, (u64, u64)>,
}

/// A job downloaded whole: its folder and its files, read once.
pub(crate) struct LocalJob {
    folder: PathBuf,
    files: HashMap<String, LocalFile>,
}

impl LocalJob {
    /// The path of one of the job's files, while it is there at its size: one look at that file.
    pub fn file(&self, id: &str) -> Option<PathBuf> {
        let file = self.files.get(id)?;
        let path = self.folder.join(&file.name);
        (std::fs::metadata(&path).ok()?.len() == file.size).then_some(path)
    }
}

/// One plugin's downloads folder.
#[derive(Clone, Debug)]
pub(crate) struct Store {
    root: PathBuf,
}

fn read_manifest(folder: &Path) -> Option<Manifest> {
    serde_json::from_str(&std::fs::read_to_string(folder.join(MANIFEST)).ok()?).ok()
}

/// The size of each file in a folder, from one listing of it (no file is opened).
fn sizes(folder: &Path) -> HashMap<String, u64> {
    let Ok(entries) = std::fs::read_dir(folder) else { return HashMap::new() };
    entries.flatten().filter_map(|e| Some((e.file_name().into_string().ok()?, e.metadata().ok()?.len()))).collect()
}

/// Whether every file a manifest names is in the folder at its size.
fn whole(manifest: &Manifest, sizes: &HashMap<String, u64>) -> bool {
    manifest.files.iter().all(|f| sizes.get(&f.name) == Some(&f.size))
}

/// The bytes of a job's files in a folder's listing: what the store keeps about it left out.
fn held(sizes: &HashMap<String, u64>) -> u64 {
    sizes.iter().filter(|(name, _)| !kept_by_store(name)).map(|(_, len)| len).sum()
}

/// The store's own files: the job's two files, resume notes and files on their way to a name.
fn kept_by_store(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == MANIFEST || lower == STARTED || lower.ends_with(".note") || lower.ends_with(".tmp")
}

/// What `job.txt` holds: the job's id, and its total bytes when known.
fn started(folder: &Path) -> Option<(String, u64)> {
    let text = std::fs::read_to_string(folder.join(STARTED)).ok()?;
    let mut lines = text.lines();
    let id = lines.next()?.trim().to_owned();
    let total = lines.next().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
    Some((id, total))
}

impl Store {
    pub fn at(root: PathBuf) -> Store {
        Store { root }
    }

    pub fn folder(&self, job: &str) -> PathBuf {
        self.root.join(folder_name(job))
    }

    /// A job's manifest when it is downloaded whole: every file there at its size.
    fn manifest(&self, job: &str) -> Option<Manifest> {
        let folder = self.folder(job);
        let manifest = read_manifest(&folder)?;
        (manifest.id == job && whole(&manifest, &sizes(&folder))).then_some(manifest)
    }

    /// The jobs downloaded whole, and those partly downloaded. One listing of each job's folder.
    pub fn scan(&self) -> Found {
        let mut found = Found::default();
        let Ok(entries) = std::fs::read_dir(&self.root) else { return found };
        for entry in entries.flatten() {
            let folder = entry.path();
            let sizes = sizes(&folder);
            if let Some(m) = read_manifest(&folder).filter(|m| self.folder(&m.id) == folder && whole(m, &sizes)) {
                found.whole.insert(m.id, m.files.iter().map(|f| f.size).sum());
                continue;
            }
            let Some((id, total)) = started(&folder) else { continue };
            let bytes = held(&sizes);
            if bytes > 0 && self.folder(&id) == folder {
                found.partial.insert(id, (bytes, total));
            }
        }
        found
    }

    /// A job's files, None unless it is downloaded whole. Reads its manifest and lists its folder
    /// once, however many files it has.
    pub fn local_job(&self, job: &str) -> Option<LocalJob> {
        let manifest = self.manifest(job)?;
        Some(LocalJob { folder: self.folder(job), files: manifest.files.into_iter().map(|f| (f.id.clone(), f)).collect() })
    }

    /// Removes a job's folder, finished or not. A file still open elsewhere is waited for, up to
    /// `wait`.
    pub fn remove(&self, job: &str, wait: Duration) -> std::io::Result<()> {
        let deadline = Instant::now() + wait;
        loop {
            match std::fs::remove_dir_all(self.folder(job)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) if in_use(&e) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                other => return other,
            }
        }
    }

    /// Downloads a job's files (blocking), resuming what an earlier try left, each with `fetch`.
    /// `stopped` is asked before every write; `progress` gets the bytes done, the job's total as
    /// far as it is known, and whether a file (or the job) has just ended, and returns false once
    /// stopped. A file without a size given counts at the size its server gives, once it answers;
    /// one that the job's `job.json` notes, and that is there at the size noted, came whole
    /// before and is not fetched again. True once the job is downloaded whole, false when stopped. An error is one sentence that
    /// never names an address.
    pub fn download(
        &self,
        job: &DownloadJob,
        stopped: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(u64, u64, bool) -> bool,
        fetch: &mut dyn FnMut(&DownloadFile, &Path, &mut dyn FnMut(u64, Option<u64>) -> bool) -> Result<bool, String>,
    ) -> Result<bool, String> {
        if job.files.is_empty() {
            return Err("The download has no files.".into());
        }
        let names: Vec<String> = job.files.iter().map(|f| safe_file_name(&f.name)).collect();
        let unique: HashSet<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
        if unique.len() != names.len() {
            return Err("Two files of the download have the same name on disk.".into());
        }
        let folder = self.folder(&job.id);
        // Each file's size: the one given, or else the one the job's `job.json` notes when the
        // file is there at it, so a file without a size given that came whole is not fetched again.
        let noted: HashMap<String, LocalFile> = read_manifest(&folder).filter(|m| m.id == job.id).map(|m| m.files.into_iter().map(|f| (f.id.clone(), f)).collect()).unwrap_or_default();
        let known: Vec<Option<u64>> = job
            .files
            .iter()
            .zip(&names)
            .map(|(file, name)| {
                file.size.or_else(|| {
                    let note = noted.get(&file.id).filter(|f| &f.name == name)?;
                    (std::fs::metadata(folder.join(name)).ok()?.len() == note.size).then_some(note.size)
                })
            })
            .collect();
        let total: u64 = known.iter().fold(0, |sum, size| sum.saturating_add(size.unwrap_or(0)));
        // Stopped before it began: nothing is written.
        if stopped() {
            return Ok(false);
        }
        let disk = |e: std::io::Error| format!("The download could not be written to disk: {e}");
        std::fs::create_dir_all(&folder).map_err(disk)?;
        std::fs::write(folder.join(STARTED), format!("{}\n{total}\n", job.id)).map_err(disk)?;
        // The bytes of the files done, and the sizes given of the files after the one under way.
        let mut before = 0;
        let mut after = total;
        let mut local = Vec::with_capacity(job.files.len());
        for ((file, name), known) in job.files.iter().zip(names).zip(known) {
            after = after.saturating_sub(known.unwrap_or(0));
            let dest = folder.join(&name);
            let have = std::fs::metadata(&dest).map(|m| m.len()).ok();
            let fetched = known.is_none() || have != known;
            if fetched {
                // This file counts at its size given, or else at the size its server gives.
                let mut on_bytes = |done: u64, server: Option<u64>| {
                    let size = known.or(server).unwrap_or(0).max(done);
                    progress(before + done, before.saturating_add(size).saturating_add(after), false)
                };
                if !fetch(file, &dest, &mut on_bytes)? {
                    return Ok(false);
                }
                let got = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
                if file.size.is_some_and(|size| got != size) {
                    if stopped() {
                        return Ok(false);
                    }
                    let _ = std::fs::remove_file(&dest);
                    return Err("A file of the download arrived with the wrong size. Try the download again.".into());
                }
            }
            let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
            before += known.unwrap_or(size);
            local.push(LocalFile { id: file.id.clone(), name, size });
            // The end of each file fetched is said at once. Stopped meanwhile, the files stay
            // for a later try.
            if fetched && !progress(before, before.saturating_add(after), true) {
                return Ok(false);
            }
        }
        // Stopped meanwhile: the files stay for a later try, and the job is not marked whole.
        if !progress(before, before, true) {
            return Ok(false);
        }
        // Written last, through a temporary name and on disk before it takes its name: a folder
        // without it never counts as whole.
        let manifest = Manifest { id: job.id.clone(), files: local };
        let temporary = folder.join(format!("{MANIFEST}.tmp"));
        let text = serde_json::to_string_pretty(&manifest).map_err(|e| format!("The download could not be noted: {e}"))?;
        fetch::write_synced(&temporary, text.as_bytes()).map_err(disk)?;
        if stopped() {
            let _ = std::fs::remove_file(&temporary);
            return Ok(false);
        }
        fetch::replace_file(&temporary, &folder.join(MANIFEST)).map_err(disk)?;
        Ok(true)
    }
}

/// Whether a file could not be removed because it is open elsewhere: Windows refuses to remove a
/// file opened without sharing its removal (a sharing or lock violation), and a folder whose
/// removed file another handle still holds is not empty yet (access denied, or not empty).
fn in_use(e: &std::io::Error) -> bool {
    // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION, ERROR_DIR_NOT_EMPTY.
    matches!(e.raw_os_error(), Some(5 | 32 | 33 | 145))
}

/// A name safe as a single path segment: letters, digits, `-` and `_` kept, the rest `_`. A
/// Windows device name (`CON`, `NUL`, `COM1` and the like, which name the device even with an
/// extension) gets a `_` in front.
pub(crate) fn safe(name: &str) -> String {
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

/// A job's folder name, one to one with its id. An id that is a [`safe`] name already, with no
/// capital letters, is its own folder name (an Audiobookshelf book's id is). Any other is made
/// safe, with a fingerprint of the whole id after a dot: `ep.1` and `ep 1` would both be `ep_1`,
/// and Windows takes `Ep1` and `ep1` for one name. A name kept as it is never holds a dot, so it
/// never meets one with a fingerprint.
pub(crate) fn folder_name(job: &str) -> String {
    let name = safe(job);
    if name == job && !job.bytes().any(|b| b.is_ascii_uppercase()) {
        return name;
    }
    format!("{name}.{:016x}", fingerprint(job))
}

/// FNV-1a over the id's bytes: the same on every PC and in every version, as a folder name must
/// stay (the standard library's hasher may change).
fn fingerprint(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// A file's name on disk: its stem made [`safe`], and its extension, in lower case, when it is
/// one to eight letters and digits. A name the store keeps for itself gets a `_` in front.
pub(crate) fn safe_file_name(name: &str) -> String {
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && (1..=8).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()) => (stem, Some(ext.to_ascii_lowercase())),
        _ => (name, None),
    };
    let name = match extension {
        Some(ext) => format!("{}.{ext}", safe(stem)),
        None => safe(stem),
    };
    if kept_by_store(&name) || name.to_ascii_lowercase().ends_with(".part") {
        format!("_{name}")
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_inside_the_folder_and_never_name_a_device() {
        assert_eq!(safe("../../evil"), "______evil");
        for (name, kept) in [("CON", "_CON"), ("nul", "_nul"), ("Com1", "_Com1"), ("LPT9", "_LPT9"), ("aux", "_aux"), ("CONSOLE", "CONSOLE"), ("COM10", "COM10")] {
            assert_eq!(safe(name), kept);
        }
        assert_eq!(safe(""), "_");
        assert_eq!(safe_file_name("Part 1.MP3"), "Part_1.mp3");
        assert_eq!(safe_file_name("../9"), "___9");
        assert_eq!(safe_file_name("track.exe!!"), "track_exe__", "an odd extension is part of the name");
        assert_eq!(safe_file_name("CON.m4b"), "_CON.m4b");
        assert_eq!(safe_file_name(".hidden"), "_hidden");
        for own in ["job.json", "JOB.TXT", "a.part", "a.note", "a.tmp"] {
            assert!(safe_file_name(own).starts_with('_'), "{own}");
        }
    }

    #[test]
    fn every_job_id_has_a_folder_of_its_own() {
        // Ids that are safe names already keep them, as an Audiobookshelf book's do.
        for id in ["li_8gch9ve09orgn4fdz8", "e3b0c442-98fc-1c14-9afb-4c8996fb9242", "li-00001"] {
            assert_eq!(folder_name(id), id);
        }
        // Ids that safe() would give one name, or Windows would take for one, never share a folder.
        let ids = ["ep.1", "ep 1", "ep_1", "Ep_1", "EP_1", "ep/1", "!", "?", "_", "CON", "_CON", "../../evil"];
        let names: Vec<String> = ids.iter().map(|id| folder_name(id)).collect();
        let unique: HashSet<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
        assert_eq!(unique.len(), ids.len(), "{names:?}");
        assert_eq!(folder_name("ep_1"), "ep_1");
        assert!(folder_name("ep.1").starts_with("ep_1.") && folder_name("CON").starts_with("_CON."), "{names:?}");
        assert_eq!(folder_name("ep.1"), folder_name("ep.1"), "the same id, the same folder");
        // Still one safe path segment.
        for name in &names {
            assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) && !name.ends_with('.'), "{name}");
        }
    }
}
