//! The one-time carry-over from the Audiobooks compiled into Prestissimo: its sign-in file
//! becomes the plugin's secret, and its settings file the plugin's settings. The old files are
//! found beside the plugin's data folder (`%APPDATA%\prestissimo\plugin-data\audiobooks`, two
//! folders up), so each test makes a folder of that shape of its own and never touches the PC's
//! real files.

use audiobooks::abs::{Auth, Credentials};
use audiobooks::carry_over::carry_over;
use prestissimo_plugin::serde_json::json;
use prestissimo_plugin::testkit::TestHost;
use prestissimo_plugin::{HostAnswer, HostCall};
use std::path::{Path, PathBuf};

const SECRET_TOKEN: &str = "rt-secret-token-never-shown";

/// `<temp>\<name>\prestissimo`, empty: the old files' folder.
fn appdata(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("prestissimo-ab-carry-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let old = root.join("prestissimo");
    std::fs::create_dir_all(&old).unwrap();
    old
}

/// A test host whose data folder is `data`.
fn host_with_data(data: &Path) -> TestHost {
    let test = TestHost::new();
    let data = data.to_path_buf();
    test.answer_some(move |call| matches!(call, HostCall::DataDir).then(|| HostAnswer::DataDir(data.clone())));
    test
}

fn credentials() -> Credentials {
    Credentials { server: "https://abs.example.com".into(), username: "alice".into(), auth: Auth::RefreshToken(SECRET_TOKEN.into()) }
}

fn logs(test: &TestHost) -> Vec<String> {
    test.calls().into_iter().filter_map(|c| if let HostCall::Log { line } = c { Some(line) } else { None }).collect()
}

/// Every call that writes something: a secret or a setting.
fn writes(test: &TestHost) -> usize {
    test.calls().iter().filter(|c| matches!(c, HostCall::SetSecret { .. } | HostCall::SetSetting { .. })).count()
}

#[test]
fn the_old_sign_in_and_settings_carry_over_once_and_the_old_files_go() {
    let old = appdata("once");
    let sign_in = old.join("audiobookshelf.json");
    let settings = old.join("audiobooks.json");
    std::fs::write(&sign_in, credentials().to_json()).unwrap();
    std::fs::write(&settings, json!({ "speed": 1.7, "volume": 55, "device_id": "prestissimo-0123456789abcdef" }).to_string()).unwrap();
    let test = host_with_data(&old.join("plugin-data").join("audiobooks"));
    let host = test.host();

    carry_over(&host);
    let kept = host.secret("credentials").expect("the sign-in is a secret now");
    assert_eq!(Credentials::from_json(&kept).unwrap(), credentials());
    assert_eq!(host.setting("speed"), Some(json!(1.7)));
    assert_eq!(host.setting("volume"), None, "the volume is the player's now");
    assert_eq!(host.setting("device_id"), Some(json!("prestissimo-0123456789abcdef")));
    assert!(!sign_in.exists() && !settings.exists(), "the old files go once kept");
    assert_eq!(logs(&test), ["Carried over the Audiobookshelf sign-in.", "Carried over the speed and device id."]);
    assert!(test.calls().iter().all(|c| !format!("{c:?}").contains(SECRET_TOKEN)), "no call shows the token: {:?}", test.calls());

    // A second run reads nothing old, even with old files back in place.
    std::fs::write(&sign_in, credentials().to_json()).unwrap();
    std::fs::write(&settings, json!({ "speed": 2.5, "volume": 10, "device_id": "prestissimo-other" }).to_string()).unwrap();
    let before = (writes(&test), logs(&test).len());
    carry_over(&host);
    assert_eq!((writes(&test), logs(&test).len()), before, "nothing carried twice");
    assert!(sign_in.exists() && settings.exists(), "files it did not read stay");
    assert_eq!(host.setting("speed"), Some(json!(1.7)));
    let _ = std::fs::remove_dir_all(old.parent().unwrap());
}

#[test]
fn a_secret_that_could_not_be_kept_leaves_the_old_file() {
    let old = appdata("refused");
    let sign_in = old.join("audiobookshelf.json");
    std::fs::write(&sign_in, credentials().to_json()).unwrap();
    let test = TestHost::new();
    let data = old.join("plugin-data").join("audiobooks");
    test.answer_some(move |call| match call {
        HostCall::DataDir => Some(HostAnswer::DataDir(data.clone())),
        HostCall::SetSecret { .. } => Some(HostAnswer::Refused("The secrets file could not be written.".into())),
        _ => None,
    });
    let host = test.host();
    carry_over(&host);
    assert_eq!(host.secret("credentials"), None);
    assert!(sign_in.exists(), "the only copy of the sign-in stays");
    assert!(!logs(&test).iter().any(|l| l == "Carried over the Audiobookshelf sign-in."), "{:?}", logs(&test));
    assert!(logs(&test).iter().all(|l| !l.contains(SECRET_TOKEN)), "{:?}", logs(&test));
    let _ = std::fs::remove_dir_all(old.parent().unwrap());
}

#[test]
fn a_damaged_old_file_is_left_and_never_quoted() {
    let old = appdata("damaged");
    let sign_in = old.join("audiobookshelf.json");
    let damaged = format!(r#"{{"server":"https://abs.example.com","refresh_token":"{SECRET_TOKEN}"#);
    std::fs::write(&sign_in, &damaged).unwrap();
    let test = host_with_data(&old.join("plugin-data").join("audiobooks"));
    let host = test.host();
    carry_over(&host);
    assert_eq!(host.secret("credentials"), None);
    assert_eq!(std::fs::read_to_string(&sign_in).unwrap(), damaged, "left as it was");
    let logged = logs(&test);
    assert!(logged.iter().any(|l| l.contains("could not be read")), "the log says so: {logged:?}");
    assert!(test.calls().iter().all(|c| !format!("{c:?}").contains(SECRET_TOKEN)), "never quoted: {:?}", test.calls());
    let _ = std::fs::remove_dir_all(old.parent().unwrap());
}

#[test]
fn a_test_host_with_another_data_folder_never_reads_the_old_files() {
    let old = appdata("elsewhere");
    let sign_in = old.join("audiobookshelf.json");
    let settings = old.join("audiobooks.json");
    std::fs::write(&sign_in, credentials().to_json()).unwrap();
    std::fs::write(&settings, json!({ "speed": 1.7, "volume": 55, "device_id": "prestissimo-0123456789abcdef" }).to_string()).unwrap();
    // A data folder two up from the old files, but not a plugin's data folder.
    for data in [old.join("other").join("audiobooks"), old.join("plugin-data").join("someone-else")] {
        let test = host_with_data(&data);
        carry_over(&test.host());
        assert_eq!((writes(&test), logs(&test).len()), (0, 0), "{data:?}: {:?}", test.calls());
    }
    // The test kit's own data folder, in the temp folder.
    let test = TestHost::new();
    carry_over(&test.host());
    assert_eq!((writes(&test), logs(&test).len()), (0, 0), "{:?}", test.calls());
    assert!(sign_in.exists() && settings.exists());
    let _ = std::fs::remove_dir_all(old.parent().unwrap());
}
