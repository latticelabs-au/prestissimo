//! The local route: the signed-in server found on the local network and used for every request,
//! as Plex does, with nothing to set up. These tests give the plugin a network of their own
//! (`Net`): the hosts to try are fake servers on this PC, the probe is a real connection, and
//! the check is the real `/ping` over a connection to the host for the server's name. The fake
//! Audiobookshelf answers at two addresses, its "public" one and its "local" one, as a home
//! server behind a tunnel does.

mod kit;
mod support;

use audiobooks::abs::{Client, Credentials};
use audiobooks::local::{find, LocalSearch, Network, LOCAL_ROUTE};
use audiobooks::Config;
use kit::*;
use prestissimo_plugin::serde_json::json;
use prestissimo_plugin::{Event, HostCall, Plugin, Screen};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::*;

type Check = Box<dyn Fn(SocketAddr) -> Option<bool> + Send + Sync>;

/// A network for tests: the hosts it offers to try, and how many looks asked for them. `check`
/// stands in for the `/ping` check for the hosts it answers for; the rest get the real one.
#[derive(Default)]
struct Net {
    hosts: Vec<SocketAddr>,
    looks: AtomicUsize,
    probe_takes: Option<Duration>,
    check: Option<Check>,
}

impl Network for Net {
    fn interfaces(&self) -> Vec<(Ipv4Addr, u8)> {
        Vec::new()
    }
    fn resolve(&self, _host: &str, _port: u16) -> Vec<IpAddr> {
        vec![IpAddr::from([104, 21, 3, 4])]
    }
    /// The fakes are plain http on this PC: worth looking for all the same.
    fn worth_looking(&self, _server: &str) -> bool {
        true
    }
    fn candidates(&self, port: u16) -> Vec<SocketAddr> {
        // Looks for the https route are counted; the plain port is looked for after one finds nothing.
        if port != audiobooks::local::PLAIN_PORT {
            self.looks.fetch_add(1, Ordering::SeqCst);
        }
        self.hosts.clone()
    }
    fn open(&self, at: SocketAddr, timeout: Duration) -> bool {
        match self.probe_takes {
            Some(takes) => {
                std::thread::sleep(takes);
                false
            }
            None => TcpStream::connect_timeout(&at, timeout).is_ok(),
        }
    }
    fn verify(&self, server: &str, at: SocketAddr, timeout: Duration) -> bool {
        match self.check.as_ref().and_then(|check| check(at)) {
            Some(passed) => passed,
            None => audiobooks::local::ping(server, at, timeout),
        }
    }
}

fn search(net: &Arc<Net>, again_after: Duration) -> LocalSearch {
    LocalSearch { network: net.clone(), probe: Duration::from_millis(150), scan: Duration::from_millis(1_500), verify: Duration::from_secs(2), again_after }
}

fn config(net: &Arc<Net>, again_after: Duration) -> Config {
    Config { local: search(net, again_after), ..Config::standard() }
}

/// Stops a fake's second address, and waits until nothing takes connections there.
fn leave(local: HttpServer) {
    let at = local.addr();
    drop(local);
    eventually("the address taking no connections", || TcpStream::connect_timeout(&at, Duration::from_millis(200)).is_err());
}

/// A port nothing listens on.
fn closed_port() -> SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap()
}

/// Something that takes connections and answers every request, `/ping` included, as no
/// Audiobookshelf does: a router, a printer. It records what it was sent.
fn impostor() -> HttpServer {
    HttpServer::start(|_| Response::json(200, &json!({ "success": false })))
}

fn header(screen: &Screen) -> String {
    // The account and route are what follows the tab, at the right of the title row, after the
    // "Loading..." a tab says while its books come.
    screen.header.as_deref().and_then(|h| h.split_once('\t')).map(|(_, right)| right.strip_prefix("Loading... · ").unwrap_or(right).to_owned()).unwrap_or_default()
}

fn says_local(screen: &Screen) -> bool {
    header(screen).contains(" · local network")
}

/// Whether a request carries a token: a bearer header or `?token=`.
fn carries_token(r: &Request) -> bool {
    r.token().is_some()
}

