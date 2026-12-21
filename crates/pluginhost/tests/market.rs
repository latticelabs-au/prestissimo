//! The plugin list (the index): what of it is sound, fetched once a day and kept, the cache when
//! a fetch fails, its size limit, 2,000 plugins within the read budget, and the index repo's own
//! lists (templates/prestissimo-plugins).
//!
//! The index is served by the fake HTTP server on localhost (tests/support).

mod support;

use prestissimo_pluginhost::market::{Home, Index, Market, CACHE_FOR, INDEX_MAX};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use support::{HttpServer, Response};

const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A folder of its own for one test, under cargo's target folder, emptied first.
fn folder(name: &str) -> PathBuf {
    let dir = std::path::absolute(env!("CARGO_TARGET_TMPDIR")).expect("an absolute temp folder").join("pluginhost-market").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A sound entry for plugin `id`.
fn entry(id: &str) -> Value {
    json!({
        "id": id,
        "name": format!("Plugin {id}"),
        "author": "someone",
        "description": format!("What {id} does"),
        "repository": format!("https://github.com/someone/prestissimo-{id}"),
        "version": "1.0.0",
        "api": 1,
        "manifest": format!("https://github.com/someone/prestissimo-{id}/releases/download/v1.0.0/manifest.toml"),
        "dll": format!("https://github.com/someone/prestissimo-{id}/releases/download/v1.0.0/{id}.dll"),
        "sha256": SHA,
    })
}

fn index_of(plugins: Vec<Value>) -> Vec<u8> {
    serde_json::to_vec(&json!({ "version": 1, "generated": "2026-12-16T10:17:00Z", "plugins": plugins })).unwrap()
}

fn with(mut value: Value, field: &str, to: Value) -> Value {
    value[field] = to;
    value
}

#[test]
fn an_index_reads_and_drops_what_is_not_sound() {
    let mut fixture = entry("fixture");
    fixture["stars"] = json!(12); // a field this Prestissimo does not know: ignored
    let local = with(with(entry("local"), "dll", json!("http://127.0.0.1:8080/local.dll")), "manifest", json!("http://localhost:8080/manifest.toml"));
    let bytes = index_of(vec![
        fixture,
        with(entry("x"), "id", json!("..\\x")),
        with(entry("x"), "id", json!("Con")),
        with(entry("x"), "id", json!("con")),
        with(entry("x"), "id", json!("apple-music")),
        with(entry("plain-http"), "dll", json!("http://example.com/plain-http.dll")),
        with(entry("plain-manifest"), "manifest", json!("http://example.com/manifest.toml")),
        with(entry("ftp"), "dll", json!("ftp://example.com/ftp.dll")),
        with(entry("lookalike"), "dll", json!("http://localhost.example.com/lookalike.dll")),
        with(entry("elsewhere"), "repository", json!("https://gitlab.com/someone/elsewhere")),
        with(entry("deeper"), "repository", json!("https://github.com/someone/deeper/tree/main")),
        with(entry("climbs"), "repository", json!("https://github.com/someone/..")),
        with(entry("short"), "sha256", json!("0123456789abcdef")),
        with(entry("not-hex"), "sha256", json!(SHA.replace('0', "g"))),
        with(entry("fixture"), "name", json!("A second fixture")),
        with(entry("no-name"), "name", json!(" ")),
        json!({ "id": "missing-fields" }),
        json!("not an entry"),
        local,
        with(entry("upper-sha"), "sha256", json!(SHA.to_uppercase())),
        with(entry("escape"), "name", json!("Bad\u{1b}[2Jname\nhere")),
        with(entry("repo-id"), "repo_id", json!(1001)),
        with(entry("repo-id-text"), "repo_id", json!("1001")),
        with(entry("repo-id-minus"), "repo_id", json!(-1)),
        with(entry("repo-id-zero"), "repo_id", json!(0)),
    ]);

    let index = Index::parse(&bytes).unwrap();
    let ids: Vec<&str> = index.plugins.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["fixture", "local", "upper-sha", "escape", "repo-id", "repo-id-zero"]);
    assert_eq!(index.get("repo-id").unwrap().repo_id, Some(1001), "GitHub's id for the repository");
    assert_eq!(index.get("fixture").unwrap().repo_id, None, "a list from before repo_id has none");
    assert_eq!(index.get("repo-id-zero").unwrap().repo_id, None, "0 is no id");
    assert_eq!(index.get("fixture").unwrap().name, "Plugin fixture", "the first fixture is kept");
    assert_eq!(index.get("upper-sha").unwrap().sha256, SHA, "kept in lower case");
    assert_eq!(index.get("escape").unwrap().name, "Bad [2Jname here", "no control character reaches the screen");
    assert_eq!(index.generated, "2026-12-16T10:17:00Z");
    assert!(index.get("con").is_none() && index.get("missing").is_none());

    // A list for a newer Prestissimo is refused whole.
    let newer = serde_json::to_vec(&json!({ "version": 2, "plugins": [entry("fixture")] })).unwrap();
    assert_eq!(Index::parse(&newer).unwrap_err(), "The plugin list is made for a newer Prestissimo.");
    // One that is not JSON says so in a sentence.
    let broken = Index::parse(b"<html>").unwrap_err();
    assert!(broken.ends_with('.') && !broken.contains('\n'), "{broken}");
}

