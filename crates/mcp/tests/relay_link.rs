//! The relay (which runs inside the player) against a fake Worker on this PC that speaks the v1
//! wire contract (docs/remote-mcp.md): the link and its bearer secret, rpc envelopes and their
//! replies, notifications, malformed frames, the keepalive, a 1,000-envelope burst, dropped and
//! replaced links, a Worker gone silent, a new relay.json, a removed one, one that cannot be read
//! yet, one others can read (encrypted as it is read, and refused until new secrets are saved), a
//! plain one from an earlier release (encrypted as it is read), one another account encrypted, a
//! refused secret, the admin calls, and the relay as the player holds it ([`Host`]): started once,
//! nothing without relay.json, not run again for a start asked while linked once relay.json is
//! removed, stopped as the player quits or hands over (the link closed with code 1001), and the
//! relay of the player that took over linking after it.

mod common;

use prestissimo_mcp::relay::host::{self, Host};
use prestissimo_mcp::relay::link::{self, stop_signal, Admin, Ended, LinkSettings, Stop, GOING_AWAY};
use prestissimo_mcp::relay::log::Log;
use prestissimo_mcp::relay::sys;
use common::fake_server;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

const SECRET: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
const NEW_SECRET: &str = "ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8";

// ---- a temporary %APPDATA% / %LOCALAPPDATA% ------------------------------------------------

struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Temp {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!("prestissimo-relay-test-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(p.join("Roaming").join("prestissimo")).unwrap();
        std::fs::create_dir_all(p.join("Local")).unwrap();
        Temp(p)
    }
    fn appdata(&self) -> PathBuf {
        self.0.join("Roaming")
    }
    fn local(&self) -> PathBuf {
        self.0.join("Local")
    }
    fn relay_json(&self) -> PathBuf {
        self.appdata().join("prestissimo").join("relay.json")
    }
    fn log(&self) -> PathBuf {
        self.local().join("prestissimo").join("relay.log")
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn relay_json_text(addr: SocketAddr, secret: &str) -> String {
    format!(
        "{{\"url\": \"http://{addr}\", \"relay_secret\": \"{secret}\", \"approval_code\": \"ABCDEFGHJKMNPQRS\", \"worker\": \"prestissimo-relay-abcdef\"}}"
    )
}

/// Writes relay.json as an earlier release of `prestissimo connect` did: plain, owner-only from
/// creation, renamed into place.
fn write_relay_json(path: &Path, text: &str) {
    let tmp = path.with_file_name(format!(".relay.json.{}.prestissimo-tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut f = sys::create_owner_only(&tmp).unwrap();
    f.write_all(text.as_bytes()).unwrap();
    f.sync_all().unwrap();
    drop(f);
    std::fs::rename(&tmp, path).unwrap();
}

/// Writes relay.json as `prestissimo connect` does now: encrypted to this Windows account,
/// owner-only from creation, renamed into place.
#[cfg(windows)]
fn save_relay_json(path: &Path, text: &str) {
    prestissimo_secrets::write(path, text.as_bytes()).unwrap();
}

/// Off Windows nothing is encrypted: as an earlier release wrote it.
#[cfg(not(windows))]
fn save_relay_json(path: &Path, text: &str) {
    write_relay_json(path, text);
}

// ---- the fake Worker -----------------------------------------------------------------------

/// One PC link the fake Worker accepted.
struct Conn {
    auth: String,
    ws: WebSocketStream<TcpStream>,
    at: Instant,
}

impl Conn {
    async fn send(&mut self, text: &str) {
        self.ws.send(Message::text(text.to_string())).await.unwrap();
    }

    async fn rpc(&mut self, id: &str, message: Value) {
        self.send(&json!({ "type": "rpc", "id": id, "message": message }).to_string()).await;
    }

    /// The next frame from the PC that is not a keepalive (those are answered here).
    async fn next_reply(&mut self) -> Value {
        let wait = async {
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Text(t))) => {
                        let v: Value = serde_json::from_str(t.as_str()).expect("the PC sends JSON");
                        if v["type"] == "ping" {
                            assert_eq!(t.as_str(), r#"{"type":"ping"}"#, "the exact keepalive text");
                            self.send(r#"{"type":"pong"}"#).await;
                            continue;
                        }
                        return v;
                    }
                    Some(Ok(_)) => continue,
                    other => panic!("the link ended: {other:?}"),
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), wait).await.expect("a reply in time")
    }

    /// The next keepalive.
    async fn next_ping(&mut self) -> Duration {
        let t = Instant::now();
        let wait = async {
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Text(t))) if t.as_str() == r#"{"type":"ping"}"# => return,
                    Some(Ok(Message::Text(t))) => panic!("expected a ping, got {t}"),
                    Some(Ok(_)) => continue,
                    other => panic!("the link ended: {other:?}"),
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), wait).await.expect("a ping in time");
        t.elapsed()
    }

    /// Waits for the PC to close the link; its close code.
    async fn closed_by_pc(&mut self) -> Option<u16> {
        let wait = async {
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Close(frame))) => return frame.map(|f| u16::from(f.code)),
                    Some(Ok(_)) => continue,
                    _ => return None,
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), wait).await.expect("the PC closes the link in time")
    }

    async fn close(&mut self, code: u16) {
        let _ = self.ws.send(Message::Close(Some(CloseFrame { code: CloseCode::from(code), reason: "test".into() }))).await;
    }
}

