//! Finding and loading plugins: manifests, the API version, missing or broken files, a folder
//! that does not match its id, folders that are not plugins, and 20 plugins within the start
//! budget, tidied first as the player does.
//!
//! Each test builds its own plugins folder with copies of the stand-in plugin's DLL, which cargo
//! builds beside this test binary. The folders go under cargo's target folder.

use prestissimo_plugin::API_VERSION;
use prestissimo_pluginhost::market::tidy;
use prestissimo_pluginhost::{discover, load, LoadError};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// A DLL that cargo builds beside this test binary, by its file name.
fn built_dll(name: &str) -> PathBuf {
    let dll = std::env::current_exe().unwrap().parent().unwrap().join(name);
    assert!(dll.is_file(), "{} is missing: cargo builds it as a dev-dependency", dll.display());
    dll
}

/// The stand-in plugin's DLL.
fn fixture_dll() -> PathBuf {
    built_dll("prestissimo_plugin_fixture.dll")
}

/// A plugins folder of its own for one test, removed afterwards.
struct Plugins(PathBuf);

impl Plugins {
    fn new(name: &str) -> Plugins {
        let root = std::path::absolute(env!("CARGO_TARGET_TMPDIR")).expect("an absolute temp folder").join("pluginhost-load");
        let mut dir = root.join(name);
        let _ = std::fs::remove_dir_all(&dir);
        if dir.exists() {
            // Another run still holds a DLL in it.
            dir = root.join(format!("{name}-{}", std::process::id()));
        }
        std::fs::create_dir_all(&dir).unwrap();
        Plugins(dir)
    }

    /// A plugin folder with this manifest, and a copy of the stand-in's DLL as `dll` when given.
    fn add(&self, folder: &str, manifest: &str, dll: Option<&str>) -> PathBuf {
        self.add_copy(folder, manifest, dll.map(|dll| (fixture_dll(), dll)))
    }