/// Serves `/index.json` from `body`, while it holds one.
fn index_server(body: Arc<Mutex<Option<Vec<u8>>>>) -> HttpServer {
    HttpServer::start(move |req| match (req.path(), body.lock().unwrap().clone()) {
        ("/index.json", Some(bytes)) => Response::bytes(200, "application/json", bytes),
        ("/moved.json", _) => Response::text(302, "").with_header("Location", "/index.json"),
        _ => Response::text(404, "Not Found"),
    })
}

fn market(server: &HttpServer, dir: &std::path::Path, path: &str) -> Market {
    Market::new(format!("{}{path}", server.base), server.base.clone(), dir.join("plugins"), dir.join("plugin-index.json"))
}

#[test]
fn the_index_is_fetched_once_a_day_and_a_failed_fetch_falls_back_to_the_cache() {
    let dir = folder("once-a-day");
    let body = Arc::new(Mutex::new(Some(index_of(vec![entry("fixture")]))));
    let server = index_server(body.clone());
    let market = market(&server, &dir, "/index.json");
    assert_eq!(market.cached(), None, "nothing kept yet");

    let now = SystemTime::now();
    let first = market.index(now).unwrap();
    assert_eq!((first.index.plugins.len(), first.at, first.stale), (1, now, false));
    assert_eq!(server.requests_to("/index.json").len(), 1);
    assert_eq!(market.cached().map(|c| c.index), Some(first.index.clone()), "kept on disk");

    // Within the day: the cache, and no request.
    *body.lock().unwrap() = Some(index_of(vec![entry("fixture"), entry("other")]));
    let again = market.index(now + Duration::from_secs(23 * 3600)).unwrap();
    assert_eq!((again.index.plugins.len(), again.stale), (1, false));
    assert_eq!(server.requests_to("/index.json").len(), 1, "no request within the day");

    // A day later: fetched again.
    let later = now + CACHE_FOR;
    let fetched = market.index(later).unwrap();
    assert_eq!((fetched.index.plugins.len(), fetched.at, fetched.stale), (2, later, false));
    assert_eq!(server.requests_to("/index.json").len(), 2);

    // Another day later with the server down: the cache, stale, from when it was fetched.
    drop(server);
    let down = market.index(later + CACHE_FOR + Duration::from_secs(1)).unwrap();
    assert_eq!((down.index.plugins.len(), down.stale), (2, true));
    let at = |t: SystemTime| t.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
    assert_eq!(at(down.at), at(later), "said from when");

    // With no cache and the server down: why, in a sentence.
    let empty = folder("once-a-day-empty");
    let lone = Market::new("http://127.0.0.1:9/index.json".into(), "http://127.0.0.1:9".into(), empty.join("plugins"), empty.join("plugin-index.json"));
    let why = lone.index(SystemTime::now()).unwrap_err();
    assert!(why.starts_with("The list of plugins could not be fetched") && why.ends_with('.') && !why.contains('\n'), "{why}");

    // A redirect is followed; an address that is not https and not on this PC is never fetched.
    let body = Arc::new(Mutex::new(Some(index_of(vec![entry("fixture")]))));
    let server = index_server(body);
    let moved = folder("once-a-day-moved");
    assert_eq!(market_at(&server, &moved, "/moved.json").index(SystemTime::now()).unwrap().index.plugins.len(), 1);
    let plain = folder("once-a-day-plain");
    let off = Market::new("http://example.com/index.json".into(), "https://github.com".into(), plain.join("plugins"), plain.join("plugin-index.json"));
    let why = off.index(SystemTime::now()).unwrap_err();
    assert!(why.contains("https"), "{why}");
}

fn market_at(server: &HttpServer, dir: &std::path::Path, path: &str) -> Market {
    market(server, dir, path)
}

