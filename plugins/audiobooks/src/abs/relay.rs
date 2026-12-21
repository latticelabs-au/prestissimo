//! The relay: how Prestissimo's player and download services reach the server over the local
//! route.
//!
//! Those services open a URL themselves (Media Foundation opens a track, the download service a
//! file), and resolve its host name the usual way, which gives the public address. They cannot
//! be told to connect elsewhere and still check the certificate for the server's name. So while
//! the local route is in use, the client hands them a URL on this PC instead:
//! `http://127.0.0.1:<port>/<key>/<the path on the server>`. The relay sends each request on to
//! the server over the client's own route (see [`super::route`]): the local route, with TLS
//! checked for the server's name, or the public address when the local one failed. So a track
//! that streams through it plays on when the PC leaves home.
//!
//! - It listens on the loopback address only, so nothing off this PC reaches it.
//! - Every URL carries a random key of 128 bits made as the relay starts; a request without it
//!   is refused. Only GET and HEAD go through.
//! - It passes on the request's Range, If-Range and Authorization (a download's token), and the
//!   answer's status and the headers a stream needs (type, length, range, version), with
//!   `Connection: close`. It follows no redirect: a 3xx goes back as it came.
//! - Nothing is logged: a URL or a header may carry a token.
//! - It stops when the client that started it is dropped: the sign-in ended or the plugin quit.

use super::route::{Failed, Route};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The longest request head read.
const MAX_HEAD: usize = 16 * 1024;
/// How long a request may take to arrive.
const READ_REQUEST: Duration = Duration::from_secs(10);
/// The request headers passed on to the server.
const REQUEST_HEADERS: [&str; 3] = ["range", "if-range", "authorization"];
/// The answer's headers passed back.
const ANSWER_HEADERS: [&str; 7] = ["content-type", "content-length", "content-range", "accept-ranges", "etag", "last-modified", "location"];

/// A random key: 16 bytes from Windows' random number generator, as hex.
fn key() -> std::io::Result<String> {
    use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    let mut bytes = [0u8; 16];
    // SAFETY: fills a local buffer; no algorithm handle with the system's preferred generator.
    let status = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status.0 != 0 {
        return Err(std::io::Error::other("no random key"));
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The relay. See the module's documentation.
pub(crate) struct Relay {
    /// `http://127.0.0.1:<port>/<key>`.
    base: String,
    /// The server's address, which the relay's URLs stand in for.
    server: String,
    stop: Arc<AtomicBool>,
    at: SocketAddr,
}

impl Relay {
    /// Starts the relay for `server` (its normalized address), sending requests over `route`.
    pub(crate) fn start(route: Arc<Route>, server: String) -> std::io::Result<Relay> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let at = listener.local_addr()?;
        let key = key()?;
        let stop = Arc::new(AtomicBool::new(false));
        let base = format!("http://{at}/{key}");
        let (quit, prefix, upstream) = (Arc::clone(&stop), format!("/{key}"), server.clone());
        std::thread::Builder::new().name("audiobooks-relay".into()).spawn(move || {
            for stream in listener.incoming() {
                if quit.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let (route, prefix, upstream) = (Arc::clone(&route), prefix.clone(), upstream.clone());
                let _ = std::thread::Builder::new().name("audiobooks-relay-request".into()).spawn(move || serve(stream, &route, &prefix, &upstream));
            }
        })?;
        Ok(Relay { base, server, stop, at })
    }

    /// The relay's URL for `url`, a URL on the server; any other URL as it is.
    pub(crate) fn url(&self, url: &str) -> String {
        match url.strip_prefix(&self.server) {
            Some(rest) if rest.is_empty() || rest.starts_with(['/', '?']) => format!("{}{rest}", self.base),
            _ => url.to_owned(),
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the listening thread, which then stops.
        let _ = TcpStream::connect_timeout(&self.at, Duration::from_millis(200));
    }
}

/// A request as the relay reads it.
struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

/// Reads a request's head: its line and headers, at most [`MAX_HEAD`] bytes.
fn read_request(stream: &TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream.take(MAX_HEAD as u64));
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next()?.to_owned(), parts.next()?.to_owned());
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).ok()? == 0 {
            return None;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
        }
    }
    Some(Request { method, target, headers })
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        206 => "Partial Content",
        301 | 302 | 303 | 307 | 308 => "Redirect",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        416 => "Range Not Satisfiable",
        502 => "Bad Gateway",
        _ => "Status",
    }
}

/// An answer with no body.
fn bare(stream: &mut TcpStream, status: u16) {
    let _ = write!(stream, "HTTP/1.1 {status} {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", reason(status));
}

/// Serves one request: checks it, sends it on over the route, and passes the answer back.
fn serve(mut stream: TcpStream, route: &Route, prefix: &str, server: &str) {
    let _ = stream.set_read_timeout(Some(READ_REQUEST));
    let Some(request) = read_request(&stream) else { return };
    let rest = match request.target.strip_prefix(prefix) {
        Some(rest) if rest.starts_with('/') => rest,
        _ => return bare(&mut stream, 404),
    };
    let head = match request.method.as_str() {
        "GET" => false,
        "HEAD" => true,
        _ => return bare(&mut stream, 405),
    };
    let url = format!("{server}{rest}");
    let headers: Vec<&(String, String)> = request.headers.iter().filter(|(k, _)| REQUEST_HEADERS.contains(&k.as_str())).collect();
    let answer = route.send(&url, true, true, |agent, url| {
        let sent = if head {
            let mut req = agent.head(url);
            for (k, v) in &headers {
                req = req.header(k.as_str(), v.as_str());
            }
            req.call()
        } else {
            let mut req = agent.get(url);
            for (k, v) in &headers {
                req = req.header(k.as_str(), v.as_str());
            }
            req.call()
        };
        sent.map_err(|e| Failed::connection(e, |_| super::AbsError::Offline("the relay could not reach the server".into())))
    });
    let Ok(answer) = answer else { return bare(&mut stream, 502) };
    let status = answer.status().as_u16();
    let mut out = format!("HTTP/1.1 {status} {}\r\n", reason(status));
    for (name, value) in answer.headers() {
        if ANSWER_HEADERS.contains(&name.as_str()) {
            if let Ok(value) = value.to_str() {
                out.push_str(&format!("{name}: {value}\r\n"));
            }
        }
    }
    out.push_str("Connection: close\r\n\r\n");
    if stream.write_all(out.as_bytes()).is_err() || head {
        return;
    }
    let mut body = answer.into_body().into_reader();
    let _ = std::io::copy(&mut body, &mut stream);
    let _ = stream.flush();
}
