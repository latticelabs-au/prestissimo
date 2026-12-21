//! The way to the server: its public address, or the same server found on the local network.
//!
//! A server signed in at an https address whose name points to the internet may also answer on
//! the local network: a home server behind a tunnel, or behind a proxy that also answers at home.
//! Once the plugin has found it there and checked it (see `crate::local`), every request goes
//! there. The URL keeps the server's own host name: only the IP address the connection goes to
//! differs ([`Pinned`]), so the TLS name and the certificate check are exactly those of the
//! public address.
//!
//! A request over the local route that fails on the way (the server cannot be reached there any
//! more: another network, the server off) drops the local route at once, and goes again over
//! the public address when it is safe to send twice: a request that never left this PC, or a
//! GET. The hook given to [`Route::on_lost`] hears of it, so the plugin can look again later.
//!
//! While the route kept from an earlier run is checked as the plugin starts (one `/ping`),
//! requests wait for the answer, at most until a deadline ([`Route::hold_until`]), so the first
//! library read already goes the local way.

use super::client::CLIENT_VERSION;
use super::error::AbsError;
use std::net::SocketAddr;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

/// How long a connection over the local route may take to open, TLS included. On the local
/// network it takes milliseconds; longer means the server is not there. (Windows tries a refused
/// connection again for about two seconds, so a refusal too ends here.)
pub(crate) const LOCAL_CONNECT: Duration = Duration::from_millis(500);
/// Each API request: 10 seconds to connect over the public address, 60 in all.
const PUBLIC_CONNECT: Duration = Duration::from_secs(10);
const API_TOTAL: Duration = Duration::from_secs(60);
/// A stream (a track, a download) has 30 seconds to start answering, and each read 60. It has
/// no limit in all: a book takes minutes.
const STREAM_ANSWER: Duration = Duration::from_secs(30);
const STREAM_READ: Duration = Duration::from_secs(60);

type LostHook = Arc<dyn Fn() + Send + Sync>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Resolves the server's host name to one address, found on the local network, and any other
/// name as usual. TLS still uses the host name from the URL, for the name it sends and the
/// certificate it checks.
#[derive(Debug)]
pub(crate) struct Pinned {
    host: String,
    to: SocketAddr,
}

impl Resolver for Pinned {
    fn resolve(&self, uri: &Uri, config: &Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        if uri.host().is_some_and(|h| h.eq_ignore_ascii_case(&self.host)) {
            let mut addrs = self.empty();
            addrs.push(self.to);
            return Ok(addrs);
        }
        DefaultResolver::default().resolve(uri, config, timeout)
    }
}

/// What an agent is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    /// API calls: short answers, a limit in all.
    Api,
    /// Tracks and downloads: long answers, a limit on each read only, the bytes as they are.
    Stream,
}

/// An agent for `use_`, connecting to `pin` for host `host` when given. It trusts what Windows
/// trusts (a home CA included, as Media Foundation does), follows no redirect (a header would
/// not go with it) and takes no proxy for a pinned connection.
fn agent(use_: Use, pin: Option<(&str, SocketAddr)>) -> ureq::Agent {
    let connect = if pin.is_some() { LOCAL_CONNECT } else { PUBLIC_CONNECT };
    let mut config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_connect(Some(connect))
        .user_agent(format!("Prestissimo/{CLIENT_VERSION}"))
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build());
    config = match use_ {
        Use::Api => config.timeout_global(Some(API_TOTAL)),
        Use::Stream => config.timeout_recv_response(Some(STREAM_ANSWER)).timeout_per_read(Some(STREAM_READ)).accept_encoding("identity"),
    };
    match pin {
        None => config.build().into(),
        Some((host, to)) => ureq::Agent::with_parts(config.proxy(None).build(), DefaultConnector::new(), Pinned { host: host.to_owned(), to }),
    }
}

/// An agent for plain http to a host on the local network: no TLS, no proxy.
fn plain_agent(use_: Use) -> ureq::Agent {
    let config = ureq::Agent::config_builder().http_status_as_error(false).max_redirects(0).proxy(None).timeout_connect(Some(LOCAL_CONNECT)).user_agent(format!("Prestissimo/{CLIENT_VERSION}"));
    match use_ {
        Use::Api => config.timeout_global(Some(API_TOTAL)),
        Use::Stream => config.timeout_recv_response(Some(STREAM_ANSWER)).timeout_per_read(Some(STREAM_READ)).accept_encoding("identity"),
    }
    .build()
    .into()
}