#[test]
fn an_index_over_its_limit_is_refused_without_reading_it_all() {
    let release = Arc::new(AtomicBool::new(false));
    let big = vec![b' '; INDEX_MAX as usize + (1 << 20)];
    let (with_length, without_length) = (big.clone(), big);
    let flag = release.clone();
    // Each answer sends a little over the limit, then holds the connection open: a reader that
    // went on to the end would wait for it.
    let server = HttpServer::start(move |req| {
        let mut response = match req.path() {
            "/sized.json" => Response::bytes(200, "application/json", with_length.clone()),
            _ => Response { no_length: true, ..Response::bytes(200, "application/json", without_length.clone()) },
        };
        response.stall = Some((INDEX_MAX as usize + 4096, flag.clone()));
        response
    });
    for path in ["/sized.json", "/unsized.json"] {
        let dir = folder(&format!("limit{}", path.replace(['/', '.'], "-")));
        let started = Instant::now();
        let why = market(&server, &dir, path).index(SystemTime::now()).unwrap_err();
        let took = started.elapsed();
        println!("{path}: refused in {:.1} ms: {why}", took.as_secs_f64() * 1000.0);
        assert!(why.contains("8 MiB") && why.ends_with('.'), "{why}");
        assert!(took < Duration::from_secs(5), "it read on to the end: {took:?}");
    }
    release.store(true, Ordering::SeqCst);
}

#[test]
fn an_index_of_2000_plugins_reads_within_budget() {
    let plugins: Vec<Value> = (0..2000).map(|i| with(entry(&format!("plugin-{i:04}")), "description", json!(format!("Plugin number {i}, which does something useful with what plays, at some length to be like the real ones")))).collect();
    let bytes = index_of(plugins);
    println!("an index of 2,000 plugins: {} KB", bytes.len() / 1024);

    let started = Instant::now();
    let index = Index::parse(&bytes).unwrap();
    let parsed = started.elapsed();
    assert_eq!(index.plugins.len(), 2000);

    // Kept, then read back from the cache.
    let dir = folder("budget");
    let body = Arc::new(Mutex::new(Some(bytes)));
    let server = index_server(body);
    let market = market(&server, &dir, "/index.json");
    market.index(SystemTime::now()).unwrap();
    let started = Instant::now();
    let cached = market.cached().unwrap();
    let from_cache = started.elapsed();
    assert_eq!(cached.index.plugins.len(), 2000);

    println!("2,000 plugins: parsed in {:.2} ms, read from the cache in {:.2} ms", parsed.as_secs_f64() * 1000.0, from_cache.as_secs_f64() * 1000.0);
    assert!(parsed < Duration::from_millis(50), "parsing took {parsed:?}, over the 50 ms budget");
    assert!(from_cache < Duration::from_millis(50), "reading the cache took {from_cache:?}, over the 50 ms budget");
}

/// The index repo's files (templates/prestissimo-plugins) read as Prestissimo reads them: the
/// empty list it starts with, and the dry run's expected list, whose plugins are kept whole.
#[test]
fn the_index_repos_lists_read_as_prestissimo_reads_them() {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("templates").join("prestissimo-plugins");
    let empty = Index::parse(&std::fs::read(repo.join("index.json")).unwrap()).unwrap();
    assert_eq!((empty.version, empty.plugins.len()), (1, 0));

    let bytes = std::fs::read(repo.join("test").join("expected-index.json")).unwrap();
    let written: Value = serde_json::from_slice(&bytes).unwrap();
    let read = Index::parse(&bytes).unwrap();
    assert_eq!(read.plugins.len(), 2, "the entries the index script writes are sound");
    for (n, id) in ["clock", "recent"].into_iter().enumerate() {
        let entry = read.get(id).unwrap();
        assert_eq!(serde_json::to_value(entry).unwrap(), written["plugins"][n], "every field the script writes is one Prestissimo reads, unchanged");
        let repository = written["plugins"][n]["repository"].as_str().unwrap();
        let repo_id = written["plugins"][n]["repo_id"].as_u64();
        assert!(repo_id.is_some() && entry.repo_id == repo_id, "the entry gives GitHub's id for its repository");
        assert_eq!(read.listed_from(id, &Home::at(&repository.to_uppercase())), Some(entry));
        // Installed from the list before the repository was renamed: still its plugin.
        assert_eq!(read.listed_from(id, &Home { repository: "https://github.com/someone/old-name".into(), repo_id }), Some(entry));
    }
}