#[test]
fn a_look_keeps_to_its_time_bound() {
    // 254 hosts, each taking 2 s to give up: far more than the look may take.
    let hosts = (1..255).map(|i| SocketAddr::from(([192, 168, 9, i as u8], 443))).collect();
    let net = Arc::new(Net { hosts, probe_takes: Some(Duration::from_secs(2)), ..Net::default() });
    let mut search = search(&net, Duration::from_secs(300));
    search.scan = Duration::from_millis(300);
    let _budget = budget_lock();
    let started = Instant::now();
    assert_eq!(find("https://abs.example.com", &search), None);
    let took = started.elapsed();
    assert!(took < Duration::from_millis(300 + 250), "the look took {took:?}, over its 300 ms bound");
}

#[test]
fn the_first_host_to_pass_the_check_is_the_route() {
    let (fake, slow, quick) = (SocketAddr::from(([10, 0, 0, 2], 443)), SocketAddr::from(([10, 0, 0, 3], 443)), SocketAddr::from(([10, 0, 0, 4], 443)));
    let check: Check = Box::new(move |at| {
        let (passes, takes) = if at == fake { (false, 0) } else if at == slow { (true, 400) } else { (true, 20) };
        std::thread::sleep(Duration::from_millis(takes));
        Some(passes)
    });
    struct Open(Net);
    impl Network for Open {
        fn interfaces(&self) -> Vec<(Ipv4Addr, u8)> {
            Vec::new()
        }
        fn resolve(&self, _: &str, _: u16) -> Vec<IpAddr> {
            Vec::new()
        }
        fn candidates(&self, port: u16) -> Vec<SocketAddr> {
            self.0.candidates(port)
        }
        fn open(&self, _at: SocketAddr, _timeout: Duration) -> bool {
            true
        }
        fn verify(&self, server: &str, at: SocketAddr, timeout: Duration) -> bool {
            self.0.verify(server, at, timeout)
        }
    }
    let net = Arc::new(Open(Net { hosts: vec![fake, slow, quick], check: Some(check), ..Net::default() }));
    let search = LocalSearch { network: net, probe: Duration::from_millis(150), scan: Duration::from_millis(1_500), verify: Duration::from_secs(2), again_after: Duration::from_secs(300) };
    assert_eq!(find("https://abs.example.com", &search), Some(quick), "the first to pass, not the first tried");

    let only_fake = Arc::new(Net { hosts: vec![fake], check: Some(Box::new(|_| Some(false))), ..Net::default() });
    assert_eq!(find("https://abs.example.com", &LocalSearch { network: only_fake, ..search }), None, "nothing passed the check");
}

/// The whole way, in the plugin: a look finds the server's local address among a host that is
/// not it, and from then on requests go there. Neither host hears a token before it passed the
/// `/ping` check: the one that never passes hears nothing but `/ping`.
#[test]
fn the_token_never_reaches_a_host_before_it_passes_the_check() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let local = abs.also_listen();
    let other = impostor();
    let net = Arc::new(Net { hosts: vec![other.addr(), closed_port(), local.addr()], ..Net::default() });
    let test = signed_in(&abs);
    let mut plugin = plugin_with(&test, config(&net, Duration::from_secs(300)));
    plugin.event(Event::ModeOpened);
    let screen = wait_shown(&test, "the library over the local route", |s| says_local(s));
    assert_eq!(header(&screen), format!("{USER} · {} · local network", abs.url().trim_start_matches("http://")));
    assert_eq!(net.looks.load(Ordering::SeqCst), 1, "one look, at the start");

    eventually("the other host was checked", || !other.requests().is_empty());
    let sent = other.requests();
    assert!(sent.iter().all(|r| r.path() == "/ping" && !carries_token(r) && r.header("authorization").is_none()), "it heard only /ping, with no token: {sent:?}");
    let here = local.requests();
    let first_token = here.iter().position(carries_token);
    let ping = here.iter().position(|r| r.path() == "/ping").expect("the local address was checked");
    assert!(!carries_token(&here[ping]));
    assert!(first_token.is_none_or(|t| t > ping), "a token only after the check passed: {:?}", here.iter().map(|r| r.target.clone()).collect::<Vec<_>>());
    let kept = value_of(&test, LOCAL_ROUTE).expect("the route is kept");
    assert_eq!(kept, json!({ "server": abs.url(), "address": local.addr().to_string() }));

    // From now on the library comes from the local address only (what was read before the route
    // was found has come in).
    wait_shown(&test, "Home", is_home);
    abs.http.clear();
    local.clear();
    plugin.event(Event::Action { key: 'r', row: None });
    eventually("the library read again, locally", || local.requests().iter().any(|r| r.path() == "/api/me"));
    std::thread::sleep(Duration::from_millis(50));
    assert!(abs.requests().is_empty(), "nothing went the public way: {:?}", abs.requests().iter().map(|r| r.target.clone()).collect::<Vec<_>>());
}

