//! Installing, updating and removing plugins, and tidying the plugins folder as the player starts.
//!
//! - From the plugin list ([`Market::install`]): the API version first, then the release's
//!   manifest, which must be the list's plugin (its id, API and version), then the DLL, whose
//!   SHA-256 must be the list's. Nothing is placed before all of that holds.
//! - By `owner/repo` ([`Market::install_repo`]): the repo's latest release on GitHub, with only
//!   its manifest and API version checked, as for a plugin not in the list (yet).
//! - A download collects in `<plugins>\.incoming\<id>\`, never where a plugin loads from, and is
//!   deleted when it fails.
//! - Placing: the old DLL is renamed `<dll>.old` (Windows renames a DLL a running Prestissimo has
//!   loaded, but never overwrites or deletes one), `manifest.toml.new` is written, the new DLL is
//!   renamed in, then `manifest.toml.new` is renamed over `manifest.toml`. A failure on the way
//!   puts the old DLL back. A Prestissimo still running keeps the old plugin until it quits.
//! - Removing deletes the plugin's folder. A DLL still loaded is renamed `.old`, the manifest
//!   goes and a `removed` file is left: the folder goes as the player next starts.
//! - [`tidy`], as the player starts and before any plugin loads, finishes what was cut off: an
//!   install stopped between its steps, `.old` files, a removed plugin's folder and `.incoming`.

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

impl Market {
    /// Installs (or reinstalls) a plugin from the plugin list. See the module's notes for the
    /// order of its checks. Blocking.
    pub fn install(&self, entry: &IndexEntry) -> Result<Installed, String> {
        if entry.api != API_VERSION {
            return Err(format!("{} is made for plugin API {}; this Prestissimo speaks {API_VERSION}.", entry.name, entry.api));
        }
        check_id(&entry.id)?;
        let (manifest, text) = fetch_manifest(&entry.manifest)?;
        for (field, release, list) in [("id", manifest.id.clone(), entry.id.clone()), ("API", manifest.api.to_string(), entry.api.to_string()), ("version", manifest.version.clone(), entry.version.clone())] {
            if release != list {
                return Err(format!("The release's manifest has the {field} {release}, but the plugin list says {list}, so nothing was installed."));
            }
        }
        self.fetch_and_place(&manifest, &text, &entry.dll, Some(&entry.sha256))
    }

    /// Installs (or reinstalls) the latest release of the GitHub repo `owner/repo`: its manifest
    /// and its API version are checked, and nothing else. Blocking.
    pub fn install_repo(&self, owner_repo: &str) -> Result<Installed, String> {
        let (manifest, text, base) = self.latest_release(owner_repo)?;
        let dll = format!("{base}{}", encode(&manifest.dll_name()));
        self.fetch_and_place(&manifest, &text, &dll, None)
    }

    /// Updates plugin `id`: from the plugin list when it lists the plugin (and a newer version),
    /// otherwise from the latest release of the repository its manifest names, when that is on
    /// GitHub. None when the installed version is the newest. Blocking.
    pub fn update(&self, id: &str, index: &Index) -> Result<Option<Installed>, String> {
        check_id(id)?;
        let installed = self.installed(id)?;
        if let Some(entry) = index.get(id) {
            return if newer(&entry.version, &installed.version) { self.install(entry).map(Some) } else { Ok(None) };
        }
        let Some((owner, repo)) = github_repo(&installed.repository) else {
            return Err(format!("{} is not in the plugin list, and its repository is not on GitHub, so it cannot be updated here.", installed.name));
        };
        let (manifest, text, base) = self.latest_release(&format!("{owner}/{repo}"))?;
        if !newer(&manifest.version, &installed.version) {
            return Ok(None);
        }
        let dll = format!("{base}{}", encode(&manifest.dll_name()));
        self.fetch_and_place(&manifest, &text, &dll, None).map(Some)
    }

