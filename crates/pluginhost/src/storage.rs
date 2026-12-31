//! A plugin's storage, in its data folder (`%APPDATA%\prestissimo\plugin-data\<id>`, see
//! [`crate::data_dir`]):
//!
//! - `settings.json`: a small store of JSON values by key. It is read at the first call and kept,
//!   and written whole on each change: to a new file beside it, then renamed over it, so it is
//!   never left half written.
//! - `secrets.json`: secrets by key, encrypted to the user's Windows account, in a file only that
//!   account can open from the moment it exists (prestissimo-secrets, which also reads it). It is
//!   rewritten the same way, through a new file made owner-only. A plain `secrets.json` from an
//!   earlier release is encrypted as it is read, and every plugin's as the player that runs
//!   plugins starts ([`encrypt_plain_secrets`]), those nothing asks for included. A secret's text
//!   is never logged, and no Debug form shows it.
//!
//! A file that cannot be read as JSON (edited by hand, say) is moved aside to `.bad` beside it,
//! and the store starts empty: a plugin is never left unable to keep its settings. So is a
//! `secrets.json` another Windows account, or this account on another PC, encrypted: the plugin
//! asks for its sign-in again.
//!
//! Nothing is made on disk until something is stored, or the folder is asked for.

use prestissimo_plugin::serde_json::{self, Map, Value};
use prestissimo_plugin::Hidden;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

const SETTINGS: &str = "settings.json";
const SECRETS: &str = "secrets.json";

/// One plugin's settings and secrets, in its data folder.
pub struct Storage {
    dir: PathBuf,
    /// Read at the first call.
    settings: Option<Map<String, Value>>,
    secrets: Option<BTreeMap<String, Hidden>>,
    /// What the host should log about this storage (a file moved aside), once.
    note: Option<String>,
}

impl std::fmt::Debug for Storage {
    /// The folder, and how many of each are kept: never a value.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Storage")
            .field("dir", &self.dir)
            .field("settings", &self.settings.as_ref().map(Map::len))
            .field("secrets", &self.secrets.as_ref().map(BTreeMap::len))
            .finish()
    }
}

/// The file's name, for a sentence.
fn name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// One line of an error, without its trailing full stop.
fn plain(e: &impl std::fmt::Display) -> String {
    e.to_string().split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches('.').to_string()
}

/// Moves a store's file aside to `.bad`, with a note: what `why` says (given the aside's name).
fn set_aside(path: &Path, note: &mut Option<String>, why: impl FnOnce(&str) -> String) -> Result<(), String> {
    let aside = path.with_extension("json.bad");
    std::fs::rename(path, &aside).map_err(|e| format!("Prestissimo could not move {} aside: {}.", name(path), plain(&e)))?;
    *note = Some(why(&name(&aside)));
    Ok(())
}

/// A store from its file's bytes. Not JSON of the right shape: the file is moved aside to
/// `.bad`, with a note saying so, and the store starts empty.
fn parse<T: DeserializeOwned + Default>(path: &Path, bytes: &[u8], note: &mut Option<String>) -> Result<T, String> {
    match serde_json::from_slice(bytes) {
        Ok(store) => Ok(store),
        Err(_) => {
            set_aside(path, note, |aside| format!("Prestissimo could not read {} and moved it aside to {aside}.", name(path)))?;
            Ok(T::default())
        }
    }
}

/// Reads the settings. A file that is not there is an empty store.
fn read<T: DeserializeOwned + Default>(path: &Path, note: &mut Option<String>) -> Result<T, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("Prestissimo could not read {}: {}.", name(path), plain(&e))),
    };
    parse(path, &bytes, note)
}

/// Reads the secrets, decrypted. A file that is not there is an empty store; one this account
/// cannot decrypt is moved aside, with a note, and is an empty store too, so the plugin asks for
/// its sign-in again.
fn read_secrets<T: DeserializeOwned + Default>(path: &Path, note: &mut Option<String>) -> Result<T, String> {
    match prestissimo_secrets::read(path) {
        Ok(Some(bytes)) => parse(path, bytes.as_bytes(), note),
        Ok(None) => Ok(T::default()),
        Err(prestissimo_secrets::Error::NotThisAccount(_)) => {
            set_aside(path, note, |aside| {
                format!(
                    "Prestissimo could not read {}: it was encrypted by another Windows account or on another PC. It moved it aside to {aside}, \
                     so the plugin asks for its sign-in again.",
                    name(path)
                )
            })?;
            Ok(T::default())
        }
        // Kept as it is: a moment's failure passes, and a file this account may not open is not
        // moved aside without asking.
        Err(prestissimo_secrets::Error::Io(_, e) | prestissimo_secrets::Error::Unreadable(_, e)) => {
            Err(format!("Prestissimo could not read {}: {}.", name(path), plain(&e)))
        }
    }
}

/// Writes the whole settings store: to a new file beside it, synced, then renamed over it.
fn write<T: Serialize>(path: &Path, store: &T) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("Prestissimo could not write {}: {}.", name(path), plain(&e));
    let bytes = serde_json::to_vec_pretty(store).map_err(|e| format!("Prestissimo could not write {}: {}.", name(path), plain(&e)))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    let new = path.with_extension("json.new");
    // One left by a write that failed half way.
    let _ = std::fs::remove_file(&new);
    let written = (|| {
        let mut file = std::fs::File::create(&new)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&new, path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&new);
        return Err(failed(e));
    }
    Ok(())
}

