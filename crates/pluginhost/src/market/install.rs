//! Installing, updating and removing plugins, and tidying the plugins folder as the player starts.
//!
//! - From the plugin list ([`Market::install`]): the API version first, then the release's
//!   manifest, which must be the list's plugin (its id, API, version and repository), then the
//!   DLL, whose SHA-256 must be the list's. Nothing is placed before all of that holds.
//! - By `owner/repo` ([`Market::install_repo`]): the repo's latest release on GitHub, with only
//!   its manifest and API version checked, as for a plugin not in the list (yet).
//! - Each records where it came from in the plugin's folder ([`Source`]), with GitHub's id for the
//!   repository when the list gives one, and an update comes only from there (see source.rs). A
//!   plugin installed here from one repository is never replaced by another repository's plugin
//!   with the same id: that one is refused until it is removed. A repository renamed since is
//!   still the same one, by its id.
//! - One Prestissimo at a time changes the plugins folder: installing, updating, removing and
//!   tidying hold `<plugins>\.lock`, and another that finds it held says so and changes nothing.
//! - A download collects in `<plugins>\.incoming\<id>\`, never where a plugin loads from, and is
//!   deleted when it fails.
//! - Placing: the old DLL is renamed `<dll>.old` (Windows renames a DLL a running Prestissimo has
//!   loaded, but never overwrites or deletes one), `manifest.toml.new` and `source.toml.new` are
//!   written, the new DLL is renamed in, then `manifest.toml.new` is renamed over `manifest.toml`
//!   and `source.toml.new` over `source.toml`. A failure on the way puts the old DLL back, and a
//!   first install that fails leaves no folder. A Prestissimo still running keeps the old plugin
//!   until it quits.
//! - Removing deletes the plugin's folder. A DLL still loaded is renamed `.old`, the manifest
//!   goes and a `removed` file is left: the folder goes as the player next starts.
//! - A plugin's folder that is a link to a folder elsewhere (a developer's build folder) is never
//!   written to or emptied: removing it removes the link alone, installing there is refused, and
//!   tidy passes it by.
//! - [`tidy`], as the player starts and before any plugin loads, finishes what was cut off: an
//!   install stopped between its steps, `.old` files, a removed plugin's folder and `.incoming`.

use super::source::{read_source, same_repository, Home, Source, NEW_SOURCE, SOURCE};
use super::{github_repo, length, open, owner_repo, size, Index, IndexEntry, Market};
use crate::manifest::{check_id, Manifest};
use prestissimo_plugin::API_VERSION;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The largest release manifest read.
pub const MANIFEST_MAX: u64 = 64 << 10;
/// The largest plugin DLL downloaded.
pub const DLL_MAX: u64 = 256 << 20;

/// Where downloads collect, in the plugins folder. A folder starting with `.` never loads.
const INCOMING: &str = ".incoming";
/// The manifest of a plugin being placed, renamed over `manifest.toml` as the last step.
const NEW_MANIFEST: &str = "manifest.toml.new";
/// Left in a removed plugin's folder while a file of it is still in use.
pub(crate) const REMOVED: &str = "removed";
/// Held open, shared with nobody, while the plugins folder changes.
const LOCK: &str = ".lock";
/// What another Prestissimo finds while the plugins folder is held.
const BUSY: &str = "Another Prestissimo is installing, updating or removing plugins now. Try again once it is done.";

/// A plugin installed or updated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub id: String,
    pub name: String,
    pub version: String,
    /// The version installed before, if any.
    pub before: Option<String>,
}

/// A plugin removed: gone now, or gone at the next start (its DLL is still loaded).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removed {
    Gone,
    AtNextStart,
}

/// The plugins folder held: `<plugins>\.lock`, open and shared with nobody, so another
/// Prestissimo cannot open it. Let go (and the file deleted) when dropped; Windows lets go of it
/// too when the process ends.
struct Held {
    file: Option<std::fs::File>,
    path: PathBuf,
}