/// An agent for one check of a server at `to`: connects there for `host` (within
/// [`LOCAL_CONNECT`]), waits at most `within` in all, and never follows a redirect. For `/ping`,
/// which needs no sign-in.
pub(crate) fn check_agent(host: &str, to: SocketAddr, within: Duration) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(None)
        .timeout_connect(Some(within.min(LOCAL_CONNECT)))
        .timeout_global(Some(within))
        .user_agent(format!("Prestissimo/{CLIENT_VERSION}"))
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .build();
    ureq::Agent::with_parts(config, DefaultConnector::new(), Pinned { host: host.to_owned(), to })
}

/// Whether a failure surely happened before the request left this PC: the name, the
/// connection or the TLS handshake (a certificate refused included). Such a request is safe to
/// send again, whatever it is.
pub(crate) fn unsent(e: &ureq::Error) -> bool {
    use std::io::ErrorKind;
    match e {
        ureq::Error::Timeout(ureq::Timeout::Resolve | ureq::Timeout::Connect) => true,
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::Rustls(_) => true,
        ureq::Error::Io(io) => {
            matches!(io.kind(), ErrorKind::ConnectionRefused | ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable | ErrorKind::AddrNotAvailable)
                || io.get_ref().is_some_and(|inner| inner.is::<rustls::Error>())
        }
        _ => false,
    }
}

/// The local route in use: where it goes, and its agents.
#[derive(Clone)]
struct Local {
    to: SocketAddr,
    /// Plain http to `to` (Audiobookshelf's own port), the URL's scheme, host and port replaced.
    /// Otherwise https to the server's own name, pinned to `to`.
    plain: bool,
    api: ureq::Agent,
    stream: ureq::Agent,
}

/// A failed attempt: why, whether it surely never left this PC, and whether the connection
/// failed (rather than the answer being something other than expected).
pub(crate) struct Failed {
    pub(crate) error: AbsError,
    pub(crate) unsent: bool,
    pub(crate) connection: bool,
}

impl Failed {
    pub(crate) fn answer(error: AbsError) -> Failed {
        Failed { error, unsent: false, connection: false }
    }

    pub(crate) fn connection(e: ureq::Error, transport: impl FnOnce(ureq::Error) -> AbsError) -> Failed {
        let unsent = unsent(&e);
        Failed { error: transport(e), unsent, connection: true }
    }
}

/// The way to one server. See the module's documentation.
pub(crate) struct Route {
    /// The server's address, as signed in.
    server: String,
    /// The server's host name, as in its address.
    host: String,
    api: ureq::Agent,
    stream: ureq::Agent,
    local: Mutex<Option<Local>>,
    /// Until when requests wait for the check of the kept route.
    hold: Mutex<Option<Instant>>,
    released: Condvar,
    lost: Mutex<Option<LostHook>>,
}

impl Route {
    /// The way to the server at `server` (`scheme://host[:port][/base]`): its public address.
    pub(crate) fn new(server: &str) -> Route {
        let authority = server.split_once("://").map_or(server, |(_, rest)| rest).split('/').next().unwrap_or("");
        let host = match authority.strip_prefix('[') {
            Some(v6) => v6.split(']').next().unwrap_or(""),
            None => authority.rsplit_once(':').map_or(authority, |(h, _)| h),
        };
        Route {
            server: server.to_owned(),
            host: host.to_owned(),
            api: agent(Use::Api, None),
            stream: agent(Use::Stream, None),
            local: Mutex::new(None),
            hold: Mutex::new(None),
            released: Condvar::new(),
            lost: Mutex::new(None),
        }
    }

    /// The server's host name.
    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    /// Where the local route goes, while it is in use.
    pub(crate) fn local(&self) -> Option<SocketAddr> {
        lock(&self.local).as_ref().map(|l| l.to)
    }

    /// Whether the local route in use is plain http.
    pub(crate) fn local_plain(&self) -> bool {
        lock(&self.local).as_ref().is_some_and(|l| l.plain)
    }

