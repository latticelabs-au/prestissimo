//! The local route: the signed-in server found on the local network, as Plex finds its servers,
//! with nothing to set up. At home every request then goes straight to the server (about 20 ms
//! a request) instead of out to the internet and back (about 650 ms behind Cloudflare).
//!
//! - It is looked for only when the server's address is https and its host name points to the
//!   internet: a public IP address. A name that already points to the local network, a plain
//!   http address and an IP address are used as they are.
//! - The look: for each private IPv4 address of this PC (RFC 1918; loopback and link-local are
//!   never private), every other host of its /24 (fewer when its own network is smaller, none
//!   when it has no other hosts) is tried on the server's port, with a short connect timeout
//!   and many at once. The whole look is bounded ([`LocalSearch::scan`]), and it runs on the
//!   plugin's own short threads, never on its event thread.
//! - A host counts only once an https request for the server's own name, connected to that
//!   address, answers `/ping` with `{"success": true}`: TLS checks the certificate for the name
//!   exactly as for the public address, which proves it is the same server. No token goes to a
//!   host before that: `/ping` needs no sign-in. Plain http (Audiobookshelf's port 13378) is
//!   tried only after the https look found nothing, and only once a cover matched (see the last
//!   item below), with no token sent before.
//! - The route found is kept in the setting `local_route` and checked as the plugin starts with
//!   one `/ping`, requests waiting for the answer (see `Client::hold_requests_until`). When that
//!   fails, the plugin looks again.
//! - A request over the local route that cannot get through goes over the public address at
//!   once, with no error shown, and the route is dropped (see `abs::route`). The plugin looks
//!   again after such a failure and as its mode opens without the local route, at most once
//!   every [`LocalSearch::again_after`]. Nothing looks on a timer: an idle plugin does nothing.
//! - Failing that, plain http on Audiobookshelf's own port ([`PLAIN_PORT`], 13378) on the same
//!   hosts, for a server whose https address has no local certificate to check. It is used only
//!   once a book cover fetched from the host (no sign-in is needed for a cover) matches the same
//!   cover from the public address byte for byte: the same library. No token goes to the host
//!   before that, and a route kept from an earlier run is checked the same way. It is looked for
//!   once the books are read, as a cover to compare is then known.
//! - The header line says "local network" while the local route is in use ("local network, http"
//!   for plain http).

use crate::abs::route::check_agent;
use crate::abs::Client;
use crate::worker::{spawn, Work, Worker};
use prestissimo_plugin::serde_json::{json, Value};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The setting that keeps the route found: `{"server": <address>, "address": "ip:port"}`.
pub const LOCAL_ROUTE: &str = "local_route";
/// Audiobookshelf's own port, for plain http.
pub const PLAIN_PORT: u16 = 13378;
/// Hosts tried at once.
const AT_ONCE: usize = 64;

/// What the look needs of the network. [`SystemNetwork`] is Windows' own; tests give theirs.
/// Every method may block, and is only called from the plugin's short threads.
pub trait Network: Send + Sync {
    /// This PC's IPv4 addresses, each with its network's prefix length, on interfaces that are
    /// up.
    fn interfaces(&self) -> Vec<(Ipv4Addr, u8)>;

    /// The addresses `host` resolves to.
    fn resolve(&self, host: &str, port: u16) -> Vec<IpAddr>;

    /// Whether the server at `server` is worth looking for on the local network: its address
    /// is https, with a host name that resolves to public addresses only.
    fn worth_looking(&self, server: &str) -> bool {
        let Some((scheme, host, port)) = parts(server) else { return false };
        if scheme != "https" || host.parse::<IpAddr>().is_ok() {
            return false;
        }
        public_only(&self.resolve(&host, port))
    }

    /// Where to look for a server on `port`: every other host of this PC's private networks
    /// (see [`candidates`]).
    fn candidates(&self, port: u16) -> Vec<SocketAddr> {
        candidates(&self.interfaces()).into_iter().map(|ip| SocketAddr::from((ip, port))).collect()
    }

