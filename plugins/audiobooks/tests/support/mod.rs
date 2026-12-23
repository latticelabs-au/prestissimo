//! A fake Audiobookshelf 2.38 on localhost: a std TcpListener on a thread speaking just enough
//! HTTP/1.1 (one request per connection), which records every request it gets. Its routes answer
//! the way the real server's do (server/Auth.js, server/routers/ApiRouter.js on the v2.38.0 tag):
//! `/login` with `x-return-tokens`, `/auth/refresh` with `x-refresh-token` and rotation, the
//! bearer or `?token=` check on `/api`, and the book, place and session routes.
//!
//! For the plugin's playback tests it can also open each session with an id of its own that
//! starts at the user's place (`fresh_sessions`), move the place on with each report, take a
//! while to open a session (`session_delay`) or to take a report (`sync_delay`), have the place
//! moved "from the phone" ([`FakeAbs::move_place_from_phone`]) and stop answering altogether
//! (`hang`).

#![allow(dead_code)]

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const USER: &str = "alice";
pub const PASSWORD: &str = "correct horse battery staple";
pub const API_KEY_PREFIX: &str = "eyJhbGciOiJIUzI1NiJ9.eyJ0eXBlIjoiYXBpIn0.key";

/// One request as the fake received it.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    /// The path with its query, as sent.
    pub target: String,
    /// Header names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("")
    }
    pub fn query(&self, name: &str) -> Option<String> {
        let q = self.target.split_once('?')?.1;
        q.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (k == name).then(|| percent_decode(v))
        })
    }
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
    /// The token the request carries: the bearer header or `?token=`.
    pub fn token(&self) -> Option<String> {
        self.header("authorization").and_then(|v| v.strip_prefix("Bearer ")).map(str::to_string).or_else(|| self.query("token"))
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
    /// Sends this many bytes of the body, then holds the connection open until the flag is set.
    pub stall: Option<(usize, Arc<AtomicBool>)>,
}

