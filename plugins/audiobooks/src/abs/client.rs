//! The client: signing in, staying signed in, and every call to the server.

use super::credentials::{Auth, Credentials};
use super::error::AbsError;
use super::models::*;
use super::relay::Relay;
use super::route::{Failed, Route};
use super::util::{encode, jwt_expiry, jwt_times, normalize_server, now_secs};
use super::wire;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

/// This crate's version, sent as the client version when a listening session starts.
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The audio types Prestissimo plays without the server converting them.
pub const SUPPORTED_MIME_TYPES: [&str; 5] = ["audio/mp4", "audio/x-m4b", "audio/mpeg", "audio/flac", "audio/aac"];

/// Books per page when reading a whole library.
const PAGE_SIZE: u32 = 500;
/// Pages read at once when reading a whole library.
const PAGES_IN_FLIGHT: usize = 4;
/// The most pages read for one library (a million books): a server answering an absurd total is
/// not trusted with the allocation or the request count.
const MAX_PAGES: usize = 2000;
/// An access token closer than this to its expiry is renewed before a call.
const RENEW_BEFORE_CALL: u64 = 60;
/// A stream URL, or a token handed out for a download, gets a token with at least this long left.
const RENEW_BEFORE_STREAM: u64 = 10 * 60;
/// The longest answer read (a page of 500 books is about 1 MB).
const MAX_ANSWER: u64 = 64 << 20;

/// Called with the new credentials when the server hands out a new refresh token.
type RenewedHook = Arc<dyn Fn(&Credentials) + Send + Sync>;

/// A blocking client for one Audiobookshelf server and one account.
///
/// Every method that talks to the server blocks until the server answers or a timeout passes
/// (each request: 10 seconds to connect, 60 seconds in all), so call them from a worker thread,
/// never from a UI thread. The client is cheap to clone (clones share the sign-in) and can be used from many
/// threads at once.
///
/// Errors are [`anyhow::Error`]s whose cause is an [`AbsError`]: find it with [`AbsError::of`].
///
/// Staying signed in: with a password sign-in the server hands out a short-lived access token
/// (one hour by default) and a refresh token (30 days by default). The client renews the access
/// token when it is about to expire, or when the server refuses it (once per call, then the call
/// is tried once more). Each renewal replaces the refresh token too, so the new one must be saved
/// at once: register a saver with [`Client::on_renewed`]. A refused renewal is
/// [`AbsError::SignInNeeded`].
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

struct Inner {
    server: String,
    /// The way to the server: its public address, or the local route once found.
    route: Arc<Route>,
    /// Hands the player and download services the local route, while it is in use. Started at
    /// the first URL made for them then.
    relay: Mutex<Option<Relay>>,
    state: Mutex<State>,
    /// Held while renewing, so threads that find the token refused at the same time renew once.
    renewing: Mutex<()>,
    on_renewed: Mutex<Option<RenewedHook>>,
}

struct State {
    username: String,
    auth: AuthState,
}

enum AuthState {
    /// Signed in with a password: an access token (none until the first renewal after loading
    /// saved credentials) and the refresh token that renews it.
    Session { access: Option<Access>, refresh: String },
    /// An API key (or a pre-2.26 server's non-expiring token), never renewed.
    Key(String),
}

/// An access token and when it stops working by this PC's clock.
#[derive(Clone)]
struct Access {
    token: String,
    /// Seconds since 1970 on this PC's clock. Taken from the token's lifetime (`exp - iat`)
    /// counted from when it arrived, so a PC clock that is off does not matter; the token's own
    /// `exp` when it has no `iat`.
    expires_at: Option<u64>,
    /// `exp - iat`, when known.
    lifetime: Option<u64>,
}

impl Access {
    fn new(token: String) -> Access {
        let (expires_at, lifetime) = match jwt_times(&token) {
            (Some(iat), Some(exp)) if exp > iat => (Some(now_secs() + (exp - iat)), Some(exp - iat)),
            (_, exp) => (exp, None),
        };
        Access { token, expires_at, lifetime }
    }

    /// Whether the token has under `margin` seconds left (or under half its lifetime, when that
    /// is shorter, so a server with very short tokens does not get a renewal before every call).
    fn expiring(&self, margin: u64) -> bool {
        let Some(at) = self.expires_at else { return false };
        let margin = self.lifetime.map_or(margin, |l| margin.min(l / 2));
        at <= now_secs() + margin
    }
}

impl fmt::Debug for Client {
    // Server and user only: never a token.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").field("server", &self.inner.server).field("username", &self.username()).finish_non_exhaustive()
    }
}

