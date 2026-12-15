//! What it takes to stay signed in, and the file that keeps it between runs.
//!
//! The file is `%APPDATA%\prestissimo\audiobookshelf.json` by default:
//!
//! ```json
//! { "server": "https://abs.example.com", "username": "alice", "refresh_token": "<refresh token>" }
//! ```
//!
//! or, when signed in with an API key, `"api_key"` instead of `"refresh_token"`. The password is
//! never saved. The file is written atomically (a new file renamed over the old one) and is
//! readable only by the current Windows user from the moment it exists.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// The name of the credentials file in `%APPDATA%\prestissimo`.
pub const FILE_NAME: &str = "audiobookshelf.json";

/// A credentials file is a few hundred bytes; anything far larger is not one.
const MAX_FILE: u64 = 256 * 1024;

/// How the client proves who it is.
#[derive(Clone, PartialEq, Eq)]
pub enum Auth {
    /// Signed in with a username and password. The refresh token renews the short-lived access
    /// token, and the server replaces it with a new one at every renewal.
    RefreshToken(String),
    /// An API key made in the server's settings (or the non-expiring token of a server older than
    /// 2.26). Sent as it is with every call and never renewed.
    ApiKey(String),
}

impl fmt::Debug for Auth {
    // The secret never appears in a debug print (or a panic message built from one).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Auth::RefreshToken(_) => f.write_str("RefreshToken(..)"),
            Auth::ApiKey(_) => f.write_str("ApiKey(..)"),
        }
    }
}

/// Everything needed to call the server again without the password: the server address, the
/// username (for display) and a refresh token or an API key. Never holds the password.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    /// The server address, normalized: `https://host[:port][/base path]`, no trailing slash.
    pub server: String,
    /// The account's username, for display.
    pub username: String,
    pub auth: Auth,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials").field("server", &self.server).field("username", &self.username).field("auth", &self.auth).finish()
    }
}

/// The JSON form of [`Credentials`].
#[derive(Serialize, Deserialize)]
struct FileForm {
    server: String,
    #[serde(default)]
    username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key: Option<String>,
}

impl Credentials {
    /// The credentials as the file holds them.
    pub fn to_json(&self) -> String {
        let (refresh_token, api_key) = match &self.auth {
            Auth::RefreshToken(t) => (Some(t.clone()), None),
            Auth::ApiKey(k) => (None, Some(k.clone())),
        };
        let form = FileForm { server: self.server.clone(), username: self.username.clone(), refresh_token, api_key };
        serde_json::to_string_pretty(&form).expect("plain strings always serialize")
    }

    /// Credentials from the file's text. Errors never quote the text (it holds a secret).
    pub fn from_json(text: &str) -> Result<Credentials> {
        let form: FileForm = serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|e| anyhow!("the Audiobookshelf credentials are not valid JSON (line {}, column {})", e.line(), e.column()))?;
        let auth = match (form.refresh_token.filter(|t| !t.is_empty()), form.api_key.filter(|k| !k.is_empty())) {
            (Some(t), None) => Auth::RefreshToken(t),
            (None, Some(k)) => Auth::ApiKey(k),
            (Some(_), Some(_)) => bail!("the Audiobookshelf credentials hold both a refresh token and an API key"),
            (None, None) => bail!("the Audiobookshelf credentials hold neither a refresh token nor an API key"),
        };
        let server = crate::util::normalize_server(&form.server)?;
        Ok(Credentials { server, username: form.username, auth })
    }
}

/// Where the credentials are kept between runs: a JSON file only the current user can read.
/// Cheap to clone; nothing is read or written until asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialStore {
    path: PathBuf,
}

impl CredentialStore {
    /// The store at `%APPDATA%\prestissimo\audiobookshelf.json`. Fails when APPDATA is not set.
    pub fn default_location() -> Result<CredentialStore> {
        let appdata = std::env::var_os("APPDATA").filter(|v| !v.is_empty());
        let Some(appdata) = appdata else { bail!("APPDATA is not set, so there is nowhere to keep the Audiobookshelf sign-in") };
        Ok(CredentialStore { path: PathBuf::from(appdata).join("prestissimo").join(FILE_NAME) })
    }