    /// Whether something takes a TCP connection at `at` within `timeout`.
    fn open(&self, at: SocketAddr, timeout: Duration) -> bool {
        TcpStream::connect_timeout(&at, timeout).is_ok()
    }

    /// Whether the server answers `/ping` with `{"success": true}` over a connection to `at`,
    /// for its own host name (TLS checked for it), within `timeout`. Sends no token.
    fn verify(&self, server: &str, at: SocketAddr, timeout: Duration) -> bool {
        ping(server, at, timeout)
    }

    /// Whether the plain http host at `at` sends the same cover as `public` (see [`same_cover`]).
    fn verify_plain(&self, at: SocketAddr, path: &str, public: &[u8], timeout: Duration) -> bool {
        same_cover(at, path, public, timeout)
    }
}

/// Whether the host at `at` (plain http) sends the same cover as the public address: `path` is
/// the cover's path and query, `public` the cover as the public address sent it. Sends no token.
pub fn same_cover(at: SocketAddr, path: &str, public: &[u8], timeout: Duration) -> bool {
    if public.is_empty() {
        return false;
    }
    let config = ureq::Agent::config_builder().http_status_as_error(false).max_redirects(0).proxy(None).timeout_connect(Some(timeout.min(crate::abs::route::LOCAL_CONNECT))).timeout_global(Some(timeout)).build();
    let agent: ureq::Agent = config.into();
    let Ok(mut answer) = agent.get(&format!("http://{at}{path}")).call() else { return false };
    answer.status().as_u16() == 200 && answer.body_mut().with_config().limit(8 * 1024 * 1024).read_to_vec().is_ok_and(|b| b == public)
}

/// Windows' own network: its adapters, its resolver, real connections.
pub struct SystemNetwork;

impl Network for SystemNetwork {
    fn interfaces(&self) -> Vec<(Ipv4Addr, u8)> {
        system_interfaces()
    }

    fn resolve(&self, host: &str, port: u16) -> Vec<IpAddr> {
        (host, port).to_socket_addrs().map(|a| a.map(|a| a.ip()).collect()).unwrap_or_default()
    }
}

/// The local route's timings and network, part of [`crate::Config`].
#[derive(Clone)]
pub struct LocalSearch {
    pub network: Arc<dyn Network>,
    /// How long one host has to take a connection while looking (150 ms).
    pub probe: Duration,
    /// The longest a look tries hosts (1.5 s).
    pub scan: Duration,
    /// How long one `/ping` check may take (2 s).
    pub verify: Duration,
    /// The least time between two looks after the first (5 minutes).
    pub again_after: Duration,
}

impl LocalSearch {
    pub fn standard() -> LocalSearch {
        LocalSearch {
            network: Arc::new(SystemNetwork),
            probe: Duration::from_millis(150),
            scan: Duration::from_millis(1_500),
            verify: Duration::from_secs(2),
            again_after: Duration::from_secs(5 * 60),
        }
    }
}

impl fmt::Debug for LocalSearch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalSearch").field("probe", &self.probe).field("scan", &self.scan).field("verify", &self.verify).field("again_after", &self.again_after).finish_non_exhaustive()
    }
}

impl PartialEq for LocalSearch {
    fn eq(&self, other: &LocalSearch) -> bool {
        Arc::ptr_eq(&self.network, &other.network) && (self.probe, self.scan, self.verify, self.again_after) == (other.probe, other.scan, other.verify, other.again_after)
    }
}

/// A server address's scheme, host and port (the scheme's own port when none is given).
pub fn parts(server: &str) -> Option<(String, String, u16)> {
    let (scheme, rest) = server.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let authority = rest.split(['/', '?', '#']).next()?;
    let default = match scheme.as_str() {
        "https" => 443,
        "http" => 80,
        _ => return None,
    };
    let (host, port) = match authority.strip_prefix('[') {
        Some(v6) => {
            let (host, after) = v6.split_once(']')?;
            (host, after.strip_prefix(':'))
        }
        None => match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        },
    };
    let port = match port {
        Some(p) => p.parse().ok()?,
        None => default,
    };
    (!host.is_empty()).then(|| (scheme, host.to_owned(), port))
}

