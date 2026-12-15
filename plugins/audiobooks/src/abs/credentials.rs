//! What it takes to stay signed in, and its JSON form:
//!
//! ```json
//! { "server": "https://abs.example.com", "username": "alice", "refresh_token": "<refresh token>" }
//! ```
//!
//! or, when signed in with an API key, `"api_key"` instead of `"refresh_token"`. The password is
//! never kept. The plugin keeps this as a host secret. Prestissimo's compiled-in Audiobooks kept
//! it in the file `%APPDATA%\prestissimo\audiobookshelf.json`, which [`CredentialStore`] reads
//! once to carry the sign-in over, and then removes.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// The name of the old credentials file in `%APPDATA%\prestissimo`.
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
        let server = super::util::normalize_server(&form.server)?;
        Ok(Credentials { server, username: form.username, auth })
    }
}

/// A credentials file, read to carry an old sign-in over. Cheap to clone; nothing is read or
/// removed until asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialStore {
    path: PathBuf,
}

impl CredentialStore {
    /// A store at any path.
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

    /// Deletes the file. Nothing there is not an error.
    pub fn delete(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("deleting {}", self.path.display())),
        }
    }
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
