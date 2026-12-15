//! The plugin marketplace's side of the host: the list of plugins (the index), fetched when asked
//! and kept for a day, and installing, updating and removing plugins ([`install`]), with [`tidy`]
//! as the player starts. Each plugin installed here records where it came from ([`Source`]), and
//! updates come only from there.
//!
//! - The index is `index.json` in the index repo ([`INDEX_URL`]), which its workflow writes every
//!   hour. Prestissimo reads only that file, never GitHub's API, so users never meet its rate
//!   limits.
//! - It is fetched when the marketplace opens or a command needs it, never in the background, and
//!   kept in `%LOCALAPPDATA%\prestissimo\plugin-index.json` for [`CACHE_FOR`]. A fetch that fails
//!   gives the list kept, marked stale.
//! - Every address fetched is `https`, or on this PC (`127.0.0.1`, `localhost`: the tests).
//!   Redirects are followed, at most [`MAX_REDIRECTS`], each held to the same rule.
//! - An entry that is not sound is dropped: an id the manifest's rules refuse ([`check_id`]), an
//!   address that breaks the rule above, a repository that is not `https://github.com/<owner>/<repo>`,
//!   a SHA-256 that is not 64 hex digits, a `repo_id` that is not a whole number, an empty name
//!   or version, or a second entry with an id already taken. Control characters in its text
//!   become spaces, so none reaches the screen.
//!
//! Everything here blocks: call it from a worker thread, never from a UI thread.

mod install;
mod source;

pub use install::{newer, tidy, Installed, Removed, DLL_MAX, MANIFEST_MAX};
pub(crate) use install::REMOVED;
pub use source::{read_source, same_repository, Home, Source};

use crate::manifest::check_id;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The index the plugin list comes from.
pub const INDEX_URL: &str = "https://raw.githubusercontent.com/latticelabs-au/prestissimo-plugins/main/index.json";
/// Where `owner/repo` installs and updates come from: `<GITHUB>/<owner>/<repo>/releases/latest/download/<file>`.
pub const GITHUB: &str = "https://github.com";
/// How long the plugin list is kept before it is fetched again.
pub const CACHE_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// The largest plugin list read.
pub const INDEX_MAX: u64 = 8 << 20;
/// The most redirects followed for one address.
pub const MAX_REDIRECTS: usize = 5;

/// The plugin list. Unknown fields are ignored, so a newer index still reads.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Index {
    pub version: u32,
    /// When the index workflow wrote it.
    #[serde(default)]
    pub generated: String,
    pub plugins: Vec<IndexEntry>,
}

/// One plugin in the list: its manifest's fields, and its latest release's files.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct IndexEntry {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    /// `https://github.com/<owner>/<repo>`.
    pub repository: String,
    /// GitHub's id for the repository, which stays the same when it is renamed or moves to
    /// another owner. A list from before it was given has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<u64>,
    pub version: String,
    /// The plugin API version it was built against.
    pub api: u32,
    /// The release's `manifest.toml`, to download.
    pub manifest: String,
    /// The release's DLL, to download.
    pub dll: String,
    /// The DLL's SHA-256, 64 hex digits in lower case.
    pub sha256: String,
}

/// The index as it arrives, before its entries are checked one by one.
#[derive(Deserialize)]
struct Raw {
    version: u32,
    #[serde(default)]
    generated: String,
    #[serde(default)]
    plugins: Vec<serde_json::Value>,
}

impl Index {
    /// Reads an index. A version other than 1 is refused whole; an entry that is not sound is
    /// dropped (see the module's notes). The error is one sentence.
    pub fn parse(bytes: &[u8]) -> Result<Index, String> {
        let raw: Raw = serde_json::from_slice(bytes).map_err(|e| format!("The list of plugins could not be read: {}", sentence(&e.to_string())))?;
        Index::sound(raw)
    }

    fn sound(raw: Raw) -> Result<Index, String> {
        if raw.version != 1 {
            return Err("The plugin list is made for a newer Prestissimo.".into());
        }
        let mut taken = HashSet::new();
        let plugins = raw
            .plugins
            .into_iter()
            .filter_map(|value| serde_json::from_value::<IndexEntry>(value).ok())
            .filter_map(IndexEntry::sound)
            .filter(|entry| taken.insert(entry.id.clone()))
            .collect();
        Ok(Index { version: 1, generated: clean(&raw.generated), plugins })
    }