/// Whether `addresses` are all public: some, and none private, loopback, link-local, shared
/// (100.64/10) or unspecified.
pub fn public_only(addresses: &[IpAddr]) -> bool {
    let public = |ip: &IpAddr| match ip {
        IpAddr::V4(v4) => !(v4.is_private() || v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() || v4.is_broadcast() || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64)),
        IpAddr::V6(v6) => !(v6.is_loopback() || v6.is_unspecified() || (v6.segments()[0] & 0xfe00) == 0xfc00 || (v6.segments()[0] & 0xffc0) == 0xfe80),
    };
    !addresses.is_empty() && addresses.iter().all(public)
}

/// The hosts to try for this PC's addresses (`interfaces`, each with its prefix length): for
/// each private IPv4 address (RFC 1918), every other host of its /24, or of its own network
/// when that is smaller. An address on a network of one or two (a /31 or /32: a tunnel, a VPN)
/// has none. This PC's own addresses are never tried, nor a network's first and last address.
/// Each host once, in the order of the interfaces.
pub fn candidates(interfaces: &[(Ipv4Addr, u8)]) -> Vec<Ipv4Addr> {
    let own: Vec<Ipv4Addr> = interfaces.iter().map(|(ip, _)| *ip).collect();
    let mut hosts = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for &(ip, prefix) in interfaces {
        if !ip.is_private() || prefix >= 31 {
            continue;
        }
        let bits = prefix.max(24) as u32;
        let mask = u32::MAX << (32 - bits);
        let network = u32::from(ip) & mask;
        let last = network | !mask;
        for host in (network + 1)..last {
            let host = Ipv4Addr::from(host);
            if !own.contains(&host) && seen.insert(host) {
                hosts.push(host);
            }
        }
    }
    hosts
}

/// `/ping` at `server`'s address, connected to `at` for its host name: true when it answers
/// `{"success": true}` within `timeout`. Sends no token.
pub fn ping(server: &str, at: SocketAddr, timeout: Duration) -> bool {
    let Some((_, host, _)) = parts(server) else { return false };
    let agent = check_agent(&host, at, timeout);
    let Ok(mut answer) = agent.get(&format!("{server}/ping")).call() else { return false };
    if answer.status().as_u16() != 200 {
        return false;
    }
    let body = answer.body_mut().with_config().limit(64 * 1024).read_to_string().unwrap_or_default();
    prestissimo_plugin::serde_json::from_str::<Value>(&body).is_ok_and(|v| v.get("success") == Some(&Value::Bool(true)))
}

/// What a look's threads report.
enum Heard {
    /// A host took a connection.
    Open(SocketAddr),
    /// A host answered the check, or did not.
    Checked(SocketAddr, bool),
    /// A trying thread has no more hosts to try.
    Done,
}

/// Looks for the server at `server` on the local network: tries every candidate at once, a few
/// dozen at a time, for at most `search.scan`, checks each host that takes a connection as soon
/// as it does, and gives the first to pass the check. Blocks: call it from a short thread.
pub fn find(server: &str, search: &LocalSearch) -> Option<SocketAddr> {
    let (_, _, port) = parts(server)?;
    let server = server.to_owned();
    scan(search, port, move |net, at, verify| net.verify(&server, at, verify))
}

/// Like [`find`] for plain http on [`PLAIN_PORT`]: the first host to send `public` as the cover
/// at `path`.
pub fn find_plain(search: &LocalSearch, path: &str, public: &[u8]) -> Option<SocketAddr> {
    let (path, public) = (path.to_owned(), Arc::<[u8]>::from(public));
    scan(search, PLAIN_PORT, move |net, at, verify| net.verify_plain(at, &path, &public, verify))
}