impl Response {
    pub fn json(status: u16, v: &Value) -> Response {
        Response { status, content_type: "application/json; charset=utf-8", body: v.to_string().into_bytes(), headers: Vec::new(), stall: None }
    }
    pub fn raw_json(status: u16, body: String) -> Response {
        Response { status, content_type: "application/json; charset=utf-8", body: body.into_bytes(), headers: Vec::new(), stall: None }
    }
    pub fn text(status: u16, s: &str) -> Response {
        Response { status, content_type: "text/plain; charset=utf-8", body: s.as_bytes().to_vec(), headers: Vec::new(), stall: None }
    }
    pub fn with_header(mut self, k: &str, v: &str) -> Response {
        self.headers.push((k.into(), v.into()));
        self
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        301 => "Moved Permanently",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

/// An HTTP server on 127.0.0.1 with a handler. Stops when dropped.
pub struct HttpServer {
    pub base: String,
    requests: Arc<Mutex<Vec<Request>>>,
    stop: Arc<AtomicBool>,
    port: u16,
}

impl HttpServer {
    pub fn start(handler: impl Fn(&Request) -> Response + Send + Sync + 'static) -> HttpServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(handler);
        {
            let (requests, stop) = (requests.clone(), stop.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let (requests, handler) = (requests.clone(), handler.clone());
                    std::thread::spawn(move || serve(stream, &requests, &*handler));
                }
            });
        }
        HttpServer { base: format!("http://127.0.0.1:{port}"), requests, stop, port }
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    /// Its address, `127.0.0.1:<port>`.
    pub fn addr(&self) -> std::net::SocketAddr {
        std::net::SocketAddr::from(([127, 0, 0, 1], self.port))
    }

    /// Requests to a path (without the query).
    pub fn requests_to(&self, path: &str) -> Vec<Request> {
        self.requests().into_iter().filter(|r| r.path() == path).collect()
    }

    pub fn clear(&self) {
        self.requests.lock().unwrap().clear();
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

fn serve(stream: TcpStream, requests: &Mutex<Vec<Request>>, handler: &(dyn Fn(&Request) -> Response + Send + Sync)) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        if let Some((k, v)) = h.trim_end().split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let header = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
    let mut body = Vec::new();
    if let Some(len) = header("content-length").and_then(|v| v.parse::<usize>().ok()) {
        body.resize(len, 0);
        let _ = reader.read_exact(&mut body);
    } else if header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        loop {
            let mut size = String::new();
            reader.read_line(&mut size).unwrap();
            let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
            let mut chunk = vec![0; n + 2];
            reader.read_exact(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
    }
    let request = Request { method, target, headers, body: String::from_utf8_lossy(&body).into_owned() };
    requests.lock().unwrap().push(request.clone());
    let response = handler(&request);
    let mut out = stream;
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        response.status,
        reason(response.status),
        response.content_type,
        response.body.len()
    );
    for (k, v) in &response.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = out.write_all(head.as_bytes());
    if let Some((n, release)) = &response.stall {
        let n = (*n).min(response.body.len());
        let _ = out.write_all(&response.body[..n]);
        let _ = out.flush();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !release.load(Ordering::SeqCst) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = out.write_all(&response.body[n..]);
    } else {
        let _ = out.write_all(&response.body);
    }
    let _ = out.flush();
}

// ---------------------------------------------------------------------------------------------
// Tokens shaped like the server's JWTs (the client reads `exp` to renew early)
// ---------------------------------------------------------------------------------------------

pub fn b64url(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, b)| acc | (*b as u32) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

static SERIAL: AtomicU64 = AtomicU64::new(1);

/// A token of `kind` ("access" or "refresh") that expires `ttl` seconds from now.
pub fn jwt(kind: &str, ttl: u64) -> String {
    jwt_on_clock(kind, ttl, 0)
}

/// A token as a server whose clock is `offset` seconds off this PC's would make it: issued at
/// its now (`iat`), expiring `ttl` seconds later (`exp`), as jsonwebtoken writes them.
pub fn jwt_on_clock(kind: &str, ttl: u64, offset: i64) -> String {
    let n = SERIAL.fetch_add(1, Ordering::Relaxed);
    let iat = (now() as i64 + offset) as u64;
    let payload = json!({ "userId": "u-alice", "type": kind, "n": n, "iat": iat, "exp": iat + ttl });
    format!("eyJhbGciOiJIUzI1NiJ9.{}.c2lnbmF0dXJl", b64url(payload.to_string().as_bytes()))
}

/// A token with an `exp` but no `iat`.
pub fn jwt_without_iat(kind: &str, ttl: u64) -> String {
    let n = SERIAL.fetch_add(1, Ordering::Relaxed);
    let payload = json!({ "userId": "u-alice", "type": kind, "n": n, "exp": now() + ttl });
    format!("eyJhbGciOiJIUzI1NiJ9.{}.c2lnbmF0dXJl", b64url(payload.to_string().as_bytes()))
}

// ---------------------------------------------------------------------------------------------
// The fake Audiobookshelf
// ---------------------------------------------------------------------------------------------

pub struct AbsState {
    pub access: HashSet<String>,
    pub refresh: HashSet<String>,
    pub api_keys: HashSet<String>,
    /// Seconds an access token lives.
    pub access_ttl: u64,
    /// Every access token is refused (an account that lost access).
    pub refuse_all_access: bool,
    /// How far the server's clock is from this PC's, in seconds.
    pub clock_offset: i64,
    /// Tokens carry `exp` but no `iat` (as some other JWT issuers write them).
    pub omit_iat: bool,
    /// `/auth/refresh` answers this status (a rate limit, a failing server) instead of renewing.
    pub refresh_fails_with: Option<u16>,
    pub refresh_calls: usize,
    pub libraries: Value,
    /// Book list items, oldest first.
    pub items: Vec<Value>,
    /// The list items of a library (by id) that has books of its own; the others have `items`.
    pub library_items: HashMap<String, Vec<Value>>,
    pub shelves: Value,
    pub books: HashMap<String, Value>,
    pub progress: Vec<Value>,
    pub sessions: HashSet<String>,
    pub session_answer: Value,
    /// Answers `/api/libraries` with a redirect to this address.
    pub redirect_to: Option<String>,
    /// Audio files by ino, served with byte ranges, `If-Range` and an ETag as Express serves
    /// them (a file not here answers "AUDIO"). An open session's tracks serve the same files.
    pub files: HashMap<String, Vec<u8>>,
    /// Answer a byte range with the whole file (200), as a server without range support would.
    pub ignore_range: bool,
    /// Answer a byte range with a part from the start of the file (206), as a broken proxy might.
    pub wrong_range: bool,
    /// A file (by ino) whose next whole-file answer stalls after so many bytes, until the flag
    /// is set. It stalls once.
    pub stall: Option<(String, usize, Arc<AtomicBool>)>,
    /// Each session opened gets an id of its own and starts at the user's place, as the real
    /// server does; reports and closes with a place move the user's place.
    pub fresh_sessions: bool,
    /// How long opening a session takes.
    pub session_delay: Option<std::time::Duration>,
    /// How long a session's report (its sync) takes.
    pub sync_delay: Option<std::time::Duration>,
    /// How many of the next answers for the personalized shelves fail with a 503.
    pub personalized_fails: u32,
    /// How long every answer takes (a slow server, or a far one).
    pub delay: Option<std::time::Duration>,
    /// While set, nothing is answered (requests are still recorded).
    pub hang: Arc<AtomicBool>,
    /// Each open session's book.
    pub session_items: HashMap<String, String>,
    /// The server's clock for `lastUpdate`, in milliseconds: never the same twice.
    pub clock_ms: i64,
    pub sessions_opened: usize,
}

impl AbsState {
    /// The server's time now, later than any it gave before.
    fn stamp(&mut self) -> i64 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
        self.clock_ms = (self.clock_ms + 1).max(now);
        self.clock_ms
    }

    /// Moves the user's place in `item` to `current`, stamped now.
    fn set_place(&mut self, item: &str, current: f64) {
        let stamp = self.stamp();
        match self.progress.iter_mut().find(|p| p["libraryItemId"] == item && p["episodeId"].is_null()) {
            Some(p) => {
                p["currentTime"] = json!(current);
                p["lastUpdate"] = json!(stamp);
                p["isFinished"] = json!(false);
            }
            None => {
                let mut p = progress_entry(item, current, false, None);
                p["lastUpdate"] = json!(stamp);
                self.progress.push(p);
            }
        }
    }

    /// The user's place in `item`: where it is and when it was set.
    pub fn place_of(&self, item: &str) -> Option<(f64, i64)> {
        let p = self.progress.iter().find(|p| p["libraryItemId"] == item && p["episodeId"].is_null())?;
        Some((p["currentTime"].as_f64()?, p["lastUpdate"].as_i64()?))
    }
}

/// The ETag the fake sends for a file's bytes (weak, as Express makes them).
pub fn etag(bytes: &[u8]) -> String {
    let hash = bytes.iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3));
    format!("W/\"{:x}-{hash:x}\"", bytes.len())
}