    /// The plugin with this id.
    pub fn get(&self, id: &str) -> Option<&IndexEntry> {
        self.plugins.iter().find(|p| p.id == id)
    }

    /// The plugin with this id, when it comes from the repository `home`: the list's version of a
    /// plugin installed from there, also under a new address once that repository was renamed
    /// (see [`Home::is`]). A plugin of another repository with the same id is never one.
    pub fn listed_from(&self, id: &str, home: &Home) -> Option<&IndexEntry> {
        self.get(id).filter(|p| home.lists(p))
    }
}

impl IndexEntry {
    /// The entry, its text cleaned, or None when it is not sound.
    fn sound(mut self) -> Option<IndexEntry> {
        check_id(&self.id).ok()?;
        if !sound_address(&self.manifest) || !sound_address(&self.dll) || github_repo(&self.repository).is_none() {
            return None;
        }
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        self.sha256.make_ascii_lowercase();
        // GitHub's ids start at 1.
        self.repo_id = self.repo_id.filter(|&id| id > 0);
        for text in [&mut self.name, &mut self.author, &mut self.description, &mut self.version] {
            *text = clean(text);
        }
        (!self.name.is_empty() && !self.version.is_empty()).then_some(self)
    }
}

/// Text with each control character (a line break, an escape) made a space, and trimmed.
fn clean(text: &str) -> String {
    let cleaned: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    cleaned.trim().to_owned()
}

/// Whether `url` may be fetched: `https`, or `http` on this PC (`127.0.0.1`, `localhost`).
pub fn sound_address(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else { return false };
    let (Some(scheme), Some(host)) = (uri.scheme_str(), uri.host()) else { return false };
    if host.is_empty() {
        return false;
    }
    if scheme.eq_ignore_ascii_case("https") {
        true
    } else if scheme.eq_ignore_ascii_case("http") {
        host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1"
    } else {
        false
    }
}

/// `owner` and `repo` of `https://github.com/<owner>/<repo>`, when that is all the address is.
pub fn github_repo(url: &str) -> Option<(&str, &str)> {
    owner_repo(url.strip_prefix("https://github.com/")?)
}

