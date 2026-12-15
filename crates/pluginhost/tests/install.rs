//! Installing, updating and removing plugins, against fake releases on localhost that serve the
//! stand-in plugin's DLL: what is checked before anything is placed, a download cut off, a DLL a
//! running Prestissimo holds, an install cut off between its steps, `owner/repo` installs,
//! addresses and names refused, and a 32 MB plugin within the install budget.
//!
//! Each test has a plugins folder of its own under cargo's target folder.

mod support;

use prestissimo_pluginhost::market::{tidy, Index, IndexEntry, Installed, Market, Removed};
use prestissimo_pluginhost::{discover, load};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::{HttpServer, Response};

/// The stand-in plugin's DLL, which cargo builds beside this test binary.
fn fixture_bytes() -> Vec<u8> {
    let dll = std::env::current_exe().unwrap().parent().unwrap().join("prestissimo_plugin_fixture.dll");
    std::fs::read(&dll).unwrap_or_else(|e| panic!("{}: {e} (cargo builds it as a dev-dependency)", dll.display()))
}

/// The stand-in's DLL as version `version` of a plugin: the same code, with bytes after its end
/// (Windows loads a DLL with an overlay), so each version's file differs.
fn dll(version: &str) -> Vec<u8> {
    let mut bytes = fixture_bytes();
    bytes.extend_from_slice(format!("version {version}").as_bytes());
    bytes
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn manifest_text(id: &str, version: &str, api: u32, owner_repo: &str) -> String {
    format!("id = \"{id}\"\nname = \"Plugin {id}\"\nversion = \"{version}\"\napi = {api}\nauthor = \"someone\"\ndescription = \"A stand-in\"\nrepository = \"https://github.com/{owner_repo}\"\nmode = true\n")
}

#[derive(Default)]
struct Served {
    /// Bytes by path under `/files/`.
    files: HashMap<String, Vec<u8>>,
    /// Paths whose answer is cut off halfway.
    cut: HashSet<String>,
}

/// Fake releases: files at `/files/<path>`, and GitHub's `<owner>/<repo>/releases/latest/download/<file>`
/// answered with a redirect to `/files/<owner>/<repo>/<file>`, as GitHub sends one to its storage.
struct Releases {
    http: HttpServer,
    served: Arc<Mutex<Served>>,
}

impl Releases {
    fn start() -> Releases {
        let served = Arc::new(Mutex::new(Served::default()));
        let state = served.clone();
        let http = HttpServer::start(move |req| {
            let s = state.lock().unwrap();
            let path = req.path().trim_start_matches('/');
            if let Some(file) = path.strip_prefix("files/") {
                return match s.files.get(file) {
                    Some(bytes) if s.cut.contains(file) => Response { cut_after: Some(bytes.len() / 2), ..Response::bytes(200, "application/octet-stream", bytes.clone()) },
                    Some(bytes) => Response::bytes(200, "application/octet-stream", bytes.clone()),
                    None => Response::text(404, "Not Found"),
                };
            }
            if path == "elsewhere.dll" {
                return Response::text(302, "").with_header("Location", "http://example.com/fixture.dll");
            }
            let parts: Vec<&str> = path.split('/').collect();
            if let [owner, repo, "releases", "latest", "download", file] = parts[..] {
                let at = format!("{owner}/{repo}/{file}");
                if s.files.contains_key(&at) {
                    return Response::text(302, "").with_header("Location", &format!("/files/{at}"));
                }
            }
            Response::text(404, "Not Found")
        });
        Releases { http, served }
    }

    fn base(&self) -> &str {
        &self.http.base
    }

    /// A release of `owner/repo` with this manifest and DLL, and its entry in a plugin list.
    fn release(&self, owner_repo: &str, id: &str, version: &str, api: u32, dll: &[u8]) -> IndexEntry {
        let mut s = self.served.lock().unwrap();
        s.files.insert(format!("{owner_repo}/manifest.toml"), manifest_text(id, version, api, owner_repo).into_bytes());
        s.files.insert(format!("{owner_repo}/{id}.dll"), dll.to_vec());
        IndexEntry {
            id: id.into(),
            name: format!("Plugin {id}"),
            author: "someone".into(),
            description: "A stand-in".into(),
            repository: format!("https://github.com/{owner_repo}"),
            version: version.into(),
            api,
            manifest: format!("{}/files/{owner_repo}/manifest.toml", self.base()),
            dll: format!("{}/files/{owner_repo}/{id}.dll", self.base()),
            sha256: sha256(dll),
        }
    }

    fn serve(&self, path: &str, bytes: &[u8]) {
        self.served.lock().unwrap().files.insert(path.into(), bytes.to_vec());
    }

    fn cut(&self, path: &str) {
        self.served.lock().unwrap().cut.insert(path.into());
    }

    fn market(&self, plugins: &Plugins) -> Market {
        Market::new(format!("{}/index.json", self.base()), self.base().into(), plugins.root(), plugins.0.join("plugin-index.json"))
    }
}

/// A plugins folder of its own for one test (and the list's cache beside it), removed afterwards.
struct Plugins(PathBuf);

impl Plugins {
    fn new(name: &str) -> Plugins {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("pluginhost-install");
        let mut dir = base.join(name);
        let _ = std::fs::remove_dir_all(&dir);
        if dir.exists() {
            // Another run still holds a DLL in it.
            dir = base.join(format!("{name}-{}", std::process::id()));
        }
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        Plugins(dir)
    }

    fn root(&self) -> PathBuf {
        self.0.join("plugins")
    }

    fn file(&self, path: &str) -> PathBuf {
        self.root().join(path)
    }

    fn read(&self, path: &str) -> Vec<u8> {
        std::fs::read(self.file(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn version(&self, id: &str) -> String {
        let text = String::from_utf8(self.read(&format!("{id}/manifest.toml"))).unwrap();
        prestissimo_pluginhost::Manifest::parse(&text).unwrap().version
    }

    /// Every file and folder under the plugins folder, as paths relative to it, sorted.
    fn listing(&self) -> Vec<String> {
        fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().filter_map(Result::ok) {
                let path = entry.path();
                out.push(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
                if path.is_dir() {
                    walk(&path, root, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root(), &self.root(), &mut out);
        out.sort();
        out
    }
}

impl Drop for Plugins {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn index_of(plugins: Vec<IndexEntry>) -> Index {
    Index { version: 1, generated: String::new(), plugins }
}

#[test]
fn installing_checks_the_sha256_the_api_and_the_id_before_anything_is_placed() {
    let releases = Releases::start();
    let plugins = Plugins::new("checks");
    let market = releases.market(&plugins);
    let good = releases.release("someone/prestissimo-fixture", "fixture", "1.0.0", 1, &dll("1.0.0"));

    let wrong_sha = IndexEntry { sha256: "0".repeat(64), ..good.clone() };
    assert_eq!(market.install(&wrong_sha).unwrap_err(), "The download did not match the plugin list, so nothing was installed.");
    assert_eq!(plugins.listing(), Vec::<String>::new(), "nothing placed, and no download left");

    // A plugin for another API is refused before anything is fetched.
    let asked = releases.http.requests().len();
    let api2 = IndexEntry { api: 2, ..good.clone() };
    assert_eq!(market.install(&api2).unwrap_err(), "Plugin fixture is made for plugin API 2; this Prestissimo speaks 1.");
    assert_eq!(releases.http.requests().len(), asked, "nothing fetched");

    // The release's manifest must be the list's plugin.
    let other_id = IndexEntry { id: "other".into(), ..good.clone() };
    let why = market.install(&other_id).unwrap_err();
    assert_eq!(why, "The release's manifest has the id fixture, but the plugin list says other, so nothing was installed.");
    let other_version = IndexEntry { version: "2.0.0".into(), ..good.clone() };
    let why = market.install(&other_version).unwrap_err();
    assert_eq!(why, "The release's manifest has the version 1.0.0, but the plugin list says 2.0.0, so nothing was installed.");
    let future = releases.release("someone/prestissimo-future", "future", "1.0.0", 2, &dll("1.0.0"));
    let why = market.install(&IndexEntry { api: 1, ..future }).unwrap_err();
    assert_eq!(why, "The release's manifest has the API 2, but the plugin list says 1, so nothing was installed.");
    assert_eq!(plugins.listing(), Vec::<String>::new(), "still nothing placed");

    // The sound one installs, and loads.
    let installed = market.install(&good).unwrap();
    assert_eq!(installed, Installed { id: "fixture".into(), name: "Plugin fixture".into(), version: "1.0.0".into(), before: None });
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll", "fixture/manifest.toml"]);
    assert_eq!(plugins.read("fixture/fixture.dll"), dll("1.0.0"));
    let found = discover(&plugins.root());
    drop(load(&found[0]).unwrap());
}

#[test]
fn an_interrupted_download_leaves_nothing_that_loads() {
    let releases = Releases::start();
    let plugins = Plugins::new("interrupted");
    let market = releases.market(&plugins);
    let first = releases.release("someone/prestissimo-fixture", "fixture", "1.0.0", 1, &dll("1.0.0"));
    market.install(&first).unwrap();

    // The next version's DLL is cut off halfway.
    let next = releases.release("someone/prestissimo-fixture-next", "fixture", "1.1.0", 1, &dll("1.1.0"));
    releases.cut("someone/prestissimo-fixture-next/fixture.dll");
    let why = market.install(&next).unwrap_err();
    assert_eq!(why, "The plugin's DLL was cut off on the way, so nothing was installed.");

    // The version installed before is there, unchanged, and loads; nothing half done is left.
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll", "fixture/manifest.toml"]);
    assert_eq!(plugins.read("fixture/fixture.dll"), dll("1.0.0"));
    assert_eq!(plugins.version("fixture"), "1.0.0");
    let found = discover(&plugins.root());
    assert_eq!(found.len(), 1);
    drop(load(&found[0]).unwrap());

    // A first install cut off leaves no folder at all.
    let fresh = Plugins::new("interrupted-fresh");
    let why = releases.market(&fresh).install(&next).unwrap_err();
    assert!(why.contains("cut off"), "{why}");
    assert_eq!(fresh.listing(), Vec::<String>::new());
}

#[test]
fn updating_a_plugin_whose_dll_is_loaded_swaps_it_for_the_next_start() {
    let releases = Releases::start();
    let plugins = Plugins::new("update-held");
    let market = releases.market(&plugins);
    market.install(&releases.release("someone/prestissimo-fixture", "fixture", "1.0.0", 1, &dll("1.0.0"))).unwrap();
    // A running Prestissimo holds it.
    let held = load(&discover(&plugins.root())[0]).unwrap();

    let next = releases.release("someone/prestissimo-fixture", "fixture", "1.1.0", 1, &dll("1.1.0"));
    let index = index_of(vec![next]);
    let updated = market.update("fixture", &index).unwrap();
    assert_eq!(updated, Some(Installed { id: "fixture".into(), name: "Plugin fixture".into(), version: "1.1.0".into(), before: Some("1.0.0".into()) }));
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll", "fixture/fixture.dll.old", "fixture/manifest.toml"]);
    assert_eq!(plugins.version("fixture"), "1.1.0");
    assert_eq!(plugins.read("fixture/fixture.dll"), dll("1.1.0"), "the new DLL in place");
    assert_eq!(plugins.read("fixture/fixture.dll.old"), dll("1.0.0"), "the old one aside, still loaded");
    assert_eq!(market.update("fixture", &index).unwrap(), None, "the newest already");

    // Tidy at a start while it is still held leaves it; once let go, it goes.
    tidy(&plugins.root());
    assert!(plugins.file("fixture/fixture.dll.old").exists());
    drop(held);
    tidy(&plugins.root());
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll", "fixture/manifest.toml"]);
    let found = discover(&plugins.root());
    let dll_now = load(&found[0]).unwrap();
    assert_eq!(dll_now.manifest.version, "1.1.0");
    drop(dll_now);

    // Not in the list: an update asks the repository its manifest names.
    let empty = index_of(Vec::new());
    assert_eq!(market.update("fixture", &empty).unwrap(), None, "the repository's latest is 1.1.0");
    releases.release("someone/prestissimo-fixture", "fixture", "1.2.0", 1, &dll("1.2.0"));
    let from_repo = market.update("fixture", &empty).unwrap().unwrap();
    assert_eq!((from_repo.version.as_str(), from_repo.before.as_deref()), ("1.2.0", Some("1.1.0")));
    assert_eq!(plugins.read("fixture/fixture.dll"), dll("1.2.0"));
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll", "fixture/manifest.toml"], "nothing held, nothing aside");
    assert_eq!(market.update("missing", &empty).unwrap_err(), "No plugin missing is installed.");
}

#[test]
fn removing_a_loaded_plugin_finishes_at_the_next_start() {
    let releases = Releases::start();
    let plugins = Plugins::new("remove");
    let market = releases.market(&plugins);
    let entry = releases.release("someone/prestissimo-fixture", "fixture", "1.0.0", 1, &dll("1.0.0"));
    market.install(&entry).unwrap();
    let held = load(&discover(&plugins.root())[0]).unwrap();

    assert_eq!(market.remove("fixture").unwrap(), Removed::AtNextStart);
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll.old", "fixture/removed"]);
    assert!(discover(&plugins.root()).is_empty(), "a removed plugin is not listed, and never loads");
    tidy(&plugins.root());
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll.old", "fixture/removed"], "still held");
    drop(held);
    tidy(&plugins.root());
    assert_eq!(plugins.listing(), Vec::<String>::new(), "gone at the next start");

    // Not loaded: gone at once.
    market.install(&entry).unwrap();
    assert_eq!(market.remove("fixture").unwrap(), Removed::Gone);
    assert_eq!(plugins.listing(), Vec::<String>::new());
    assert_eq!(market.remove("fixture").unwrap_err(), "No plugin fixture is installed.");

    // Removed while held, then installed again in the same run: it stays.
    market.install(&entry).unwrap();
    let held = load(&discover(&plugins.root())[0]).unwrap();
    assert_eq!(market.remove("fixture").unwrap(), Removed::AtNextStart);
    market.install(&entry).unwrap();
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll", "fixture/fixture.dll.old", "fixture/manifest.toml"]);
    drop(held);
    tidy(&plugins.root());
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll", "fixture/manifest.toml"]);
}

#[test]
fn an_install_cut_off_between_the_dll_and_the_manifest_is_finished_by_tidy() {
    let releases = Releases::start();
    let plugins = Plugins::new("cut-off");
    let market = releases.market(&plugins);
    market.install(&releases.release("someone/prestissimo-fixture", "fixture", "1.0.0", 1, &dll("1.0.0"))).unwrap();
    let file = |p: &str| plugins.file(p);

    // Cut off after the new DLL came in: finished.
    std::fs::rename(file("fixture/fixture.dll"), file("fixture/fixture.dll.old")).unwrap();
    std::fs::write(file("fixture/manifest.toml.new"), manifest_text("fixture", "1.1.0", 1, "someone/prestissimo-fixture")).unwrap();
    std::fs::write(file("fixture/fixture.dll"), dll("1.1.0")).unwrap();
    tidy(&plugins.root());
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll", "fixture/manifest.toml"]);
    assert_eq!(plugins.version("fixture"), "1.1.0");
    assert_eq!(plugins.read("fixture/fixture.dll"), dll("1.1.0"));

    // Cut off before the new DLL came in: undone, the old DLL back.
    std::fs::rename(file("fixture/fixture.dll"), file("fixture/fixture.dll.old")).unwrap();
    std::fs::write(file("fixture/manifest.toml.new"), manifest_text("fixture", "1.2.0", 1, "someone/prestissimo-fixture")).unwrap();
    tidy(&plugins.root());
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll", "fixture/manifest.toml"]);
    assert_eq!(plugins.version("fixture"), "1.1.0");
    assert_eq!(plugins.read("fixture/fixture.dll"), dll("1.1.0"));

    // Cut off as the new manifest was written: it goes.
    std::fs::write(file("fixture/manifest.toml.new"), "id = \"fix").unwrap();
    tidy(&plugins.root());
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll", "fixture/manifest.toml"]);
    assert_eq!(plugins.version("fixture"), "1.1.0");

    // A download left in .incoming goes, and a stray partial file.
    std::fs::create_dir_all(file(".incoming/fixture")).unwrap();
    std::fs::write(file(".incoming/fixture/fixture.dll.part"), b"half").unwrap();
    std::fs::write(file("fixture/fixture.dll.part"), b"half").unwrap();
    tidy(&plugins.root());
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll", "fixture/manifest.toml"]);
    drop(load(&discover(&plugins.root())[0]).unwrap());
}

#[test]
fn installing_by_owner_and_repo_takes_the_latest_release_and_checks_the_manifest_and_api() {
    let releases = Releases::start();
    let plugins = Plugins::new("owner-repo");
    let market = releases.market(&plugins);
    releases.release("someone/prestissimo-fixture", "fixture", "1.2.0", 1, &dll("1.2.0"));

    let installed = market.install_repo("someone/prestissimo-fixture").unwrap();
    assert_eq!(installed, Installed { id: "fixture".into(), name: "Plugin fixture".into(), version: "1.2.0".into(), before: None });
    assert_eq!(plugins.read("fixture/fixture.dll"), dll("1.2.0"));
    let asked: Vec<String> = releases.http.requests().iter().map(|r| r.path().to_owned()).collect();
    assert_eq!(asked, [
        "/someone/prestissimo-fixture/releases/latest/download/manifest.toml",
        "/files/someone/prestissimo-fixture/manifest.toml",
        "/someone/prestissimo-fixture/releases/latest/download/fixture.dll",
        "/files/someone/prestissimo-fixture/fixture.dll",
    ]);
    drop(load(&discover(&plugins.root())[0]).unwrap());

    // Made for another API: refused, nothing placed.
    releases.release("someone/prestissimo-future", "future", "1.0.0", 2, &dll("1.0.0"));
    assert_eq!(market.install_repo("someone/prestissimo-future").unwrap_err(), "Plugin future is made for plugin API 2; this Prestissimo speaks 1.");
    // A manifest that is not sound: refused.
    releases.serve("someone/prestissimo-bad/manifest.toml", manifest_text("Con", "1.0.0", 1, "someone/prestissimo-bad").as_bytes());
    releases.serve("someone/prestissimo-bad/Con.dll", &dll("1.0.0"));
    let why = market.install_repo("someone/prestissimo-bad").unwrap_err();
    assert!(why.starts_with("manifest.toml has the id \"Con\""), "{why}");
    // No release.
    let why = market.install_repo("someone/nothing").unwrap_err();
    assert_eq!(why, "The plugin's manifest could not be fetched: it was not found.");
    assert_eq!(plugins.listing(), ["fixture", "fixture/fixture.dll", "fixture/manifest.toml"]);
}

#[test]
fn addresses_that_are_not_https_and_unsound_names_are_refused() {
    let releases = Releases::start();
    let plugins = Plugins::new("refused");
    let market = releases.market(&plugins);
    let good = releases.release("someone/prestissimo-fixture", "fixture", "1.0.0", 1, &dll("1.0.0"));

    let plain_manifest = IndexEntry { manifest: "http://example.com/manifest.toml".into(), ..good.clone() };
    assert_eq!(market.install(&plain_manifest).unwrap_err(), "The plugin's manifest is not at an https address, so it was not fetched.");
    let plain_dll = IndexEntry { dll: "http://example.com/fixture.dll".into(), ..good.clone() };
    assert_eq!(market.install(&plain_dll).unwrap_err(), "The plugin's DLL is not at an https address, so it was not fetched.");
    let moved_off = IndexEntry { dll: format!("{}/elsewhere.dll", releases.base()), ..good.clone() };
    assert_eq!(market.install(&moved_off).unwrap_err(), "The plugin's DLL is not at an https address, so it was not fetched.", "a redirect is held to the rule too");
    let climbing = IndexEntry { id: "..\\x".into(), ..good.clone() };
    assert!(market.install(&climbing).is_err());
    assert_eq!(plugins.listing(), Vec::<String>::new());

    let asked = releases.http.requests().len();
    for name in ["someone/..", "../x", "someone/prestissimo-fixture/extra", "someone", "some one/x", "", "/x", "someone/.", "someone/x?y"] {
        let why = market.install_repo(name).unwrap_err();
        assert!(why.contains("is not a GitHub repository"), "{name}: {why}");
    }
    assert_eq!(releases.http.requests().len(), asked, "nothing fetched for a name refused");
    for id in ["..\\x", "../x", "Con", ""] {
        assert!(market.remove(id).is_err(), "{id}");
        assert!(market.update(id, &index_of(Vec::new())).is_err(), "{id}");
    }
    assert_eq!(plugins.listing(), Vec::<String>::new());
}

#[test]
fn a_32_mb_plugin_installs_within_budget() {
    let releases = Releases::start();
    let plugins = Plugins::new("budget");
    let market = releases.market(&plugins);
    let mut big = fixture_bytes();
    big.resize(32 << 20, 0x5a);
    let entry = releases.release("someone/prestissimo-big", "big", "1.0.0", 1, &big);

    let started = Instant::now();
    market.install(&entry).unwrap();
    let took = started.elapsed();
    println!("a 32 MB plugin installed from localhost in {:.1} ms", took.as_secs_f64() * 1000.0);
    assert_eq!(std::fs::metadata(plugins.file("big/big.dll")).unwrap().len(), 32 << 20);
    assert!(took < Duration::from_secs(2), "installing took {took:?}, over the 2 s budget");
}
