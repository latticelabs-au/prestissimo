//! `prestissimo plugin install, update, remove and list`, against a fake plugin list and fake
//! releases on localhost serving the stand-in plugin's DLL: what each command says and gives,
//! `list` never reaching the network, updates only from where a plugin came from, no control
//! character ever printed, and the usage for anything else.

#[path = "../../pluginhost/tests/support/mod.rs"]
mod support;

use prestissimo_pluginhost::market::Market;
use prestissimo_tui::plugin_cli::run_with;
use prestissimo_tui::state;
use sha2::{Digest, Sha256};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use support::{HttpServer, Response};

/// The stand-in's DLL as version `version`: bytes after its end make each version's file differ.
fn dll(version: &str) -> Vec<u8> {
    let path = std::env::current_exe().unwrap().parent().unwrap().join("prestissimo_plugin_fixture.dll");
    let mut bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e} (cargo builds it as a dev-dependency)", path.display()));
    bytes.extend_from_slice(format!("version {version}").as_bytes());
    bytes
}

fn manifest_text(id: &str, version: &str, owner_repo: &str) -> String {
    format!("id = \"{id}\"\nname = \"Plugin {id}\"\nversion = \"{version}\"\napi = 1\nauthor = \"someone\"\ndescription = \"A stand-in\"\nrepository = \"https://github.com/{owner_repo}\"\nmode = true\n")
}

/// A plugin list and releases: `/index.json`, files at `/files/<path>`, and GitHub's latest
/// release addresses, answered with a redirect to the files.
struct Fake {
    http: HttpServer,
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

impl Fake {
    fn start() -> Fake {
        let files: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::default();
        let served = files.clone();
        let http = HttpServer::start(move |req| {
            let files = served.lock().unwrap();
            let path = req.path().trim_start_matches('/');
            let parts: Vec<&str> = path.split('/').collect();
            let path = match parts[..] {
                [owner, repo, "releases", "latest", "download", file] => {
                    let at = format!("files/{owner}/{repo}/{file}");
                    return if files.contains_key(&at) { Response::text(302, "").with_header("Location", &format!("/{at}")) } else { Response::text(404, "Not Found") };
                }
                _ => path.to_owned(),
            };
            match files.get(&path) {
                Some(bytes) => Response::bytes(200, "application/octet-stream", bytes.clone()),
                None => Response::text(404, "Not Found"),
            }
        });
        Fake { http, files }
    }

    /// A release of `owner/repo`, and its entry for the plugin list.
    fn release(&self, owner_repo: &str, id: &str, version: &str) -> Value {
        self.release_with(owner_repo, &manifest_text(id, version, owner_repo), id, version)
    }

    /// [`Fake::release`] with the manifest's text given.
    fn release_with(&self, owner_repo: &str, manifest: &str, id: &str, version: &str) -> Value {
        let bytes = dll(version);
        let sha: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        let mut files = self.files.lock().unwrap();
        files.insert(format!("files/{owner_repo}/manifest.toml"), manifest.as_bytes().to_vec());
        files.insert(format!("files/{owner_repo}/{id}.dll"), bytes);
        let base = &self.http.base;
        json!({
            "id": id, "name": format!("Plugin {id}"), "author": "someone", "description": "A stand-in",
            "repository": format!("https://github.com/{owner_repo}"), "version": version, "api": 1,
            "manifest": format!("{base}/files/{owner_repo}/manifest.toml"), "dll": format!("{base}/files/{owner_repo}/{id}.dll"), "sha256": sha,
        })
    }

    fn list(&self, plugins: Vec<Value>) {
        let index = json!({ "version": 1, "generated": "", "plugins": plugins });
        self.files.lock().unwrap().insert("index.json".into(), serde_json::to_vec(&index).unwrap());
    }
}

/// A test's own folder: the plugins folder, the plugin list's cache and the player's state file.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let base = std::path::absolute(env!("CARGO_TARGET_TMPDIR")).expect("an absolute temp folder").join("tui-plugin-cli");
        let dir = base.join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    fn market(&self, fake: &Fake) -> Market {
        Market::new(format!("{}/index.json", fake.http.base), fake.http.base.clone(), self.0.join("plugins"), self.cache())
    }

    fn cache(&self) -> PathBuf {
        self.0.join("plugin-index.json")
    }