/// `owner` and `repo` of `owner/repo`: each letters, digits, `-`, `_` and `.`, and not only dots.
pub fn owner_repo(text: &str) -> Option<(&str, &str)> {
    let (owner, repo) = text.split_once('/')?;
    let sound = |name: &str| {
        !name.is_empty() && name.len() <= 100 && !name.bytes().all(|b| b == b'.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    (sound(owner) && sound(repo)).then_some((owner, repo))
}

/// The plugin list as fetched or kept.
#[derive(Clone, Debug, PartialEq)]
pub struct Fetched {
    pub index: Index,
    /// When it was fetched.
    pub at: SystemTime,
    /// A fetch failed and this is the list kept, or the list kept is over a day old.
    pub stale: bool,
}

/// The marketplace: where the list comes from, where `owner/repo` releases come from, the plugins
/// folder and the file the list is kept in.
#[derive(Clone, Debug)]
pub struct Market {
    index_url: String,
    github: String,
    root: PathBuf,
    cache: PathBuf,
}

/// The kept list on disk: when it was fetched (seconds since 1970) and the list.
#[derive(Serialize)]
struct CacheOut<'a> {
    at: u64,
    index: &'a Index,
}

#[derive(Deserialize)]
struct CacheIn {
    at: u64,
    index: Raw,
}

impl Market {
    pub fn new(index_url: String, github: String, root: PathBuf, cache: PathBuf) -> Market {
        Market { index_url, github: github.trim_end_matches('/').to_owned(), root, cache }
    }

    /// The real index, GitHub, `%LOCALAPPDATA%\prestissimo\plugins` and
    /// `%LOCALAPPDATA%\prestissimo\plugin-index.json`. None without a full `%LOCALAPPDATA%`.
    pub fn standard() -> Option<Market> {
        let cache = crate::under(std::env::var_os("LOCALAPPDATA"), &["prestissimo", "plugin-index.json"])?;
        Some(Market::new(INDEX_URL.into(), GITHUB.into(), crate::plugins_dir()?, cache))
    }

    /// The plugins folder.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where `owner/repo` releases come from.
    pub fn github(&self) -> &str {
        &self.github
    }

    /// The plugin list: the one kept while it is younger than [`CACHE_FOR`] at `now`, otherwise
    /// fetched and kept. A fetch that fails gives the one kept, stale; with none kept, why.
    pub fn index(&self, now: SystemTime) -> Result<Fetched, String> {
        let kept = self.kept(now);
        if let Some(kept) = kept.as_ref().filter(|k| !k.stale) {
            return Ok(kept.clone());
        }
        match get(&self.index_url, INDEX_MAX, "The list of plugins").and_then(|bytes| Index::parse(&bytes)) {
            Ok(index) => {
                self.keep(&index, now);
                Ok(Fetched { index, at: now, stale: false })
            }
            Err(why) => kept.map(|k| Fetched { stale: true, ..k }).ok_or(why),
        }
    }

    /// The plugin list kept on disk, if any. Never the network.
    pub fn cached(&self) -> Option<Fetched> {
        self.kept(SystemTime::now())
    }

    /// The list kept, stale when it is [`CACHE_FOR`] old or more at `now` (or from after `now`).
    fn kept(&self, now: SystemTime) -> Option<Fetched> {
        let file = std::fs::File::open(&self.cache).ok()?;
        let mut bytes = Vec::new();
        // Twice the index's limit: the kept form is a little larger than the index.
        file.take(2 * INDEX_MAX).read_to_end(&mut bytes).ok()?;
        let kept: CacheIn = serde_json::from_slice(&bytes).ok()?;
        let index = Index::sound(kept.index).ok()?;
        let at = UNIX_EPOCH + Duration::from_secs(kept.at);
        let fresh = now.duration_since(at).is_ok_and(|age| age < CACHE_FOR);
        Some(Fetched { index, at, stale: !fresh })
    }

    /// Keeps the list, fetched at `now`: written beside the cache, then renamed over it, so a
    /// reader never sees half of it. A failure leaves the old one.
    fn keep(&self, index: &Index, now: SystemTime) {
        let at = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let Ok(bytes) = serde_json::to_vec(&CacheOut { at, index }) else { return };
        let Some(dir) = self.cache.parent() else { return };
        let mut name = self.cache.file_name().map(|n| n.to_os_string()).unwrap_or_default();
        name.push(format!(".{}.tmp", std::process::id()));
        let temp = dir.join(name);
        let written = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&temp, &bytes)).and_then(|()| std::fs::rename(&temp, &self.cache));
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
    }
}

/// The agent for the marketplace's fetches: it trusts what Windows trusts, and follows no
/// redirect itself ([`open`] does, checking each address).
pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_resolve(Some(Duration::from_secs(10)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .user_agent(format!("Prestissimo/{}", env!("CARGO_PKG_VERSION")))
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .build()
        .into()
}

/// Asks for `url`, following up to [`MAX_REDIRECTS`] redirects, each address held to
/// [`sound_address`]. The answer once it is a 200. `what` starts each sentence of an error
/// ("The list of plugins").
pub(crate) fn open(url: &str, what: &str) -> Result<ureq::http::Response<ureq::Body>, String> {
    let agent = agent();
    let mut url = url.to_owned();
    for _ in 0..=MAX_REDIRECTS {
        if !sound_address(&url) {
            return Err(format!("{what} is not at an https address, so it was not fetched."));
        }
        let response = agent.get(&url).call().map_err(|e| format!("{what} could not be fetched ({}).", network(e)))?;
        let status = response.status().as_u16();
        match status {
            200 => return Ok(response),
            301 | 302 | 303 | 307 | 308 => {
                let location = response.headers().get("location").and_then(|v| v.to_str().ok()).ok_or_else(|| format!("{what} moved, but the server did not say where."))?;
                url = resolve(&url, location).ok_or_else(|| format!("{what} moved to an address that is not one."))?;
            }
            404 => return Err(format!("{what} could not be fetched: it was not found.")),
            _ => return Err(format!("{what} could not be fetched: the server answered {status}.")),
        }
    }
    Err(format!("{what} moved more than {MAX_REDIRECTS} times, so it was not fetched."))
}

/// The bytes at `url`, at most `limit` of them: more is refused without reading on.
pub(crate) fn get(url: &str, limit: u64, what: &str) -> Result<Vec<u8>, String> {
    let response = open(url, what)?;
    let over = || format!("{what} is larger than {}, so it was not read.", size(limit));
    if length(&response).is_some_and(|l| l > limit) {
        return Err(over());
    }
    let mut bytes = Vec::new();
    response.into_body().into_reader().take(limit + 1).read_to_end(&mut bytes).map_err(|e| format!("{what} could not be fetched (the connection was cut: {}).", sentence(&e.to_string()).trim_end_matches('.')))?;
    if bytes.len() as u64 > limit {
        return Err(over());
    }
    Ok(bytes)
}

/// The answer's Content-Length, when it gives one.
pub(crate) fn length(response: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    response.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok())
}