/// The route kept from an earlier run is checked with one `/ping` as the plugin starts, and the
/// library's first request already goes there: requests wait for the check.
#[test]
fn a_kept_route_is_checked_with_one_ping_and_used_from_the_first_request() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let local = abs.also_listen();
    let net = Arc::new(Net::default());
    let test = signed_in(&abs);
    test.host().set_setting(LOCAL_ROUTE, json!({ "server": abs.url(), "address": local.addr().to_string() }));
    let mut plugin = plugin_with(&test, config(&net, Duration::from_secs(300)));
    plugin.event(Event::ModeOpened);
    let screen = wait_shown(&test, "the library", |s| says_local(s));
    assert!(says_local(&screen));
    eventually("the library read locally", || local.requests().iter().any(|r| r.path() == "/api/libraries"));
    let here: Vec<String> = local.requests().iter().map(|r| r.path().to_owned()).collect();
    assert_eq!(here.iter().filter(|p| *p == "/ping").count(), 1, "one check: {here:?}");
    assert_eq!(here[0], "/ping", "first, before any request with the sign-in");
    assert!(here.iter().any(|p| p == "/api/libraries"));
    assert!(abs.requests().iter().all(|r| r.path() != "/api/libraries" && r.path() != "/api/me"), "the library never went the public way");
    assert_eq!(net.looks.load(Ordering::SeqCst), 0, "no look needed");
}

/// A kept route that no longer answers (another network, a new address) is given up: the plugin
/// reads the library the public way at once, and looks again, finding the server's new address.
#[test]
fn a_kept_route_that_does_not_answer_is_looked_for_again() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let local = abs.also_listen();
    let net = Arc::new(Net { hosts: vec![local.addr()], ..Net::default() });
    let test = signed_in(&abs);
    test.host().set_setting(LOCAL_ROUTE, json!({ "server": abs.url(), "address": closed_port().to_string() }));
    let mut plugin = plugin_with(&test, config(&net, Duration::from_secs(300)));
    plugin.event(Event::ModeOpened);
    wait_shown(&test, "the library, found again locally", |s| says_local(s));
    assert_eq!(net.looks.load(Ordering::SeqCst), 1);
    assert_eq!(value_of(&test, LOCAL_ROUTE).unwrap()["address"], json!(local.addr().to_string()), "the new address is kept");
    assert!(notices(&test).is_empty(), "no error was shown: {:?}", notices(&test));
}