/// A file's answer, as Express's `send` gives it: a range (206), past the end (416), or the whole
/// file (200) when there is no range or `If-Range` names another version.
fn file_answer(s: &mut AbsState, ino: &str, req: &Request) -> Response {
    let Some(bytes) = s.files.get(ino) else { return Response::text(404, "Not Found") };
    let tag = etag(bytes);
    let fresh = req.header("if-range").is_none_or(|v| v == tag);
    let from = req.header("range").and_then(|r| r.strip_prefix("bytes=")).and_then(|r| r.trim_end_matches('-').parse::<usize>().ok());
    let answer = |status: u16, body: Vec<u8>| Response { status, content_type: "audio/mp4", body, headers: Vec::new(), stall: None }.with_header("ETag", &tag);
    match from {
        Some(_) if s.wrong_range => answer(206, bytes.clone()).with_header("Content-Range", &format!("bytes 0-{}/{}", bytes.len() - 1, bytes.len())),
        Some(from) if !s.ignore_range && fresh && from >= bytes.len() => answer(416, Vec::new()).with_header("Content-Range", &format!("bytes */{}", bytes.len())),
        Some(from) if !s.ignore_range && fresh => {
            answer(206, bytes[from..].to_vec()).with_header("Content-Range", &format!("bytes {from}-{}/{}", bytes.len() - 1, bytes.len()))
        }
        _ => {
            let mut whole = answer(200, bytes.clone());
            if s.stall.as_ref().is_some_and(|(i, _, _)| i == ino) {
                whole.stall = s.stall.take().map(|(_, n, flag)| (n, flag));
            }
            whole
        }
    }
}