    fn state(&self) -> PathBuf {
        self.0.join("state.json")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs `prestissimo plugin <words>`: its exit code and what it printed.
fn plugin(words: &[&str], market: &Market, folder: &Folder) -> (i32, String) {
    let args: Vec<String> = words.iter().map(|w| w.to_string()).collect();
    let mut out = Vec::new();
    let code = run_with(&args, market, &folder.state(), &mut out);
    (code, String::from_utf8(out).unwrap())
}

#[test]
fn install_list_update_and_remove_through_the_command_line() {
    let fake = Fake::start();
    let folder = Folder::new("all");
    let market = folder.market(&fake);
    fake.list(vec![fake.release("someone/prestissimo-fixture", "fixture", "1.0.0")]);

    assert_eq!(plugin(&["list"], &market, &folder), (0, "No plugins are installed.\n".into()));
    assert_eq!(plugin(&["install", "fixture"], &market, &folder), (0, "Installed Plugin fixture 1.0.0. It starts once Prestissimo restarts (quit it with q or from its icon, then open it again).\n".into()));
    assert_eq!(plugin(&["list"], &market, &folder), (0, "Plugin fixture 1.0.0 (fixture), on.\n".into()));
    state::save_plugins_off(&folder.state(), &["fixture".to_string()]).unwrap();
    assert_eq!(plugin(&["list"], &market, &folder), (0, "Plugin fixture 1.0.0 (fixture), off.\n".into()));
    assert_eq!(plugin(&["update", "fixture"], &market, &folder), (0, "Plugin fixture 1.0.0 is the newest.\n".into()));

    // A newer version in the list: list says so (from the list kept), and update takes it.
    fake.list(vec![fake.release("someone/prestissimo-fixture", "fixture", "1.1.0")]);
    std::fs::remove_file(folder.cache()).unwrap();
    market.index(SystemTime::now()).unwrap();
    assert_eq!(plugin(&["list"], &market, &folder), (0, "Plugin fixture 1.0.0 (fixture), off. Version 1.1.0 is out.\n".into()));
    assert_eq!(plugin(&["update"], &market, &folder), (0, "Updated Plugin fixture from 1.0.0 to 1.1.0. It starts once Prestissimo restarts (quit it with q or from its icon, then open it again).\n".into()));
    assert_eq!(plugin(&["update"], &market, &folder), (0, "Plugin fixture 1.1.0 is the newest.\n".into()));

    // By owner/repo, for a plugin not in the list.
    fake.release("someone/prestissimo-other", "other", "0.3.0");
    assert_eq!(plugin(&["install", "someone/prestissimo-other"], &market, &folder), (0, "Installed Plugin other 0.3.0. It starts once Prestissimo restarts (quit it with q or from its icon, then open it again).\n".into()));
    assert_eq!(plugin(&["list"], &market, &folder), (0, "Plugin fixture 1.1.0 (fixture), off.\nPlugin other 0.3.0 (other), on.\n".into()));

    // Removed, and what fails says why and gives 1.
    assert_eq!(plugin(&["remove", "fixture"], &market, &folder), (0, "Removed Plugin fixture.\n".into()));
    assert_eq!(plugin(&["list"], &market, &folder), (0, "Plugin other 0.3.0 (other), on.\n".into()));
    assert_eq!(plugin(&["remove", "fixture"], &market, &folder), (1, "No plugin fixture is installed.\n".into()));
    assert_eq!(plugin(&["install", "nothing"], &market, &folder), (1, "No plugin nothing is in the plugin list.\n".into()));
    assert_eq!(plugin(&["install", "Con"], &market, &folder), (1, "\"Con\" is not a plugin id: an id is lowercase letters, digits, - and _ only, starting with a letter or digit.\n".into()));
    let (code, said) = plugin(&["install", "someone/missing"], &market, &folder);
    assert_eq!((code, said.as_str()), (1, "The plugin's manifest could not be fetched: it was not found.\n"));
}

#[test]
fn list_never_reaches_the_network() {
    let fake = Fake::start();
    let folder = Folder::new("offline-list");
    let market = folder.market(&fake);
    fake.list(vec![fake.release("someone/prestissimo-fixture", "fixture", "1.0.0")]);
    assert_eq!(plugin(&["install", "fixture"], &market, &folder).0, 0);
    // A broken folder beside it is listed with why.
    std::fs::create_dir_all(folder.0.join("plugins").join("broken")).unwrap();
    fake.list(vec![fake.release("someone/prestissimo-fixture", "fixture", "2.0.0")]);
    std::fs::remove_file(folder.cache()).unwrap();
    market.index(SystemTime::now()).unwrap();
    fake.http.clear();

    let (code, said) = plugin(&["list"], &market, &folder);
    assert_eq!(code, 0);
    assert_eq!(said, "broken: The folder has no manifest.toml.\nPlugin fixture 1.0.0 (fixture), on. Version 2.0.0 is out.\n");
    assert!(fake.http.requests().is_empty(), "list asked the network: {:?}", fake.http.requests());

    // With nothing kept and the server gone, list still answers.
    drop(fake);
    std::fs::remove_file(folder.cache()).unwrap();
    let (code, said) = plugin(&["list"], &market, &folder);
    assert_eq!((code, said.as_str()), (0, "broken: The folder has no manifest.toml.\nPlugin fixture 1.0.0 (fixture), on.\n"));
}

#[test]
fn another_repositorys_plugin_with_the_same_id_is_never_an_update() {
    let fake = Fake::start();
    let folder = Folder::new("other-repo");
    let market = folder.market(&fake);
    fake.list(vec![fake.release("someone/prestissimo-fixture", "fixture", "1.0.0")]);
    assert_eq!(plugin(&["install", "fixture"], &market, &folder).0, 0);

    // The list's fixture is now grace's, newer.
    fake.list(vec![fake.release("grace/prestissimo-fixture", "fixture", "9.0.0")]);
    std::fs::remove_file(folder.cache()).unwrap();
    market.index(SystemTime::now()).unwrap();
    assert_eq!(plugin(&["list"], &market, &folder), (0, "Plugin fixture 1.0.0 (fixture), on.\n".into()), "no newer version named");
    let (code, said) = plugin(&["update"], &market, &folder);
    assert_eq!((code, said.as_str()), (1, "The plugin list's fixture is another plugin, from https://github.com/grace/prestissimo-fixture, so Plugin fixture was not updated. To switch to that one, remove Plugin fixture first.\n"));
    let (code, said) = plugin(&["install", "fixture"], &market, &folder);
    assert_eq!(code, 1);
    assert!(said.starts_with("Plugin fixture is installed as fixture from another repository, so nothing was installed."), "{said}");
    assert_eq!(market.installed("fixture").unwrap().version, "1.0.0");

    // Gone from the list: not updated from anywhere.
    fake.list(Vec::new());
    std::fs::remove_file(folder.cache()).unwrap();
    assert_eq!(plugin(&["update", "fixture"], &market, &folder), (1, "Plugin fixture is no longer in the plugin list, so it was not updated.\n".into()));
}

#[test]
fn nothing_a_release_says_reaches_the_terminal_as_an_escape_sequence() {
    let fake = Fake::start();
    let folder = Folder::new("escapes");
    let market = folder.market(&fake);
    // A name that would set the clipboard and erase the line in Windows Terminal, for API 2.
    let evil = "id = \"evil\"\nname = \"\\u001b]52;c;aGk=\\u0007\\u001b[2KEvil\"\nversion = \"1.0.0\\u001b[31m\"\napi = 2\nauthor = \"x\"\ndescription = \"x\"\nrepository = \"https://github.com/evil/repo\"\n";
    fake.release_with("evil/repo", evil, "evil", "1.0.0");
    let (code, said) = plugin(&["install", "evil/repo"], &market, &folder);
    assert_eq!(code, 1);
    assert!(!said.chars().any(|c| c.is_control() && c != '\n'), "{said:?}");
    assert_eq!(said, " ]52;c;aGk=  [2KEvil is made for plugin API 2; this Prestissimo speaks 1.\n");

    // Installed, its name and version print plain too.
    fake.release_with("evil/repo", &evil.replace("api = 2", "api = 1"), "evil", "1.0.0");
    let (code, said) = plugin(&["install", "evil/repo"], &market, &folder);
    assert_eq!(code, 0, "{said}");
    assert!(!said.chars().any(|c| c.is_control() && c != '\n'), "{said:?}");
    let (_, listed) = plugin(&["list"], &market, &folder);
    assert!(!listed.chars().any(|c| c.is_control() && c != '\n'), "{listed:?}");
}

#[test]
fn an_unknown_command_prints_the_usage_and_fails() {
    let fake = Fake::start();
    let folder = Folder::new("usage");
    let market = folder.market(&fake);
    for words in [&["frobnicate"][..], &[], &["install"], &["remove"], &["list", "extra"], &["install", "a", "b"], &["update", "a", "b"]] {
        let (code, said) = plugin(words, &market, &folder);
        assert_eq!(code, 2, "{words:?}");
        assert!(said.starts_with("Usage: prestissimo plugin <command>\n"), "{words:?}: {said}");
        assert!(said.ends_with("What changes takes effect once Prestissimo restarts (quit it with q or from its icon, then open it again).\n"), "{words:?}: {said}");
        for command in ["list", "install <id>", "install <owner/repo>", "update [<id>]", "remove <id>"] {
            assert!(said.contains(command), "{words:?}: {said}");
        }
    }
    assert!(fake.http.requests().is_empty());
}