/// Tries every candidate on `port`, as [`find`] says, with `check` as the check.
fn scan(search: &LocalSearch, port: u16, check: impl Fn(&dyn Network, SocketAddr, Duration) -> bool + Send + Sync + 'static) -> Option<SocketAddr> {
    let check = Arc::new(check);
    let net = Arc::clone(&search.network);
    let hosts: Arc<Vec<SocketAddr>> = Arc::new(net.candidates(port));
    if hosts.is_empty() {
        return None;
    }
    let started = Instant::now();
    let scan_end = started + search.scan;
    let (tx, rx) = channel();
    let next = Arc::new(AtomicUsize::new(0));
    let threads = AT_ONCE.min(hosts.len());
    for _ in 0..threads {
        let (net, hosts, next, tx, probe) = (Arc::clone(&net), Arc::clone(&hosts), Arc::clone(&next), tx.clone(), search.probe);
        spawn("audiobooks-look", move || {
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= hosts.len() || Instant::now() >= scan_end {
                    break;
                }
                let left = scan_end.saturating_duration_since(Instant::now());
                if net.open(hosts[i], probe.min(left)) && tx.send(Heard::Open(hosts[i])).is_err() {
                    break;
                }
            }
            let _ = tx.send(Heard::Done);
        });
    }
    let (mut trying, mut checking) = (threads, 0usize);
    // A host found open by the scan's end still has its check's time.
    let end = scan_end + search.verify;
    loop {
        if trying == 0 && checking == 0 {
            return None;
        }
        let until = if checking == 0 { scan_end } else { end };
        let heard = match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(heard) => heard,
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return None,
        };
        match heard {
            Heard::Open(at) => {
                checking += 1;
                let (net, tx, check, verify) = (Arc::clone(&net), tx.clone(), Arc::clone(&check), search.verify);
                spawn("audiobooks-check", move || {
                    let _ = tx.send(Heard::Checked(at, check(&*net, at, verify)));
                });
            }
            Heard::Checked(at, true) => return Some(at),
            Heard::Checked(_, false) => checking -= 1,
            Heard::Done => trying -= 1,
        }
        // The look is over once no host is being tried and none is being checked; past the
        // scan's end, a host still being tried no longer counts.
        if Instant::now() >= scan_end && checking == 0 {
            return None;
        }
    }
}

/// This PC's IPv4 addresses with their prefix lengths, on adapters that are up and are not the
/// loopback.
fn system_interfaces() -> Vec<(Ipv4Addr, u8)> {
    use windows::Win32::NetworkManagement::IpHelper::{GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_FRIENDLY_NAME, GAA_FLAG_SKIP_MULTICAST, IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH};
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
    const OVERFLOW: u32 = 111;
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER | GAA_FLAG_SKIP_FRIENDLY_NAME;
    let mut size: u32 = 16 * 1024;
    let mut buf: Vec<u64> = Vec::new();
    for _ in 0..4 {
        buf = vec![0u64; (size as usize).div_ceil(8)];
        // SAFETY: the buffer is `size` bytes, aligned for the structures written into it.
        let status = unsafe { GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(buf.as_mut_ptr().cast()), &mut size) };
        match status {
            0 => break,
            OVERFLOW => continue,
            _ => return Vec::new(),
        }
    }
    let mut found = Vec::new();
    let mut adapter = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    // SAFETY: GetAdaptersAddresses wrote a linked list into `buf`, which lives until the end.
    unsafe {
        while let Some(a) = adapter.as_ref() {
            if a.OperStatus == IfOperStatusUp && a.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
                let mut unicast = a.FirstUnicastAddress as *const windows::Win32::NetworkManagement::IpHelper::IP_ADAPTER_UNICAST_ADDRESS_LH;
                while let Some(u) = unicast.as_ref() {
                    let sockaddr = u.Address.lpSockaddr;
                    if !sockaddr.is_null() && (*sockaddr).sa_family == AF_INET {
                        let v4 = &*(sockaddr as *const SOCKADDR_IN);
                        let ip = Ipv4Addr::from(u32::from_be(v4.sin_addr.S_un.S_addr));
                        found.push((ip, u.OnLinkPrefixLength));
                    }
                    unicast = u.Next;
                }
            }
            adapter = a.Next;
        }
    }
    found
}