pub struct FakeAbs {
    pub http: HttpServer,
    pub state: Arc<Mutex<AbsState>>,
}

impl FakeAbs {
    pub fn start() -> FakeAbs {
        let state = Arc::new(Mutex::new(AbsState {
            access: HashSet::new(),
            refresh: HashSet::new(),
            api_keys: HashSet::new(),
            access_ttl: 3600,
            refuse_all_access: false,
            clock_offset: 0,
            omit_iat: false,
            refresh_fails_with: None,
            refresh_calls: 0,
            libraries: json!({ "libraries": [] }),
            items: Vec::new(),
            library_items: HashMap::new(),
            shelves: json!([]),
            books: HashMap::new(),
            progress: Vec::new(),
            sessions: HashSet::new(),
            session_answer: Value::Null,
            redirect_to: None,
            files: HashMap::new(),
            ignore_range: false,
            wrong_range: false,
            stall: None,
            fresh_sessions: false,
            session_delay: None,
            sync_delay: None,
            personalized_fails: 0,
            delay: None,
            hang: Arc::new(AtomicBool::new(false)),
            session_items: HashMap::new(),
            clock_ms: 0,
            sessions_opened: 0,
        }));
        let s = state.clone();
        let http = HttpServer::start(move |req| route(&s, req));
        FakeAbs { http, state }
    }

    pub fn url(&self) -> &str {
        &self.http.base
    }

    /// The same server, answering at another address too: as a home server answers on the local
    /// network as well as through the internet. Its requests are recorded apart.
    pub fn also_listen(&self) -> HttpServer {
        let s = self.state.clone();
        HttpServer::start(move |req| route(&s, req))
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut AbsState) -> R) -> R {
        f(&mut self.state.lock().unwrap())
    }

    /// Every access token handed out so far stops working (as an hour passing would do).
    pub fn expire_access_tokens(&self) {
        self.with(|s| s.access.clear());
    }

    /// Every session ends: refresh tokens stop working too.
    pub fn sign_out_everywhere(&self) {
        self.with(|s| {
            s.access.clear();
            s.refresh.clear();
        });
    }

    pub fn add_api_key(&self) -> String {
        let key = format!("{API_KEY_PREFIX}{}", SERIAL.fetch_add(1, Ordering::Relaxed));
        self.with(|s| s.api_keys.insert(key.clone()));
        key
    }

    pub fn refresh_calls(&self) -> usize {
        self.with(|s| s.refresh_calls)
    }

    /// Another app (Prologue on the phone) moves the place in `item` to `current`, later than
    /// anything before.
    pub fn move_place_from_phone(&self, item: &str, current: f64) {
        self.with(|s| {
            s.stamp();
            s.clock_ms += 1_000;
            s.set_place(item, current);
        });
    }

    /// The server forgets every open session (it restarted).
    pub fn lose_sessions(&self) {
        self.with(|s| {
            s.sessions.clear();
            s.session_items.clear();
        });
    }

    /// Stops answering anything, or answers again.
    pub fn hang(&self, on: bool) {
        self.with(|s| s.hang.store(on, Ordering::SeqCst));
    }

    pub fn requests(&self) -> Vec<Request> {
        self.http.requests()
    }

    pub fn requests_to(&self, path: &str) -> Vec<Request> {
        self.http.requests_to(path)
    }
}

fn issue(s: &mut AbsState) -> (String, String) {
    let access = if s.omit_iat { jwt_without_iat("access", s.access_ttl) } else { jwt_on_clock("access", s.access_ttl, s.clock_offset) };
    let refresh = jwt_on_clock("refresh", 30 * 86_400, s.clock_offset);
    s.access.insert(access.clone());
    s.refresh.insert(refresh.clone());
    (access, refresh)
}

fn user_answer(access: &str, refresh: Option<&str>) -> Value {
    json!({
        "user": {
            "id": "u-alice", "username": USER, "email": null, "type": "user",
            "token": "legacy-token-never-used",
            "mediaProgress": [], "bookmarks": [], "isActive": true,
            "accessToken": access, "refreshToken": refresh
        },
        "userDefaultLibraryId": "lib-books",
        "serverSettings": { "version": "2.38.0" },
        "ereaderDevices": [],
        "Source": "docker"
    })
}

