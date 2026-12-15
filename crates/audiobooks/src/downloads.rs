//! Downloaded books: their audio files on this PC, so a book opens at once and plays from disk
//! instead of streaming. Playing still goes through the server: the listening session keeps the
//! place there, as for any book.
//!
//! Each book has a folder `<root>\<item id>` holding its audio files as `<ino>.<extension>`,
//! `item.txt` (the item id, written when the download starts) and `book.json`, written last: a
//! folder without it (or with a file of the wrong size) is an unfinished download and never
//! plays. The root is `%LOCALAPPDATA%\prestissimo\audiobooks`.

use prestissimo_audiobookshelf::{AudioFile, Client};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const MANIFEST: &str = "book.json";
/// The item id of the book a folder holds, so a download left unfinished is known after a restart.
const ITEM: &str = "item.txt";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub item_id: String,
    pub title: String,
    pub files: Vec<LocalFile>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct LocalFile {
    pub ino: String,
    /// The file's name in the book's folder.
    pub name: String,
    pub size: u64,
    /// Its length in seconds as the server had it.
    #[serde(default)]
    pub duration: f64,
}

#[derive(Clone, Debug)]
pub(crate) struct Downloads {
    root: PathBuf,
}

/// What the downloads folder holds.
#[derive(Debug, Default)]
pub(crate) struct Found {
    /// Books downloaded whole.
    pub complete: HashSet<String>,
    /// Books partly downloaded, with the bytes they hold on this PC.
    pub partial: HashMap<String, u64>,
}

/// A downloaded book's local files, read once to start playing it.
pub(crate) struct LocalBook {
    folder: PathBuf,
    files: HashMap<String, LocalFile>,
}

impl LocalBook {
    /// The local copy of one of the book's audio files, when it is as long as the server's file
    /// (`duration`, in seconds): a file replaced on the server since streams instead.
    pub fn track(&self, ino: &str, duration: f64) -> Option<PathBuf> {
        let file = self.files.get(ino)?;
        let same = file.duration <= 0.0 || duration <= 0.0 || (file.duration - duration).abs() < 1.0;
        same.then(|| self.folder.join(&file.name))
    }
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

impl Downloads {
    pub fn standard() -> Option<Downloads> {
        std::env::var_os("LOCALAPPDATA").map(|d| Downloads::at(PathBuf::from(d).join("prestissimo").join("audiobooks")))
    }

    pub fn at(root: impl Into<PathBuf>) -> Downloads {
        Downloads { root: root.into() }
    }

    fn folder(&self, item: &str) -> PathBuf {
        self.root.join(safe(item))
    }

    /// A book's manifest when its download is whole: every file there with its size.
    fn manifest(&self, item: &str) -> Option<Manifest> {
        let folder = self.folder(item);
        let manifest = read_manifest(&folder)?;
        (manifest.item_id == item && whole(&manifest, &sizes(&folder))).then_some(manifest)
    }

    pub fn is_complete(&self, item: &str) -> bool {
        self.manifest(item).is_some()
    }

    /// The books downloaded whole, and those partly downloaded. One listing of each book's folder.
    pub fn scan(&self) -> Found {
        let mut found = Found::default();
        let Ok(entries) = std::fs::read_dir(&self.root) else { return found };
        for entry in entries.flatten() {
            let folder = entry.path();
            let sizes = sizes(&folder);
            if let Some(m) = read_manifest(&folder).filter(|m| self.folder(&m.item_id) == folder && whole(m, &sizes)) {
                found.complete.insert(m.item_id);
                continue;
            }
            let Some(item) = std::fs::read_to_string(folder.join(ITEM)).ok().map(|t| t.trim().to_owned()) else { continue };
            let bytes = held(&sizes);
            if bytes > 0 && self.folder(&item) == folder {
                found.partial.insert(item, bytes);
            }
        }
        found
    }

    /// The bytes of a book's audio held on this PC, downloaded whole or not.
    pub fn bytes_here(&self, item: &str) -> u64 {
        held(&sizes(&self.folder(item)))
    }