/// The route kept for `server`, from the setting's value.
pub(crate) fn kept_for(value: Option<Value>, server: &str) -> Option<(SocketAddr, bool)> {
    let value = value?;
    (value.get("server")?.as_str()? == server).then_some(())?;
    let plain = value.get("plain").and_then(Value::as_bool).unwrap_or(false);
    Some((value.get("address")?.as_str()?.parse().ok()?, plain))
}

/// What became of a check or a look, for the worker.
#[derive(Debug)]
pub(crate) enum Found {
    /// The kept route answered its check, and is in use.
    Kept,
    /// A look found this route (https), now in use.
    New(SocketAddr),
    /// A look found this plain http route, whose cover matched the book's, now in use.
    NewPlain(SocketAddr, String),
    /// A look found nothing.
    Nothing,
    /// Not worth looking (the server's address is used as it is), and the kept route, if any,
    /// did not answer.
    NotLooked,
}

impl Worker {
    /// A sign-in was adopted: the kept route is checked, or the server looked for, on a short
    /// thread. Requests wait for the kept https route's check.
    pub(crate) fn settle_route(&mut self, client: &Arc<Client>) {
        let kept = kept_for(self.host.setting(LOCAL_ROUTE), client.server());
        if let Some((at, true)) = kept {
            return self.check_plain(client, at);
        }
        self.look(client, kept.map(|(at, _)| at));
    }

    /// Looks again, when it is time: after the local route failed, or as the mode opens without
    /// it. Never more often than every `again_after`, and never two at once.
    pub(crate) fn look_again(&mut self) {
        let Some(client) = self.client.clone() else { return };
        let due = self.last_look.is_none_or(|at| at.elapsed() >= self.config.local.again_after);
        if client.local_route().is_none() && due {
            self.look(&client, None);
        }
    }

    /// Checks `kept` with one `/ping`, then looks when there is no route yet: on a short
    /// thread, whose answer comes back as [`Work::Route`].
    fn look(&mut self, client: &Arc<Client>, kept: Option<SocketAddr>) {
        if self.looking {
            return;
        }
        self.looking = true;
        self.last_look = Some(Instant::now());
        let (me, gen, client, search) = (self.me.clone(), self.client_gen, Arc::clone(client), self.config.local.clone());
        if kept.is_some() {
            client.hold_requests_until(Instant::now() + search.verify);
        }
        spawn("audiobooks-route", move || {
            let server = client.server().to_owned();
            let found = match kept {
                Some(at) if search.network.verify(&server, at, search.verify) => {
                    client.use_local_route(at);
                    Found::Kept
                }
                _ => {
                    client.release_requests();
                    if search.network.worth_looking(&server) {
                        match find(&server, &search) {
                            Some(at) => {
                                client.use_local_route(at);
                                Found::New(at)
                            }
                            None => Found::Nothing,
                        }
                    } else {
                        Found::NotLooked
                    }
                }
            };
            client.release_requests();
            let _ = me.send(Work::Route { gen, found });
        });
    }