fn route(state: &Mutex<AbsState>, req: &Request) -> Response {
    let path = req.path().to_string();
    let m = req.method.as_str();
    // Waits happen with the state unlocked, so other requests are answered meanwhile.
    let (hang, delay) = {
        let s = state.lock().unwrap();
        let opens = m == "POST" && path.starts_with("/api/items/") && path.ends_with("/play");
        let syncs = m == "POST" && path.starts_with("/api/session/") && path.ends_with("/sync");
        (s.hang.clone(), s.session_delay.filter(|_| opens).or(s.sync_delay.filter(|_| syncs)).or(s.delay))
    };
    let until = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while hang.load(Ordering::SeqCst) && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if let Some(delay) = delay {
        std::thread::sleep(delay);
    }
    let mut s = state.lock().unwrap();
    if m == "POST" && path == "/login" {
        let b = req.json();
        if b["username"] != USER || b["password"] != PASSWORD {
            return Response::text(401, "Unauthorized");
        }
        let (access, refresh) = issue(&mut s);
        let returned = (req.header("x-return-tokens") == Some("true")).then_some(refresh.as_str());
        return Response::json(200, &user_answer(&access, returned));
    }
    if m == "POST" && path == "/auth/refresh" {
        s.refresh_calls += 1;
        if let Some(status) = s.refresh_fails_with {
            return Response::json(status, &json!({ "error": "Too many authentication requests" }));
        }
        let Some(old) = req.header("x-refresh-token").map(str::to_string) else {
            return Response::json(401, &json!({ "error": "No refresh token provided" }));
        };
        if !s.refresh.remove(&old) {
            return Response::json(401, &json!({ "error": "Invalid refresh token" }));
        }
        let (access, refresh) = issue(&mut s);
        return Response::json(200, &user_answer(&access, Some(&refresh)));
    }
    if m == "POST" && path == "/logout" {
        if let Some(t) = req.header("x-refresh-token") {
            s.refresh.remove(t);
        }
        return Response::json(200, &json!({ "redirect_url": null }));
    }
    // As the real server answers it, with no sign-in.
    if m == "GET" && path == "/ping" {
        return Response::json(200, &json!({ "success": true }));
    }
    if path.starts_with("/public/session/") {
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() != 6 || !s.sessions.contains(parts[3]) {
            return Response::text(404, "Not Found");
        }
        // The track's own file when the fake holds it.
        let tracks = s.session_answer["audioTracks"].as_array().cloned().unwrap_or_default();
        let url = tracks.iter().find(|t| t["index"].to_string() == parts[5]).and_then(|t| t["contentUrl"].as_str().map(str::to_owned));
        let ino = url.and_then(|u| u.rsplit_once("/file/").map(|(_, ino)| ino.to_owned()));
        return match ino.filter(|i| s.files.contains_key(i)) {
            Some(ino) => file_answer(&mut s, &ino, req),
            None => Response::text(200, "AUDIO"),
        };
    }
    if !path.starts_with("/api/") {
        return Response::text(404, "Not Found");
    }
    // Covers need no sign-in.
    if m == "GET" && path.starts_with("/api/items/") && path.ends_with("/cover") {
        return Response::text(200, "JPEG");
    }
    let authorized = req.token().is_some_and(|t| (s.access.contains(&t) && !s.refuse_all_access) || s.api_keys.contains(&t));
    if !authorized {
        return Response::text(401, "Unauthorized");
    }
    let seg: Vec<&str> = path.trim_start_matches("/api/").split('/').collect();
    match (m, seg.as_slice()) {
        ("GET", ["libraries"]) => match &s.redirect_to {
            Some(to) => Response::text(301, "Moved").with_header("Location", &format!("{to}/api/libraries")),
            None => Response::json(200, &s.libraries),
        },
        ("GET", ["libraries", library, "items"]) => {
            let limit: usize = req.query("limit").and_then(|v| v.parse().ok()).unwrap_or(0);
            let page: usize = req.query("page").and_then(|v| v.parse().ok()).unwrap_or(0);
            let items = s.library_items.get(*library).unwrap_or(&s.items);
            let total = items.len();
            // The real server ignores a sort it has no order for (`updatedAt` is one): the books
            // come in the order it stores them, whatever `sort` says.
            let ordered: Vec<Value> = items.clone();
            let results: Vec<Value> =
                if limit == 0 { ordered } else { ordered.iter().skip(page * limit).take(limit).cloned().collect() };
            Response::json(
                200,
                &json!({ "results": results, "total": total, "limit": limit.to_string(), "page": page.to_string(),
                         "sortBy": req.query("sort"), "sortDesc": false, "mediaType": "book", "minified": req.query("minified").as_deref() == Some("1"),
                         "collapseseries": false, "include": "", "offset": page * limit }),
            )
        }
        ("GET", ["libraries", _, "personalized"]) if s.personalized_fails > 0 => {
            s.personalized_fails -= 1;
            Response::text(503, "Service Unavailable")
        }
        ("GET", ["libraries", _, "personalized"]) => Response::json(200, &s.shelves),
        ("GET", ["items", id]) => match s.books.get(*id) {
            Some(b) => Response::json(200, b),
            None => Response::text(404, "Not Found"),
        },
        ("GET", ["items", _, "file", _]) if s.files.is_empty() => Response::text(200, "AUDIO"),
        ("GET", ["items", _, "file", ino]) => {
            let ino = ino.to_string();
            file_answer(&mut s, &ino, req)
        }
        ("POST", ["items", id, "play"]) => {
            if !s.books.contains_key(*id) {
                return Response::text(404, "Not Found");
            }
            let mut answer = s.session_answer.clone();
            s.sessions_opened += 1;
            if s.fresh_sessions {
                answer["id"] = json!(format!("ses-{}", s.sessions_opened));
                // The session starts at the user's place, or at the start of a finished book.
                if let Some(p) = s.progress.iter().find(|p| p["libraryItemId"] == *id && p["episodeId"].is_null()) {
                    let at = if p["isFinished"] == true { 0.0 } else { p["currentTime"].as_f64().unwrap_or(0.0) };
                    answer["currentTime"] = json!(at);
                    answer["startTime"] = json!(at);
                }
            }
            let sid = answer["id"].as_str().unwrap_or("ses-1").to_string();
            answer["libraryItemId"] = json!(id);
            s.session_items.insert(sid.clone(), id.to_string());
            s.sessions.insert(sid);
            Response::json(200, &answer)
        }
        ("POST", ["session", id, "sync"]) => {
            if s.sessions.contains(*id) {
                report_place(&mut s, id, req);
                Response::text(200, "OK")
            } else {
                Response::text(404, "Not Found")
            }
        }
        ("POST", ["session", id, "close"]) => {
            if s.sessions.contains(*id) {
                report_place(&mut s, id, req);
                s.sessions.remove(*id);
                s.session_items.remove(*id);
                Response::text(200, "OK")
            } else {
                Response::text(404, "Not Found")
            }
        }
        ("GET", ["me"]) => Response::json(
            200,
            &json!({ "id": "u-alice", "username": USER, "type": "user", "token": "legacy-token-never-used",
                     "mediaProgress": s.progress, "bookmarks": [], "isActive": true }),
        ),
        ("GET", ["me", "progress", id]) => match s.progress.iter().find(|p| p["libraryItemId"] == *id && p["episodeId"].is_null()) {
            Some(p) => Response::json(200, p),
            None => Response::text(404, "Not Found"),
        },
        _ => Response::text(404, "Not Found"),
    }
}