    /// From now on every request goes to `to`, for the server's own host name.
    pub(crate) fn use_local(&self, to: SocketAddr) {
        let local = Local { to, plain: false, api: agent(Use::Api, Some((&self.host, to))), stream: agent(Use::Stream, Some((&self.host, to))) };
        *lock(&self.local) = Some(local);
    }

    /// From now on every request goes to `to` over plain http (the address of Audiobookshelf's
    /// own port), after a cover from it matched the public one.
    pub(crate) fn use_local_plain(&self, to: SocketAddr) {
        let local = Local { to, plain: true, api: plain_agent(Use::Api), stream: plain_agent(Use::Stream) };
        *lock(&self.local) = Some(local);
    }

    /// From now on every request goes to the public address.
    pub(crate) fn use_public(&self) {
        *lock(&self.local) = None;
    }

    /// What to do when the local route is dropped after a request over it failed.
    pub(crate) fn on_lost(&self, hook: impl Fn() + Send + Sync + 'static) {
        *lock(&self.lost) = Some(Arc::new(hook));
    }

    /// Requests wait until `deadline`, or until [`Route::release`]: the kept route is checked.
    pub(crate) fn hold_until(&self, deadline: Instant) {
        *lock(&self.hold) = Some(deadline);
    }

    /// Requests go on.
    pub(crate) fn release(&self) {
        *lock(&self.hold) = None;
        self.released.notify_all();
    }

    fn wait_for_release(&self) {
        let mut hold = lock(&self.hold);
        while let Some(deadline) = *hold {
            let now = Instant::now();
            if now >= deadline {
                *hold = None;
                break;
            }
            hold = self.released.wait_timeout(hold, deadline - now).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
        }
    }

    /// Drops the local route to `to` (when it is still the one in use) after a request over it
    /// failed, and says so.
    fn drop_local(&self, to: SocketAddr) {
        let dropped = {
            let mut local = lock(&self.local);
            let ours = local.as_ref().is_some_and(|l| l.to == to);
            if ours {
                *local = None;
            }
            ours
        };
        if dropped {
            let hook = lock(&self.lost).clone();
            if let Some(hook) = hook {
                hook();
            }
        }
    }

    /// Sends one request with `send`, given the agent to send it with: over the local route
    /// while there is one, and again over the public address when the local one failed and the
    /// request is safe to send twice (`repeatable`, or it never left this PC).
    pub(crate) fn send<T>(&self, url: &str, stream: bool, repeatable: bool, send: impl Fn(&ureq::Agent, &str) -> Result<T, Failed>) -> Result<T, AbsError> {
        self.wait_for_release();
        let local = lock(&self.local).clone();
        if let Some(local) = local {
            let there = match (local.plain, url.strip_prefix(self.server.as_str())) {
                (true, Some(rest)) => format!("http://{}{rest}", local.to),
                _ => url.to_owned(),
            };
            match send(if stream { &local.stream } else { &local.api }, &there) {
                Err(failed) if failed.connection => {
                    self.drop_local(local.to);
                    if !(repeatable || failed.unsent) {
                        return Err(failed.error);
                    }
                }
                other => return other.map_err(|f| f.error),
            }
        }
        send(if stream { &self.stream } else { &self.api }, url).map_err(|f| f.error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_name_comes_from_the_address() {
        assert_eq!(Route::new("https://abs.example.com").host(), "abs.example.com");
        assert_eq!(Route::new("https://abs.example.com:8443/books").host(), "abs.example.com");
        assert_eq!(Route::new("http://192.168.1.10:13378").host(), "192.168.1.10");
        assert_eq!(Route::new("http://[::1]:13378").host(), "::1");
    }

    #[test]
    fn only_failures_before_sending_count_as_unsent() {
        use std::io::{Error, ErrorKind};
        assert!(unsent(&ureq::Error::Io(Error::new(ErrorKind::ConnectionRefused, "no"))));
        assert!(unsent(&ureq::Error::Timeout(ureq::Timeout::Connect)));
        assert!(unsent(&ureq::Error::Io(Error::new(ErrorKind::InvalidData, rustls::Error::InvalidCertificate(rustls::CertificateError::NotValidForName)))));
        assert!(!unsent(&ureq::Error::Io(Error::new(ErrorKind::ConnectionReset, "cut"))));
        assert!(!unsent(&ureq::Error::Timeout(ureq::Timeout::RecvResponse)));
    }
}