    /// The plain http route kept from an earlier run is checked with a cover, as it was found:
    /// no token goes there before the cover matched.
    fn check_plain(&mut self, client: &Arc<Client>, at: SocketAddr) {
        let Some(book) = self.host.setting(LOCAL_ROUTE).and_then(|v| v.get("cover").and_then(Value::as_str).map(str::to_owned)) else { return };
        if self.looking {
            return;
        }
        self.looking = true;
        self.last_look = Some(Instant::now());
        let (me, gen, client, search) = (self.me.clone(), self.client_gen, Arc::clone(client), self.config.local.clone());
        spawn("audiobooks-route", move || {
            let path = crate::abs::cover_path(&book);
            let same = client.cover_bytes(&book).is_ok_and(|public| search.network.verify_plain(at, &path, &public, search.verify));
            let found = if same {
                client.use_local_plain_route(at);
                Found::Kept
            } else {
                Found::Nothing
            };
            let _ = me.send(Work::Route { gen, found });
        });
    }

    /// Looks for the server's plain http port on the local network, once the books are known
    /// (a cover to compare): when no route is in use, the server is worth looking for, and it
    /// is time. On a short thread; the answer comes back as [`Work::Route`].
    pub(crate) fn look_plain(&mut self) {
        let Some(client) = self.client.clone() else { return };
        if self.looking || !self.plain_pending || client.local_route().is_some() {
            return;
        }
        let book = self.library.as_ref().and_then(|l| l.books.iter().find(|b| b.has_cover)).or_else(|| self.home.iter().flatten().flat_map(|s| &s.books).find(|b| b.has_cover)).map(|b| b.id.clone());
        let Some(book) = book else { return };
        self.looking = true;
        self.plain_pending = false;
        self.last_look = Some(Instant::now());
        let (me, gen, search) = (self.me.clone(), self.client_gen, self.config.local.clone());
        spawn("audiobooks-route", move || {
            let found = if search.network.worth_looking(client.server()) {
                match client.cover_bytes(&book).ok().and_then(|public| find_plain(&search, &crate::abs::cover_path(&book), &public)) {
                    Some(at) => {
                        client.use_local_plain_route(at);
                        Found::NewPlain(at, book)
                    }
                    None => Found::Nothing,
                }
            } else {
                Found::NotLooked
            };
            let _ = me.send(Work::Route { gen, found });
        });
    }

    /// What a check or a look came to: the route kept or forgotten, and the header shown again
    /// when it now says "local network".
    pub(crate) fn route_found(&mut self, found: Found) {
        self.looking = false;
        let Some(server) = self.client.as_ref().map(|c| c.server().to_owned()) else { return };
        match &found {
            Found::New(at) => self.host.set_setting(LOCAL_ROUTE, json!({ "server": server, "address": at.to_string() })),
            Found::NewPlain(at, book) => self.host.set_setting(LOCAL_ROUTE, json!({ "server": server, "address": at.to_string(), "plain": true, "cover": book })),
            Found::Nothing => {
                if self.host.setting(LOCAL_ROUTE).is_some() {
                    self.host.set_setting(LOCAL_ROUTE, Value::Null);
                }
                // The https look found nothing: the plain port is next, once a cover is known.
                self.plain_pending = true;
            }
            Found::Kept | Found::NotLooked => {}
        }
        if matches!(found, Found::Kept | Found::New(_) | Found::NewPlain(..)) {
            self.show();
        } else {
            self.look_plain();
        }
    }