    /// A store at any path (tests, or a plugin's own folder).
    pub fn at(path: impl Into<PathBuf>) -> CredentialStore {
        CredentialStore { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The saved credentials, or `None` when nothing is saved. A file that cannot be read or is
    /// not a credentials file is an error.
    pub fn load(&self) -> Result<Option<Credentials>> {
        let size = match std::fs::metadata(&self.path) {
            Ok(m) => m.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", self.path.display())),
        };
        if size > MAX_FILE {
            bail!("{} is too large to be Audiobookshelf credentials", self.path.display());
        }
        let text = match std::fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", self.path.display())),
        };
        Credentials::from_json(&text).map(Some).with_context(|| format!("reading {}", self.path.display()))
    }

    /// Saves the credentials, replacing what was saved: a new file only the current user can
    /// open is written next to the old one and renamed over it, so a crash leaves the old file
    /// or the new one, never half of either. Creates the folder when needed.
    pub fn save(&self, credentials: &Credentials) -> Result<()> {
        let dir = self.path.parent().filter(|d| !d.as_os_str().is_empty()).ok_or_else(|| anyhow!("{} has no folder", self.path.display()))?;
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let tmp = temp_sibling(&self.path);
        let text = credentials.to_json();
        let written = (|| -> io::Result<()> {
            let mut f = crate::private_file::create_new(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, &self.path)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written.with_context(|| format!("saving the Audiobookshelf sign-in to {}", self.path.display()))
    }

    /// Deletes the saved credentials (signing out on this PC). Nothing saved is not an error.
    pub fn delete(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("deleting {}", self.path.display())),
        }
    }

    /// Whether the saved file can be opened by the current user only (its access list names this
    /// user, full control, and nobody else, with nothing inherited).
    pub fn is_private(&self) -> Result<bool> {
        crate::private_file::is_owner_only(&self.path).with_context(|| format!("reading who may open {}", self.path.display()))
    }
}

/// A not-yet-existing name next to `path` for a file that is about to replace it.
fn temp_sibling(path: &Path) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{name}.{}-{}.tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_json_form_round_trips_and_never_shows_secrets_in_debug() {
        let c = Credentials { server: "https://abs.example.com".into(), username: "alice".into(), auth: Auth::RefreshToken("rt-secret".into()) };
        let json = c.to_json();
        assert!(json.contains("\"refresh_token\"") && !json.contains("api_key") && !json.contains("password"), "{json}");
        assert_eq!(Credentials::from_json(&json).unwrap(), c);
        assert!(!format!("{c:?}").contains("rt-secret"));

        let k = Credentials { server: "http://10.20.30.2:13378".into(), username: "bob".into(), auth: Auth::ApiKey("key-secret".into()) };
        let json = k.to_json();
        assert!(json.contains("\"api_key\"") && !json.contains("refresh_token"), "{json}");
        assert_eq!(Credentials::from_json(&json).unwrap(), k);
        assert!(!format!("{k:?}").contains("key-secret"));
    }

    #[test]
    fn a_file_with_no_secret_or_two_secrets_is_refused_without_quoting_it() {
        let neither = r#"{"server":"https://x","username":"a"}"#;
        assert!(Credentials::from_json(neither).is_err());
        let both = r#"{"server":"https://x","username":"a","refresh_token":"t","api_key":"k"}"#;
        assert!(Credentials::from_json(both).is_err());
        let broken = r#"{"server":"https://x","refresh_token":"secret-value"#;
        let err = format!("{:#}", Credentials::from_json(broken).unwrap_err());
        assert!(!err.contains("secret-value"), "{err}");
        let bom = "\u{feff}{\"server\":\"https://x/\",\"refresh_token\":\"t\"}";
        assert_eq!(Credentials::from_json(bom).unwrap().server, "https://x");
    }
}