struct Worker {
    addr: SocketAddr,
    links: mpsc::UnboundedReceiver<Conn>,
    /// Every attempt at /relay/connect: when, and whether its secret was taken.
    attempts: Arc<Mutex<Vec<(Instant, bool)>>>,
    /// The secret it takes; others get 401.
    secret: Arc<Mutex<String>>,
}

impl Worker {
    async fn start(secret: &str) -> Worker {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, links) = mpsc::unbounded_channel();
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let secret = Arc::new(Mutex::new(secret.to_string()));
        let (a, s) = (attempts.clone(), secret.clone());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (tx, a, s) = (tx.clone(), a.clone(), s.clone());
                tokio::spawn(async move {
                    let _ = serve(stream, tx, a, s).await;
                });
            }
        });
        Worker { addr, links, attempts, secret }
    }

    async fn next_link(&mut self) -> Conn {
        tokio::time::timeout(Duration::from_secs(10), self.links.recv()).await.expect("the PC links in time").unwrap()
    }

    /// No new link within `wait`.
    async fn no_link_within(&mut self, wait: Duration) {
        if let Ok(Some(_)) = tokio::time::timeout(wait, self.links.recv()).await {
            panic!("the PC linked when it should not have");
        }
    }
}

/// Reads an HTTP request head byte by byte (so no WebSocket bytes are taken with it).
async fn read_head(stream: &mut TcpStream) -> Option<(String, String, HashMap<String, String>)> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).await.ok()? == 0 || head.len() > 16 * 1024 {
            return None;
        }
        head.push(byte[0]);
    }
    let text = String::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, path) = (first.next()?.to_string(), first.next()?.to_string());
    let headers = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
    Some((method, path, headers))
}

async fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    let text = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let _ = stream.write_all(text.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn serve(
    mut stream: TcpStream,
    links: mpsc::UnboundedSender<Conn>,
    attempts: Arc<Mutex<Vec<(Instant, bool)>>>,
    secret: Arc<Mutex<String>>,
) -> Option<()> {
    let (method, path, headers) = read_head(&mut stream).await?;
    let auth = headers.get("authorization").cloned().unwrap_or_default();
    let authorized = auth == format!("Bearer {}", secret.lock().unwrap());
    match (method.as_str(), path.as_str()) {
        ("GET", "/relay/connect") => {
            attempts.lock().unwrap().push((Instant::now(), authorized));
            if !authorized {
                respond(&mut stream, "401 Unauthorized", r#"{"error":"unauthorized"}"#).await;
                return None;
            }
            let key = headers.get("sec-websocket-key")?;
            let accept = derive_accept_key(key.as_bytes());
            let reply = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
            stream.write_all(reply.as_bytes()).await.ok()?;
            let ws = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
            links.send(Conn { auth, ws, at: Instant::now() }).ok()?;
        }
        (_, "/relay/status" | "/relay/revoke-all") if !authorized => respond(&mut stream, "401 Unauthorized", r#"{"error":"unauthorized"}"#).await,
        ("GET", "/relay/status") => respond(&mut stream, "200 OK", r#"{"linked": false, "grants": 2, "extra": "ignored"}"#).await,
        ("POST", "/relay/revoke-all") => respond(&mut stream, "200 OK", r#"{"revoked": 2}"#).await,
        _ => respond(&mut stream, "404 Not Found", "{}").await,
    }
    Some(())
}

fn fast() -> LinkSettings {
    LinkSettings {
        ping_every: Duration::from_millis(150),
        silence_limit: Duration::from_secs(5),
        backoff_unit: Duration::from_millis(20),
        backoff_cap: Duration::from_millis(300),
        connect_timeout: Duration::from_secs(5),
        stable_after: Duration::from_secs(60),
        max_in_flight: 16,
    }
}

/// Runs the relay for `temp`'s relay.json on a thread of its own (it builds its own runtime, as
/// the relay's thread in the player does), until relay.json goes.
fn start_relay(temp: &Temp, settings: LinkSettings) -> std::thread::JoinHandle<anyhow::Result<Ended>> {
    start_relay_until(temp, settings, Stop::never())
}

/// [`start_relay`], stopped by `stop` too.
fn start_relay_until(temp: &Temp, settings: LinkSettings, stop: Stop) -> std::thread::JoinHandle<anyhow::Result<Ended>> {
    let (path, log) = (temp.relay_json(), temp.log());
    std::thread::spawn(move || {
        let (server, _) = fake_server();
        host::run_with(&path, server, &settings, &Log::new(log), stop)
    })
}

/// A host for `temp`'s relay.json, as the player makes one, holding the mutex `instance`.
fn host_for(temp: &Temp, settings: LinkSettings, instance: &str) -> Host {
    Host::new(temp.relay_json(), Log::new(temp.log()), settings, instance.to_string(), || fake_server().0)
}

/// A mutex name of this test's own, so tests running at once do not share one.
fn instance_name(tag: &str) -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    format!("Local\\prestissimo-relay-test-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

/// Waits (bounded) for the relay thread to end.
async fn ended(relay: std::thread::JoinHandle<anyhow::Result<Ended>>, within: Duration) -> anyhow::Result<Ended> {
    let deadline = Instant::now() + within;
    while !relay.is_finished() {
        assert!(Instant::now() < deadline, "the relay did not stop within {within:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    relay.join().unwrap()
}

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_link_answers_rpcs_and_survives_drops_replacement_and_a_new_secret() {
    let temp = Temp::new("link");
    let mut worker = Worker::start(SECRET).await;
    write_relay_json(&temp.relay_json(), &relay_json_text(worker.addr, SECRET));
    let relay = start_relay(&temp, fast());

    let mut link = worker.next_link().await;
    assert_eq!(link.auth, format!("Bearer {SECRET}"), "the secret is the bearer token");
    // The plain relay.json of an earlier release, which only this account could open, is
    // encrypted now: the same link, nobody signs in again.
    #[cfg(windows)]
    assert!(prestissimo_secrets::is_encrypted_file(&temp.relay_json()).unwrap());

    // initialize, then a notification (no reply), then ping: ids are echoed.
    link.rpc("e1", request(1, "initialize", json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "claude-ai", "version": "1" } })))
        .await;
    let reply = link.next_reply().await;
    assert_eq!(reply["type"], "rpc_result");
    assert_eq!(reply["id"], "e1");
    assert_eq!(reply["message"]["id"], 1);
    assert_eq!(reply["message"]["result"]["serverInfo"]["name"], "prestissimo");
    link.rpc("n1", json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
    link.rpc("e2", request(2, "ping", json!({}))).await;
    let reply = link.next_reply().await;
    assert_eq!(reply["id"], "e2", "the notification got no reply: {reply}");
    assert_eq!(reply["message"], json!({ "jsonrpc": "2.0", "id": 2, "result": {} }));

    // The same JSON-RPC id from two AI clients: told apart by the envelope id.
    link.rpc("same-a", request(7, "tools/list", json!({}))).await;
    link.rpc("same-b", request(7, "tools/call", json!({ "name": "now_playing", "arguments": {} }))).await;
    let mut got = HashMap::new();
    for _ in 0..2 {
        let r = link.next_reply().await;
        got.insert(r["id"].as_str().unwrap().to_string(), r["message"].clone());
    }
    let tools = got["same-a"]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 15);
    assert!(!got["same-a"].to_string().to_lowercase().contains("lyric"));
    assert!(got["same-b"]["result"]["content"][0]["text"].as_str().unwrap().contains("Bohemian Rhapsody"));

    // Malformed frames are ignored, and the link keeps answering.
    for junk in ["garbage", "{}", "[]", r#"{"type":"rpc"}"#, r#"{"type":"rpc","id":5,"message":{}}"#, r#"{"type":"something"}"#, r#"{"type":"pong"}"#] {
        link.send(junk).await;
    }
    link.ws.send(Message::binary(vec![1u8, 2, 3])).await.unwrap();
    link.rpc("e3", request(3, "ping", json!({}))).await;
    assert_eq!(link.next_reply().await["id"], "e3");

    // The keepalive comes on time.
    let gap = link.next_ping().await;
    assert!(gap < Duration::from_secs(2), "{gap:?}");
    link.send(r#"{"type":"pong"}"#).await;

    // A burst of 1,000 envelopes: every one answered once, under budget.
    let started = Instant::now();
    for i in 0..1_000u64 {
        link.rpc(&format!("b{i}"), request(i, "tools/call", json!({ "name": "now_playing", "arguments": {} }))).await;
    }
    let mut seen = HashSet::new();
    while seen.len() < 1_000 {
        let r = link.next_reply().await;
        let id = r["id"].as_str().unwrap().to_string();
        let n: u64 = id[1..].parse().unwrap();
        assert_eq!(r["message"]["id"], n, "the JSON-RPC id inside is the one sent");
        assert!(seen.insert(id), "answered twice");
    }
    let took = started.elapsed();
    eprintln!("1,000-envelope burst answered in {took:?}");
    assert!(took < Duration::from_secs(5), "the burst took {took:?}");

    // The Worker drops the link: the relay is back within the first backoff steps.
    let dropped_at = Instant::now();
    link.close(1011).await;
    drop(link);
    let mut link = worker.next_link().await;
    let back = link.at - dropped_at;
    assert!(back < Duration::from_secs(2), "relinked after {back:?}");
    link.rpc("after-drop", request(4, "ping", json!({}))).await;
    assert_eq!(link.next_reply().await["id"], "after-drop");

    // Replaced by another link (code 4000): the relay waits the longest step before trying again.
    let replaced_at = Instant::now();
    link.close(4000).await;
    drop(link);
    let link = worker.next_link().await;
    let waited = link.at - replaced_at;
    assert!(waited >= Duration::from_millis(230), "a replaced link waits the longest step, not {waited:?}");

    // A new secret in relay.json: the relay leaves the old link and links with the new one.
    let mut link = link;
    *worker.secret.lock().unwrap() = NEW_SECRET.to_string();
    save_relay_json(&temp.relay_json(), &relay_json_text(worker.addr, NEW_SECRET));
    assert_eq!(link.closed_by_pc().await, Some(1000), "closed normally");
    let mut link = worker.next_link().await;
    assert_eq!(link.auth, format!("Bearer {NEW_SECRET}"));
    link.rpc("new", request(5, "ping", json!({}))).await;
    assert_eq!(link.next_reply().await["id"], "new");

    // relay.json removed: the relay closes the link and ends cleanly, without polling for it.
    let removed_at = Instant::now();
    std::fs::remove_file(temp.relay_json()).unwrap();
    assert_eq!(link.closed_by_pc().await, Some(1000));
    let result = ended(relay, Duration::from_secs(5)).await;
    assert!(matches!(result, Ok(Ended::Removed)), "{result:?}");
    eprintln!("stopped {:?} after relay.json was removed", removed_at.elapsed());
    worker.no_link_within(Duration::from_millis(300)).await;

    // The log tells what happened, and never a secret or a message.
    let log = std::fs::read_to_string(temp.log()).unwrap();
    assert!(log.contains(&format!("linked to {}", worker.addr)), "{log}");
    assert!(log.contains("code 4000") && log.contains("relay.json changed") && log.contains("relay.json was removed"), "{log}");
    for never in [SECRET, NEW_SECRET, "now_playing", "tools/list", "Bohemian", "initialize", "rpc_result", "ABCDEFGHJKMNPQRS"] {
        assert!(!log.contains(never), "the log shows {never}:\n{log}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_json_other_accounts_can_read_is_refused() {
    let temp = Temp::new("readable");
    let mut worker = Worker::start(SECRET).await;
    // Owner plus Everyone (read).
    let sddl = format!("D:P(A;;FA;;;{})(A;;FR;;;WD)", sys::user_sid().unwrap());
    let mut f = sys::create_with_sddl(&temp.relay_json(), &sddl).unwrap();
    f.write_all(relay_json_text(worker.addr, SECRET).as_bytes()).unwrap();
    drop(f);
    let relay = start_relay(&temp, fast());
    let result = ended(relay, Duration::from_secs(5)).await;
    let e = result.expect_err("the relay refuses to run");
    assert!(format!("{e:#}").contains("other accounts"), "{e:#}");
    worker.no_link_within(Duration::from_millis(300)).await;
    let log = std::fs::read_to_string(temp.log()).unwrap();
    assert!(log.contains("other accounts") && !log.contains(SECRET), "{log}");
    // Its secret is in plain text no more: encrypted, only this account can open it, and noted
    // as maybe seen.
    let on_disk = std::fs::read(temp.relay_json()).unwrap();
    assert!(prestissimo_secrets::is_encrypted(&on_disk) && !on_disk.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));
    assert!(sys::is_owner_only(&temp.relay_json()).unwrap());
    assert!(prestissimo_secrets::may_have_been_seen(&temp.relay_json()));

    // Refused again at the next start, encrypted or not: its secrets may have been seen.
    let e = ended(start_relay(&temp, fast()), Duration::from_secs(5)).await.expect_err("still refused");
    let said = format!("{e:#}");
    assert!(said.contains("was kept in plain text that other accounts") && said.contains("prestissimo connect claude-web"), "{said}");
    worker.no_link_within(Duration::from_millis(300)).await;

    // `prestissimo connect claude-web` saves new secrets: the relay links again.
    prestissimo_secrets::write(&temp.relay_json(), relay_json_text(worker.addr, SECRET).as_bytes()).unwrap();
    assert!(!prestissimo_secrets::may_have_been_seen(&temp.relay_json()));
    let relay = start_relay(&temp, fast());
    let mut link = worker.next_link().await;
    link.rpc("e1", request(1, "ping", json!({}))).await;
    assert_eq!(link.next_reply().await["id"], "e1");
    std::fs::remove_file(temp.relay_json()).unwrap();
    assert!(matches!(ended(relay, Duration::from_secs(5)).await, Ok(Ended::Removed)));

    // No relay.json at all: nothing to do, and a clean end.
    let empty = Temp::new("none");
    let result = ended(start_relay(&empty, fast()), Duration::from_secs(5)).await;
    assert!(matches!(result, Ok(Ended::Removed)), "{result:?}");
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_json_another_account_encrypted_is_refused() {
    let temp = Temp::new("other-account");
    let mut worker = Worker::start(SECRET).await;
    // Encrypted, but with a master key this account does not have (another account's, or this
    // account's on another PC), in a file only this account can open.
    let mut blob = prestissimo_secrets::encrypt(relay_json_text(worker.addr, SECRET).as_bytes()).unwrap();
    for b in &mut blob[24..40] {
        *b ^= 0x5a;
    }
    let mut f = sys::create_owner_only(&temp.relay_json()).unwrap();
    f.write_all(&blob).unwrap();
    drop(f);
    let relay = start_relay(&temp, fast());
    let result = ended(relay, Duration::from_secs(5)).await;
    let e = result.expect_err("the relay refuses to run");
    let said = format!("{e:#}");
    assert!(said.contains("another Windows account or on another PC") && said.contains("prestissimo connect claude-web"), "{said}");
    worker.no_link_within(Duration::from_millis(300)).await;
    let log = std::fs::read_to_string(temp.log()).unwrap();
    assert!(log.contains("another Windows account or on another PC"), "{log}");
    assert_eq!(std::fs::read(temp.relay_json()).unwrap(), blob, "left as it is");
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_json_that_cannot_be_read_yet_is_tried_again_until_it_can() {
    use std::os::windows::fs::OpenOptionsExt;
    let temp = Temp::new("locked");
    let mut worker = Worker::start(SECRET).await;
    write_relay_json(&temp.relay_json(), &relay_json_text(worker.addr, SECRET));
    // Held open with no sharing, as a virus scanner might at sign-in: the relay sees the file but
    // cannot read it yet.
    let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(temp.relay_json()).unwrap();
    assert!(std::fs::read_to_string(temp.relay_json()).is_err(), "the lock keeps readers out");
    let relay = start_relay(&temp, fast());
    worker.no_link_within(Duration::from_millis(700)).await;
    assert!(!relay.is_finished(), "a relay.json that cannot be read yet does not stop the relay");

    let readable = Instant::now();
    drop(lock);
    let mut link = worker.next_link().await;
    let took = link.at.saturating_duration_since(readable);
    eprintln!("linked {took:?} after relay.json could be read");
    assert!(took < Duration::from_secs(2), "linked {took:?} after relay.json could be read");
    link.rpc("e1", request(1, "ping", json!({}))).await;
    assert_eq!(link.next_reply().await["id"], "e1");

    std::fs::remove_file(temp.relay_json()).unwrap();
    let result = ended(relay, Duration::from_secs(5)).await;
    assert!(matches!(result, Ok(Ended::Removed)), "{result:?}");
    let log = std::fs::read_to_string(temp.log()).unwrap();
    assert!(log.contains("relay.json could not be read") && log.contains("linked to"), "{log}");
    assert!(!log.contains(SECRET), "{log}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_gone_silent_is_dropped_at_the_silence_limit_not_at_the_next_ping() {
    // Keepalives every 3 s but a 400 ms silence limit: a check made only when a ping is due
    // would hold the dead link for 3 s.
    let temp = Temp::new("silent");
    let mut worker = Worker::start(SECRET).await;
    write_relay_json(&temp.relay_json(), &relay_json_text(worker.addr, SECRET));
    let settings = LinkSettings { ping_every: Duration::from_secs(3), silence_limit: Duration::from_millis(400), ..fast() };
    let relay = start_relay(&temp, settings);

    // This link is accepted and then never says anything.
    let silent = worker.next_link().await;
    let mut link = worker.next_link().await;
    let gap = link.at - silent.at;
    eprintln!("a silent link was dropped and replaced after {gap:?}");
    assert!(gap >= Duration::from_millis(380), "dropped before the silence limit: {gap:?}");
    assert!(gap < Duration::from_millis(1500), "a silent link lingered {gap:?} (limit 400 ms, pings every 3 s)");
    drop(silent);

    // A Worker that keeps talking keeps the link, well past the silence limit: every frame
    // counts, not only a pong.
    let busy_until = Instant::now() + Duration::from_millis(1200);
    let mut n = 0u64;
    while Instant::now() < busy_until {
        n += 1;
        link.rpc(&format!("k{n}"), request(n, "ping", json!({}))).await;
        assert_eq!(link.next_reply().await["id"], format!("k{n}"));
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(worker.links.try_recv().is_err(), "a link that talks is never taken as dead");

    std::fs::remove_file(temp.relay_json()).unwrap();
    assert_eq!(link.closed_by_pc().await, Some(1000));
    assert!(matches!(ended(relay, Duration::from_secs(5)).await, Ok(Ended::Removed)));
    let log = std::fs::read_to_string(temp.log()).unwrap();
    assert!(log.contains("nothing from the Worker for 0."), "{log}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_secret_is_tried_again_on_the_backoff_schedule() {
    let temp = Temp::new("refused");
    let worker = Worker::start("not-the-secret-the-pc-has-at-all-000000000").await;
    write_relay_json(&temp.relay_json(), &relay_json_text(worker.addr, SECRET));
    let relay = start_relay(&temp, fast());
    // Attempts at about 0, 20, 40, 80, 160, 300, 300 ms apart (less up to a fifth each).
    let deadline = Instant::now() + Duration::from_secs(10);
    while worker.attempts.lock().unwrap().len() < 7 {
        assert!(Instant::now() < deadline, "too few attempts");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let attempts = worker.attempts.lock().unwrap().clone();
    assert!(attempts.iter().all(|(_, ok)| !ok));
    let gaps: Vec<Duration> = attempts.windows(2).map(|w| w[1].0 - w[0].0).collect();
    eprintln!("gaps between refused attempts: {gaps:?}");
    for (n, gap) in gaps.iter().take(6).enumerate() {
        let step = Duration::from_millis(20 * (1 << n)).min(Duration::from_millis(300));
        assert!(*gap >= step.mul_f64(0.75), "gap {n} is {gap:?}, its step {step:?}");
    }
    std::fs::remove_file(temp.relay_json()).unwrap();
    assert!(ended(relay, Duration::from_secs(5)).await.is_ok());
    let log = std::fs::read_to_string(temp.log()).unwrap();
    assert!(log.contains("refused the relay secret (HTTP 401)"), "{log}");
    assert!(!log.contains(SECRET));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_admin_calls_reach_the_worker_and_never_show_the_secret() {
    let worker = Worker::start(SECRET).await;
    let config = link_config(worker.addr, SECRET);
    let call = |config: prestissimo_mcp::relay::config::RelayConfig, what: Admin| tokio::task::spawn_blocking(move || link::admin(&config, what));
    let status = call(config.clone(), Admin::Status).await.unwrap().unwrap();
    assert_eq!(status, json!({ "linked": false, "grants": 2 }), "only the contract's fields");
    let revoked = call(config.clone(), Admin::RevokeAll).await.unwrap().unwrap();
    assert_eq!(revoked, json!({ "revoked": 2 }));

    *worker.secret.lock().unwrap() = NEW_SECRET.to_string();
    let e = format!("{:#}", call(config, Admin::Status).await.unwrap().unwrap_err());
    assert!(e.contains("401") && e.contains("prestissimo connect claude-web") && !e.contains(SECRET), "{e}");
}

/// relay.json's config for a Worker at `addr`.
fn link_config(addr: SocketAddr, secret: &str) -> prestissimo_mcp::relay::config::RelayConfig {
    prestissimo_mcp::relay::config::RelayConfig::parse(&relay_json_text(addr, secret)).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_told_to_stop_closes_its_link_going_away_and_links_no_more() {
    let temp = Temp::new("stop");
    let mut worker = Worker::start(SECRET).await;
    write_relay_json(&temp.relay_json(), &relay_json_text(worker.addr, SECRET));
    let (stopper, stop) = stop_signal();
    let relay = start_relay_until(&temp, fast(), stop);
    let mut link = worker.next_link().await;
    link.rpc("e1", request(1, "ping", json!({}))).await;
    assert_eq!(link.next_reply().await["id"], "e1");

    // The player quits (or hands over): told from another thread, which does not wait.
    let t = Instant::now();
    stopper.stop();
    assert!(t.elapsed() < Duration::from_millis(50), "telling the relay to stop waits for nothing");
    assert_eq!(link.closed_by_pc().await, Some(GOING_AWAY), "the Worker hears that the PC went, at once");
    let result = ended(relay, Duration::from_secs(3)).await;
    assert!(matches!(result, Ok(Ended::Stopped)), "{result:?}");
    eprintln!("the relay stopped {:?} after it was told", t.elapsed());
    worker.no_link_within(Duration::from_millis(500)).await;
    let log = std::fs::read_to_string(temp.log()).unwrap();
    assert!(log.contains("quitting or handing over"), "{log}");
    assert!(!log.contains(SECRET), "{log}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_waiting_to_link_again_stops_at_once_when_told() {
    let temp = Temp::new("stop-backoff");
    // A refused secret: the relay waits out its backoff, here a long one.
    let worker = Worker::start("not-the-secret-the-pc-has-at-all-000000000").await;
    write_relay_json(&temp.relay_json(), &relay_json_text(worker.addr, SECRET));
    let settings = LinkSettings { backoff_unit: Duration::from_secs(30), backoff_cap: Duration::from_secs(60), ..fast() };
    let (stopper, stop) = stop_signal();
    let relay = start_relay_until(&temp, settings, stop);
    let deadline = Instant::now() + Duration::from_secs(5);
    while worker.attempts.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "the relay never tried to link");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let t = Instant::now();
    stopper.stop();
    let result = ended(relay, Duration::from_secs(2)).await;
    assert!(matches!(result, Ok(Ended::Stopped)), "{result:?}");
    assert!(t.elapsed() < Duration::from_secs(1), "stopped after {:?}, in the middle of a 30 s wait", t.elapsed());
    assert_eq!(worker.attempts.lock().unwrap().len(), 1, "no attempt after the stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_host_starts_one_relay_and_stops_it_as_the_player_goes() {
    let temp = Temp::new("host");
    let mut worker = Worker::start(SECRET).await;
    save_relay_json(&temp.relay_json(), &relay_json_text(worker.addr, SECRET));
    let host = host_for(&temp, fast(), &instance_name("host"));
    let t = Instant::now();
    assert!(host.start(), "the relay starts");
    assert!(t.elapsed() < Duration::from_millis(50), "starting waits for nothing (the relay reads relay.json on its own thread)");
    let mut link = worker.next_link().await;
    assert_eq!(link.auth, format!("Bearer {SECRET}"));
    link.rpc("e1", request(1, "tools/call", json!({ "name": "now_playing", "arguments": {} }))).await;
    let reply = link.next_reply().await;
    assert!(reply["message"]["result"]["content"][0]["text"].as_str().unwrap().contains("Bohemian Rhapsody"), "{reply}");

    // Asked again (`prestissimo connect claude-web` with the player running): still one link.
    assert!(host.start());
    assert!(host.clone().start(), "a clone is the same relay");
    worker.no_link_within(Duration::from_millis(400)).await;
    link.rpc("e2", request(2, "ping", json!({}))).await;
    assert_eq!(link.next_reply().await["id"], "e2", "the first link is still the one");

    // The player quits.
    host.stop();
    assert_eq!(link.closed_by_pc().await, Some(GOING_AWAY));
    assert!(host.wait_ended(Duration::from_secs(3)), "the relay's thread ends");
    assert!(!host.start(), "a stopped host starts nothing more");
    worker.no_link_within(Duration::from_millis(400)).await;
    let log = std::fs::read_to_string(temp.log()).unwrap();
    assert_eq!(log.matches("started in the player").count(), 1, "{log}");
    for never in [SECRET, "now_playing", "Bohemian", "rpc_result"] {
        assert!(!log.contains(never), "the log shows {never}:\n{log}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_player_that_hands_over_stops_its_relay_and_the_player_that_took_over_links_its_own() {
    let temp = Temp::new("hand-over");
    let mut worker = Worker::start(SECRET).await;
    save_relay_json(&temp.relay_json(), &relay_json_text(worker.addr, SECRET));
    // Two players of the same account: the mutex is the account's.
    let instance = instance_name("hand-over");
    let old = host_for(&temp, fast(), &instance);
    assert!(old.start());
    let mut old_link = worker.next_link().await;

    // The new player, before the old one has gone: it leaves the link to the relay that runs.
    let early = host_for(&temp, fast(), &instance);
    assert!(early.start());
    assert!(early.wait_ended(Duration::from_secs(3)), "a second relay of the account does not run");
    worker.no_link_within(Duration::from_millis(300)).await;

    // The old player hands over: its relay stops as its loop ends, and the player that took over
    // starts its own after its first frame.
    old.stop();
    assert_eq!(old_link.closed_by_pc().await, Some(GOING_AWAY));
    assert!(old.wait_ended(Duration::from_secs(3)));
    let new = host_for(&temp, fast(), &instance);
    let t = Instant::now();
    assert!(new.start());
    let mut link = worker.next_link().await;
    eprintln!("the new player's relay linked {:?} after it started", t.elapsed());
    assert!(t.elapsed() < Duration::from_secs(2), "claude.ai reaches the new player within seconds");
    link.rpc("after", request(1, "ping", json!({}))).await;
    assert_eq!(link.next_reply().await["id"], "after");
    let log = std::fs::read_to_string(temp.log()).unwrap();
    assert!(log.contains("another relay runs for this account"), "{log}");
    new.stop();
    assert!(new.wait_ended(Duration::from_secs(3)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_relay_json_the_host_starts_nothing_and_writes_nothing() {
    let temp = Temp::new("host-none");
    let mut worker = Worker::start(SECRET).await;
    let host = host_for(&temp, fast(), &instance_name("none"));
    assert!(host.start());
    assert!(host.wait_ended(Duration::from_secs(2)), "claude.ai is not connected: the relay's thread ends at once");
    assert!(!temp.log().exists(), "nothing is written to relay.log for a player with claude.ai not connected");
    worker.no_link_within(Duration::from_millis(200)).await;

    // `prestissimo connect claude-web` saves relay.json and asks the player to start its relay.
    save_relay_json(&temp.relay_json(), &relay_json_text(worker.addr, SECRET));
    assert!(host.start());
    let mut link = worker.next_link().await;
    link.rpc("e1", request(1, "ping", json!({}))).await;
    assert_eq!(link.next_reply().await["id"], "e1");

    // `--remove`: relay.json goes, the relay with it, and a later start finds nothing again.
    std::fs::remove_file(temp.relay_json()).unwrap();
    assert_eq!(link.closed_by_pc().await, Some(1000));
    assert!(host.wait_ended(Duration::from_secs(3)));
    assert!(host.start());
    assert!(host.wait_ended(Duration::from_secs(2)));
    worker.no_link_within(Duration::from_millis(200)).await;
    host.stop();
}

/// `prestissimo connect claude-web` run while the relay is linked asks the player to start it
/// again, which it needs not (a relay that runs reads a new relay.json by itself). A later
/// `--remove` takes relay.json away and waits for the relay's mutex as the relay lets go of it.
/// The relay does not go round again for the start it was asked for while linked, as relay.json
/// is gone: it never finds the mutex held by that wait, and never says that another relay runs.
/// The next `connect claude-web` starts it as before.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_asked_while_linked_is_not_run_again_once_relay_json_is_removed() {
    let temp = Temp::new("host-again");
    let mut worker = Worker::start(SECRET).await;
    save_relay_json(&temp.relay_json(), &relay_json_text(worker.addr, SECRET));
    let instance = instance_name("again");
    let host = host_for(&temp, fast(), &instance);
    assert!(host.start());
    let mut link = worker.next_link().await;
    assert!(host.start(), "asked again while linked");

    // `--remove`: a wait for the relay's mutex, opened while the relay holds it, which wins it the
    // moment the relay lets go. The real wait lets go at once; this one holds it a while, so a
    // relay that asked for the mutex again then would find it held.
    let waiter = mutex_wait::win_and_hold(&instance, Duration::from_millis(500));
    std::fs::remove_file(temp.relay_json()).unwrap();
    assert_eq!(link.closed_by_pc().await, Some(1000));
    assert!(host.wait_ended(Duration::from_secs(3)), "the relay's thread ends");
    assert!(waiter.join().unwrap(), "the wait won the mutex as the relay let go of it");
    let log = std::fs::read_to_string(temp.log()).unwrap();
    assert!(!log.contains("another relay runs"), "no other relay runs:\n{log}");

    // `prestissimo connect claude-web` again: relay.json is back, and the relay starts.
    save_relay_json(&temp.relay_json(), &relay_json_text(worker.addr, SECRET));
    assert!(host.start());
    let mut link = worker.next_link().await;
    link.rpc("e1", request(1, "ping", json!({}))).await;
    assert_eq!(link.next_reply().await["id"], "e1");
    host.stop();
    assert!(host.wait_ended(Duration::from_secs(3)));
}

/// A wait for the relay's mutex as `prestissimo connect claude-web --remove` makes one.
#[cfg(windows)]
mod mutex_wait {
    use std::ffi::c_void;
    use std::time::Duration;

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenMutexW(access: u32, inherit: i32, name: *const u16) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, millis: u32) -> u32;
        fn ReleaseMutex(handle: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_ABANDONED: u32 = 0x80;

    /// Opens the mutex `name` (which must exist: the relay holds it) before it returns, then, on a
    /// thread of its own, waits up to 5 s to win it, holds it for `hold` and lets it go. Whether it
    /// was won.
    pub fn win_and_hold(name: &str, hold: Duration) -> std::thread::JoinHandle<bool> {
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let (opened, is_open) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            // SAFETY: a NUL-terminated name; the handle is released (when won) and closed here.
            unsafe {
                let h = OpenMutexW(SYNCHRONIZE, 0, wide.as_ptr());
                opened.send(!h.is_null()).unwrap();
                if h.is_null() {
                    return false;
                }
                let r = WaitForSingleObject(h, 5_000);
                let won = r == WAIT_OBJECT_0 || r == WAIT_ABANDONED;
                if won {
                    std::thread::sleep(hold);
                    ReleaseMutex(h);
                }
                CloseHandle(h);
                won
            }
        });
        assert!(is_open.recv().unwrap(), "the relay holds its mutex");
        waiter
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_host_refuses_a_relay_json_others_could_read_until_new_secrets_are_saved() {
    let temp = Temp::new("host-readable");
    let mut worker = Worker::start(SECRET).await;
    let sddl = format!("D:P(A;;FA;;;{})(A;;FR;;;WD)", sys::user_sid().unwrap());
    let mut f = sys::create_with_sddl(&temp.relay_json(), &sddl).unwrap();
    f.write_all(relay_json_text(worker.addr, SECRET).as_bytes()).unwrap();
    drop(f);
    let host = host_for(&temp, fast(), &instance_name("readable"));
    assert!(host.start());
    assert!(host.wait_ended(Duration::from_secs(3)), "a refused relay.json stops the relay, never the player");
    worker.no_link_within(Duration::from_millis(300)).await;
    let log = std::fs::read_to_string(temp.log()).unwrap();
    assert!(log.contains("other accounts") && !log.contains(SECRET), "{log}");
    assert!(prestissimo_secrets::may_have_been_seen(&temp.relay_json()));

    // New secrets, and the player is asked to start its relay again.
    prestissimo_secrets::write(&temp.relay_json(), relay_json_text(worker.addr, SECRET).as_bytes()).unwrap();
    assert!(host.start());
    let mut link = worker.next_link().await;
    link.rpc("e1", request(1, "ping", json!({}))).await;
    assert_eq!(link.next_reply().await["id"], "e1");
    host.stop();
    assert!(host.wait_ended(Duration::from_secs(3)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "network: checks the TLS setup against a public HTTPS host (no Worker, a made-up secret)"]
async fn tls_with_the_mozilla_roots_reaches_a_real_https_host() {
    // cloudflare.com serves no relay: the answer is an HTTP error, which proves the TLS handshake
    // (rustls, aws-lc-rs, webpki roots) worked. A TLS failure reads differently.
    let config = prestissimo_mcp::relay::config::RelayConfig::new("https://cloudflare.com", "not-a-real-relay-secret-0000000000000000000").unwrap();
    let error = prestissimo_mcp::relay::link::connect(&config).await.err().expect("cloudflare.com is not a relay");
    eprintln!("{error}");
    assert!(error.starts_with("the Worker answered HTTP") || error.contains("refused the relay secret"), "{error}");
}