/// A report's place moves the user's place, when sessions are the plugin's (`fresh_sessions`).
fn report_place(s: &mut AbsState, session: &str, req: &Request) {
    if !s.fresh_sessions {
        return;
    }
    let (Some(item), Some(current)) = (s.session_items.get(session).cloned(), req.json()["currentTime"].as_f64()) else { return };
    s.set_place(&item, current);
}

// ---------------------------------------------------------------------------------------------
// Library content
// ---------------------------------------------------------------------------------------------

/// A minified list item, as `/api/libraries/{id}/items` sends it.
pub fn list_item(i: usize) -> Value {
    json!({
        "id": format!("li-{i:05}"), "ino": format!("{}", 7_000_000 + i), "oldLibraryItemId": null,
        "libraryId": "lib-books", "folderId": "fol-1",
        "path": format!("/audiobooks/Author {}/Book {i}", i % 500), "relPath": format!("Author {}/Book {i}", i % 500),
        "isFile": false, "mtimeMs": 1_700_000_000_000i64, "ctimeMs": 1_700_000_000_000i64, "birthtimeMs": 0,
        "addedAt": 1_700_000_000_000i64 + i as i64 * 1000, "updatedAt": 1_700_000_500_000i64,
        "isMissing": false, "isInvalid": false, "mediaType": "book",
        "media": {
            "id": format!("bk-{i:05}"),
            "metadata": {
                "title": format!("Book {i}"), "titleIgnorePrefix": format!("Book {i}"), "subtitle": null,
                "authorName": format!("Author {}", i % 500), "authorNameLF": format!("{}, Author", i % 500),
                "narratorName": "Reader One, Reader Two", "seriesName": format!("Cycle #{}", i % 7 + 1),
                "genres": ["Fiction"], "publishedYear": "2020", "publishedDate": null, "publisher": "Press",
                "description": "A description of the book. ".repeat(30), "isbn": null, "asin": null,
                "language": "English", "explicit": false, "abridged": false
            },
            "coverPath": format!("/metadata/items/li-{i:05}/cover.jpg"), "tags": [],
            "numTracks": 2, "numAudioFiles": 2, "numChapters": 12, "duration": 36_000.25,
            "size": 500_000_000u64, "ebookFormat": null
        },
        "numFiles": 3, "size": 500_000_000u64
    })
}