/// A request over the local route that cannot get through goes the public way at once, with no
/// error, and the route is dropped: a GET, and a POST that never left this PC.
#[test]
fn a_request_that_cannot_get_through_locally_goes_the_public_way_at_once() {
    let abs = FakeAbs::start();
    with_books_to_play(&abs);
    let local = abs.also_listen();
    let client = Client::sign_in(abs.url(), USER, PASSWORD).unwrap();
    let lost = Arc::new(AtomicUsize::new(0));
    let heard = lost.clone();
    client.on_route_lost(move || {
        heard.fetch_add(1, Ordering::SeqCst);
    });
    client.use_local_route(local.addr());
    assert_eq!(client.libraries().unwrap().len(), 1);
    assert!(local.requests().iter().any(|r| r.path() == "/api/libraries"), "locally while it answers");

    let public_before = abs.requests().len();
    let to = local.addr();
    leave(local);
    let started = Instant::now();
    assert_eq!(client.libraries().unwrap().len(), 1, "no error");
    // At once: the local connection is given up within half a second.
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    assert_eq!(lost.load(Ordering::SeqCst), 1, "the route was dropped, once");
    assert_eq!(client.local_route(), None);
    assert!(abs.requests().len() > public_before, "the public way");

    // A POST that cannot connect never left this PC: it goes the public way too.
    let session = client.play("li-00001", "dev").unwrap();
    client.use_local_route(to);
    client.close_without_report(&session.id).unwrap();
    assert_eq!(lost.load(Ordering::SeqCst), 2);
    assert_eq!(abs.requests_to(&format!("/api/session/{}/close", session.id)).len(), 1, "sent once, the public way");
}

/// After the local route failed the plugin looks again, but never more often than every
/// `again_after`, and never on a timer: a failure, or the mode opening, asks for it.
#[test]
fn the_route_is_looked_for_again_after_a_failure_at_most_every_few_minutes() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let local = abs.also_listen();
    let net = Arc::new(Net::default());
    let test = signed_in(&abs);
    test.host().set_setting(LOCAL_ROUTE, json!({ "server": abs.url(), "address": local.addr().to_string() }));
    let again_after = Duration::from_secs(5);
    let mut plugin = plugin_with(&test, config(&net, again_after));
    let started = Instant::now();
    plugin.event(Event::ModeOpened);
    wait_shown(&test, "the library, locally", |s| says_local(s));
    wait_shown(&test, "Home", is_home);

    // The server leaves the local network: a reload goes the public way, with no error, and the
    // header says so. The check at start was a look, so it is too soon for another.
    leave(local);
    plugin.event(Event::Action { key: 'r', row: None });
    wait_shown(&test, "the header without the local network", |s| !says_local(s));
    plugin.event(Event::ModeClosed);
    plugin.event(Event::ModeOpened);
    std::thread::sleep(Duration::from_millis(100));
    assert!(started.elapsed() < again_after, "the test ran too slowly to check the limit");
    assert_eq!(net.looks.load(Ordering::SeqCst), 0, "too soon");
    assert!(notices(&test).is_empty(), "no error was shown: {:?}", notices(&test));

    // Once the limit passed, the mode opening looks again, once.
    std::thread::sleep(again_after.saturating_sub(started.elapsed()) + Duration::from_millis(50));
    plugin.event(Event::ModeClosed);
    plugin.event(Event::ModeOpened);
    eventually("a look", || net.looks.load(Ordering::SeqCst) == 1);
    plugin.event(Event::ModeClosed);
    plugin.event(Event::ModeOpened);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(net.looks.load(Ordering::SeqCst), 1, "not again so soon");
}

