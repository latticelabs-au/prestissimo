//! Failures after which the engine cannot play any song, told to the app as a fatal `Error` (see
//! prestissimo_protocol) right before the engine exits: Apple refusing the user's sign-in token, no
//! sign-in token set up at all, and Windows' PlayReady module not starting. Every other failure
//! is about one song.
//!
//! A refused token is told by its HTTP status (401 or 403) alone, never by the words Apple sent
//! with it, and only for the calls that carry the token (the storefront check, webPlayback, the
//! license server, and a radio station's or episode's stream lookup and key server; segment
//! downloads carry none). prestissimo-apple reports a status as text in front of the body ("license
//! HTTP 401: ..."), so the status is read from that fixed prefix of the exact call that failed,
//! where the engine makes the call. A test reads prestissimo-apple's source to check that wording,
//! so a rewording there fails here instead of silently making refused tokens per-song again.
//!
//! The developer token goes with those calls too, and Apple refuses one that expired with 401. The
//! engine takes it once, as it starts, and may run for days (Settings' warm-up keeps it up), so a 401
//! from a stream lookup or a license server, a song's or a radio stream's, has a fresh developer
//! token loaded and the call made once more before it counts as a refused sign-in
//! ([`with_fresh_dev_token`]).

use std::fmt;
use std::path::Path;
use windows::Win32::Foundation::{E_ACCESSDENIED, REGDB_E_CLASSNOTREG};
use windows::Win32::Media::MediaFoundation::MF_E_NOT_AVAILABLE;

/// What the app is told when Apple refuses the token (it then opens Apple's sign-in window).
pub const TOKEN_REFUSED: &str = prestissimo_protocol::SIGN_IN_REFUSED;
/// What the app is told when no token is set up at all.
pub const NO_TOKEN: &str = prestissimo_protocol::SIGN_IN_MISSING;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fatal {
    /// Apple answered 401 or 403 to a request carrying the user token.
    TokenRefused { status: u16 },
    /// No user token is set up (neither `PRESTISSIMO_USER_TOKEN` nor the token file): no request was
    /// made, so reporting it cannot repeat any.
    NoToken,
    /// Windows' PlayReady module could not be created; `reason` is short and plain.
    PlayReadyUnavailable { reason: String },
}

impl fmt::Display for Fatal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fatal::TokenRefused { .. } => f.write_str(TOKEN_REFUSED),
            Fatal::NoToken => f.write_str(NO_TOKEN),
            Fatal::PlayReadyUnavailable { reason } => write!(f, "PlayReady is not available on this PC: {reason}"),
        }
    }
}

impl std::error::Error for Fatal {}

impl Fatal {
    /// The reason of the `Exiting` event that follows the error.
    pub fn exit_reason(&self) -> String {
        match self {
            Fatal::TokenRefused { status } => format!("Apple Music refused the sign-in token (HTTP {status})"),
            Fatal::NoToken => "no Apple Music sign-in token".into(),
            Fatal::PlayReadyUnavailable { .. } => "PlayReady is not available".into(),
        }
    }
}

/// A request that carries the user token, by the text prestissimo-apple puts in front of its status.
#[derive(Clone, Copy, Debug)]
pub enum Call {
    /// GET /v1/me/storefront: the first request `Client::new` makes with the token.
    Storefront,
    /// The stream lookup.
    WebPlayback,
    /// The license server.
    License,
    /// A radio station's or episode's stream lookup (`Client::radio_stream`): the station's play
    /// parameters (GET /v1/catalog/{storefront}/stations/{id}), then its stream (GET
    /// /v1/play/assets).
    RadioStream,
    /// A radio stream's key server (`Client::radio_license`).
    RadioLicense,
}

