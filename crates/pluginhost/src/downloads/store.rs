//! Jobs on disk: one folder per job under the plugin's downloads folder, the files in it, and
//! what makes a job whole. Moved from the Audiobooks plugin's downloads (crates/audiobooks).
//!
//! A job's folder is `<root>\<job>` (its id made safe as one folder name). It holds the job's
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

/// Written last: the job is whole when every file it names is there at its size.
const MANIFEST: &str = "job.json";
/// The job's id and total bytes, written as the download starts.
const STARTED: &str = "job.txt";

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
        self.root.join(safe(job))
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

    /// Removes a job's folder, finished or not.
    pub fn remove(&self, job: &str) -> std::io::Result<()> {
        match std::fs::remove_dir_all(self.folder(job)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// Downloads a job's files (blocking), resuming what an earlier try left, each with `fetch`.
    /// `stopped` is asked before every write; `progress` gets the bytes done and the job's total,
    /// and returns false once stopped. True once the job is downloaded whole, false when stopped.
    /// An error is one sentence that never names an address.
    pub fn download(
        &self,
        job: &DownloadJob,
        stopped: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(u64, u64) -> bool,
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
        let total: u64 = job.files.iter().map(|f| f.size.unwrap_or(0)).sum();
        // Stopped before it began: nothing is written.
        if stopped() {
            return Ok(false);
        }
        let folder = self.folder(&job.id);
        let disk = |e: std::io::Error| format!("The download could not be written to disk: {e}");
        std::fs::create_dir_all(&folder).map_err(disk)?;
        std::fs::write(folder.join(STARTED), format!("{}\n{total}\n", job.id)).map_err(disk)?;
        let mut before = 0;
        let mut local = Vec::with_capacity(job.files.len());
        for (file, name) in job.files.iter().zip(names) {
            let dest = folder.join(&name);
            let have = std::fs::metadata(&dest).map(|m| m.len()).ok();
            if file.size.is_none() || have != file.size {
                let mut on_bytes = |done: u64, _: Option<u64>| progress(before + done, total.max(before + done));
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
            before += file.size.unwrap_or(size);
            local.push(LocalFile { id: file.id.clone(), name, size });
        }
        // Stopped meanwhile: the files stay for a later try, and the job is not marked whole.
        if !progress(before, total.max(before)) {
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
}