    /// A downloaded book's local files, None unless it is downloaded whole. Reads its manifest
    /// and lists its folder once, however many files it has.
    pub fn local_book(&self, item: &str) -> Option<LocalBook> {
        let manifest = self.manifest(item)?;
        Some(LocalBook { folder: self.folder(item), files: manifest.files.into_iter().map(|f| (f.ino.clone(), f)).collect() })
    }

    #[cfg(test)]
    fn local_track(&self, item: &str, ino: &str, duration: f64) -> Option<PathBuf> {
        self.local_book(item)?.track(ino, duration)
    }

    /// Removes a book's download, finished or not.
    pub fn remove(&self, item: &str) -> std::io::Result<()> {
        let folder = self.folder(item);
        match std::fs::remove_dir_all(&folder) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// Downloads a book's audio files (blocking), resuming what an earlier try left. `progress`
    /// gets the bytes done and the book's total; returning false stops (what arrived stays for a
    /// later try). True once the book is downloaded whole.
    pub fn download(&self, client: &Client, item: &str, title: &str, files: &[AudioFile], progress: impl FnMut(u64, u64) -> bool) -> anyhow::Result<bool> {
        self.download_with(item, title, files, progress, |file, dest, on_bytes| {
            client.download_file(item, &file.ino, (file.size > 0).then_some(file.size), dest, |done, _| on_bytes(done))
        })
    }

    /// [`Downloads::download`] with the fetching of one file given (the client's, or a test's).
    pub(crate) fn download_with(
        &self,
        item: &str,
        title: &str,
        files: &[AudioFile],
        mut progress: impl FnMut(u64, u64) -> bool,
        mut fetch: impl FnMut(&AudioFile, &Path, &mut dyn FnMut(u64) -> bool) -> anyhow::Result<bool>,
    ) -> anyhow::Result<bool> {
        if files.is_empty() {
            anyhow::bail!("This book has no audio to download.");
        }
        let mut files: Vec<&AudioFile> = files.iter().collect();
        files.sort_by_key(|f| f.index);
        let total: u64 = files.iter().map(|f| f.size).sum();
        // Stopped before it began: nothing is written.
        if !progress(0, total) {
            return Ok(false);
        }
        let folder = self.folder(item);
        std::fs::create_dir_all(&folder)?;
        std::fs::write(folder.join(ITEM), item)?;
        let mut before = 0;
        let mut local = Vec::new();
        for file in files {
            let name = local_name(file);
            let dest = folder.join(&name);
            let have = std::fs::metadata(&dest).map(|m| m.len()).ok();
            if file.size == 0 || have != Some(file.size) {
                let mut on_bytes = |done: u64| progress(before + done, total);
                if !fetch(file, &dest, &mut on_bytes)? {
                    return Ok(false);
                }
                let got = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
                if file.size > 0 && got != file.size {
                    let _ = std::fs::remove_file(&dest);
                    anyhow::bail!("A file of the book arrived with the wrong size. Try the download again.");
                }
            }
            before += file.size;
            let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(file.size);
            local.push(LocalFile { ino: file.ino.clone(), name, size, duration: file.duration });
        }
        // Stopped meanwhile: the files stay for a later try, and the book is not marked whole.
        if !progress(total, total) {
            return Ok(false);
        }
        // Written last, through a temporary name and on disk before it takes its name: a folder
        // without it never counts as whole.
        let manifest = Manifest { item_id: item.to_owned(), title: title.to_owned(), files: local };
        let temporary = folder.join(format!("{MANIFEST}.tmp"));
        {
            use std::io::Write;
            let mut file = std::fs::File::create(&temporary)?;
            file.write_all(serde_json::to_string_pretty(&manifest)?.as_bytes())?;
            file.sync_all()?;
        }
        let _ = std::fs::remove_file(folder.join(MANIFEST));
        std::fs::rename(&temporary, folder.join(MANIFEST))?;
        Ok(true)
    }
}

/// The ino in a track's content address (`/api/items/<id>/file/<ino>`).
pub(crate) fn ino_of(content_url: &str) -> Option<&str> {
    let path = content_url.split('?').next()?;
    let mut parts = path.split('/');
    parts.by_ref().find(|p| *p == "file")?;
    parts.next().filter(|s| !s.is_empty())
}

fn local_name(file: &AudioFile) -> String {
    let extension = Path::new(&file.filename)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "m4b".into());
    format!("{}.{extension}", safe(&file.ino))
}

/// The bytes of audio in a folder's listing: the item id and the manifest left out.
fn held(sizes: &HashMap<String, u64>) -> u64 {
    sizes.iter().filter(|(name, _)| *name != ITEM && *name != MANIFEST).map(|(_, len)| len).sum()
}

/// A name safe as a single path segment: letters, digits, `-` and `_` kept, the rest `_`. A
/// Windows device name (`CON`, `NUL`, `COM1` and the like, which name the device even with an
/// extension) gets a `_` in front.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("prs-downloads-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn audio(index: u32, ino: &str, filename: &str, size: u64) -> AudioFile {
        AudioFile { index, ino: ino.into(), filename: filename.into(), duration: 60.0, mime_type: None, codec: None, size }
    }

    /// A fetch that writes `size` bytes, a chunk at a time, stopping when told.
    fn writer(chunks: u64) -> impl FnMut(&AudioFile, &Path, &mut dyn FnMut(u64) -> bool) -> anyhow::Result<bool> {
        move |file, dest, on_bytes| {
            let mut written = 0;
            let mut out = Vec::new();
            for i in 0..chunks {
                let part = file.size / chunks + if i == chunks - 1 { file.size % chunks } else { 0 };
                out.extend(std::iter::repeat_n(7u8, part as usize));
                written += part;
                if !on_bytes(written) {
                    return Ok(false);
                }
            }
            std::fs::write(dest, out)?;
            Ok(true)
        }
    }

    #[test]
    fn a_book_downloads_whole_then_plays_from_its_local_files() {
        let d = Downloads::at(root("whole"));
        let files = [audio(2, "222", "Part 2.mp3", 300), audio(1, "111", "Part 1.MP3", 500)];
        let mut seen = Vec::new();
        assert!(d.download_with("li-1", "Book", &files, |done, total| {
            seen.push((done, total));
            true
        }, writer(4))
        .unwrap());
        assert_eq!(seen.last(), Some(&(800, 800)));
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "progress only grows, across files");
        let found = d.scan();
        assert_eq!(found.complete, HashSet::from(["li-1".to_owned()]));
        assert!(found.partial.is_empty());
        let first = d.local_track("li-1", "111", 60.0).unwrap();
        assert!(first.ends_with("111.mp3") && first.exists());
        assert!(d.local_track("li-1", "999", 60.0).is_none());
        assert!(d.local_track("li-1", "111", 75.0).is_none(), "a file replaced on the server streams");
        d.remove("li-1").unwrap();
        assert!(d.scan().complete.is_empty() && d.local_track("li-1", "111", 60.0).is_none());
        d.remove("li-1").unwrap();
        let _ = std::fs::remove_dir_all(root("whole"));
    }

    #[test]
    fn an_unfinished_or_damaged_download_never_counts_and_resumes() {
        let d = Downloads::at(root("partial"));
        let files = [audio(1, "111", "a.m4b", 1000), audio(2, "222", "b.m4b", 1000)];
        // Stopped halfway through the second file.
        let stopped = d.download_with("li-2", "Book", &files, |done, _| done < 1500, writer(10)).unwrap();
        assert!(!stopped);
        let found = d.scan();
        assert!(found.complete.is_empty(), "no manifest yet");
        assert_eq!(found.partial, HashMap::from([("li-2".to_owned(), 1000)]), "the bytes held, known after a restart");
        assert_eq!(d.bytes_here("li-2"), 1000);
        // The next try only fetches what is missing.
        let mut fetched = Vec::new();
        let mut inner = writer(2);
        assert!(d.download_with("li-2", "Book", &files, |_, _| true, |f, dest, on| {
            fetched.push(f.ino.clone());
            inner(f, dest, on)
        })
        .unwrap());
        assert_eq!(fetched, ["222"], "the first file was already whole");
        let found = d.scan();
        assert!(found.complete.contains("li-2") && found.partial.is_empty());
        // A file cut short on disk afterwards: no longer whole.
        let path = d.local_track("li-2", "222", 60.0).unwrap();
        std::fs::write(&path, b"cut").unwrap();
        assert!(d.scan().complete.is_empty() && d.local_track("li-2", "222", 60.0).is_none());
        assert_eq!(d.scan().partial.get("li-2"), Some(&1003), "a damaged download is a partial one");
        d.remove("li-2").unwrap();
        assert!(d.scan().partial.is_empty() && d.bytes_here("li-2") == 0);
        let _ = std::fs::remove_dir_all(root("partial"));
    }

    #[test]
    fn a_file_of_the_wrong_size_is_refused_and_names_stay_inside_the_folder() {
        let d = Downloads::at(root("wrong"));
        let short = |_: &AudioFile, dest: &Path, _: &mut dyn FnMut(u64) -> bool| -> anyhow::Result<bool> {
            std::fs::write(dest, b"short")?;
            Ok(true)
        };
        assert!(d.download_with("li-3", "Book", &[audio(1, "1", "x.m4b", 100)], |_, _| true, short).is_err());
        assert!(d.scan().complete.is_empty());
        assert_eq!(safe("../../evil"), "______evil");
        assert_eq!(local_name(&audio(1, "../9", "track.exe!!", 1)), "___9.m4b", "odd extensions become m4b");
        // Windows device names, which name the device even with an extension.
        for (name, kept) in [("CON", "_CON"), ("nul", "_nul"), ("Com1", "_Com1"), ("LPT9", "_LPT9"), ("aux", "_aux"), ("CONSOLE", "CONSOLE"), ("COM10", "COM10")] {
            assert_eq!(safe(name), kept);
        }
        assert_eq!(local_name(&audio(1, "CON", "a.m4b", 1)), "_CON.m4b");
        d.download_with("NUL", "Book", &[audio(1, "PRN", "a.m4b", 16)], |_, _| true, writer(1)).unwrap();
        assert!(d.scan().complete.contains("NUL") && d.local_track("NUL", "PRN", 60.0).unwrap().exists());
        assert_eq!(ino_of("/api/items/li-1/file/12345"), Some("12345"));
        assert_eq!(ino_of("/api/items/li-1/file/12345?token=x"), Some("12345"));
        assert_eq!(ino_of("/public/session/s/track/1"), None);
        let _ = std::fs::remove_dir_all(root("wrong"));
    }

    /// The largest plausible collection: 500 downloaded books, read at start within budget.
    #[test]
    fn five_hundred_downloaded_books_are_found_within_budget() {
        let _budget = crate::budget_lock();
        let d = Downloads::at(root("many"));
        for n in 0..500 {
            d.download_with(&format!("li-{n}"), "Book", &[audio(1, "1", "a.m4b", 16)], |_, _| true, writer(1)).unwrap();
        }
        let t = Instant::now();
        let found = d.scan();
        let took = t.elapsed();
        eprintln!("500 downloaded books found in {took:?}");
        assert_eq!(found.complete.len(), 500);
        assert!(took < Duration::from_millis(500), "{took:?}");
        let _ = std::fs::remove_dir_all(root("many"));
    }

    /// The largest plausible books: CD rips of 500 files each. Finding ten of them at start, and
    /// reading one's local files to play it, each list a folder once rather than open every file.
    #[test]
    fn books_of_five_hundred_files_are_found_and_opened_within_budget() {
        let _budget = crate::budget_lock();
        let d = Downloads::at(root("files"));
        let files: Vec<AudioFile> = (1..=500).map(|i| audio(i, &format!("{i}"), "track.mp3", 16)).collect();
        for n in 0..10 {
            d.download_with(&format!("li-{n}"), "Book", &files, |_, _| true, writer(1)).unwrap();
        }
        let t = Instant::now();
        let found = d.scan();
        let scanned = t.elapsed();
        assert_eq!(found.complete.len(), 10);
        let t = Instant::now();
        let book = d.local_book("li-3").unwrap();
        let local: Vec<PathBuf> = files.iter().filter_map(|f| book.track(&f.ino, f.duration)).collect();
        let opened = t.elapsed();
        eprintln!("ten books of 500 files found in {scanned:?}; one opened in {opened:?}");
        assert_eq!(local.len(), 500);
        assert!(scanned < Duration::from_millis(200), "{scanned:?}");
        assert!(opened < Duration::from_millis(50), "{opened:?}");
        let _ = std::fs::remove_dir_all(root("files"));
    }
}
