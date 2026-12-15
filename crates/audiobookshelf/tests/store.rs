//! The credentials file: saved, loaded, replaced and deleted, and readable only by the current
//! user. The budget test saves and loads it as often as a long listening session renews.

use prestissimo_audiobookshelf::{Auth, CredentialStore, Credentials};
use std::time::{Duration, Instant};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("prestissimo-abs-store-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn creds(token: &str) -> Credentials {
    Credentials { server: "https://abs.example.com".into(), username: "alice".into(), auth: Auth::RefreshToken(token.into()) }
}

fn names(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[test]
fn credentials_round_trip_and_replace_the_old_file_whole() {
    let dir = temp_dir("round-trip");
    let store = CredentialStore::at(dir.join("prestissimo").join("audiobookshelf.json"));
    assert_eq!(store.load().unwrap(), None, "nothing saved yet");
    store.delete().unwrap(); // nothing to delete is fine

    store.save(&creds("first-token")).unwrap(); // creates the folder
    assert_eq!(store.load().unwrap(), Some(creds("first-token")));

    store.save(&creds("second-token")).unwrap();
    assert_eq!(store.load().unwrap(), Some(creds("second-token")));
    let text = std::fs::read_to_string(store.path()).unwrap();
    assert!(!text.contains("first-token"));
    assert_eq!(names(&dir.join("prestissimo")), ["audiobookshelf.json"], "no temporary file left behind");

    let key = Credentials { server: "http://10.20.30.5:13378".into(), username: "bob".into(), auth: Auth::ApiKey("a-key".into()) };
    store.save(&key).unwrap();
    assert_eq!(store.load().unwrap(), Some(key));

    store.delete().unwrap();
    assert_eq!(store.load().unwrap(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_damaged_file_is_an_error_that_does_not_quote_it() {
    let dir = temp_dir("damaged");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("audiobookshelf.json");
    std::fs::write(&path, r#"{"server":"https://abs.example.com","refresh_token":"secret-tok"#).unwrap();
    let err = CredentialStore::at(&path).load().unwrap_err();
    assert!(!format!("{err:#}").contains("secret-tok"), "{err:#}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_default_location_is_in_appdata_prestissimo() {
    if std::env::var_os("APPDATA").is_some() {
        let store = CredentialStore::default_location().unwrap();
        assert!(store.path().ends_with("prestissimo\\audiobookshelf.json") || store.path().ends_with("prestissimo/audiobookshelf.json"));
    }
}

#[cfg(windows)]
#[test]
fn the_saved_file_is_readable_only_by_the_current_user() {
    let dir = temp_dir("private");
    let store = CredentialStore::at(dir.join("audiobookshelf.json"));
    store.save(&creds("private-token")).unwrap();
    assert!(store.is_private().unwrap(), "only the current user may open the file");
    // Replaced: still private (the new file is made private before it is renamed in).
    store.save(&creds("next-token")).unwrap();
    assert!(store.is_private().unwrap());

    // The check is real: a file written the ordinary way inherits the folder's access list
    // (SYSTEM and Administrators at least) and is not private.
    let plain = CredentialStore::at(dir.join("plain.json"));
    std::fs::write(plain.path(), creds("x").to_json()).unwrap();
    assert!(!plain.is_private().unwrap(), "an inherited access list is not private");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A save happens on the thread of the call that renewed (once an hour while listening), so it
/// must be quick: each of 100 saves (written, flushed to disk, renamed) within 250 ms, and 1,000
/// loads within a second.
#[test]
fn budget_saving_and_loading_credentials() {
    let dir = temp_dir("budget");
    let store = CredentialStore::at(dir.join("audiobookshelf.json"));
    let token = "eyJhbGciOiJIUzI1NiJ9.".to_string() + &"x".repeat(300) + ".sig";
    let mut slowest = Duration::ZERO;
    let t = Instant::now();
    for i in 0..100 {
        let one = Instant::now();
        store.save(&creds(&format!("{token}{i}"))).unwrap();
        slowest = slowest.max(one.elapsed());
    }
    let saving = t.elapsed();
    let t = Instant::now();
    for _ in 0..1_000 {
        store.load().unwrap().unwrap();
    }
    let loading = t.elapsed();
    println!("100 saves: {saving:?}, slowest {slowest:?} (budget 250 ms each); 1,000 loads: {loading:?} (budget 1 s)");
    assert!(slowest < Duration::from_millis(250), "a save took {slowest:?}");
    assert!(loading < Duration::from_secs(1), "1,000 loads took {loading:?}");
    assert_eq!(store.load().unwrap().unwrap().auth, Auth::RefreshToken(format!("{token}99")));
    let _ = std::fs::remove_dir_all(&dir);
}
