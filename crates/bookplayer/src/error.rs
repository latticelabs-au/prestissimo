//! Errors with plain-language messages, and how Windows error codes map to them.

use std::fmt;

/// What kind of problem an [`Error`] is. The player retries [`ErrorKind::Network`] problems by
/// itself; the others need the caller (a fresh link, another file, a device).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// An argument was out of range: no tracks, a time that is not a number, a bad track index.
    InvalidInput,
    /// The server could not be reached, or the connection dropped or timed out.
    Network,
    /// The server refused the link (HTTP 401, 403 and the like). A link with an expired token
    /// ends up here; [`crate::Player::replace_source`] swaps in a fresh one.
    Refused,
    /// No such file, or the server no longer has it (HTTP 404 or 410).
    NotFound,
    /// The file is there but Windows cannot decode it.
    Unsupported,
    /// There is no audio output to play on.
    NoOutput,
    /// The audio output failed.
    Output,
    /// Anything else.
    Other,
}

/// An error with a message that can be shown to the user as it is. Messages never contain a
/// track's source (a URL may carry an auth token).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    kind: ErrorKind,
    message: String,
    code: Option<i32>,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Error {
        Error { kind, message: message.into(), code: None }
    }

    pub(crate) fn with_code(mut self, code: i32) -> Error {
        self.code = Some(code);
        self
    }

    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The plain-language message.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The Windows error code (HRESULT) behind it, when there is one: for logs, not for users.
    pub fn code(&self) -> Option<i32> {
        self.code
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// True for sources that go over the network: http and https links.
pub(crate) fn is_url(source: &str) -> bool {
    let lower = source.trim_start().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// The kind of problem a Windows error code means when opening or reading a track.
pub(crate) fn classify(code: u32, url: bool) -> ErrorKind {
    match code {
        // HTTP status codes as HRESULTs (0x80190000 plus the status).
        0x8019_0194 | 0x8019_019A => ErrorKind::NotFound,
        0x8019_0198 | 0x8019_01AD => ErrorKind::Network, // 408 timeout, 429 too many requests
        0x8019_0190..=0x8019_01F3 => ErrorKind::Refused,
        0x8019_01F4..=0x8019_0257 => ErrorKind::Network, // 5xx
        // Media Foundation's network errors.
        0xC00D_4285 | 0xC00D_4286 => ErrorKind::Refused, // server or proxy access denied
        0xC00D_428B => ErrorKind::NotFound,                // resource gone
        0xC00D_4268..=0xC00D_42FF => ErrorKind::Network,
        // WinHTTP and WinINet (12000 and up) and Winsock connection errors.
        0x8007_2EE0..=0x8007_2FFF => ErrorKind::Network,
        0x8007_2740..=0x8007_2AFF => ErrorKind::Network,
        0x8007_05B4 | 0x8007_0079 | 0x8007_04CF | 0x8007_04D0 | 0x8007_04D1 | 0x8007_0040 => ErrorKind::Network,
        // Access denied: for a link the server said no; for a file, Windows did.
        0x8007_0005 if url => ErrorKind::Refused,
        // File and path not found, bad file name.
        0x8007_0002 | 0x8007_0003 | 0x8007_007B | 0x8007_0035 => ErrorKind::NotFound,
        // Media Foundation cannot handle the file: unknown container, no decoder, no audio.
        0xC00D_36C4 // MF_E_UNSUPPORTED_BYTESTREAM_TYPE
        | 0xC00D_36C3 // MF_E_UNSUPPORTED_SCHEME
        | 0xC00D_36B4 // MF_E_INVALIDMEDIATYPE
        | 0xC00D_36B9 // MF_E_NO_MORE_TYPES
        | 0xC00D_36B3 // MF_E_INVALIDSTREAMNUMBER
        | 0xC00D_5212 // MF_E_TOPO_CODEC_NOT_FOUND
        | 0xC00D_3E98 // MF_E_UNSUPPORTED_FORMAT
        | 0xC00D_3E8C // MF_E_INVALID_FORMAT
        | 0xC00D_36BE // MF_E_INVALID_FILE_FORMAT
        | 0xC00D_36CB // MF_E_INVALID_STREAM_DATA
        | 0xC00D_6D60 // MF_E_TRANSFORM_TYPE_NOT_SET
        => ErrorKind::Unsupported,
        _ => ErrorKind::Other,
    }
}

/// An error opening or reading a source, with a message that names no track (the player adds
/// which one).
pub(crate) fn source_error(e: &windows::core::Error, url: bool) -> Error {
    let code = e.code().0;
    let kind = classify(code as u32, url);
    let message = match kind {
        ErrorKind::Network => "The server could not be reached.",
        ErrorKind::Refused => "The server refused the link. It may have expired.",
        ErrorKind::NotFound if url => "The server does not have this file.",
        ErrorKind::NotFound => "The file was not found.",
        ErrorKind::Unsupported => "Windows cannot decode this file.",
        _ if url => "The file could not be read from the server.",
        _ => "The file could not be read.",
    };
    Error::new(kind, message).with_code(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_map_to_kinds() {
        assert_eq!(classify(0x8019_0193, true), ErrorKind::Refused);
        assert_eq!(classify(0x8019_0194, true), ErrorKind::NotFound);
        assert_eq!(classify(0x8019_01F7, true), ErrorKind::Network);
        assert_eq!(classify(0x8007_2EE7, true), ErrorKind::Network);
        assert_eq!(classify(0xC00D_426A, true), ErrorKind::Network);
        assert_eq!(classify(0x8007_0002, false), ErrorKind::NotFound);
        assert_eq!(classify(0xC00D_36C4, false), ErrorKind::Unsupported);
        assert_eq!(classify(0x8007_0005, false), ErrorKind::Other);
        assert!(is_url("HTTPS://example.com/a.m4b?token=x"));
        assert!(!is_url(r"C:\books\a.m4b"));
    }
}
