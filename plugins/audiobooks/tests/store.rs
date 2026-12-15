//! The credentials' JSON form and loading them from a file. The plugin keeps the sign-in as a
//! host secret, which the host's own tests keep owner-only, so the client writes no file; the
//! file is read only to carry an old sign-in over.

use audiobooks::abs::{Auth, CredentialStore, Credentials};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("prestissimo-abs-store-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn creds(token: &str) -> Credentials {
    Credentials { server: "https://abs.example.com".into(), username: "alice".into(), auth: Auth::RefreshToken(token.into()) }
}

#[test]
fn credentials_round_trip_as_json_and_load_from_a_file() {
    let dir = temp_dir("round-trip");
    std::fs::create_dir_all(&dir).unwrap();
    let store = CredentialStore::at(dir.join("audiobookshelf.json"));
    assert_eq!(store.load().unwrap(), None, "nothing kept yet");
    store.delete().unwrap(); // nothing to delete is fine

    let token = creds("first-token");
    assert_eq!(Credentials::from_json(&token.to_json()).unwrap(), token);
    std::fs::write(store.path(), token.to_json()).unwrap();
    assert_eq!(store.load().unwrap(), Some(token));

    let key = Credentials { server: "http://10.20.30.5:13378".into(), username: "bob".into(), auth: Auth::ApiKey("a-key".into()) };
    assert_eq!(Credentials::from_json(&key.to_json()).unwrap(), key);
    std::fs::write(store.path(), key.to_json()).unwrap();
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