/// A minified list item with little in it, for a library of thousands: book `i` is by author
/// `i % authors`, and every `per_series` books are a series, numbered in turn.
pub fn light_item(i: usize, authors: usize, per_series: usize) -> Value {
    json!({
        "id": format!("li-{i:05}"), "libraryId": "lib-books", "addedAt": 1_700_000_000_000i64 + i as i64 * 1000, "updatedAt": 1_700_000_500_000i64,
        "isMissing": false, "isInvalid": false, "mediaType": "book",
        "media": {
            "metadata": {
                "title": format!("Book {i}"), "authorName": format!("Author {}", i % authors),
                "narratorName": "Reader One", "seriesName": format!("Series {} #{}", i / per_series, i % per_series + 1)
            },
            "coverPath": "/c.jpg", "numTracks": 2, "numAudioFiles": 2, "numChapters": 12, "duration": 36_000.0 + i as f64
        }
    })
}

/// A book as `/api/items/{id}?expanded=1&include=progress` sends it.
pub fn expanded_book(id: &str) -> Value {
    json!({
        "id": id, "ino": "7000001", "libraryId": "lib-books", "folderId": "fol-1",
        "addedAt": 1_700_000_000_000i64, "updatedAt": 1_700_000_500_000i64,
        "isMissing": false, "isInvalid": false, "mediaType": "book", "numFiles": 3, "size": 1000,
        "lastScan": 1_700_000_000_000i64, "scanVersion": "2.38.0",
        "media": {
            "id": "bk-1", "libraryItemId": id,
            "metadata": {
                "title": "The Lost Way", "subtitle": "A Novel",
                "authors": [{ "id": "au-1", "name": "Smith, Jr., Anne" }, { "id": "au-2", "name": "Bo Li" }],
                "narrators": ["Reader One"],
                "series": [{ "id": "se-1", "name": "Wanderers", "sequence": "1" }, { "id": "se-2", "name": "Omnibus", "sequence": null }],
                "genres": ["Science Fiction"], "publishedYear": "2014", "publishedDate": null, "publisher": "Press",
                "description": "<p>A ship &amp; its crew.</p>", "descriptionPlain": "A ship & its crew.",
                "isbn": null, "asin": "B00", "language": "English", "explicit": false, "abridged": false,
                "titleIgnorePrefix": "Long Way, The", "authorName": "Smith, Jr., Anne, Bo Li", "authorNameLF": "x",
                "narratorName": "Reader One", "seriesName": "Wanderers #1, Omnibus"
            },
            "coverPath": "/metadata/items/x/cover.jpg", "tags": [],
            "numTracks": 2, "numAudioFiles": 3, "numChapters": 3, "duration": 3000.5, "size": 1000, "ebookFormat": null,
            "audioFiles": [
                { "index": 2, "ino": "222", "metadata": { "filename": "part2.mp3", "ext": ".mp3", "path": "/a/part2.mp3", "relPath": "part2.mp3", "size": 2000 },
                  "duration": 1500.25, "mimeType": "audio/mpeg", "codec": "mp3", "exclude": false, "chapters": [], "metaTags": {} },
                { "index": 1, "ino": "111", "metadata": { "filename": "part1.mp3", "ext": ".mp3", "path": "/a/part1.mp3", "relPath": "part1.mp3", "size": 1000 },
                  "duration": 1500.25, "mimeType": "audio/mpeg", "codec": "mp3", "exclude": false, "chapters": [], "metaTags": {} },
                { "index": 3, "ino": "333", "metadata": { "filename": "bonus.mp3", "size": 10 },
                  "duration": 10.0, "mimeType": "audio/mpeg", "codec": "mp3", "exclude": true }
            ],
            "chapters": [
                { "id": 1, "start": 1000.0, "end": 2000.0, "title": "Two" },
                { "id": 0, "start": 0, "end": 1000.0, "title": "One" },
                { "id": 2, "start": 2000.0, "end": 3000.5, "title": "Three" }
            ],
            "ebookFile": null, "tracks": []
        },
        "libraryFiles": [],
        "userMediaProgress": {
            "id": "mp-1", "userId": "u-alice", "libraryItemId": id, "episodeId": null, "mediaItemId": "bk-1", "mediaItemType": "book",
            "duration": 3000.5, "progress": 0.4, "currentTime": 1200.5, "isFinished": false, "hideFromContinueListening": false,
            "ebookLocation": null, "ebookProgress": 0, "lastUpdate": 1_700_000_900_000i64, "startedAt": 1_700_000_100_000i64, "finishedAt": null
        }
    })
}