impl Drop for Held {
    fn drop(&mut self) {
        drop(self.file.take());
        // Fails while another has opened it since, which is as it should be.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Holds the plugins folder `root`, made first if need be. Err when another Prestissimo holds it.
fn hold(root: &Path) -> Result<Held, String> {
    let failed = |e: std::io::Error| format!("The plugins folder could not be used: {}", sentence(&e.to_string()));
    std::fs::create_dir_all(root).map_err(failed)?;
    let path = root.join(LOCK);
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    match options.open(&path) {
        Ok(file) => Ok(Held { file: Some(file), path }),
        // ERROR_SHARING_VIOLATION: another has it open.
        Err(e) if e.raw_os_error() == Some(32) => Err(BUSY.into()),
        Err(e) => Err(failed(e)),
    }
}

/// Whether `path` is a link (a symbolic link or a junction) to a folder elsewhere, not a folder of
/// its own.
fn is_link(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return false };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    false
}

impl Market {
    /// Installs (or reinstalls) a plugin from the plugin list. See the module's notes for the
    /// order of its checks. Blocking.
    pub fn install(&self, entry: &IndexEntry) -> Result<Installed, String> {
        let _held = hold(&self.root)?;
        self.install_entry(entry, Source::List { repository: entry.repository.clone(), repo_id: entry.repo_id }, false)
    }

    /// Installs the plugin list's `entry` over the plugin installed with its id, whether that one
    /// was put there by hand or came from another repository: the old one's manifest, source
    /// record and DLL are replaced by the listed one's, in one step under one hold of the plugins
    /// folder. The checks are those
    /// of [`Market::install`] but the repository's, and run first: a refused one leaves the
    /// installed plugin as it was. A loaded DLL is renamed `.old`, as in remove and install. The
    /// plugin's settings (kept outside this folder) stay. A folder that is a link is refused.
    /// Blocking.
    pub fn replace(&self, entry: &IndexEntry) -> Result<Installed, String> {
        let _held = hold(&self.root)?;
        self.install_entry(entry, Source::List { repository: entry.repository.clone(), repo_id: entry.repo_id }, true)
    }

    /// Installs (or reinstalls) the latest release of the GitHub repo `owner/repo`: its manifest
    /// and its API version are checked, and nothing else. Blocking.
    pub fn install_repo(&self, owner_repo_text: &str) -> Result<Installed, String> {
        let (owner, repo) = owner_repo(owner_repo_text).ok_or_else(|| not_a_repo(owner_repo_text))?;
        let _held = hold(&self.root)?;
        let repository = format!("https://github.com/{owner}/{repo}");
        let (manifest, text, base) = self.latest_release(owner, repo)?;
        self.check_place(&manifest.id, &Home::at(&repository))?;
        let dll = format!("{base}{}", encode(&manifest.dll_name()));
        self.fetch_and_place(&manifest, &text, &dll, None, &Source::Repo(repository))
    }

    /// Updates plugin `id` from where it came from (see source.rs): the plugin list when it lists
    /// the plugin from the same repository (and a newer version), also under a new address once
    /// that repository was renamed, or, for a plugin installed by `owner/repo`, that repository's
    /// latest release. None when the installed version is the newest. A plugin the list no longer
    /// has, or has from another repository, is not updated, and the error says why. Blocking.
    pub fn update(&self, id: &str, index: &Index) -> Result<Option<Installed>, String> {
        check_id(id)?;
        let installed = self.installed(id)?;
        let _held = hold(&self.root)?;
        let source = read_source(&self.root.join(id));
        if let Some(entry) = index.listed_from(id, &Home::of(&installed, source.as_ref())) {
            if !newer(&entry.version, &installed.version) {
                return Ok(None);
            }
            // One installed by owner/repo stays so, for when the list no longer has it.
            let record = match &source {
                Some(Source::Repo(repository)) => Source::Repo(repository.clone()),
                _ => Source::List { repository: entry.repository.clone(), repo_id: entry.repo_id },
            };
            return self.install_entry(entry, record, false).map(Some);
        }
        let name = &installed.name;
        match (&source, index.get(id)) {
            (Some(Source::Repo(repository)), _) => self.update_from_repo(id, &installed, repository),
            (_, Some(entry)) => Err(format!("The plugin list's {id} is another plugin, from {}, so {name} was not updated. To switch to that one, remove {name} first.", entry.repository)),
            (Some(Source::List { .. }), None) => Err(format!("{name} is no longer in the plugin list, so it was not updated.")),
            (None, None) => Err(format!("{name} is not in the plugin list, and was installed by hand, so it is not updated here.")),
        }
    }