/// A limit in words: "8 MiB", "64 KiB".
pub(crate) fn size(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{} MiB", bytes >> 20)
    } else {
        format!("{} KiB", bytes >> 10)
    }
}

/// A redirect's `Location` made a full address against the address that gave it.
fn resolve(base: &str, location: &str) -> Option<String> {
    let location = location.trim();
    if location.contains("://") {
        return Some(location.to_owned());
    }
    let uri = base.parse::<ureq::http::Uri>().ok()?;
    let (scheme, authority) = (uri.scheme_str()?, uri.authority()?.as_str());
    if let Some(rest) = location.strip_prefix("//") {
        return Some(format!("{scheme}://{rest}"));
    }
    if location.starts_with('/') {
        return Some(format!("{scheme}://{authority}{location}"));
    }
    let path = uri.path();
    let folder = &path[..path.rfind('/').map_or(0, |i| i + 1)];
    Some(format!("{scheme}://{authority}{}{location}", if folder.is_empty() { "/" } else { folder }))
}

/// What a failed connection means, in a few words.
fn network(e: ureq::Error) -> String {
    use std::io::ErrorKind;
    match e {
        ureq::Error::Io(io) => match io.kind() {
            ErrorKind::ConnectionRefused => "nothing answers there".into(),
            ErrorKind::TimedOut => "the server did not answer in time".into(),
            ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::UnexpectedEof => "the connection was cut".into(),
            _ => format!("the connection failed: {}", sentence(&io.to_string()).trim_end_matches('.')),
        },
        ureq::Error::HostNotFound => "no network, or the server's name cannot be found".into(),
        ureq::Error::Timeout(_) => "the server did not answer in time".into(),
        ureq::Error::ConnectionFailed => "the connection failed".into(),
        ureq::Error::Rustls(_) => "a secure connection could not be made".into(),
        other => sentence(&other.to_string()).trim_end_matches('.').to_owned(),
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
    fn addresses_redirects_and_repositories() {
        for good in ["https://github.com/a/b/releases/latest/download/x.dll", "http://127.0.0.1:8080/x", "http://localhost/x", "HTTPS://objects.githubusercontent.com/x"] {
            assert!(sound_address(good), "{good}");
        }
        for bad in ["http://example.com/x", "http://localhost.example.com/x", "http://127.0.0.1.example.com/x", "ftp://example.com/x", "file:///C:/x.dll", "/x", "", "https://", "http://127.0.0.2/x"] {
            assert!(!sound_address(bad), "{bad}");
        }
        assert_eq!(resolve("https://a.test/x/y.json", "https://b.test/z").as_deref(), Some("https://b.test/z"));
        assert_eq!(resolve("https://a.test/x/y.json", "/z").as_deref(), Some("https://a.test/z"));
        assert_eq!(resolve("https://a.test/x/y.json", "//c.test/z").as_deref(), Some("https://c.test/z"));
        assert_eq!(resolve("https://a.test/x/y.json", "z").as_deref(), Some("https://a.test/x/z"));
        assert_eq!(github_repo("https://github.com/owner/repo.rs"), Some(("owner", "repo.rs")));
        for bad in ["https://github.com/owner", "https://github.com/owner/repo/", "https://github.com/owner/..", "https://github.com/../repo", "http://github.com/a/b", "https://github.com.evil/a/b", "https://github.com/a b/c"] {
            assert_eq!(github_repo(bad), None, "{bad}");
        }
        assert_eq!(size(INDEX_MAX), "8 MiB");
        assert_eq!(size(64 << 10), "64 KiB");
    }
}