/// Writes the whole secrets store, encrypted to the Windows account, through a new owner-only
/// file renamed over it (prestissimo-secrets). The JSON in memory is overwritten afterwards.
fn write_secrets<T: Serialize>(path: &Path, store: &T) -> Result<(), String> {
    let bytes = prestissimo_secrets::SecretBytes::from(
        serde_json::to_vec_pretty(store).map_err(|e| format!("Prestissimo could not write {}: {}.", name(path), plain(&e)))?,
    );
    prestissimo_secrets::write(path, bytes.as_bytes()).map_err(|e| format!("Prestissimo could not write {}: {}.", name(path), plain(&e)))
}

/// Encrypts each plugin's plain `secrets.json` from an earlier release under `root`
/// (`%APPDATA%\prestissimo\plugin-data`, [`crate::data_root`]), as the player that runs plugins
/// starts: those of plugins turned off, that cannot load or that were removed too, whose secrets
/// nothing else would read. An encrypted one is only looked at (its first bytes), never decrypted.
/// Blocks: a worker's job, never the UI thread's. Quiet: one that cannot be done now is tried at
/// the next start, and the plugin's own first read does it too. A folder that is a link is left.
pub fn encrypt_plain_secrets(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.filter_map(Result::ok) {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = prestissimo_secrets::encrypt_if_plain(&entry.path().join(SECRETS));
        }
    }
}

impl Storage {
    /// The storage in `dir`, the plugin's data folder. Nothing is read or made yet.
    pub fn new(dir: PathBuf) -> Storage {
        Storage { dir, settings: None, secrets: None, note: None }
    }

    /// The plugin's data folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// What the host should log about this storage since the last call, if anything.
    pub fn take_note(&mut self) -> Option<String> {
        self.note.take()
    }

    fn settings(&mut self) -> Result<&mut Map<String, Value>, String> {
        if self.settings.is_none() {
            self.settings = Some(read(&self.dir.join(SETTINGS), &mut self.note)?);
        }
        Ok(self.settings.get_or_insert_with(Map::new))
    }

    fn secrets(&mut self) -> Result<&mut BTreeMap<String, Hidden>, String> {
        if self.secrets.is_none() {
            self.secrets = Some(read_secrets(&self.dir.join(SECRETS), &mut self.note)?);
        }
        Ok(self.secrets.get_or_insert_with(BTreeMap::new))
    }

    /// A setting, when there is one.
    pub fn setting(&mut self, key: &str) -> Result<Option<Value>, String> {
        Ok(self.settings()?.get(key).cloned())
    }

    /// Keeps a setting, or removes it with `null`, and writes the file. Kept as it was when the
    /// file cannot be written.
    pub fn set_setting(&mut self, key: &str, value: Value) -> Result<(), String> {
        let path = self.dir.join(SETTINGS);
        let settings = self.settings()?;
        let mut changed = settings.clone();
        if value.is_null() {
            changed.remove(key);
        } else {
            changed.insert(key.to_owned(), value);
        }
        write(&path, &changed)?;
        self.settings = Some(changed);
        Ok(())
    }

    /// A secret, when there is one.
    pub fn secret(&mut self, key: &str) -> Result<Option<Hidden>, String> {
        Ok(self.secrets()?.get(key).cloned())
    }

    /// Keeps a secret, or removes it with `None`, and writes the encrypted, owner-only file. Kept
    /// as it was when the file cannot be written.
    pub fn set_secret(&mut self, key: &str, value: Option<Hidden>) -> Result<(), String> {
        let path = self.dir.join(SECRETS);
        let secrets = self.secrets()?;
        let mut changed = secrets.clone();
        match value {
            Some(value) => changed.insert(key.to_owned(), value),
            None => changed.remove(key),
        };
        write_secrets(&path, &changed)?;
        self.secrets = Some(changed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("prestissimo-plugin-storage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_file_that_is_not_json_is_moved_aside_and_the_store_starts_empty() {
        let dir = temp("bad");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SETTINGS), "{ not json").unwrap();
        let mut storage = Storage::new(dir.clone());
        assert_eq!(storage.setting("a"), Ok(None));
        assert_eq!(storage.take_note().as_deref(), Some("Prestissimo could not read settings.json and moved it aside to settings.json.bad."));
        assert_eq!(std::fs::read_to_string(dir.join("settings.json.bad")).unwrap(), "{ not json");
        storage.set_setting("a", Value::from(1)).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(SETTINGS)).unwrap().replace([' ', '\n'], ""), r#"{"a":1}"#);
        assert!(!dir.join("settings.json.new").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nothing_is_made_until_something_is_stored() {
        let dir = temp("lazy");
        let mut storage = Storage::new(dir.clone());
        assert_eq!(storage.setting("a"), Ok(None));
        assert_eq!(storage.secret("a"), Ok(None));
        assert!(!dir.exists());
        assert!(!format!("{storage:?}").contains("Hidden"));
    }
}