    /// Plugin `id`, installed by `owner/repo`, updated from that repository's latest release.
    fn update_from_repo(&self, id: &str, installed: &Manifest, repository: &str) -> Result<Option<Installed>, String> {
        let (owner, repo) = github_repo(repository).ok_or_else(|| format!("{} came from {repository}, which is not a GitHub repository, so it cannot be updated here.", installed.name))?;
        let (manifest, text, base) = self.latest_release(owner, repo)?;
        if manifest.id != id {
            return Err(format!("The latest release of {owner}/{repo} is the plugin {}, not {id}, so nothing was updated.", manifest.id));
        }
        if !newer(&manifest.version, &installed.version) {
            return Ok(None);
        }
        let dll = format!("{base}{}", encode(&manifest.dll_name()));
        self.fetch_and_place(&manifest, &text, &dll, None, &Source::Repo(repository.to_owned())).map(Some)
    }

    /// Removes plugin `id`: its folder deleted, or, with its DLL still loaded, emptied but for
    /// that DLL (renamed `.old`) and a `removed` file, to go at the next start. A folder that is a
    /// link to one elsewhere loses the link alone.
    pub fn remove(&self, id: &str) -> Result<Removed, String> {
        check_id(id)?;
        let dir = self.root.join(id);
        if !dir.is_dir() {
            return Err(format!("No plugin {id} is installed."));
        }
        let _held = hold(&self.root)?;
        let failed = |e: std::io::Error| format!("The plugin {id} could not be removed: {}", sentence(&e.to_string()));
        if is_link(&dir) {
            // Never what it points at: that is the developer's own folder.
            std::fs::remove_dir(&dir).or_else(|_| std::fs::remove_file(&dir)).map_err(failed)?;
            return Ok(Removed::Gone);
        }
        // The mark first: from here the folder never loads, whatever is cut off.
        std::fs::write(dir.join(REMOVED), b"").map_err(failed)?;
        remove_if_there(&dir.join("manifest.toml")).map_err(failed)?;
        let _ = remove_if_there(&dir.join(NEW_MANIFEST));
        for dll in files_ending(&dir, ".dll") {
            if std::fs::remove_file(&dll).is_err() {
                // Loaded: aside, so its name is free for an install in this run.
                let _ = std::fs::rename(&dll, aside(&dll));
            }
        }
        Ok(if clear_removed(&dir) { Removed::Gone } else { Removed::AtNextStart })
    }

    /// The installed plugin `id`'s manifest.
    pub fn installed(&self, id: &str) -> Result<Manifest, String> {
        let text = std::fs::read_to_string(self.root.join(id).join("manifest.toml")).map_err(|_| format!("No plugin {id} is installed."))?;
        Manifest::parse(&text)
    }

    /// [`Market::install`] with the plugins folder held already, recording `record` as where the
    /// plugin came from.
    fn install_entry(&self, entry: &IndexEntry, record: Source, replacing: bool) -> Result<Installed, String> {
        if entry.api != API_VERSION {
            return Err(format!("{} is made for plugin API {}; this Prestissimo speaks {API_VERSION}.", entry.name, entry.api));
        }
        check_id(&entry.id)?;
        if replacing {
            self.check_not_link(&entry.id)?;
        } else {
            self.check_place(&entry.id, &Home::of_entry(entry))?;
        }
        let (manifest, text) = fetch_manifest(&entry.manifest)?;
        for (field, release, list) in [("id", manifest.id.clone(), entry.id.clone()), ("API", manifest.api.to_string(), entry.api.to_string()), ("version", manifest.version.clone(), entry.version.clone())] {
            if release != list {
                return Err(format!("The release's manifest has the {field} {release}, but the plugin list says {list}, so nothing was installed."));
            }
        }
        if !same_repository(&manifest.repository, &entry.repository) {
            return Err(format!("The release's manifest names the repository {}, but the plugin list says {}, so nothing was installed.", manifest.repository, entry.repository));
        }
        self.fetch_and_place(&manifest, &text, &entry.dll, Some(&entry.sha256), &record)
    }

    /// Err when the plugins folder's `id` is a link to a folder elsewhere.
    fn check_not_link(&self, id: &str) -> Result<(), String> {
        if is_link(&self.root.join(id)) {
            return Err(format!("The plugins folder's {id} is a link to a folder elsewhere, so Prestissimo leaves it be. Remove the link first to install there."));
        }
        Ok(())
    }

