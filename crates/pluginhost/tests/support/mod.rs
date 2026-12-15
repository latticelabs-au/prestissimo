//! A fake file server on localhost for the download service: the HTTP server of the
//! Audiobookshelf fake (now plugins/audiobooks/tests/support), a std TcpListener on a thread
//! speaking just enough HTTP/1.1, plus keep-alive: a connection serves one request after another
//! until the client closes it. It records every request and counts the connections it accepted.
//!
//! Files are served as Express serves them: byte ranges, `If-Range` and an ETag. A file can
//! answer slowly once, stall once partway, ignore ranges, or answer a range from the start. The
//! plugin marketplace's tests serve an index and releases through the same server.

#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
}

pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
    /// Sends this many bytes of the body, then holds the connection open until the flag is set.
    pub stall: Option<(usize, Arc<AtomicBool>)>,
    /// Waits this long before answering at all.
    pub delay: Option<Duration>,
    /// Sends no Content-Length: the body ends when the connection closes.
    pub no_length: bool,
    /// Sends this many bytes of the body, then closes the connection: a download cut off.
    pub cut_after: Option<usize>,
}

impl Response {
    pub fn text(status: u16, s: &str) -> Response {
        Response::bytes(status, "text/plain; charset=utf-8", s.as_bytes().to_vec())
    }
    pub fn bytes(status: u16, content_type: &'static str, body: Vec<u8>) -> Response {
        Response { status, content_type, body, headers: Vec::new(), stall: None, delay: None, no_length: false, cut_after: None }
    }
    pub fn with_header(mut self, k: &str, v: &str) -> Response {
        self.headers.push((k.into(), v.into()));
        self
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        401 => "Unauthorized",
        404 => "Not Found",
        416 => "Range Not Satisfiable",
        _ => "Status",
    }
}

/// An HTTP server on 127.0.0.1 with a handler, keeping connections alive. Stops when dropped.
pub struct HttpServer {
    pub base: String,
    requests: Arc<Mutex<Vec<Request>>>,
    accepts: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    port: u16,
}

impl HttpServer {
    pub fn start(handler: impl Fn(&Request) -> Response + Send + Sync + 'static) -> HttpServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let accepts = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(handler);
        {
            let (requests, accepts, stop) = (requests.clone(), accepts.clone(), stop.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    accepts.fetch_add(1, Ordering::SeqCst);
                    let (requests, handler) = (requests.clone(), handler.clone());
                    std::thread::spawn(move || serve(stream, &requests, &*handler));
                }
            });
        }
        HttpServer { base: format!("http://127.0.0.1:{port}"), requests, accepts, stop, port }
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    /// Requests to a path (without the query).
    pub fn requests_to(&self, path: &str) -> Vec<Request> {
        self.requests().into_iter().filter(|r| r.path() == path).collect()
    }

    pub fn clear(&self) {
        self.requests.lock().unwrap().clear();
    }

    /// The connections accepted so far.
    pub fn accepts(&self) -> usize {
        self.accepts.load(Ordering::SeqCst)
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

/// Serves one connection: one request after another, until the client closes it or asks to.
fn serve(stream: TcpStream, requests: &Mutex<Vec<Request>>, handler: &(dyn Fn(&Request) -> Response + Send + Sync)) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut out = stream;
    loop {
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
        }
        let close = header("connection").is_some_and(|v| v.eq_ignore_ascii_case("close"));
        let request = Request { method, target, headers, body: String::from_utf8_lossy(&body).into_owned() };
        requests.lock().unwrap().push(request.clone());
        let response = handler(&request);
        if let Some(delay) = response.delay {
            std::thread::sleep(delay);
        }
        let mut head = format!("HTTP/1.1 {} {}\r\nContent-Type: {}\r\n", response.status, reason(response.status), response.content_type);
        if response.no_length {
            head.push_str("Connection: close\r\n");
        } else {
            head.push_str(&format!("Content-Length: {}\r\n", response.body.len()));
        }
        for (k, v) in &response.headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        if out.write_all(head.as_bytes()).is_err() {
            return;
        }
        if let Some(n) = response.cut_after {
            let _ = out.write_all(&response.body[..n.min(response.body.len())]);
            let _ = out.flush();
            let _ = out.shutdown(std::net::Shutdown::Both);
            return;
        }
        let sent = if let Some((n, release)) = &response.stall {
            let n = (*n).min(response.body.len());
            let _ = out.write_all(&response.body[..n]);
            let _ = out.flush();
            let until = Instant::now() + Duration::from_secs(30);
            while !release.load(Ordering::SeqCst) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            out.write_all(&response.body[n..])
        } else {
            out.write_all(&response.body)
        };
        if sent.is_err() || out.flush().is_err() || close || response.no_length {
            return;
        }
    }
}