    /// A request over the local route failed and went over the public address: the header
    /// says so, and the plugin looks again when it is time.
    pub(crate) fn route_lost(&mut self) {
        self.show();
        self.look_again();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> Ipv4Addr {
        s.parse().unwrap()
    }

    #[test]
    fn candidates_come_from_the_private_networks_of_this_pc() {
        let interfaces = [
            (ip("192.168.1.20"), 24),
            (ip("127.0.0.1"), 8),
            (ip("169.254.3.4"), 16),
            (ip("203.0.113.7"), 24),
            (ip("10.20.30.5"), 8),
            (ip("172.20.1.2"), 32),
            (ip("172.21.0.1"), 31),
            (ip("172.16.5.9"), 28),
            (ip("192.168.1.21"), 24),
        ];
        let hosts = candidates(&interfaces);
        let in_net = |prefix: &str| hosts.iter().filter(|h| h.to_string().starts_with(prefix)).count();
        assert_eq!(in_net("192.168.1."), 252, "a /24 but this PC's two addresses");
        assert_eq!(in_net("10.20.30."), 253, "a wider network: only its /24, this PC left out");
        assert_eq!(in_net("172.16.5."), 13, "a /28: its own 14 hosts, this PC left out");
        assert_eq!(hosts.len(), 252 + 253 + 13, "nothing from loopback, link-local, public, /31 or /32");
        assert!(!hosts.contains(&ip("192.168.1.0")) && !hosts.contains(&ip("192.168.1.255")), "no network or broadcast address");
        assert!(!hosts.contains(&ip("192.168.1.20")) && !hosts.contains(&ip("10.20.30.5")));
        assert_eq!(hosts[0], ip("192.168.1.1"), "in the interfaces' order");
        assert!(candidates(&[(ip("192.168.7.7"), 32), (ip("127.0.0.1"), 8)]).is_empty());
    }

    #[test]
    fn only_an_https_name_pointing_to_the_internet_is_worth_looking_for() {
        struct Resolves(Vec<IpAddr>);
        impl Network for Resolves {
            fn interfaces(&self) -> Vec<(Ipv4Addr, u8)> {
                Vec::new()
            }
            fn resolve(&self, _host: &str, _port: u16) -> Vec<IpAddr> {
                self.0.clone()
            }
        }
        let public = Resolves(vec!["104.21.3.4".parse().unwrap(), "2606:4700::1".parse().unwrap()]);
        assert!(public.worth_looking("https://audiobooks.example.au"));
        assert!(!public.worth_looking("http://audiobooks.example.au"), "plain http never");
        assert!(!public.worth_looking("https://104.21.3.4"), "an address is used as it is");
        assert!(!Resolves(vec!["10.20.30.3".parse().unwrap()]).worth_looking("https://audiobooks.example.au"), "already local");
        assert!(!Resolves(vec!["104.21.3.4".parse().unwrap(), "192.168.1.9".parse().unwrap()]).worth_looking("https://audiobooks.example.au"));
        assert!(!Resolves(Vec::new()).worth_looking("https://audiobooks.example.au"), "no answer: nothing to compare");
        assert!(!Resolves(vec!["100.100.1.1".parse().unwrap()]).worth_looking("https://audiobooks.example.au"), "a shared (tailnet) address is not the internet");
    }

    #[test]
    fn addresses_read_with_their_ports() {
        assert_eq!(parts("https://abs.example.com"), Some(("https".into(), "abs.example.com".into(), 443)));
        assert_eq!(parts("https://abs.example.com:8443/books"), Some(("https".into(), "abs.example.com".into(), 8443)));
        assert_eq!(parts("http://[::1]:13378"), Some(("http".into(), "::1".into(), 13378)));
        assert_eq!(parts("ftp://x"), None);
        assert_eq!(kept_for(Some(json!({ "server": "https://a", "address": "10.20.30.3:443" })), "https://a"), Some(("10.20.30.3:443".parse().unwrap(), false)));
        assert_eq!(kept_for(Some(json!({ "server": "https://b", "address": "10.20.30.3:443" })), "https://a"), None, "another server's route");
    }

    #[test]
    fn this_pcs_addresses_read_as_ipv4_with_prefixes() {
        for (ip, prefix) in SystemNetwork.interfaces() {
            assert!(prefix <= 32, "{prefix}");
            assert!(!ip.is_unspecified());
        }
    }

    #[test]
    fn a_host_that_does_not_answer_is_given_up_within_its_timeout() {
        let started = Instant::now();
        // TEST-NET-1: nothing answers there.
        assert!(!SystemNetwork.open("192.0.2.1:443".parse().unwrap(), Duration::from_millis(150)));
        assert!(started.elapsed() < Duration::from_millis(1_000), "{:?}", started.elapsed());
    }
}
