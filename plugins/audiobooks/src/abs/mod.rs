//! A blocking client for an Audiobookshelf server (written against 2.38): sign in, stay signed
//! in, list book libraries and books, read the user's places, and listen through playback
//! sessions that move the user's place on every device (the Prologue app on a phone included).
//! Downloads go through Prestissimo's download service, with [`Client::access_token`] in their
//! header and [`Client::file_url`] as their address.
//!
//! # Signing in and staying signed in
//!
//! The plugin keeps the sign-in as a host secret, as [`Credentials::to_json`] writes it.
//!
//! ```no_run
//! use audiobooks::abs::{AbsError, Client, Credentials};
//!
//! # fn kept() -> Option<String> { None }
//! # fn keep(_json: &str) {}
//! # fn main() -> anyhow::Result<()> {
//! let client = match kept().map(|json| Credentials::from_json(&json)).transpose()? {
//!     Some(saved) => Client::from_credentials(saved)?,
//!     None => {
//!         let client = Client::sign_in("https://abs.example.com", "alice", "password")?;
//!         keep(&client.credentials().to_json()); // never the password
//!         client
//!     }
//! };
//! // The server replaces the refresh token at every renewal: keep each new one at once.
//! client.on_renewed(|credentials| keep(&credentials.to_json()));
//!
//! match client.libraries() {
//!     Ok(libraries) => println!("{} book libraries", libraries.len()),
//!     Err(e) if AbsError::of(&e).is_some_and(AbsError::needs_sign_in) => { /* ask for the password */ }
//!     Err(e) if AbsError::of(&e).is_some_and(AbsError::is_offline) => { /* show cached books */ }
//!     Err(e) => return Err(e),
//! }
//! # Ok(())
//! # }
//! ```
//!
//! An API key ([`Client::sign_in_with_api_key`]) works too; it is never renewed.
//!
//! # Listening
//!
//! [`Client::play`] opens a listening session and answers with its tracks and the user's place.
//! Open a track with [`Client::track_url`] (carries the access token, valid about an hour) or
//! [`Client::session_track_url`] (no token, valid while the session is open). Report progress
//! with [`Client::sync`] every 10 to 30 seconds while playing and finish with [`Client::close`].
//!
//! # Threads
//!
//! Every method that talks to the server blocks (each request: up to 10 seconds to connect, 60 in
//! all) and is documented as blocking: call them from worker threads, never from the plugin's
//! event thread. [`Client`] is cheap to clone and safe to share between threads.
//!
//! # Secrets
//!
//! The password is never stored. Tokens, API keys and stream URLs never appear in `Debug`
//! output or error messages; the caller must not log [`StreamUrl::url`] or an access token
//! either.

mod client;
mod credentials;
mod error;
mod models;
mod relay;
pub(crate) mod route;
mod util;
mod wire;

pub use client::{cover_path, Client, CLIENT_VERSION, SUPPORTED_MIME_TYPES};
pub use credentials::{Auth, CredentialStore, Credentials, FILE_NAME};
pub use error::AbsError;
pub use models::*;
pub use util::normalize_server;