    /// Whether plugin `id` from the repository `from` may be placed: its folder is not a link to
    /// one elsewhere, and no plugin of another repository is installed with that id.
    fn check_place(&self, id: &str, from: &Home) -> Result<(), String> {
        self.check_not_link(id)?;
        let dir = self.root.join(id);
        if let Ok(installed) = self.installed(id) {
            let source = read_source(&dir);
            if !Home::of(&installed, source.as_ref()).is(&from.repository, from.repo_id) {
                let name = &installed.name;
                return Err(format!("{name} is installed as {id} from another repository, so nothing was installed. To install the one from {}, remove {name} first.", from.repository));
            }
        }
        Ok(())
    }

    /// The manifest of the latest release of `owner/repo`, its text, and the address its files
    /// download from.
    fn latest_release(&self, owner: &str, repo: &str) -> Result<(Manifest, String, String), String> {
        let base = format!("{}/{owner}/{repo}/releases/latest/download/", self.github);
        let (manifest, text) = fetch_manifest(&format!("{base}manifest.toml"))?;
        if manifest.api != API_VERSION {
            return Err(format!("{} is made for plugin API {}; this Prestissimo speaks {API_VERSION}.", manifest.name, manifest.api));
        }
        Ok((manifest, text, base))
    }

    /// Downloads the DLL at `url` into `.incoming`, checked against `sha256` when given, then
    /// places it with the manifest and where it came from.
    fn fetch_and_place(&self, manifest: &Manifest, text: &str, url: &str, sha256: Option<&str>, source: &Source) -> Result<Installed, String> {
        let incoming = self.root.join(INCOMING).join(&manifest.id);
        let part = incoming.join(format!("{}.part", manifest.dll_name()));
        let result = download(url, &part, sha256).and_then(|()| self.place(manifest, text, &part, source));
        let _ = std::fs::remove_dir_all(&incoming);
        let _ = std::fs::remove_dir(self.root.join(INCOMING));
        result
    }

