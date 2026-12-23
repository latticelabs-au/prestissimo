//! The typed causes behind this crate's errors.

use std::fmt;

/// Why a call to the server failed. Every network call returns an [`anyhow::Error`] whose cause is
/// one of these; find it with [`AbsError::of`] (or `err.downcast_ref::<AbsError>()`).
///
/// Messages never hold a password, a token or an API key.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AbsError {
    /// The server could not be reached: no network, nothing answers at the address, the name does
    /// not resolve, a secure connection could not be made, or it took too long. Trying again later
    /// may work. The text says what happened, in plain words.
    Offline(String),
    /// The saved sign-in no longer works: the server refused the refresh token (expired, revoked,
    /// or the user was signed out everywhere), or refused the API key. Ask for the password again.
    SignInNeeded,
    /// Sign in was refused: the username or password (or the API key) is wrong, or the account is
    /// disabled.
    LoginRefused,
    /// The server answered with an error status. `message` is the server's own text, clipped, or
    /// a plain description when it sent none. For a redirect (3xx) it is the host the server
    /// sends the address on to, or empty when none is given or it is a loopback address. 404 from `sync` or `close` means the server no
    /// longer has that listening session open (it restarted, or another session started on the
    /// same device): start a new one.
    Server { status: u16, message: String },
    /// The server's answer was not understood: the address is not an Audiobookshelf server, or a
    /// version that answers differently.
    BadAnswer(String),
    /// The server address is not usable (it must be a web address such as
    /// `https://abs.example.com` or `http://192.168.1.10:13378`).
    BadAddress(String),
    /// The server answers, but its certificate is not trusted by Windows (expired, for another
    /// name, self-signed, or from an issuer not in Windows' certificate store).
    Untrusted(String),
}

impl AbsError {
    /// The typed cause of an error from this crate, if it has one.
    pub fn of(err: &anyhow::Error) -> Option<&AbsError> {
        err.chain().find_map(|e| e.downcast_ref::<AbsError>())
    }

    /// Whether the user has to sign in (again) with a password or a new API key.
    pub fn needs_sign_in(&self) -> bool {
        matches!(self, AbsError::SignInNeeded | AbsError::LoginRefused)
    }

    /// Whether the server could not be reached at all.
    pub fn is_offline(&self) -> bool {
        matches!(self, AbsError::Offline(_))
    }

    /// The host an address moved to, for a redirect ([`AbsError::Server`] 3xx) that named a public
    /// one. Never a path, and never a loopback address.
    pub fn moved_to(&self) -> Option<&str> {
        match self {
            AbsError::Server { status: 300..=399, message } if !message.is_empty() => Some(message),
            _ => None,
        }
    }

    /// The HTTP status of a [`AbsError::Server`] error.
    pub fn status(&self) -> Option<u16> {
        match self {
            AbsError::Server { status, .. } => Some(*status),
            _ => None,
        }
    }
}

impl fmt::Display for AbsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AbsError::Offline(why) => write!(f, "the Audiobookshelf server cannot be reached: {why}"),
            AbsError::SignInNeeded => f.write_str("the Audiobookshelf sign-in has expired: sign in again"),
            AbsError::LoginRefused => f.write_str("Audiobookshelf refused the sign-in: check the username and password"),
            AbsError::Server { status: 300..=399, message } if message.is_empty() => f.write_str("the Audiobookshelf server has moved to another address"),
            AbsError::Server { status: 300..=399, message } => write!(f, "the Audiobookshelf server has moved to {message}"),
            AbsError::Server { status, message } => write!(f, "the Audiobookshelf server answered {status}: {message}"),
            AbsError::BadAnswer(why) => write!(f, "the server's answer is not what Audiobookshelf sends: {why}"),
            AbsError::BadAddress(why) => write!(f, "the server address is not usable: {why}"),
            AbsError::Untrusted(why) => write!(f, "the Audiobookshelf server's certificate is not trusted by Windows: {why}"),
        }
    }
}

impl std::error::Error for AbsError {}