#[derive(Clone, Copy)]
enum Method {
    Get,
    Post,
}

impl Method {
    fn name(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
        }
    }
}

/// An answer, whatever its status.
struct Reply {
    status: u16,
    body: String,
    location: Option<String>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The path and query of the cover a plain local route is checked with.
pub fn cover_path(item_id: &str) -> String {
    format!("/api/items/{}/cover?format=jpeg&width=400", encode(item_id))
}

/// The largest cover read.
const COVER_MAX: u64 = 8 * 1024 * 1024;

/// What a failed connection means for the caller.
pub(crate) fn transport_error(e: ureq::Error) -> AbsError {
    use std::io::ErrorKind;
    // A certificate refusal in the TLS handshake arrives wrapped in an I/O error.
    if let ureq::Error::Io(io) = &e {
        if let Some(rustls::Error::InvalidCertificate(why)) = io.get_ref().and_then(|inner| inner.downcast_ref::<rustls::Error>()) {
            return AbsError::Untrusted(format!("{why:?}"));
        }
    }
    match e {
        ureq::Error::Io(io) => AbsError::Offline(match io.kind() {
            ErrorKind::ConnectionRefused => "nothing answers at that address (connection refused)".into(),
            ErrorKind::TimedOut => "it did not answer in time".into(),
            ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::UnexpectedEof => "the connection was cut".into(),
            _ => format!("the connection failed ({io})"),
        }),
        ureq::Error::HostNotFound => AbsError::Offline("the server's name cannot be found (no network, or a typing mistake)".into()),
        ureq::Error::Timeout(_) => AbsError::Offline("it did not answer in time".into()),
        ureq::Error::ConnectionFailed => AbsError::Offline("the connection failed".into()),
        ureq::Error::BadUri(_) => AbsError::BadAddress("it is not a web address".into()),
        // A header value that cannot be sent: only a saved token can be one, so it is damaged.
        ureq::Error::Http(_) => AbsError::SignInNeeded,
        ureq::Error::Protocol(_) => AbsError::BadAnswer("it does not speak HTTP the way a web server does (is http:// and https:// mixed up?)".into()),
        ureq::Error::Rustls(rustls::Error::InvalidCertificate(why)) => AbsError::Untrusted(format!("{why:?}")),
        ureq::Error::Rustls(other) => AbsError::Offline(format!("a secure connection could not be made ({other})")),
        other => AbsError::Offline(format!("a secure connection could not be made ({other})")),
    }
}

/// A plain description of an HTTP status, for answers with no text of their own.
fn status_text(status: u16) -> &'static str {
    match status {
        400 => "the request was refused as malformed",
        401 => "not signed in",
        403 => "this account may not do that",
        404 => "not found",
        429 => "too many requests: wait a little and try again",
        500 => "the server failed",
        502..=504 => "the server is not reachable behind its proxy",
        _ => "the request failed",
    }
}