    /// Puts a downloaded DLL (`part`), its manifest and where it came from in the plugin's
    /// folder: the old DLL aside, `manifest.toml.new` and `source.toml.new` written, the new DLL
    /// in, then each `.new` renamed over the old one. A failure puts the old DLL back; a first
    /// install that fails leaves no folder.
    fn place(&self, manifest: &Manifest, text: &str, part: &Path, source: &Source) -> Result<Installed, String> {
        let dir = self.root.join(&manifest.id);
        let failed = |e: std::io::Error| format!("{} could not be put in place: {}", manifest.name, sentence(&e.to_string()));
        if is_link(&dir) {
            return Err(format!("The plugins folder's {} is a link to a folder elsewhere, so Prestissimo leaves it be. Remove the link first to install there.", manifest.id));
        }
        let fresh = !dir.exists();
        // A first install that fails takes its folder with it, so it is never listed as broken.
        let undo_fresh = || {
            if fresh {
                let _ = std::fs::remove_dir(&dir);
            }
        };
        std::fs::create_dir_all(&dir).map_err(failed)?;
        let before = self.installed(&manifest.id).ok();
        // The DLLs that go aside: the old manifest's (when it named another) and the new one's name.
        let mut olds: Vec<PathBuf> = before.iter().map(|m| dir.join(m.dll_name())).collect();
        olds.push(dir.join(manifest.dll_name()));
        olds.dedup_by(|a, b| a.as_os_str().eq_ignore_ascii_case(b.as_os_str()));
        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        let put_back = |moved: &[(PathBuf, PathBuf)]| {
            for (from, to) in moved.iter().rev() {
                let _ = std::fs::rename(to, from);
            }
        };
        for old in olds.iter().filter(|p| p.exists()) {
            let to = aside(old);
            if let Err(e) = std::fs::rename(old, &to) {
                put_back(&moved);
                undo_fresh();
                return Err(failed(e));
            }
            moved.push((old.clone(), to));
        }
        let new_manifest = dir.join(NEW_MANIFEST);
        let new_source = dir.join(NEW_SOURCE);
        let target = dir.join(manifest.dll_name());
        let steps = write_synced(&new_manifest, text.as_bytes())
            .and_then(|()| write_synced(&new_source, source.text().as_bytes()))
            .and_then(|()| std::fs::rename(part, &target))
            .and_then(|()| std::fs::rename(&new_manifest, dir.join("manifest.toml")));
        if let Err(e) = steps {
            // Undone where it can be: the new manifest and DLL out, the old DLL back. What cannot
            // be undone now, tidy finishes at the next start.
            let _ = remove_if_there(&new_source);
            if remove_if_there(&new_manifest).is_ok() && (!target.exists() || std::fs::remove_file(&target).is_ok()) {
                put_back(&moved);
                undo_fresh();
            }
            return Err(failed(e));
        }
        // The plugin is in place. Should this rename fail, tidy makes it at the next start.
        let _ = std::fs::rename(&new_source, dir.join(SOURCE));
        let _ = remove_if_there(&dir.join(REMOVED));
        // Gone now unless a running Prestissimo holds it; then tidy deletes it at the next start.
        for (_, to) in &moved {
            let _ = std::fs::remove_file(to);
        }
        Ok(Installed { id: manifest.id.clone(), name: manifest.name.clone(), version: manifest.version.clone(), before: before.map(|m| m.version) })
    }
}

/// Why `text` is not taken as `owner/repo`.
fn not_a_repo(text: &str) -> String {
    format!("\"{text}\" is not a GitHub repository: give it as owner/repo, in letters, digits, -, _ and .")
}

/// A release's manifest, read and parsed, with its text.
fn fetch_manifest(url: &str) -> Result<(Manifest, String), String> {
    let bytes = super::get(url, MANIFEST_MAX, "The plugin's manifest")?;
    let text = String::from_utf8(bytes).map_err(|_| "The plugin's manifest is not text, so nothing was installed.".to_string())?;
    let manifest = Manifest::parse(&text)?;
    Ok((manifest, text))
}

/// Downloads the DLL at `url` to `dest`, at most [`DLL_MAX`], counting its SHA-256 as it
/// arrives; with `sha256`, a DLL that does not match is deleted. Any failure deletes `dest`.
fn download(url: &str, dest: &Path, sha256: Option<&str>) -> Result<(), String> {
    let result = (|| {
        let response = open(url, "The plugin's DLL")?;
        let over = || format!("The plugin's DLL is larger than {}, so nothing was installed.", size(DLL_MAX));
        let expected = length(&response);
        if expected.is_some_and(|l| l > DLL_MAX) {
            return Err(over());
        }
        let disk = |e: std::io::Error| format!("The plugin's DLL could not be written to disk: {}", sentence(&e.to_string()));
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).map_err(disk)?;
        }
        let mut file = std::fs::File::create(dest).map_err(disk)?;
        let mut hasher = Sha256::new();
        let mut reader = response.into_body().into_reader();
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(|_| "The plugin's DLL was cut off on the way, so nothing was installed.".to_string())?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > DLL_MAX {
                return Err(over());
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n]).map_err(disk)?;
        }
        if expected.is_some_and(|l| l != total) {
            return Err("The plugin's DLL was cut off on the way, so nothing was installed.".into());
        }
        file.sync_all().map_err(disk)?;
        let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if sha256.is_some_and(|want| !want.eq_ignore_ascii_case(&got)) {
            return Err("The download did not match the plugin list, so nothing was installed.".into());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    result
}

/// Tidies the plugins folder `root` as the player starts, before any plugin loads (see the
/// module's notes). Quiet: what cannot be done now (a file another Prestissimo still holds)
/// waits for the next start, and while another Prestissimo is changing the folder, nothing is
/// done.
pub fn tidy(root: &Path) {
    if !root.is_dir() {
        return;
    }
    let Ok(_held) = hold(root) else { return };
    let _ = std::fs::remove_dir_all(root.join(INCOMING));
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.filter_map(Result::ok) {
        let dir = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') || !dir.is_dir() || is_link(&dir) {
            continue;
        }
        tidy_folder(&dir);
    }
}