/// One GET to the relay: the status line, the headers, and the body.
fn fetch(url: &str, headers: &[(&str, &str)]) -> (String, String, Vec<u8>) {
    let rest = url.strip_prefix("http://").unwrap();
    let (at, path) = rest.split_once('/').unwrap();
    let mut stream = TcpStream::connect(at).unwrap();
    let mut request = format!("GET /{path} HTTP/1.1\r\nHost: {at}\r\n");
    for (k, v) in headers {
        request.push_str(&format!("{k}: {v}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    let split = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&answer[..split]).into_owned();
    let (status, headers) = head.split_once("\r\n").unwrap_or((&head, ""));
    (status.to_owned(), headers.to_lowercase(), answer[split + 4..].to_vec())
}

/// The player and download services cannot be pointed at the local address themselves, so they
/// get URLs on a relay on this PC, which sends each request on over the route: locally, with its
/// byte range and the download's token, or the public way once the local route is gone.
#[test]
fn tracks_and_downloads_go_the_local_route_through_the_relay() {
    let abs = FakeAbs::start();
    with_books_to_play(&abs);
    abs.with(|s| {
        s.files.insert("111".into(), b"0123456789".to_vec());
    });
    let local = abs.also_listen();
    let test = signed_in(&abs);
    test.host().set_setting(LOCAL_ROUTE, json!({ "server": abs.url(), "address": local.addr().to_string() }));
    let (_place, _store) = answer_as_services(&test);
    let net = Arc::new(Net::default());
    let mut plugin = plugin_with(&test, config(&net, Duration::from_secs(300)));
    plugin.event(Event::ModeOpened);
    wait_shown(&test, "the library, locally", |s| says_local(s));

    plugin.event(Event::Action { key: 'P', row: Some("li-00001".into()) });
    wait_call(&test, "the play", |c| matches!(c, HostCall::Play(_)));
    let request = plays(&test).pop().unwrap();
    let track = request.tracks.iter().find(|t| t.start == 0.0).unwrap().source.clone();
    assert!(track.starts_with("http://127.0.0.1:") && !track.starts_with(abs.url()), "the relay's address");
    assert!(!format!("{:?}", request.tracks[0]).contains("/public/session"), "the Debug form shows no path");

    let (status, headers, body) = fetch(&track, &[("Range", "bytes=4-")]);
    assert!(status.contains(" 206 "), "{status}");
    assert!(headers.contains("content-range: bytes 4-9/10"), "{headers}");
    assert_eq!(body, b"456789");
    assert!(local.requests().iter().any(|r| r.path().starts_with("/public/session/") && r.header("range") == Some("bytes=4-")), "locally, with its range");
    assert!(abs.requests().iter().all(|r| !r.path().starts_with("/public/session/")), "not the public way");

    // Without the key, or another method: refused.
    let base = &track[..track.find("/public/").unwrap()];
    let wrong = format!("{}/0000{}", &base[..base.rfind('/').unwrap()], &track[base.len()..]);
    assert!(fetch(&wrong, &[]).0.contains(" 404 "));
    let at = track.strip_prefix("http://").unwrap().split('/').next().unwrap().to_owned();
    let mut post = TcpStream::connect(&at).unwrap();
    post.write_all(format!("POST {} HTTP/1.1\r\nHost: {at}\r\nContent-Length: 0\r\n\r\n", &track[7 + at.len()..]).as_bytes()).unwrap();
    let mut answer = String::new();
    post.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 405"), "{answer}");

    // A download's files go through the relay with its token.
    plugin.event(Event::Row { list: "library".into(), row: "li-00001".into() });
    wait_shown(&test, "the book's page", |s| page_of(s).is_some());
    plugin.event(Event::Action { key: 'D', row: None });
    wait_call(&test, "the download", |c| matches!(c, HostCall::Download(_)));
    let job = downloads_asked(&test).pop().unwrap();
    let file = job.files.iter().find(|f| f.id == "111").unwrap();
    assert!(file.url.starts_with(base), "the relay's address: {:?}", file);
    let headers: Vec<(&str, &str)> = file.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let (status, _, body) = fetch(&file.url, &headers);
    assert!(status.contains(" 200 "), "{status}");
    assert_eq!(body, b"0123456789");
    assert!(local.requests().iter().any(|r| r.path() == "/api/items/li-00001/file/111" && r.header("authorization").is_some()));

    // The server leaves the local network: the relay goes the public way, and the track plays on.
    leave(local);
    let (status, _, body) = fetch(&track, &[]);
    assert!(status.contains(" 200 "), "{status}");
    assert_eq!(body, b"0123456789");
    assert!(abs.requests().iter().any(|r| r.path().starts_with("/public/session/")));
    plugin.event(Event::Quit);
}

/// Saved credentials name the public address: the local route is never written into them.
#[test]
fn the_kept_sign_in_keeps_the_public_address() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let local = abs.also_listen();
    let net = Arc::new(Net { hosts: vec![local.addr()], ..Net::default() });
    let test = signed_in(&abs);
    let mut plugin = plugin_with(&test, config(&net, Duration::from_secs(300)));
    plugin.event(Event::ModeOpened);
    wait_shown(&test, "the library, locally", |s| says_local(s));
    let kept = Credentials::from_json(&test.host().secret("credentials").unwrap()).unwrap();
    assert_eq!(kept.server, abs.url());
}

/// Without a certificate to check, plain http on Audiobookshelf's own port is used, but only
/// once a book's cover from there matches the public one byte for byte. A host that sends
/// another cover (a different library) is never sent a token.
#[test]
fn plain_http_is_used_only_after_its_cover_matches_the_public_one() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let local = abs.also_listen();
    let other = HttpServer::start(|_| Response::text(200, "a different picture"));
    // No host passes the https check.
    let net = Arc::new(Net { hosts: vec![other.addr(), local.addr()], check: Some(Box::new(|_| Some(false))), ..Net::default() });
    let test = signed_in(&abs);
    let mut plugin = plugin_with(&test, config(&net, Duration::from_secs(300)));
    plugin.event(Event::ModeOpened);
    let screen = wait_shown(&test, "the plain route", |s| header(s).ends_with(" · local network, http"));
    assert!(header(&screen).starts_with(USER));
    eventually("the other host was asked for the cover", || !other.requests().is_empty());
    let sent = other.requests();
    assert!(sent.iter().all(|r| r.path().ends_with("/cover") && !carries_token(r) && r.header("authorization").is_none()), "it heard a cover request and no token: {sent:?}");
    let here = local.requests();
    let cover = here.iter().position(|r| r.path().ends_with("/cover")).expect("the cover was fetched from the local host");
    assert!(here.iter().position(carries_token).is_none_or(|t| t > cover), "a token only after the cover matched");
    let kept = value_of(&test, LOCAL_ROUTE).expect("the route is kept");
    assert_eq!(kept["plain"], json!(true));
    assert_eq!(kept["address"], json!(local.addr().to_string()));

    // From then on the library comes from the plain port only, and the services get relay URLs.
    abs.http.clear();
    local.clear();
    plugin.event(Event::Action { key: 'r', row: None });
    eventually("the library read again, locally", || local.requests().iter().any(|r| r.path() == "/api/me"));
    std::thread::sleep(Duration::from_millis(50));
    assert!(abs.requests().iter().all(|r| r.path().ends_with("/cover")), "nothing but the public cover went the public way: {:?}", abs.requests().iter().map(|r| r.target.clone()).collect::<Vec<_>>());
}

/// A plain route kept from an earlier run is checked with a cover, as it was found.
#[test]
fn a_kept_plain_route_is_checked_with_a_cover_before_any_token_goes_there() {
    let abs = FakeAbs::start();
    with_library(&abs);
    let local = abs.also_listen();
    let test = signed_in(&abs);
    let net = Arc::new(Net { check: Some(Box::new(|_| Some(false))), ..Net::default() });
    test.host().set_setting(LOCAL_ROUTE, json!({ "server": abs.url(), "address": local.addr().to_string(), "plain": true, "cover": "li-00001" }));
    let mut plugin = plugin_with(&test, config(&net, Duration::from_secs(300)));
    plugin.event(Event::ModeOpened);
    wait_shown(&test, "the plain route", |s| header(s).ends_with(" · local network, http"));
    let here = local.requests();
    assert!(here[0].path().ends_with("/cover") && !carries_token(&here[0]), "the cover first: {:?}", here.iter().map(|r| r.target.clone()).collect::<Vec<_>>());

    // A kept plain route whose host sends another cover is dropped, and no token went there.
    let abs = FakeAbs::start();
    with_library(&abs);
    let other = HttpServer::start(|_| Response::text(200, "a different picture"));
    let test = signed_in(&abs);
    test.host().set_setting(LOCAL_ROUTE, json!({ "server": abs.url(), "address": other.addr().to_string(), "plain": true, "cover": "li-00001" }));
    let mut plugin = plugin_with(&test, config(&net, Duration::from_secs(300)));
    plugin.event(Event::ModeOpened);
    wait_shown(&test, "the library the public way", |s| matches!(&s.body, prestissimo_plugin::Body::Shelves(_)) && !says_local(s));
    assert!(other.requests().iter().all(|r| !carries_token(r)), "no token went there");
    assert!(notices(&test).is_empty());
}