    /// Removes plugin `id`: its folder deleted, or, with its DLL still loaded, emptied but for
    /// that DLL (renamed `.old`) and a `removed` file, to go at the next start.
    pub fn remove(&self, id: &str) -> Result<Removed, String> {
        check_id(id)?;
        let dir = self.root.join(id);
        if !dir.is_dir() {
            return Err(format!("No plugin {id} is installed."));
        }
        let failed = |e: std::io::Error| format!("The plugin {id} could not be removed: {}", sentence(&e.to_string()));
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

    /// The manifest of the latest release of `owner/repo`, its text, and the address its files
    /// download from.
    fn latest_release(&self, owner_repo_text: &str) -> Result<(Manifest, String, String), String> {
        let Some((owner, repo)) = owner_repo(owner_repo_text) else {
            return Err(format!("\"{owner_repo_text}\" is not a GitHub repository: give it as owner/repo, in letters, digits, -, _ and ."));
        };
        let base = format!("{}/{owner}/{repo}/releases/latest/download/", self.github);
        let (manifest, text) = fetch_manifest(&format!("{base}manifest.toml"))?;
        if manifest.api != API_VERSION {
            return Err(format!("{} is made for plugin API {}; this Prestissimo speaks {API_VERSION}.", manifest.name, manifest.api));
        }
        Ok((manifest, text, base))
    }

    /// Downloads the DLL at `url` into `.incoming`, checked against `sha256` when given, then
    /// places it with the manifest.
    fn fetch_and_place(&self, manifest: &Manifest, text: &str, url: &str, sha256: Option<&str>) -> Result<Installed, String> {
        let incoming = self.root.join(INCOMING).join(&manifest.id);
        let part = incoming.join(format!("{}.part", manifest.dll_name()));
        let result = download(url, &part, sha256).and_then(|()| self.place(manifest, text, &part));
        let _ = std::fs::remove_dir_all(&incoming);
        let _ = std::fs::remove_dir(self.root.join(INCOMING));
        result
    }

    /// Puts a downloaded DLL (`part`) and its manifest in the plugin's folder: the old DLL aside,
    /// `manifest.toml.new` written, the new DLL in, then the manifest renamed over the old one.
    /// A failure puts the old DLL back.
    fn place(&self, manifest: &Manifest, text: &str, part: &Path) -> Result<Installed, String> {
        let dir = self.root.join(&manifest.id);
        let failed = |e: std::io::Error| format!("{} could not be put in place: {}", manifest.name, sentence(&e.to_string()));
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
                return Err(failed(e));
            }
            moved.push((old.clone(), to));
        }
        let new_manifest = dir.join(NEW_MANIFEST);
        let target = dir.join(manifest.dll_name());
        let steps = write_synced(&new_manifest, text.as_bytes()).and_then(|()| std::fs::rename(part, &target)).and_then(|()| std::fs::rename(&new_manifest, dir.join("manifest.toml")));
        if let Err(e) = steps {
            // Undone where it can be: the new manifest and DLL out, the old DLL back. What cannot
            // be undone now, tidy finishes at the next start.
            if remove_if_there(&new_manifest).is_ok() && (!target.exists() || std::fs::remove_file(&target).is_ok()) {
                put_back(&moved);
            }
            return Err(failed(e));
        }
        let _ = remove_if_there(&dir.join(REMOVED));
        // Gone now unless a running Prestissimo holds it; then tidy deletes it at the next start.
        for (_, to) in &moved {
            let _ = std::fs::remove_file(to);
        }
        Ok(Installed { id: manifest.id.clone(), name: manifest.name.clone(), version: manifest.version.clone(), before: before.map(|m| m.version) })
    }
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
/// waits for the next start.
pub fn tidy(root: &Path) {
    let _ = std::fs::remove_dir_all(root.join(INCOMING));
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.filter_map(Result::ok) {
        let dir = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') || !dir.is_dir() {
            continue;
        }
        tidy_folder(&dir);
    }
}

fn tidy_folder(dir: &Path) {
    let manifest = dir.join("manifest.toml");
    let new_manifest = dir.join(NEW_MANIFEST);
    // An install cut off: finished when its new DLL came in (the old one went aside before the
    // new manifest was written), otherwise undone.
    if new_manifest.exists() {
        let finished = std::fs::read_to_string(&new_manifest).ok().and_then(|text| Manifest::parse(&text).ok()).is_some_and(|m| dir.join(m.dll_name()).is_file());
        let _ = if finished { std::fs::rename(&new_manifest, &manifest) } else { std::fs::remove_file(&new_manifest) };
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
