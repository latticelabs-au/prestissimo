//! A blocking client for an Audiobookshelf server (written against 2.38): sign in, stay signed
//! in, list book libraries and books, read the user's places, and listen through playback
//! sessions that move the user's place on every device (the Prologue app on a phone included).
//!
//! # Signing in and staying signed in
//!
//! ```no_run
//! use prestissimo_audiobookshelf::{AbsError, Client, CredentialStore};
//!
//! # fn main() -> anyhow::Result<()> {
//! let store = CredentialStore::default_location()?; // %APPDATA%\prestissimo\audiobookshelf.json
//! let client = match store.load()? {
//!     Some(saved) => Client::from_credentials(saved)?,
//!     None => {
//!         let client = Client::sign_in("https://abs.example.com", "alice", "password")?;
//!         store.save(&client.credentials())?; // never the password
//!         client
//!     }
//! };
//! // The server replaces the refresh token at every renewal: save each new one at once.
//! let saver = store.clone();
//! client.on_renewed(move |credentials| {
//!     if let Err(e) = saver.save(credentials) {
//!         eprintln!("could not save the Audiobookshelf sign-in: {e:#}");
//!     }
//! });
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
//! all) and is documented as blocking: call them from worker threads, never from a UI thread.
//! [`Client`] is cheap to clone and safe to share between threads.
//!
//! # Secrets
//!
//! The password is never stored. Tokens, API keys and stream URLs never appear in `Debug`
//! output or error messages; the caller must not log [`StreamUrl::url`] either.

mod client;
mod credentials;
mod error;
mod models;
mod private_file;
mod util;
mod wire;

pub use client::{part_path, resume_note_path, Client, CLIENT_VERSION, SUPPORTED_MIME_TYPES};
pub use credentials::{Auth, CredentialStore, Credentials, FILE_NAME};
pub use error::AbsError;
pub use models::*;
pub use util::normalize_server;