/// What the file server serves, and how.
#[derive(Default)]
pub struct Files {
    /// Bytes by name, served at `/files/<name>`.
    pub files: HashMap<String, Vec<u8>>,
    /// Answer a byte range with the whole file (200), as a server without range support would.
    pub ignore_range: bool,
    /// Answer a byte range with a part from the start of the file (206), as a broken proxy might.
    pub wrong_range: bool,
    /// A file (by name) whose next whole-file answer stalls after so many bytes, until the flag
    /// is set. It stalls once.
    pub stall: Option<(String, usize, Arc<AtomicBool>)>,
    /// A file (by name) whose next answer comes only after this long. Once.
    pub slow: Option<(String, Duration)>,
}

/// The ETag the fake sends for a file's bytes (weak, as Express makes them).
pub fn etag(bytes: &[u8]) -> String {
    let hash = bytes.iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3));
    format!("W/\"{:x}-{hash:x}\"", bytes.len())
}

/// A file's answer, as Express's `send` gives it: a range (206), past the end (416), or the whole
/// file (200) when there is no range or `If-Range` names another version.
fn file_answer(s: &mut Files, name: &str, req: &Request) -> Response {
    let Some(bytes) = s.files.get(name) else { return Response::text(404, "Not Found") };
    let tag = etag(bytes);
    let fresh = req.header("if-range").is_none_or(|v| v == tag);
    let from = req.header("range").and_then(|r| r.strip_prefix("bytes=")).and_then(|r| r.trim_end_matches('-').parse::<usize>().ok());
    let answer = |status: u16, body: Vec<u8>| Response::bytes(status, "audio/mp4", body).with_header("ETag", &tag);
    let mut response = match from {
        Some(_) if s.wrong_range => answer(206, bytes.clone()).with_header("Content-Range", &format!("bytes 0-{}/{}", bytes.len() - 1, bytes.len())),
        Some(from) if !s.ignore_range && fresh && from >= bytes.len() => answer(416, Vec::new()).with_header("Content-Range", &format!("bytes */{}", bytes.len())),
        Some(from) if !s.ignore_range && fresh => {
            answer(206, bytes[from..].to_vec()).with_header("Content-Range", &format!("bytes {from}-{}/{}", bytes.len() - 1, bytes.len()))
        }
        _ => {
            let mut whole = answer(200, bytes.clone());
            if s.stall.as_ref().is_some_and(|(i, _, _)| i == name) {
                whole.stall = s.stall.take().map(|(_, n, flag)| (n, flag));
            }
            whole
        }
    };
    if s.slow.as_ref().is_some_and(|(i, _)| i == name) {
        response.delay = s.slow.take().map(|(_, d)| d);
    }
    response
}

/// The file server: files at `/files/<name>`, anything else 404.
pub struct FileServer {
    pub http: HttpServer,
    pub state: Arc<Mutex<Files>>,
}

impl FileServer {
    pub fn start() -> FileServer {
        let state = Arc::new(Mutex::new(Files::default()));
        let routes = state.clone();
        let http = HttpServer::start(move |req| match req.path().strip_prefix("/files/") {
            Some(name) if req.method == "GET" => file_answer(&mut routes.lock().unwrap(), name, req),
            _ => Response::text(404, "Not Found"),
        });
        FileServer { http, state }
    }

    /// The address of file `name`.
    pub fn url(&self, name: &str) -> String {
        format!("{}/files/{name}", self.http.base)
    }

    pub fn serve(&self, name: &str, bytes: &[u8]) {
        self.with(|s| {
            s.files.insert(name.into(), bytes.to_vec());
        });
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut Files) -> R) -> R {
        f(&mut self.state.lock().unwrap())
    }

    /// The requests for file `name`.
    pub fn requests_to(&self, name: &str) -> Vec<Request> {
        self.http.requests_to(&format!("/files/{name}"))
    }

    pub fn clear(&self) {
        self.http.clear();
    }

    pub fn accepts(&self) -> usize {
        self.http.accepts()
    }
}