    /// A plugin folder with this manifest, and a copy of `from` named `to` when given.
    fn add_copy(&self, folder: &str, manifest: &str, dll: Option<(PathBuf, &str)>) -> PathBuf {
        let dir = self.0.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("manifest.toml"), manifest).unwrap();
        if let Some((from, to)) = dll {
            std::fs::copy(from, dir.join(to)).unwrap();
        }
        dir
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Plugins {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn manifest(id: &str, api: u32) -> String {
    format!(
        "id = \"{id}\"\nname = \"Stand-in {id}\"\nversion = \"1.0.0\"\napi = {api}\nauthor = \"latticelabs-au\"\ndescription = \"A stand-in plugin\"\nrepository = \"https://github.com/latticelabs-au/prestissimo\"\n"
    )
}

#[test]
fn the_stand_in_loads_and_reports_api_1() {
    let plugins = Plugins::new("loads");
    plugins.add("fixture", &(manifest("fixture", 1) + "mode = true\n"), Some("fixture.dll"));

    let found = discover(plugins.path());
    assert_eq!(found.len(), 1);
    let manifest = found[0].manifest.as_ref().unwrap();
    assert_eq!((manifest.id.as_str(), manifest.name.as_str(), manifest.api, manifest.mode, manifest.dll.as_deref()), ("fixture", "Stand-in fixture", 1, true, None));

    let dll = load(&found[0]).unwrap();
    assert_eq!(dll.manifest.id, "fixture");
    assert_eq!(dll.api(), API_VERSION);
    assert_eq!(API_VERSION, 1);
}

#[test]
fn a_plugin_built_for_another_api_is_refused_naming_both_versions() {
    let plugins = Plugins::new("api");
    plugins.add("fixture", &manifest("fixture", 2), Some("fixture.dll"));

    let found = discover(plugins.path());
    let err = load(&found[0]).err().expect("a plugin for API 2 loaded");
    assert_eq!(err, LoadError::Api { plugin: 2, host: 1 });
    let message = err.to_string();
    assert!(message.contains('2') && message.contains('1'), "{message}");
}

#[test]
fn a_dll_that_reports_another_api_is_refused_whatever_its_manifest_says() {
    let plugins = Plugins::new("api_dll");
    // The manifest says 1, but the DLL was built for version 2. Its start function ends the
    // process if called, so this test passing also shows it never was.
    plugins.add_copy("future", &manifest("future", 1), Some((built_dll("prestissimo_plugin_fixture_api2.dll"), "future.dll")));

    let found = discover(plugins.path());
    let err = load(&found[0]).err().expect("a DLL for API 2 loaded");
    assert_eq!(err, LoadError::Api { plugin: 2, host: 1 });
}

#[test]
fn a_relative_plugins_folder_loads() {
    let plugins = Plugins::new("relative");
    plugins.add("fixture", &manifest("fixture", 1), Some("fixture.dll"));

    // The same folder, relative to the folder the tests run in.
    let here = std::env::current_dir().unwrap();
    let Some(relative) = relative_path(&here, plugins.path()) else {
        println!("skipped: {} and {} are on different drives", here.display(), plugins.path().display());
        return;
    };
    assert!(relative.is_relative() && relative.is_dir(), "{}", relative.display());

    let found = discover(&relative);
    assert_eq!(found.len(), 1);
    assert!(found[0].dir.is_relative());
    let dll = load(&found[0]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(dll.manifest.id, "fixture");
}

/// `to` written relative to `from`, both full paths, or `None` when they are on different drives.
fn relative_path(from: &Path, to: &Path) -> Option<PathBuf> {
    let from: Vec<Component> = from.components().collect();
    let to: Vec<Component> = to.components().collect();
    // Drive letters ignore case.
    let drive = |path: &[Component]| path.first().map(|c| c.as_os_str().to_ascii_lowercase());
    if from.is_empty() || drive(&from) != drive(&to) {
        return None;
    }
    let shared = 1 + from[1..].iter().zip(&to[1..]).take_while(|(a, b)| a == b).count();
    let mut relative: PathBuf = std::iter::repeat_n("..", from.len() - shared).collect();
    relative.extend(&to[shared..]);
    Some(relative)
}

#[test]
fn a_missing_dll_and_a_bad_manifest_are_errors_not_crashes() {
    let plugins = Plugins::new("broken");
    let no_dll = plugins.add("nodll", &manifest("nodll", 1), None);
    plugins.add("bad", "this is not = = a manifest", None);
    plugins.add("partial", "id = \"partial\"\nname = \"Partial\"\n", None);
    let named = plugins.add("named", &(manifest("named", 1) + "dll = \"other.dll\"\n"), Some("named.dll"));
    plugins.add("outside", &(manifest("outside", 1) + "dll = \"..\\\\fixture.dll\"\n"), None);
    plugins.add("upper", &manifest("Upper Case", 1), None);
    let garbage = plugins.add("garbage", &manifest("garbage", 1), None);
    std::fs::write(garbage.join("garbage.dll"), b"MZ but not really a DLL").unwrap();
    std::fs::create_dir_all(plugins.path().join("empty")).unwrap();
    std::fs::write(plugins.path().join("stray.txt"), "not a folder").unwrap();

    let found = discover(plugins.path());
    let folders: Vec<String> = found.iter().map(|f| f.dir.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(folders, ["bad", "empty", "garbage", "named", "nodll", "outside", "partial", "upper"], "sorted by folder name, folders only");

    let result = |folder: &str| load(found.iter().find(|f| f.dir.ends_with(folder)).unwrap());
    assert_eq!(result("nodll").err(), Some(LoadError::MissingDll(no_dll.join("nodll.dll"))));
    assert_eq!(result("named").err(), Some(LoadError::MissingDll(named.join("other.dll"))), "the manifest's dll names the file");
    for folder in ["bad", "partial", "empty", "outside", "upper"] {
        match result(folder) {
            Err(LoadError::Manifest(why)) => assert!(!why.is_empty() && !why.contains('\n'), "{folder}: {why:?}"),
            other => panic!("{folder}: {:?}", other.map(|d| d.manifest.id.clone())),
        }
    }
    match result("garbage") {
        Err(e @ LoadError::Load(_)) => {
            // Windows' own reason, not the name of the function that failed.
            let message = e.to_string();
            println!("a DLL that is not one: {message}");
            assert!(!message.contains("LoadLibraryExW") && !message.contains("%1"), "{message}");
            assert!(message.contains("os error 193"), "{message}");
            assert!(message.ends_with('.') && !message.contains('\n'), "{message}");
        }
        other => panic!("garbage: {:?}", other.map(|d| d.manifest.id.clone())),
    }
    for e in [result("nodll").err().unwrap(), result("bad").err().unwrap()] {
        let message = e.to_string();
        assert!(message.ends_with('.') && !message.contains('\n'), "one plain sentence: {message}");
    }

    // A folder that is not there holds no plugins.
    assert!(discover(&plugins.path().join("missing")).is_empty());
}

#[test]
fn folders_starting_with_a_dot_and_plugins_removed_while_they_ran_are_not_listed() {
    let plugins = Plugins::new("not-listed");
    plugins.add("fixture", &manifest("fixture", 1), Some("fixture.dll"));
    plugins.add(".incoming", &manifest("incoming", 1), None);
    let removed = plugins.add("gone", &manifest("gone", 1), None);
    std::fs::remove_file(removed.join("manifest.toml")).unwrap();
    std::fs::write(removed.join("removed"), "").unwrap();
    std::fs::write(removed.join("gone.dll.old"), "held").unwrap();
    // A folder with no manifest and no `removed` file is still listed, with why.
    std::fs::create_dir_all(plugins.path().join("empty")).unwrap();

    let found = discover(plugins.path());
    let folders: Vec<String> = found.iter().map(|f| f.dir.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(folders, ["empty", "fixture"]);
}

#[test]
fn a_folder_named_differently_from_its_id_is_skipped_and_the_matching_one_loads() {
    let plugins = Plugins::new("mismatch");
    plugins.add("fixture", &manifest("fixture", 1), Some("fixture.dll"));
    plugins.add("copy", &manifest("fixture", 1), Some("fixture.dll"));

    let found = discover(plugins.path());
    assert_eq!(found.len(), 2);
    assert!(found[0].dir.ends_with("copy") && found[1].dir.ends_with("fixture"));

    let err = load(&found[0]).err().expect("the copy loaded");
    assert_eq!(err, LoadError::FolderMismatch { folder: "copy".into(), id: "fixture".into() });
    let message = err.to_string();
    assert!(message.contains("copy") && message.contains("fixture"), "the notice names both: {message}");

    let dll = load(&found[1]).unwrap();
    assert_eq!(dll.manifest.id, "fixture");
}

#[test]
fn twenty_plugins_are_found_and_loaded_within_budget() {
    let plugins = Plugins::new("twenty");
    for i in 1..=20 {
        let id = format!("p{i:02}");
        plugins.add(&id, &manifest(&id, 1), Some(&format!("{id}.dll")));
    }

    let started = Instant::now();
    tidy(plugins.path());
    let found = discover(plugins.path());
    let loaded: Vec<_> = found.iter().map(|f| load(f).unwrap()).collect();
    let took = started.elapsed();

    println!("tidy, discover and load of 20 plugins: {:.2} ms", took.as_secs_f64() * 1000.0);
    assert_eq!(loaded.len(), 20);
    let ids: Vec<&str> = loaded.iter().map(|d| d.manifest.id.as_str()).collect();
    assert_eq!(ids[0], "p01");
    assert_eq!(ids[19], "p20");
    assert!(took < Duration::from_millis(150), "20 plugins took {took:?}, over the 150 ms budget");
}