fn tidy_folder(dir: &Path) {
    let manifest = dir.join("manifest.toml");
    let new_manifest = dir.join(NEW_MANIFEST);
    let new_source = dir.join(NEW_SOURCE);
    // An install cut off: finished when its new DLL came in (the old one went aside before the
    // new manifest was written), otherwise undone.
    let mut undone = false;
    if new_manifest.exists() {
        let finished = std::fs::read_to_string(&new_manifest).ok().and_then(|text| Manifest::parse(&text).ok()).is_some_and(|m| dir.join(m.dll_name()).is_file());
        if finished {
            let _ = std::fs::rename(&new_manifest, &manifest);
            if new_source.exists() {
                let _ = std::fs::rename(&new_source, dir.join(SOURCE));
            }
        } else {
            let _ = std::fs::remove_file(&new_manifest);
            let _ = remove_if_there(&new_source);
            undone = true;
        }
    } else if new_source.exists() {
        // Cut off after the manifest went in: where it came from goes in too.
        let _ = std::fs::rename(&new_source, dir.join(SOURCE));
    }
    if dir.join(REMOVED).exists() {
        if !manifest.exists() {
            clear_removed(dir);
            return;
        }
        // Installed again since.
        let _ = std::fs::remove_file(dir.join(REMOVED));
    }
    // The manifest's DLL missing, and the one put aside for it there: the install never got as
    // far as the new DLL, so the old one comes back.
    if let Some(m) = std::fs::read_to_string(&manifest).ok().and_then(|text| Manifest::parse(&text).ok()) {
        let dll = dir.join(m.dll_name());
        if !dll.exists() {
            if let Some(old) = last_aside(&dll) {
                let _ = std::fs::rename(old, &dll);
            }
        }
    }
    for file in files_ending(dir, ".old").into_iter().chain(files_ending(dir, ".part")) {
        let _ = std::fs::remove_file(file);
    }
    // A first install undone leaves its folder empty: it goes, so it is never listed as broken.
    // A folder with anything else in it stays.
    if undone && !manifest.exists() {
        let _ = std::fs::remove_dir(dir);
    }
}

/// Deletes everything in a removed plugin's folder but the `removed` file, then that file and
/// the folder once all else went. True when the folder is gone.
fn clear_removed(dir: &Path) -> bool {
    let mut left = false;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.filter_map(Result::ok) {
            if entry.file_name() == REMOVED {
                continue;
            }
            let path = entry.path();
            let gone = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
            left |= gone.is_err();
        }
    }
    !left && std::fs::remove_file(dir.join(REMOVED)).is_ok() && std::fs::remove_dir(dir).is_ok()
}

/// A free name to put `dll` aside under: `<dll>.old`, or `<dll>.<n>.old` while an older one is
/// still held. A stale one that can be deleted is.
fn aside(dll: &Path) -> PathBuf {
    for n in 0..100 {
        let candidate = aside_name(dll, n);
        if !candidate.exists() || std::fs::remove_file(&candidate).is_ok() {
            return candidate;
        }
    }
    aside_name(dll, 100)
}

fn aside_name(dll: &Path, n: u32) -> PathBuf {
    let mut name = dll.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    if n > 0 {
        name.push(format!(".{n}"));
    }
    name.push(".old");
    dll.with_file_name(name)
}

/// The copy of `dll` put aside last: the highest numbered one there.
fn last_aside(dll: &Path) -> Option<PathBuf> {
    (0..=100).rev().map(|n| aside_name(dll, n)).find(|p| p.is_file())
}

/// The files in `dir` whose names end with `suffix`, in any case.
fn files_ending(dir: &Path, suffix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().to_ascii_lowercase().ends_with(suffix) && e.path().is_file())
        .map(|e| e.path())
        .collect()
}

/// `a` is a newer version than `b`: dotted numbers compared in turn, a missing one as 0. A
/// leading `v` and anything after a number's digits (`1.0.0-beta`) are not counted.
pub fn newer(a: &str, b: &str) -> bool {
    let numbers = |v: &str| -> Vec<u64> {
        v.trim().trim_start_matches(['v', 'V']).split('.').map(|part| part.chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0)).collect()
    };
    let (a, b) = (numbers(a), numbers(b));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// A file name as one segment of an address: letters, digits, `-`, `_`, `.` and `~` kept, the
/// rest percent-encoded.
fn encode(name: &str) -> String {
    name.bytes().map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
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

/// One line, ending in a full stop.
fn sentence(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{}.", joined.trim_end_matches('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_dotted_numbers() {
        assert!(newer("1.0.1", "1.0.0"));
        assert!(newer("1.10.0", "1.9.9"));
        assert!(newer("2", "1.9"));
        assert!(newer("v1.2", "1.1.9"));
        assert!(!newer("1.0.0", "1.0.0"));
        assert!(!newer("1.0", "1.0.0"));
        assert!(!newer("1.0.0-beta", "1.0.0"));
        assert!(!newer("0.9.9", "1.0.0"));
        assert_eq!(encode("my plugin.dll"), "my%20plugin.dll");
        assert_eq!(aside_name(Path::new(r"C:\p\x.dll"), 0), Path::new(r"C:\p\x.dll.old"));
        assert_eq!(aside_name(Path::new(r"C:\p\x.dll"), 2), Path::new(r"C:\p\x.dll.2.old"));
    }
}
