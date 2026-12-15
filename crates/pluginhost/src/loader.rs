//! Finding plugin folders and loading their DLLs.

use crate::manifest::Manifest;
use crate::market::{read_source, Source, REMOVED};
use prestissimo_plugin::abi::{ApiFn, StartFn};
use prestissimo_plugin::API_VERSION;
use std::path::{Path, PathBuf};

const API_SYMBOL: &[u8] = b"prestissimo_plugin_api\0";
const START_SYMBOL: &[u8] = b"prestissimo_plugin_start\0";

/// A folder in the plugins folder, with its manifest or why it could not be read, and where
/// Prestissimo installed it from (None: by hand).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub dir: PathBuf,
    pub manifest: Result<Manifest, String>,
    pub source: Option<Source>,
}

/// Every folder in `root`, sorted by name, with its manifest read. Files beside the folders are
/// ignored, and a missing `root` holds nothing. So are folders whose names start with `.` (where
/// downloads collect) and the folder of a plugin removed while it ran, which goes at the next
/// start (it holds a `removed` file and no manifest).
pub fn discover(root: &Path) -> Vec<Found> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found: Vec<Found> = entries
        .filter_map(Result::ok)
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path())
        // `is_dir` follows links, so a folder can point at a plugin's build folder.
        .filter(|dir| dir.is_dir())
        .filter_map(|dir| {
            let manifest = match std::fs::read_to_string(dir.join("manifest.toml")) {
                Ok(text) => Manifest::parse(&text),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if dir.join(REMOVED).exists() {
                        return None;
                    }
                    Err("The folder has no manifest.toml.".to_string())
                }
                Err(e) => Err(format!("manifest.toml could not be read: {}", sentence(&e.to_string()))),
            };
            let source = read_source(&dir);
            Some(Found { dir, manifest, source })
        })
        .collect();
    found.sort_by_cached_key(|f| {
        let name = folder_name(&f.dir);
        (name.to_lowercase(), name)
    });
    found
}

/// Why a plugin did not load. Its `Display` is one plain sentence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// The manifest is missing or wrong; the text says how.
    Manifest(String),
    /// The folder's name is not the manifest's id.
    FolderMismatch { folder: String, id: String },
    /// Built for another plugin API version than this Prestissimo's.
    Api { plugin: u32, host: u32 },
    MissingDll(PathBuf),
    /// The DLL does not export this function.
    Symbol(String),
    /// Windows could not load the DLL; the text says why.
    Load(String),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Manifest(why) => f.write_str(&sentence(why)),
            LoadError::FolderMismatch { folder, id } => {
                write!(f, "The folder {folder} holds the plugin {id}, so it was skipped: a plugin loads only from a folder named after its id.")
            }
            LoadError::Api { plugin, host } => write!(f, "The plugin was built for plugin API version {plugin}, and this Prestissimo runs version {host}."),
            LoadError::MissingDll(path) => write!(f, "The plugin's DLL is missing: {}.", path.display()),
            LoadError::Symbol(name) => write!(f, "The DLL does not export {name}, so it is not a Prestissimo plugin."),
            LoadError::Load(why) => write!(f, "Windows could not load the DLL: {}", sentence(why)),
        }
    }
}

impl std::error::Error for LoadError {}

/// A plugin's DLL, loaded, with its API version checked. Not started yet.
pub struct PluginDll {
    pub manifest: Manifest,
    lib: libloading::Library,
    start: StartFn,
}

impl std::fmt::Debug for PluginDll {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginDll").field("manifest", &self.manifest).finish_non_exhaustive()
    }
}

impl PluginDll {
    /// The API version the DLL itself reports.
    pub fn api(&self) -> u32 {
        // SAFETY: `load` found this symbol with this type, and the library is still loaded.
        unsafe { self.lib.get::<ApiFn>(API_SYMBOL).map(|api| api()).unwrap_or(0) }
    }

    /// The DLL's `prestissimo_plugin_start`. It is valid only while this `PluginDll` lives.
    pub fn start_fn(&self) -> StartFn {
        self.start
    }

    /// The manifest, the library (which must stay loaded while the plugin runs) and its start
    /// function.
    pub(crate) fn into_parts(self) -> (Manifest, libloading::Library, StartFn) {
        (self.manifest, self.lib, self.start)
    }
}

/// Loads a found plugin's DLL. It checks, in order: the manifest, that the folder is named after
/// the id, the manifest's API version, that the DLL is there, that Windows loads it, and the API
/// version the DLL reports, before it looks for the start function.
pub fn load(found: &Found) -> Result<PluginDll, LoadError> {
    let manifest = found.manifest.clone().map_err(LoadError::Manifest)?;
    let folder = folder_name(&found.dir);
    // Windows folder names ignore case, so `Fixture` is the folder of `fixture`.
    if !folder.eq_ignore_ascii_case(&manifest.id) {
        return Err(LoadError::FolderMismatch { folder, id: manifest.id });
    }
    if manifest.api != API_VERSION {
        return Err(LoadError::Api { plugin: manifest.api, host: API_VERSION });
    }
    let path = found.dir.join(manifest.dll_name());
    if !path.is_file() {
        return Err(LoadError::MissingDll(path));
    }
    let lib = open(&path).map_err(|e| LoadError::Load(windows_reason(&e)))?;
    // SAFETY: the symbols are looked up with the types `export!` gives them. Calling
    // `prestissimo_plugin_api` runs no plugin code beyond returning a number.
    let version = unsafe { lib.get::<ApiFn>(API_SYMBOL).map(|api| api()) }.map_err(|_| LoadError::Symbol("prestissimo_plugin_api".into()))?;
    if version != API_VERSION {
        return Err(LoadError::Api { plugin: version, host: API_VERSION });
    }
    // SAFETY: as above; the function pointer is kept only with the library that holds it.
    let start = unsafe { lib.get::<StartFn>(START_SYMBOL).map(|start| *start) }.map_err(|_| LoadError::Symbol("prestissimo_plugin_start".into()))?;
    Ok(PluginDll { manifest, lib, start })
}

/// Why Windows did not load a DLL, in its own words: libloading's message only names the function
/// that failed, and Windows' reason is the error's source.
fn windows_reason(e: &libloading::Error) -> String {
    let reason = std::error::Error::source(e).map_or_else(|| e.to_string(), |source| source.to_string());
    // Windows' text for a bad file has a placeholder for the file's name.
    reason.replace("%1 is", "It is")
}

/// Loads a DLL so that DLLs beside it are found first, then the usual system folders.
fn open(path: &Path) -> Result<libloading::Library, libloading::Error> {
    #[cfg(windows)]
    {
        use libloading::os::windows::{Library, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR};
        // Windows needs a full path to search the DLL's own folder, and the plugins folder may be
        // given as a relative one.
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        // SAFETY: loading runs the DLL's initialisation, which is the point: it is a plugin the
        // user put in the plugins folder.
        unsafe { Library::load_with_flags(path, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) }.map(Into::into)
    }
    #[cfg(not(windows))]
    {
        // SAFETY: as above.
        unsafe { libloading::Library::new(path) }
    }
}

fn folder_name(dir: &Path) -> String {
    dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// One line, ending in a full stop.
fn sentence(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{}.", joined.trim_end_matches('.'))
}