/// The host of the address a redirect names: no scheme, port or path, and none for a loopback
/// address, which means nothing to the user.
fn moved_host(to: &str) -> Option<String> {
    let rest = to.split_once("://").map_or(to, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let host = if let Some(v6) = authority.strip_prefix('[') { v6.split(']').next()? } else { authority.split(':').next()? };
    let host = host.trim().to_ascii_lowercase();
    let loopback = host.is_empty() || host == "localhost" || host.starts_with("127.") || host == "::1" || host == "0.0.0.0" || host.ends_with(".localhost");
    (!loopback).then_some(host)
}

/// `Ok` for a 2xx answer, otherwise the error it means.
fn check(reply: &Reply) -> Result<(), AbsError> {
    match reply.status {
        200..=299 => Ok(()),
        300..=399 => Err(AbsError::Server {
            status: reply.status,
            message: reply.location.as_deref().and_then(moved_host).unwrap_or_default(),
        }),
        status => Err(AbsError::Server { status, message: wire::error_message(&reply.body).unwrap_or_else(|| status_text(status).into()) }),
    }
}

/// One request over `route`, with no sign-in logic. Network failures are [`AbsError::Offline`].
/// A redirect is reported, not followed: the Authorization header would not go with it, and a
/// moved server should be given its new address. GETs are safe to send again over the public
/// address when the local route failed on the way.
fn send(route: &Route, method: Method, url: &str, headers: &[(&str, &str)], body: Option<&Value>) -> Result<Reply, AbsError> {
    route.send(url, false, matches!(method, Method::Get), |http, url| send_with(http, method, url, headers, body))
}

/// One request with `http`.
fn send_with(http: &ureq::Agent, method: Method, url: &str, headers: &[(&str, &str)], body: Option<&Value>) -> Result<Reply, Failed> {
    let sent = match method {
        Method::Get => {
            let mut req = http.get(url);
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            req.call()
        }
        Method::Post => {
            let mut req = http.post(url);
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            match body {
                Some(b) => req.send_json(b),
                None => req.send_empty(),
            }
        }
    };
    let mut resp = sent.map_err(|e| Failed::connection(e, transport_error))?;
    let status = resp.status().as_u16();
    let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
    let body = match resp.body_mut().with_config().limit(MAX_ANSWER).read_to_string() {
        Ok(b) => b,
        Err(ureq::Error::Io(e)) if e.kind() == std::io::ErrorKind::InvalidData => {
            return Err(Failed::answer(AbsError::BadAnswer(format!("{} answered with something that is not text", method.name()))))
        }
        Err(e @ (ureq::Error::Io(_) | ureq::Error::Timeout(_))) => return Err(Failed::connection(e, transport_error)),
        Err(e) => return Err(Failed::answer(AbsError::BadAnswer(format!("the answer could not be read ({e})")))),
    };
    Ok(Reply { status, body, location })
}

impl Client {
    // -----------------------------------------------------------------------------------------
    // Signing in
    // -----------------------------------------------------------------------------------------

    /// Signs in with a username and password (blocking). The password is sent once, over the
    /// connection to `server`, and is never kept. Save [`Client::credentials`] afterwards to stay
    /// signed in, and register [`Client::on_renewed`] to keep the saved copy current.
    ///
    /// `server` is the address the user types: `https://abs.example.com`,
    /// `http://192.168.1.10:13378` or with a base path. Without a scheme, `https://` is used.
    ///
    /// Errors: [`AbsError::LoginRefused`] for a wrong username or password,
    /// [`AbsError::Offline`], [`AbsError::BadAddress`], [`AbsError::Server`] (429: too many tries,
    /// wait a few minutes) and [`AbsError::BadAnswer`].
    pub fn sign_in(server: &str, username: &str, password: &str) -> anyhow::Result<Client> {
        let server = normalize_server(server)?;
        let route = Arc::new(Route::new(&server));
        let body = json!({ "username": username, "password": password });
        let reply = send(&route, Method::Post, &format!("{server}/login"), &[("x-return-tokens", "true")], Some(&body))?;
        if reply.status == 401 {
            return Err(AbsError::LoginRefused.into());
        }
        check(&reply)?;
        let tokens = wire::tokens(&reply.body)?;
        let auth = match (tokens.access, tokens.refresh, tokens.legacy) {
            (Some(access), Some(refresh), _) => AuthState::Session { access: Some(Access::new(access)), refresh },
            // A server older than 2.26: one token that never expires.
            (_, None, Some(legacy)) => AuthState::Key(legacy),
            _ => return Err(AbsError::BadAnswer("the sign-in answer holds no refresh token".into()).into()),
        };
        let username = tokens.username.unwrap_or_else(|| username.to_string());
        Ok(Client::assemble(server, route, username, auth))
    }

    /// Signs in with an API key made in the server's settings (blocking: it asks the server who
    /// the key belongs to). The key is sent with every call and never renewed.
    ///
    /// Errors: [`AbsError::LoginRefused`] when the server refuses the key, and the network errors
    /// of [`Client::sign_in`].
    pub fn sign_in_with_api_key(server: &str, api_key: &str) -> anyhow::Result<Client> {
        let server = normalize_server(server)?;
        let api_key = api_key.trim();
        if api_key.is_empty() {
            return Err(AbsError::LoginRefused.into());
        }
        let route = Arc::new(Route::new(&server));
        let client = Client::assemble(server, route, String::new(), AuthState::Key(api_key.to_string()));
        let (username, _) = match client.me() {
            Err(AbsError::SignInNeeded) => return Err(AbsError::LoginRefused.into()),
            other => other?,
        };
        lock(&client.inner.state).username = username.unwrap_or_default();
        Ok(client)
    }

    /// A client from saved credentials. Does not touch the network: the first call renews the
    /// access token (and so may return [`AbsError::SignInNeeded`]).
    pub fn from_credentials(credentials: Credentials) -> anyhow::Result<Client> {
        let server = normalize_server(&credentials.server)?;
        let auth = match credentials.auth {
            Auth::RefreshToken(refresh) => AuthState::Session { access: None, refresh },
            Auth::ApiKey(key) => AuthState::Key(key),
        };
        let route = Arc::new(Route::new(&server));
        Ok(Client::assemble(server, route, credentials.username, auth))
    }

    fn assemble(server: String, route: Arc<Route>, username: String, auth: AuthState) -> Client {
        Client {
            inner: Arc::new(Inner {
                server,
                route,
                relay: Mutex::new(None),
                state: Mutex::new(State { username, auth }),
                renewing: Mutex::new(()),
                on_renewed: Mutex::new(None),
            }),
        }
    }

    /// What it takes to sign in again without the password, as of now. Save it after signing in.
    pub fn credentials(&self) -> Credentials {
        let state = lock(&self.inner.state);
        Credentials {
            server: self.inner.server.clone(),
            username: state.username.clone(),
            auth: match &state.auth {
                AuthState::Session { refresh, .. } => Auth::RefreshToken(refresh.clone()),
                AuthState::Key(key) => Auth::ApiKey(key.clone()),
            },
        }
    }

    /// Registers what to do when the server hands out a new refresh token: keep the credentials
    /// (the plugin keeps them as a host secret). It is called at once, before the call that
    /// caused the renewal returns, on that call's thread; renewals wait for it, so saves happen
    /// in order. It must not call the server through this client (that would wait for itself).
    /// Replaces any earlier one.
    pub fn on_renewed(&self, hook: impl Fn(&Credentials) + Send + Sync + 'static) {
        *lock(&self.inner.on_renewed) = Some(Arc::new(hook));
    }

    /// The server address, normalized (`https://host[:port][/base path]`).
    pub fn server(&self) -> &str {
        &self.inner.server
    }

    /// The account's username.
    pub fn username(&self) -> String {
        lock(&self.inner.state).username.clone()
    }

    // -----------------------------------------------------------------------------------------
    // The route
    // -----------------------------------------------------------------------------------------

    /// The server's host name, as in its address.
    pub fn host(&self) -> &str {
        self.inner.route.host()
    }

    /// Where the local route goes, while it is in use (see [`Client::use_local_route`]).
    pub fn local_route(&self) -> Option<SocketAddr> {
        self.inner.route.local()
    }

    /// From now on every request goes to `to`, the same server found on the local network, for
    /// the server's own host name: TLS sends that name and checks the certificate for it, as
    /// for the public address. Only for an address that passed that check without a token
    /// (`/ping`): this sends the sign-in there. The player and download services get URLs on a
    /// relay on this PC (see [`Client::session_track_url`] and [`Client::file_url`]).
    pub fn use_local_route(&self, to: SocketAddr) {
        self.inner.route.use_local(to);
    }

    /// Whether the local route in use is plain http.
    pub fn local_plain(&self) -> bool {
        self.inner.route.local_plain()
    }

    /// From now on every request goes to `to` over plain http (Audiobookshelf's own port): only
    /// for an address a cover from which matched the public one byte for byte (see
    /// `crate::local`), before any token went there.
    pub fn use_local_plain_route(&self, to: SocketAddr) {
        self.inner.route.use_local_plain(to);
    }

    /// A book's cover as bytes, over the route in use (blocking). Covers need no sign-in: no
    /// token goes with the request. The same path and query as the local check asks for.
    pub fn cover_bytes(&self, item_id: &str) -> anyhow::Result<Vec<u8>> {
        let url = format!("{}{}", self.inner.server, cover_path(item_id));
        let bytes = self.inner.route.send(&url, true, true, |http, url| {
            let mut answer = http.get(url).call().map_err(|e| Failed::connection(e, transport_error))?;
            if answer.status().as_u16() != 200 {
                return Err(Failed::answer(AbsError::BadAnswer("the cover was not sent".into())));
            }
            answer.body_mut().with_config().limit(COVER_MAX).read_to_vec().map_err(|e| Failed::connection(e, transport_error))
        })?;
        Ok(bytes)
    }

    /// From now on every request goes to the public address.
    pub fn use_public_route(&self) {
        self.inner.route.use_public();
    }

    /// What to do when a request over the local route failed on the way and the client dropped
    /// it: the request went again over the public address when that was safe. Called on the
    /// request's thread; it must not call the server through this client.
    pub fn on_route_lost(&self, hook: impl Fn() + Send + Sync + 'static) {
        self.inner.route.on_lost(hook);
    }

    /// Requests wait until `deadline` or [`Client::release_requests`]: while the route kept
    /// from an earlier run is checked, so they go the local way when it answers.
    pub fn hold_requests_until(&self, deadline: Instant) {
        self.inner.route.hold_until(deadline);
    }

    /// Requests held by [`Client::hold_requests_until`] go now.
    pub fn release_requests(&self) {
        self.inner.route.release();
    }

    /// `url`, a URL on the server, as the player and download services are to open it: through
    /// the relay while the local route is in use (see `relay.rs`), otherwise as it is.
    fn for_services(&self, url: String) -> String {
        if self.inner.route.local().is_none() {
            return url;
        }
        let mut relay = lock(&self.inner.relay);
        if relay.is_none() {
            *relay = Relay::start(Arc::clone(&self.inner.route), self.inner.server.clone()).ok();
        }
        match relay.as_ref() {
            Some(relay) => relay.url(&url),
            None => url,
        }
    }

    /// Signs out on the server (blocking): the refresh token stops working everywhere it was
    /// kept. With an API key there is nothing to do on the server. Forget the kept credentials
    /// too, whatever this returns.
    pub fn sign_out(&self) -> anyhow::Result<()> {
        let refresh = match &lock(&self.inner.state).auth {
            AuthState::Session { refresh, .. } => refresh.clone(),
            AuthState::Key(_) => return Ok(()),
        };
        let url = format!("{}/logout", self.inner.server);
        let reply = send(&self.inner.route, Method::Post, &url, &[("x-refresh-token", &refresh)], None)?;
        if reply.status != 401 {
            check(&reply)?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Tokens
    // -----------------------------------------------------------------------------------------

    /// A token for the next call with at least `margin` seconds to run (see [`Access::expiring`]),
    /// renewing first when needed, and when it stops working by this PC's clock.
    fn token(&self, margin: u64) -> Result<(String, Option<u64>), AbsError> {
        let access = match &lock(&self.inner.state).auth {
            AuthState::Key(key) => return Ok((key.clone(), jwt_expiry(key))),
            AuthState::Session { access, .. } => access.clone(),
        };
        if let Some(a) = &access {
            // A token whose expiry cannot be read is used until the server refuses it.
            if !a.expiring(margin) {
                return Ok((a.token.clone(), a.expires_at));
            }
        }
        if let Err(e) = self.renew(access.as_ref().map(|a| a.token.as_str())) {
            // An early renewal that failed for a passing reason (offline, rate limited) leaves a
            // token that still works for now: use it, and try renewing again on the next call.
            if let Some(a) = access.filter(|a| !a.expiring(0)) {
                if !e.needs_sign_in() {
                    return Ok((a.token, a.expires_at));
                }
            }
            return Err(e);
        }
        match &lock(&self.inner.state).auth {
            AuthState::Session { access: Some(a), .. } => Ok((a.token.clone(), a.expires_at)),
            _ => Err(AbsError::SignInNeeded),
        }
    }

    /// Renews the access token, unless another thread already replaced `seen` (the token the
    /// caller found refused or expiring).
    fn renew(&self, seen: Option<&str>) -> Result<(), AbsError> {
        let _one_at_a_time = lock(&self.inner.renewing);
        let refresh = match &lock(&self.inner.state).auth {
            AuthState::Key(_) => return Err(AbsError::SignInNeeded),
            AuthState::Session { access, refresh } => {
                if let Some(a) = access {
                    if Some(a.token.as_str()) != seen {
                        return Ok(()); // renewed while this thread waited
                    }
                }
                refresh.clone()
            }
        };
        let url = format!("{}/auth/refresh", self.inner.server);
        let reply = send(&self.inner.route, Method::Post, &url, &[("x-refresh-token", &refresh)], None)?;
        if matches!(reply.status, 401 | 403) {
            return Err(AbsError::SignInNeeded);
        }
        check(&reply)?;
        let tokens = wire::tokens(&reply.body)?;
        let access = tokens.access.ok_or_else(|| AbsError::BadAnswer("the renewal answer holds no access token".into()))?;
        let new_refresh = tokens.refresh.unwrap_or_else(|| refresh.clone());
        let rotated = new_refresh != refresh;
        {
            let mut state = lock(&self.inner.state);
            state.auth = AuthState::Session { access: Some(Access::new(access)), refresh: new_refresh };
            if let Some(u) = tokens.username {
                state.username = u;
            }
        }
        if rotated {
            let hook = lock(&self.inner.on_renewed).clone();
            if let Some(hook) = hook {
                hook(&self.credentials());
            }
        }
        Ok(())
    }

    /// One API call with the sign-in: renews an expiring token first, and on 401 renews once and
    /// tries once more.
    fn call(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Reply, AbsError> {
        let url = format!("{}{path}", self.inner.server);
        let (token, _) = self.token(RENEW_BEFORE_CALL)?;
        let reply = send(&self.inner.route, method, &url, &[("Authorization", &format!("Bearer {token}"))], body)?;
        if reply.status != 401 {
            return Ok(reply);
        }
        if matches!(lock(&self.inner.state).auth, AuthState::Key(_)) {
            return Err(AbsError::SignInNeeded);
        }
        self.renew(Some(&token))?;
        let (token, _) = self.token(0)?;
        let reply = send(&self.inner.route, method, &url, &[("Authorization", &format!("Bearer {token}"))], body)?;
        if reply.status == 401 {
            return Err(AbsError::SignInNeeded);
        }
        Ok(reply)
    }

    /// A call whose answer must be 2xx.
    fn call_ok(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Reply, AbsError> {
        let reply = self.call(method, path, body)?;
        check(&reply)?;
        Ok(reply)
    }

    fn me(&self) -> Result<(Option<String>, Vec<Progress>), AbsError> {
        wire::me(&self.call_ok(Method::Get, "/api/me", None)?.body)
    }

    // -----------------------------------------------------------------------------------------
    // Books
    // -----------------------------------------------------------------------------------------

    /// The libraries that hold books, in the server's order (blocking).
    pub fn libraries(&self) -> anyhow::Result<Vec<Library>> {
        Ok(wire::libraries(&self.call_ok(Method::Get, "/api/libraries", None)?.body)?)
    }

    /// One page of a library's books, oldest added first (blocking). `page` counts from 0;
    /// `per_page` is at least 1.
    pub fn books_page(&self, library_id: &str, page: u32, per_page: u32) -> anyhow::Result<BooksPage> {
        let path = format!("/api/libraries/{}/items?limit={}&page={page}&minified=1&sort=addedAt", encode(library_id), per_page.max(1));
        Ok(wire::books_page(&self.call_ok(Method::Get, &path, None)?.body)?)
    }

    /// Every book in a library, oldest added first (blocking). Reads the first page of 500, then
    /// the rest four at a time, so 5,000 books take about as long as four pages read one after
    /// another. A book that moves between pages while they are read (one added meanwhile)
    /// appears once.
    pub fn books(&self, library_id: &str) -> anyhow::Result<Vec<BookSummary>> {
        let first = self.books_page(library_id, 0, PAGE_SIZE)?;
        let pages = first.total.div_ceil(PAGE_SIZE as usize).clamp(1, MAX_PAGES);
        if pages == 1 || first.books.len() >= first.total {
            return Ok(first.books);
        }
        let rest: Vec<Mutex<Option<anyhow::Result<BooksPage>>>> = (1..pages).map(|_| Mutex::new(None)).collect();
        let next = std::sync::atomic::AtomicUsize::new(1);
        std::thread::scope(|scope| {
            for _ in 0..PAGES_IN_FLIGHT.min(pages - 1) {
                scope.spawn(|| loop {
                    let page = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if page >= pages {
                        break;
                    }
                    let result = self.books_page(library_id, page as u32, PAGE_SIZE);
                    let failed = result.is_err();
                    *lock(&rest[page - 1]) = Some(result);
                    if failed {
                        break;
                    }
                });
            }
        });
        let mut seen: HashSet<String> = first.books.iter().map(|b| b.id.clone()).collect();
        let mut books = first.books;
        books.reserve(first.total.min(MAX_PAGES * PAGE_SIZE as usize).saturating_sub(books.len()));
        for slot in rest {
            match slot.into_inner().unwrap_or_else(|e| e.into_inner()) {
                Some(Ok(page)) => books.extend(page.books.into_iter().filter(|b| seen.insert(b.id.clone()))),
                Some(Err(e)) => return Err(e),
                // Not read because another page failed first; that failure is returned above.
                None => {}
            }
        }
        Ok(books)
    }

    /// The books on the user's Continue Listening shelf in a library, most recently listened
    /// first, at most `limit` of them (blocking). Empty when nothing is in progress. Pair them
    /// with [`Client::places`] for where the user is in each.
    pub fn continue_listening(&self, library_id: &str, limit: u32) -> anyhow::Result<Vec<BookSummary>> {
        let path = format!("/api/libraries/{}/personalized?limit={}", encode(library_id), limit.max(1));
        Ok(wire::continue_listening(&self.call_ok(Method::Get, &path, None)?.body)?)
    }

    /// The server's personalized shelves of books for a library, each with at most `limit` books
    /// (blocking): Continue Listening, Continue Series, Recently Added, Listen Again and Discover,
    /// as the server has them. One request, where `continue_listening` reads one shelf of it.
    pub fn personalized(&self, library_id: &str, limit: u32) -> anyhow::Result<Vec<PersonalShelf>> {
        let path = format!("/api/libraries/{}/personalized?limit={}", encode(library_id), limit.max(1));
        Ok(wire::personalized(&self.call_ok(Method::Get, &path, None)?.body)?)
    }

    /// One book in full: chapters, audio files, description and the user's place (blocking).
    pub fn book(&self, item_id: &str) -> anyhow::Result<Book> {
        let path = format!("/api/items/{}?expanded=1&include=progress", encode(item_id));
        Ok(wire::book(&self.call_ok(Method::Get, &path, None)?.body)?)
    }

    /// The URL of a book's cover as a JPEG, `width` pixels wide when given. Covers need no
    /// sign-in, so the URL carries no token. No network.
    pub fn cover_url(&self, item_id: &str, width: Option<u32>) -> String {
        let mut url = format!("{}/api/items/{}/cover?format=jpeg", self.inner.server, encode(item_id));
        if let Some(w) = width {
            url.push_str(&format!("&width={w}"));
        }
        self.for_services(url)
    }

    // -----------------------------------------------------------------------------------------
    // Places
    // -----------------------------------------------------------------------------------------

    /// The user's place in every book started, from any device (blocking).
    pub fn places(&self) -> anyhow::Result<Vec<Progress>> {
        Ok(self.me()?.1)
    }

    /// The user's place in one book, or `None` when it has not been started (blocking).
    pub fn place(&self, item_id: &str) -> anyhow::Result<Option<Progress>> {
        let reply = self.call(Method::Get, &format!("/api/me/progress/{}", encode(item_id)), None)?;
        if reply.status == 404 {
            return Ok(None);
        }
        check(&reply)?;
        Ok(Some(wire::one_progress(&reply.body, item_id)?))
    }

    // -----------------------------------------------------------------------------------------
    // Listening
    // -----------------------------------------------------------------------------------------

    /// Starts listening to a book (blocking): the server opens a listening session that plays
    /// the files as they are, and answers with the tracks and the user's place to start from.
    /// Starting another session from the same `device_id` closes the earlier one.
    ///
    /// `device_id` is a stable id for this PC, chosen by the caller (the same every run); the
    /// server lists listening by device.
    pub fn play(&self, item_id: &str, device_id: &str) -> anyhow::Result<PlaybackSession> {
        let body = play_body(device_id);
        let reply = self.call_ok(Method::Post, &format!("/api/items/{}/play", encode(item_id)), Some(&body))?;
        Ok(wire::session(&reply.body)?)
    }

    /// A URL for one track that a media framework can open with no headers: the server address,
    /// the track's path and `?token=<access token>` (Audiobookshelf reads a token from the
    /// `token` query parameter as well as from the Authorization header). Blocking only when the
    /// token has under 10 minutes left: then it is renewed first.
    ///
    /// The URL stops working when its token expires (an hour by default; see
    /// [`StreamUrl::expires_at`]). A seek or reconnect after that is refused: get a fresh URL and
    /// reopen at the same place. Never log or show the URL.
    pub fn track_url(&self, track: &AudioTrack) -> anyhow::Result<StreamUrl> {
        let (token, expires_at) = self.token(RENEW_BEFORE_STREAM)?;
        let path = &track.content_url;
        if path.is_empty() {
            return Err(AbsError::BadAnswer("the track has no content URL".into()).into());
        }
        let base = if path.starts_with("http://") || path.starts_with("https://") {
            path.clone()
        } else if path.starts_with('/') {
            format!("{}{path}", self.inner.server)
        } else {
            format!("{}/{path}", self.inner.server)
        };
        let sep = if base.contains('?') { '&' } else { '?' };
        Ok(StreamUrl { url: self.for_services(format!("{base}{sep}token={}", encode(&token))), expires_at })
    }

    /// The access token, for a download's `Authorization: Bearer` header. Blocking only when the
    /// token has under 10 minutes left: then it is renewed first, as for [`Client::track_url`].
    /// With an API key, the key. Never log or show it.
    pub fn access_token(&self) -> anyhow::Result<String> {
        Ok(self.token(RENEW_BEFORE_STREAM)?.0)
    }

    /// A new access token after the server refused `refused` (a download's 401): renewed, unless
    /// another call renewed it meanwhile (blocking). With an API key, which is never renewed,
    /// [`AbsError::SignInNeeded`]. Never log or show it.
    pub fn renewed_access_token(&self, refused: &str) -> anyhow::Result<String> {
        if matches!(lock(&self.inner.state).auth, AuthState::Key(_)) {
            return Err(AbsError::SignInNeeded.into());
        }
        self.renew(Some(refused))?;
        Ok(self.token(0)?.0)
    }

    /// The address of one of a book's audio files, by its inode number (`ino`):
    /// `<server>/api/items/<item>/file/<ino>`, or the relay's for it while the local route is in
    /// use. It carries no token: a download sends [`Client::access_token`] in its header. No
    /// network.
    pub fn file_url(&self, item_id: &str, ino: &str) -> String {
        self.for_services(format!("{}/api/items/{}/file/{}", self.inner.server, encode(item_id), encode(ino)))
    }

    /// A URL for one track that needs no token at all: `/public/session/<session id>/track/<index>`,
    /// which Audiobookshelf serves while the session is open (the session id is the key), or the
    /// relay's for it while the local route is in use. It works until the session is closed or
    /// the server restarts, with no expiry in between. No network.
    pub fn session_track_url(&self, session_id: &str, track_index: u32) -> String {
        self.for_services(format!("{}/public/session/{}/track/{track_index}", self.inner.server, encode(session_id)))
    }

    /// Reports listening in an open session (blocking): moves the user's place to
    /// `report.current_time` on every device and adds `report.time_listened` to the stats.
    /// Report every 10 to 30 seconds while playing, and on pause.
    ///
    /// A 404 [`AbsError::Server`] means the server no longer has the session open: start a new
    /// one with [`Client::play`].
    pub fn sync(&self, session_id: &str, report: &ListeningReport) -> anyhow::Result<()> {
        let body = serde_json::to_value(report)?;
        self.call_ok(Method::Post, &format!("/api/session/{}/sync", encode(session_id)), Some(&body))?;
        Ok(())
    }

    /// Reports the last listening and closes the session (blocking). The same 404 as
    /// [`Client::sync`].
    pub fn close(&self, session_id: &str, report: &ListeningReport) -> anyhow::Result<()> {
        let body = serde_json::to_value(report)?;
        self.call_ok(Method::Post, &format!("/api/session/{}/close", encode(session_id)), Some(&body))?;
        Ok(())
    }

    /// Closes a listening session without reporting a place (blocking): for a session whose last
    /// report still stands, so a place moved on elsewhere since is never written over.
    pub fn close_without_report(&self, session_id: &str) -> anyhow::Result<()> {
        self.call_ok(Method::Post, &format!("/api/session/{}/close", encode(session_id)), None)?;
        Ok(())
    }
}

/// The body of `POST /api/items/{id}/play`.
fn play_body(device_id: &str) -> Value {
    json!({
        "deviceInfo": { "clientName": "Prestissimo", "clientVersion": CLIENT_VERSION, "deviceId": device_id },
        "mediaPlayer": "prestissimo",
        "forceDirectPlay": true,
        "forceTranscode": false,
        "supportedMimeTypes": SUPPORTED_MIME_TYPES,
    })
}

#[cfg(test)]
mod transport_tests {
    use super::*;

    #[test]
    fn a_redirect_names_its_host_only_and_never_a_loopback_address() {
        assert_eq!(moved_host("https://abs.example.com/api/libraries?x=1").as_deref(), Some("abs.example.com"));
        assert_eq!(moved_host("https://User:pw@Abs.Example.com:8443/a").as_deref(), Some("abs.example.com"));
        for loopback in ["http://127.0.0.1:13378/x", "http://localhost/x", "http://[::1]:80/", "/relative/path", ""] {
            assert_eq!(moved_host(loopback), None, "{loopback}");
        }
    }

    #[test]
    fn a_refused_certificate_reads_as_untrusted_not_unreachable() {
        let refused = rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer);
        let wrapped = ureq::Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, refused.clone()));
        assert!(matches!(transport_error(wrapped), AbsError::Untrusted(_)));
        assert!(matches!(transport_error(ureq::Error::Rustls(refused)), AbsError::Untrusted(_)));
        let refused_connection = ureq::Error::Io(std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "no"));
        assert!(matches!(transport_error(refused_connection), AbsError::Offline(_)));
    }
}