impl Call {
    /// The fixed words in front of this call's status; None for a radio stream lookup, whose words
    /// hold the path of the request that failed.
    fn prefix(self) -> Option<&'static str> {
        match self {
            Call::Storefront => Some("GET /v1/me/storefront: HTTP "),
            Call::WebPlayback => Some("webPlayback HTTP "),
            Call::License => Some("license HTTP "),
            Call::RadioLicense => Some("radio license HTTP "),
            Call::RadioStream => None,
        }
    }

    /// The rest of a failure's text after the words prestissimo-apple puts in front of this call's
    /// status, when the text starts with them. For a radio stream lookup, "GET " and one of its two
    /// requests' paths: the status of any other request does not count.
    fn after_prefix(self, text: &str) -> Option<&str> {
        if let Some(prefix) = self.prefix() {
            return text.strip_prefix(prefix);
        }
        let (path, rest) = text.strip_prefix("GET ")?.split_once(": HTTP ")?;
        let station = path.strip_prefix("/v1/catalog/").is_some_and(|p| p.contains("/stations/"));
        ((station || path == "/v1/play/assets") && !path.contains(char::is_whitespace)).then_some(rest)
    }

    /// How much of a failure's text holds the call's words and its status (three digits and a
    /// colon). A radio stream lookup's words hold a station's path, whose id is 128 characters at
    /// most.
    fn head_len(self) -> usize {
        self.prefix().map_or(256, |p| p.len() + 4)
    }

    /// The call as the log names it.
    fn name(self) -> &'static str {
        match self {
            Call::Storefront => "the storefront check",
            Call::WebPlayback => "webPlayback",
            Call::License => "the license server",
            Call::RadioStream => "the radio stream lookup",
            Call::RadioLicense => "the radio key server",
        }
    }
}

/// The HTTP status Apple answered to a failed `call`, if it answered at all (a transport error
/// has none): exactly three digits and a colon after the call's prefix, in the error itself or
/// in one of its causes.
pub fn http_status(e: &anyhow::Error, call: Call) -> Option<u16> {
    e.chain().find_map(|cause| {
        let text = head(cause, call.head_len());
        let rest = call.after_prefix(&text)?;
        let digits = rest.get(..3)?;
        if !digits.bytes().all(|b| b.is_ascii_digit()) || !rest[3..].starts_with(':') {
            return None;
        }
        digits.parse().ok()
    })
}