pub fn progress_entry(item: &str, current: f64, finished: bool, episode: Option<&str>) -> Value {
    json!({
        "id": format!("mp-{item}"), "userId": "u-alice", "libraryItemId": item, "episodeId": episode,
        "mediaItemId": "m", "mediaItemType": if episode.is_some() { "podcastEpisode" } else { "book" },
        "duration": 3600.0, "progress": current / 3600.0, "currentTime": current, "isFinished": finished,
        "hideFromContinueListening": false, "ebookLocation": null, "ebookProgress": null,
        "lastUpdate": 1_700_001_000_000i64, "startedAt": 1_700_000_000_000i64,
        "finishedAt": if finished { json!(1_700_001_000_000i64) } else { Value::Null }
    })
}

/// A playback session as `POST /api/items/{id}/play` answers (direct play, two files).
pub fn session_answer(id: &str) -> Value {
    json!({
        "id": id, "userId": "u-alice", "libraryId": "lib-books", "libraryItemId": "li-00001", "bookId": "bk-1",
        "episodeId": null, "mediaType": "book",
        "mediaMetadata": { "title": "The Lost Way" },
        "chapters": [{ "id": 0, "start": 0, "end": 1500.25, "title": "One" }, { "id": 1, "start": 1500.25, "end": 3000.5, "title": "Two" }],
        "displayTitle": "The Lost Way", "displayAuthor": "Anne Smith", "coverPath": "/metadata/items/x/cover.jpg",
        "duration": 3000.5, "playMethod": 0, "mediaPlayer": "prestissimo",
        "deviceInfo": { "id": "dev", "clientName": "Prestissimo" }, "serverVersion": "2.38.0",
        "date": "2026-12-15", "dayOfWeek": "Tuesday", "timeListening": 0, "startTime": 1200.5, "currentTime": 1200.5,
        "startedAt": 1_700_000_000_000i64, "updatedAt": 1_700_000_000_000i64,
        "audioTracks": [
            { "index": 2, "startOffset": 1500.25, "duration": 1500.25, "title": "part2.mp3", "contentUrl": "/api/items/li-00001/file/222",
              "mimeType": "audio/mpeg", "codec": "mp3", "metadata": { "filename": "part2.mp3" } },
            { "index": 1, "startOffset": 0, "duration": 1500.25, "title": "part1.mp3", "contentUrl": "/api/items/li-00001/file/111",
              "mimeType": "audio/mpeg", "codec": "mp3", "metadata": { "filename": "part1.mp3" } }
        ],
        "libraryItem": { "id": "li-00001", "media": { "metadata": { "title": "The Lost Way" } } }
    })
}