/// The first `n` bytes (or fewer, at a character boundary) of a cause's text, without formatting
/// the rest: the text can hold a body of megabytes.
fn head(cause: &(dyn std::error::Error + 'static), n: usize) -> String {
    struct Head {
        text: String,
        room: usize,
    }
    impl fmt::Write for Head {
        fn write_str(&mut self, part: &str) -> fmt::Result {
            if part.len() <= self.room {
                self.text.push_str(part);
                self.room -= part.len();
                return Ok(());
            }
            let mut cut = self.room;
            while !part.is_char_boundary(cut) {
                cut -= 1;
            }
            self.text.push_str(&part[..cut]);
            self.room = 0;
            Err(fmt::Error) // enough: stop formatting
        }
    }
    let mut h = Head { text: String::with_capacity(n), room: n };
    let _ = fmt::write(&mut h, format_args!("{cause}"));
    h.text
}

/// A failed `call` marked fatal when Apple refused the user token (HTTP 401 or 403); any other
/// failure comes back as it was.
pub fn check_token(e: anyhow::Error, call: Call) -> anyhow::Error {
    match http_status(&e, call) {
        Some(status @ (401 | 403)) => e.context(Fatal::TokenRefused { status }),
        _ => e,
    }
}

/// Makes `request`, a `call` that carries the developer token (a stream lookup, or a license
/// server), and tells what its failure means as [`check_token`] does, with one more try first:
/// when Apple answered it 401, which is how it refuses a developer token that expired, `refresh`
/// loads a fresh one (see [`fresh_dev_token`]) and, when it did, `request` is made once more. Only a
/// 401 after that, or a 403 (a refused user token), is a refused sign-in.
pub fn with_fresh_dev_token<T>(call: Call, mut request: impl FnMut() -> anyhow::Result<T>, refresh: impl FnOnce() -> bool) -> anyhow::Result<T> {
    let e = match request() {
        Ok(answer) => return Ok(answer),
        Err(e) => e,
    };
    if http_status(&e, call) == Some(401) && refresh() {
        eprintln!("{} answered HTTP 401: trying once more with a fresh developer token", call.name());
        return request().map_err(|e| check_token(e, call));
    }
    Err(check_token(e, call))
}

/// Loads a fresh developer token into `client` and every clone of it (prestissimo-apple's
/// `Client::refresh_dev_token`): whether there is one to try. A failure to load one goes to the log
/// (it names no token) and counts as none.
pub fn fresh_dev_token(client: &crate::apple::Client) -> bool {
    client.refresh_dev_token().unwrap_or_else(|e| {
        eprintln!("loading a fresh developer token failed: {e:#}");
        false
    })
}

/// The fatal verdict an error carries, if any (through any context added on top).
pub fn fatal_of(e: &anyhow::Error) -> Option<&Fatal> {
    e.downcast_ref::<Fatal>()
}

/// Starts the Apple client with `new` (prestissimo-apple's `Client::new`) and tells what a failure means:
///
/// - Apple answers a refused developer token with 401 and a refused user token with 403, and the
///   developer token is cached until it expires. So a 401 from the storefront check first has
///   `forget_dev_token` drop the cached one, and when there was one to drop, `new` runs once more
///   with a fresh one. A 401 or 403 after that is a refused token.
/// - A failure with no HTTP status while `token_present` says no user token is set up is
///   [`Fatal::NoToken`]: prestissimo-apple fails before any request then.
///
/// Any other failure comes back as it was (not fatal).
pub fn start_client<T>(
    mut new: impl FnMut() -> anyhow::Result<T>,
    forget_dev_token: impl FnOnce() -> bool,
    token_present: impl FnOnce() -> bool,
) -> anyhow::Result<T> {
    let mut e = match new() {
        Ok(client) => return Ok(client),
        Err(e) => e,
    };
    if http_status(&e, Call::Storefront) == Some(401) && forget_dev_token() {
        eprintln!("the storefront check answered HTTP 401: trying once more with a fresh developer token");
        e = match new() {
            Ok(client) => return Ok(client),
            Err(e) => e,
        };
    }
    if http_status(&e, Call::Storefront).is_none() && !token_present() {
        return Err(e.context(Fatal::NoToken));
    }
    Err(check_token(e, Call::Storefront))
}

/// Drops prestissimo-apple's cached developer token `file` when it was cached before `since` (this
/// engine's start), so the next `Client::new` fetches a fresh one. False when there is nothing to
/// drop: no cached token, one fetched just now, or `overridden` (`PRESTISSIMO_DEV_TOKEN` is set, and the
/// cache is not used).
pub fn forget_dev_token(file: &Path, since: std::time::SystemTime, overridden: bool) -> bool {
    if overridden {
        return false;
    }
    let cached_before = std::fs::metadata(file).and_then(|m| m.modified()).is_ok_and(|at| at < since);
    cached_before && std::fs::remove_file(file).is_ok()
}

/// Whether a user token is set up where prestissimo-apple looks for one: `env` (`PRESTISSIMO_USER_TOKEN`) not
/// blank, or a token saved in `file` for this Windows account. A token encrypted by another account
/// or on another PC is none, as is one whose file this account may not open: the app then opens
/// Apple's sign-in, which saves a new one over it. One that cannot be read just now (another
/// program holding the file, say) still counts, so a moment's failure never opens the sign-in.
/// Asked only after the client failed to start, never on the way to a song.
pub fn user_token_present(env: Option<&str>, file: &Path) -> bool {
    env.is_some_and(|t| !t.trim().is_empty()) || crate::apple::has_saved_user_token(file)
}

/// Windows' PlayReady module did not start: the verdict, with a reason told by the Windows error
/// code under `e`.
pub fn playready_unavailable(e: &anyhow::Error) -> Fatal {
    let reason = match e.downcast_ref::<windows::core::Error>() {
        Some(w) if w.code() == REGDB_E_CLASSNOTREG => {
            "Windows' media features are not installed (on an N edition of Windows, add the Media Feature Pack)".to_string()
        }
        Some(w) if w.code() == MF_E_NOT_AVAILABLE => "Windows does not offer it here".to_string(),
        Some(w) if w.code() == E_ACCESSDENIED => "Windows refused access to it".to_string(),
        Some(w) => {
            let text = w.message();
            let text = text.trim().trim_end_matches('.');
            let code = w.code().0 as u32;
            if text.is_empty() {
                format!("Windows error {code:#010X}")
            } else {
                format!("{text} ({code:#010X})")
            }
        }
        None => "Windows could not start it".to_string(),
    };
    Fatal::PlayReadyUnavailable { reason }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    #[test]
    fn a_refused_token_is_told_by_the_status_of_the_call_that_carries_it() {
        // As prestissimo-apple words them.
        let cases = [
            (anyhow!("license HTTP 401: no license (status -1, errorCode 3)"), Call::License, Some(401)),
            (anyhow!("webPlayback HTTP 403: no assets (failureType \"\", null)"), Call::WebPlayback, Some(403)),
            (anyhow!("GET /v1/me/storefront: HTTP 401: "), Call::Storefront, Some(401)),
            (anyhow!("license HTTP 500: no license (status 500, errorCode null)"), Call::License, Some(500)),
            // A transport error: no status at all.
            (anyhow!("timed out").context("license request"), Call::License, None),
            // The status of another call does not count, nor a status the body mentions.
            (anyhow!("GET https://aod.itunes.apple.com/x.mp4 [0-9]: HTTP 403"), Call::License, None),
            (anyhow!("license HTTP 200: no license (said: license HTTP 401: x)"), Call::License, Some(200)),
            (anyhow!("license HTTP 4011: odd"), Call::License, None),
            (anyhow!("license HTTP 40: odd"), Call::License, None),
            // A radio stream lookup: either of its two requests, by its own path, and no other.
            (anyhow!("GET /v1/catalog/us/stations/ra.1578046585: HTTP 401: "), Call::RadioStream, Some(401)),
            (anyhow!("GET /v1/play/assets: HTTP 403: denied"), Call::RadioStream, Some(403)),
            (anyhow!("GET /v1/play/assets: HTTP 404: "), Call::RadioStream, Some(404)),
            (anyhow!("GET /v1/me/storefront: HTTP 401: "), Call::RadioStream, None),
            (anyhow!("GET /v1/catalog/us/songs/1: HTTP 401: "), Call::RadioStream, None),
            (anyhow!("GET /v1/play/assets extra: HTTP 401: "), Call::RadioStream, None),
            (anyhow!("timed out").context("GET /v1/play/assets"), Call::RadioStream, None),
            // A radio stream's key server.
            (anyhow!("radio license HTTP 401: <html>"), Call::RadioLicense, Some(401)),
            (anyhow!("radio license HTTP 200: Apple Music refused it (status -1)"), Call::RadioLicense, Some(200)),
            (anyhow!("license HTTP 401: x"), Call::RadioLicense, None),
            (anyhow!("radio license HTTP 401: x"), Call::License, None),
        ];
        for (e, call, want) in cases {
            assert_eq!(http_status(&e, call), want, "{e:#}");
        }
        // A cause further down the chain: the body did not parse, under prestissimo-apple's context.
        let not_json = serde_json::from_str::<serde_json::Value>("<html>").unwrap_err();
        let e = anyhow::Error::new(not_json).context("webPlayback HTTP 401: <html>");
        assert_eq!(http_status(&e, Call::WebPlayback), Some(401));
        let e = e.context("preparing 1097863108");
        assert_eq!(http_status(&e, Call::WebPlayback), Some(401));
    }

    /// A call Apple answers 401 has a fresh developer token loaded and is made once more, and only a
    /// 401 after that (or none to load) is a refused sign-in; a 403 is one at once, and any other
    /// failure is about the song, with nothing loaded.
    #[test]
    fn a_401_is_tried_once_more_with_a_fresh_developer_token_before_it_is_fatal() {
        use std::cell::Cell;
        let run = |answers: Vec<anyhow::Result<u8>>, loads: bool| {
            let (made, loaded) = (Cell::new(0), Cell::new(0));
            let mut answers = answers.into_iter();
            let r = with_fresh_dev_token(
                Call::License,
                || {
                    made.set(made.get() + 1);
                    answers.next().expect("asked no more than it was told")
                },
                || {
                    loaded.set(loaded.get() + 1);
                    loads
                },
            );
            (r, made.get(), loaded.get())
        };
        let refused = || Err(anyhow!("license HTTP 401: no license (status -1, errorCode 3)"));
        let (r, made, loaded) = run(vec![refused(), Ok(7)], true);
        assert_eq!((r.unwrap(), made, loaded), (7, 2, 1), "the second try works");
        let (r, made, loaded) = run(vec![refused(), refused()], true);
        assert_eq!((fatal_of(&r.unwrap_err()).cloned(), made, loaded), (Some(Fatal::TokenRefused { status: 401 }), 2, 1));
        let (r, made, loaded) = run(vec![refused()], false);
        assert_eq!((fatal_of(&r.unwrap_err()).cloned(), made, loaded), (Some(Fatal::TokenRefused { status: 401 }), 1, 1), "none to load");
        let (r, made, loaded) = run(vec![Err(anyhow!("license HTTP 403: no license"))], true);
        assert_eq!((fatal_of(&r.unwrap_err()).cloned(), made, loaded), (Some(Fatal::TokenRefused { status: 403 }), 1, 0), "a refused user token");
        for other in ["license HTTP 500: busy", "timed out"] {
            let (r, made, loaded) = run(vec![Err(anyhow!("{other}"))], true);
            assert_eq!((fatal_of(&r.unwrap_err()).cloned(), made, loaded), (None, 1, 0), "{other}");
        }
        // The stream lookup's 401, in its own words, is tried again too.
        let (made, loaded) = (Cell::new(0), Cell::new(false));
        let r = with_fresh_dev_token(
            Call::WebPlayback,
            || {
                made.set(made.get() + 1);
                if made.get() == 1 { Err(anyhow!("webPlayback HTTP 401: <html>")) } else { Ok(()) }
            },
            || {
                loaded.set(true);
                true
            },
        );
        assert!(r.is_ok() && loaded.get());
    }

    #[test]
    fn only_401_and_403_are_fatal_and_the_verdict_survives_more_context() {
        let refused = check_token(anyhow!("license HTTP 403: no license"), Call::License);
        assert_eq!(fatal_of(&refused), Some(&Fatal::TokenRefused { status: 403 }));
        let refused = refused.context("preparing 5");
        assert_eq!(fatal_of(&refused), Some(&Fatal::TokenRefused { status: 403 }));
        assert_eq!(fatal_of(&refused).unwrap().to_string(), TOKEN_REFUSED);
        // The original words stay in the full text, for the log.
        assert!(format!("{refused:#}").contains("license HTTP 403"), "{refused:#}");
        for (text, call) in [
            ("license HTTP 404: no license", Call::License),
            ("license HTTP 429: slow down", Call::License),
            ("webPlayback HTTP 500: oops", Call::WebPlayback),
            ("webPlayback HTTP 200: no assets (failureType \"3076\", \"sign in again\")", Call::WebPlayback),
            ("GET /v1/me/storefront: HTTP 503: down", Call::Storefront),
            // The words alone never decide.
            ("no Apple Music user token: set PRESTISSIMO_USER_TOKEN", Call::Storefront),
            ("unauthorized: token rejected", Call::License),
        ] {
            assert_eq!(fatal_of(&check_token(anyhow!("{text}"), call)), None, "{text}");
        }
        // A 401 for the storefront check is not taken for one of the license server.
        assert_eq!(fatal_of(&check_token(anyhow!("GET /v1/me/storefront: HTTP 401: x"), Call::License)), None);
    }

    #[test]
    fn apple_clients_own_wording_is_what_the_status_is_read_from() {
        // prestissimo-apple writes these messages; the engine reads the status back from them. Should
        // its wording change, this fails rather than every 401 and 403 turning per-song again.
        let src = include_str!("../../apple/src/client.rs");
        for (template, call) in [
            ("\"GET {path}: HTTP {status}: {}\"", Call::Storefront),
            ("\"webPlayback HTTP {status}: {}\"", Call::WebPlayback),
            ("\"webPlayback HTTP {status}: no assets", Call::WebPlayback),
            ("\"license HTTP {status}: {}\"", Call::License),
            ("\"license HTTP {status}: no license", Call::License),
        ] {
            assert!(src.contains(template), "prestissimo-apple no longer words a failed call as {template}: update fatal::Call");
            // Filled in as prestissimo-apple fills it in.
            let filled = template.trim_matches('"').replace("{path}", "/v1/me/storefront").replace("{status}", "403").replace("{}", "body");
            assert_eq!(http_status(&anyhow!("{filled}"), call), Some(403), "{filled}");
        }
        // The storefront check is the request `Client::new` makes with the token, through the
        // call whose wording is checked above.
        assert!(src.contains("api_get(\"/v1/me/storefront\""), "Client::new no longer checks the storefront");
        // A radio stream lookup makes its two requests through `get_opt`, which words a failure with
        // the request's path; a radio key server's answer is read by `license_of`.
        let requests = include_str!("../../apple/src/requests.rs");
        let radio = include_str!("../../apple/src/radio.rs");
        assert!(requests.contains("pub(crate) fn get_opt"), "prestissimo-apple's get_opt is gone: update fatal::Call::RadioStream");
        let template = "\"GET {path}: HTTP {status}: {}\"";
        assert!(requests.contains(template), "get_opt no longer words a failed request as {template}: update fatal::Call::RadioStream");
        for (request, path) in [
            ("get_opt(&format!(\"/v1/catalog/{}/stations/{id}\", storefront(self)?)", "/v1/catalog/us/stations/ra.1578046585"),
            ("get_opt(\"/v1/play/assets\"", "/v1/play/assets"),
        ] {
            assert!(radio.contains(request), "Client::radio_stream no longer asks {path} through get_opt: update fatal::Call::RadioStream");
            let filled = template.trim_matches('"').replace("{path}", path).replace("{status}", "403").replace("{}", "body");
            assert_eq!(http_status(&anyhow!("{filled}"), Call::RadioStream), Some(403), "{filled}");
        }
        for template in ["\"radio license HTTP {status}: {}\"", "\"radio license HTTP {status}: Apple Music refused it (status {c})\""] {
            assert!(radio.contains(template), "prestissimo-apple no longer words a failed radio license as {template}: update fatal::Call");
            let filled = template.trim_matches('"').replace("{status}", "403").replace("{}", "body").replace("{c}", "3");
            assert_eq!(http_status(&anyhow!("{filled}"), Call::RadioLicense), Some(403), "{filled}");
        }
    }

    /// `start_client` with a scripted series of `Client::new` results; the number of calls made.
    fn start(results: Vec<anyhow::Result<u8>>, cached: bool, present: bool) -> (anyhow::Result<u8>, usize, bool) {
        let mut results = results.into_iter();
        let mut calls = 0;
        let mut forgot = false;
        let r = start_client(
            || {
                calls += 1;
                results.next().expect("no more scripted results")
            },
            || {
                forgot = true;
                cached
            },
            || present,
        );
        (r, calls, forgot)
    }

    #[test]
    fn a_storefront_401_is_tried_once_more_with_a_fresh_developer_token() {
        let unauthorized = || Err(anyhow!("GET /v1/me/storefront: HTTP 401: "));
        // A stale cached developer token: the second try works.
        let (r, calls, forgot) = start(vec![unauthorized(), Ok(7)], true, true);
        assert_eq!((r.unwrap(), calls, forgot), (7, 2, true));
        // Still 401 with a fresh one: refused.
        let (r, calls, _) = start(vec![unauthorized(), unauthorized()], true, true);
        assert_eq!(fatal_of(&r.unwrap_err()), Some(&Fatal::TokenRefused { status: 401 }));
        assert_eq!(calls, 2);
        // Nothing cached to drop (fetched just now, or PRESTISSIMO_DEV_TOKEN): no second try.
        let (r, calls, _) = start(vec![unauthorized()], false, true);
        assert_eq!(fatal_of(&r.unwrap_err()), Some(&Fatal::TokenRefused { status: 401 }));
        assert_eq!(calls, 1);
        // A 403 is the user token: refused at once, the developer token kept.
        let (r, calls, forgot) = start(vec![Err(anyhow!("GET /v1/me/storefront: HTTP 403: "))], true, true);
        assert_eq!(fatal_of(&r.unwrap_err()), Some(&Fatal::TokenRefused { status: 403 }));
        assert_eq!((calls, forgot), (1, false));
        // Working at once: one call, nothing forgotten.
        let (r, calls, forgot) = start(vec![Ok(1)], true, true);
        assert_eq!((r.unwrap(), calls, forgot), (1, 1, false));
    }

    #[test]
    fn no_token_set_up_is_fatal_but_a_failure_without_a_status_otherwise_is_not() {
        let missing = || Err(anyhow!("no Apple Music user token: set PRESTISSIMO_USER_TOKEN or put it in a file"));
        let (r, _, _) = start(vec![missing()], true, false);
        let e = r.unwrap_err();
        assert_eq!(fatal_of(&e), Some(&Fatal::NoToken));
        assert_eq!(fatal_of(&e).unwrap().to_string(), NO_TOKEN);
        // A token is there, the network is not: about this start only.
        let offline = || Err(anyhow!("io: connection refused").context("GET /v1/me/storefront"));
        let (r, _, _) = start(vec![offline()], true, true);
        assert_eq!(fatal_of(&r.unwrap_err()), None);
        let (r, _, _) = start(vec![Err(anyhow!("GET /v1/me/storefront: HTTP 503: down"))], true, true);
        assert_eq!(fatal_of(&r.unwrap_err()), None);
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("prestissimo-fatal-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_a_developer_token_cached_before_the_start_is_forgotten() {
        let dir = temp_dir("dev-token");
        let file = dir.join("dev-token.txt");
        let now = std::time::SystemTime::now();
        let hour = std::time::Duration::from_secs(3600);
        // None cached.
        assert!(!forget_dev_token(&file, now, false));
        // Cached an hour before the start: dropped.
        std::fs::write(&file, "stand-in").unwrap();
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(now - hour).unwrap();
        assert!(!forget_dev_token(&file, now, true), "PRESTISSIMO_DEV_TOKEN overrides the cache: nothing to forget");
        assert!(file.exists());
        assert!(forget_dev_token(&file, now, false));
        assert!(!file.exists());
        // Fetched by this very start: a fresh one would be the same.
        std::fs::write(&file, "stand-in").unwrap();
        assert!(!forget_dev_token(&file, now - hour, false));
        assert!(file.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_user_token_is_present_when_the_variable_or_the_file_has_one() {
        let dir = temp_dir("user-token");
        let file = dir.join("user-token.txt");
        assert!(!user_token_present(None, &file));
        assert!(!user_token_present(Some("  "), &file));
        assert!(user_token_present(Some("stand-in"), &file));
        std::fs::write(&file, "").unwrap();
        assert!(!user_token_present(None, &file));
        std::fs::write(&file, "stand-in").unwrap();
        assert!(user_token_present(None, &file));
        // Saved encrypted, as `prestissimo setup` saves it.
        prestissimo_secrets::write(&file, b"stand-in").unwrap();
        assert!(user_token_present(None, &file));
        // Encrypted by another account (a master key this account does not have): no token here,
        // unless the variable gives one.
        let mut blob = std::fs::read(&file).unwrap();
        for b in &mut blob[24..40] {
            *b ^= 0x5a;
        }
        std::fs::write(&file, &blob).unwrap();
        assert!(!user_token_present(None, &file));
        assert!(user_token_present(Some("stand-in"), &file));
        // One that cannot be read just now (held by a program that shares it with nobody) is
        // still there.
        prestissimo_secrets::write(&file, b"stand-in").unwrap();
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap()
        };
        assert!(user_token_present(None, &file));
        drop(held);
        // One whose file this account may not open (a profile moved with another account's
        // access lists keeps them) is none: the sign-in's save replaces it.
        std::fs::remove_file(&file).unwrap();
        let mut denied = prestissimo_secrets::owner_only::create_with_sddl(&file, "D:P(A;;FA;;;SY)").unwrap();
        std::io::Write::write_all(&mut denied, &prestissimo_secrets::encrypt(b"stand-in").unwrap()).unwrap();
        drop(denied);
        assert!(!user_token_present(None, &file));
        assert!(user_token_present(Some("stand-in"), &file));
        // As is a folder where the file should be.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(&file).unwrap();
        assert!(!user_token_present(None, &file));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn playready_reasons_are_short_and_plain() {
        let opened = |code| anyhow::Error::new(windows::core::Error::from(code)).context("opening Windows' PlayReady module");
        let not_installed = playready_unavailable(&opened(REGDB_E_CLASSNOTREG)).to_string();
        assert!(not_installed.starts_with("PlayReady is not available on this PC: "), "{not_installed}");
        assert!(not_installed.contains("Media Feature Pack"), "{not_installed}");
        assert!(playready_unavailable(&opened(MF_E_NOT_AVAILABLE)).to_string().contains("does not offer it"));
        let other = playready_unavailable(&opened(windows::Win32::Foundation::E_OUTOFMEMORY)).to_string();
        assert!(other.contains("0x8007000E"), "{other}");
        assert!(!other.contains('\n') && other.len() < 160, "{other}");
        let plain = playready_unavailable(&anyhow!("store folder missing")).to_string();
        assert_eq!(plain, "PlayReady is not available on this PC: Windows could not start it");
        assert_eq!(playready_unavailable(&opened(REGDB_E_CLASSNOTREG)).exit_reason(), "PlayReady is not available");
    }

    #[test]
    fn budget_a_long_chain_with_a_large_body_is_classified_quickly() {
        // Largest plausible input: the 64 MiB body limit as the text of an unrelated cause, under
        // fifty layers of context, classified for every call ten times.
        let body = "x".repeat(64 << 20);
        let mut e = anyhow!("{body}");
        for i in 0..50 {
            e = e.context(format!("layer {i}"));
        }
        let t = std::time::Instant::now();
        for _ in 0..10 {
            for call in [Call::Storefront, Call::WebPlayback, Call::License, Call::RadioStream, Call::RadioLicense] {
                assert_eq!(http_status(&e, call), None);
            }
        }
        let took = t.elapsed();
        assert!(took < std::time::Duration::from_millis(100), "classifying took {took:?}");
        // The same body behind the real prefix still reads its status at once.
        let refused = anyhow!("license HTTP 401: {body}");
        let t = std::time::Instant::now();
        assert_eq!(http_status(&refused, Call::License), Some(401));
        assert!(t.elapsed() < std::time::Duration::from_millis(20), "{:?}", t.elapsed());
    }

    #[test]
    fn the_head_of_a_text_stops_at_a_character_boundary() {
        let e = anyhow!("license HTTP 4é1: x");
        assert_eq!(http_status(&e, Call::License), None);
        // "license HTTP 4" is 14 bytes; the é takes two more.
        assert_eq!(head(e.chain().next().unwrap(), 15), "license HTTP 4");
        assert_eq!(head(e.chain().next().unwrap(), 16), "license HTTP 4é");
        assert_eq!(head(e.chain().next().unwrap(), 17), "license HTTP 4é1");
        assert_eq!(head(e.chain().next().unwrap(), 500), "license HTTP 4é1: x");
    }
}
